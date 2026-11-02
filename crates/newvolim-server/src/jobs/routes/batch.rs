//! Transactional multi-job admission and submission.
use super::compatibility::{compatibility_for, job_contracts, resolve_compatibility};
use super::drafts::pin_current_dataset_versions;
use crate::jobs::admission::submit_job_impl;
use crate::jobs::routes::admission::job_admission_error_to_api;
use axum::{
    extract::{Extension, Path as AxumPath, State},
    http::StatusCode,
    Json,
};
use newvolim_protocol::{
    DatasetInputRef, JobBatchMode, JobBatchSubmission, JobBatchSubmissionResult, JobBatchSummary,
    JobCompatibilityRequest, JobInputSelection, JobOutputTarget, JobSubmission,
    RequestedOutputPlacement,
};

use crate::auth_store::Identity;
use crate::http::error::CanonicalApiError;
use crate::jobs::store::JobStore;
use crate::server_services::bounded_storage;
use crate::AppState;

fn batch_output_target(
    placement: &RequestedOutputPlacement,
    dataset: &str,
    multiple: bool,
) -> Result<JobOutputTarget, CanonicalApiError> {
    match placement {
        RequestedOutputPlacement::DefinitionDefault => Ok(JobOutputTarget::InInputDataset {
            group_name: None,
            conflict_policy: newvolim_protocol::JobOutputConflictPolicy::Fail,
        }),
        RequestedOutputPlacement::InputDataset {
            namespace,
            conflict_policy,
        } => Ok(JobOutputTarget::InInputDataset {
            group_name: (!namespace.is_empty()).then(|| namespace.clone()),
            conflict_policy: *conflict_policy,
        }),
        RequestedOutputPlacement::ConfiguredRoot {
            root_id,
            relative_name_template,
            conflict_policy,
        } => {
            if multiple && !relative_name_template.contains("{dataset}") {
                return Err(CanonicalApiError::from((
                    StatusCode::BAD_REQUEST,
                    "per-dataset output templates must contain {dataset}".into(),
                )));
            }
            Ok(JobOutputTarget::SeparateDataset {
                configured_root_id: root_id.0.clone(),
                relative_name: relative_name_template.replace("{dataset}", dataset),
                conflict_policy: *conflict_policy,
            })
        }
    }
}

fn selected_batch_datasets(
    inputs: &JobInputSelection,
) -> Result<Vec<DatasetInputRef>, CanonicalApiError> {
    let JobInputSelection::Datasets { datasets } = inputs else {
        return Err(CanonicalApiError::from((
            StatusCode::BAD_REQUEST,
            "this batch endpoint currently accepts catalog datasets".into(),
        )));
    };
    let mut datasets = datasets.clone();
    datasets.sort_by_key(|dataset| dataset.ordinal);
    if datasets
        .windows(2)
        .any(|pair| pair[0].ordinal == pair[1].ordinal)
    {
        return Err(CanonicalApiError::new(
            StatusCode::BAD_REQUEST,
            "duplicate input ordinal".into(),
        ));
    }
    Ok(datasets)
}

fn batch_requests(
    state: &AppState,
    submission: &JobBatchSubmission,
) -> Result<(JobBatchMode, Vec<JobSubmission>), CanonicalApiError> {
    let definition = state
        .jobs
        .definitions()
        .into_iter()
        .find(|definition| definition.id == submission.definition_id.0)
        .ok_or_else(|| (StatusCode::BAD_REQUEST, "unknown job definition".into()))?;
    if definition.version != submission.definition_version.0 {
        return Err(CanonicalApiError::from((
            StatusCode::CONFLICT,
            "job definition version changed".into(),
        )));
    }
    if submission.resources.profile_id != definition.profile.profile_id
        || submission
            .resources
            .maximum_memory_per_node
            .is_some_and(|memory| memory > definition.profile.maximum_memory_per_node)
    {
        return Err(CanonicalApiError::from((
            StatusCode::BAD_REQUEST,
            "requested resources exceed the selected server profile".into(),
        )));
    }
    let compatibility = compatibility_for(
        state,
        &JobCompatibilityRequest {
            definition_id: submission.definition_id.clone(),
            definition_version: submission.definition_version,
            inputs: submission.inputs.clone(),
            payload: submission.payload.clone(),
        },
    );
    if !compatibility.compatible {
        return Err(CanonicalApiError::from((
            StatusCode::CONFLICT,
            serde_json::to_string(&compatibility)
                .unwrap_or_else(|_| "inputs are incompatible".into()),
        )));
    }
    let datasets = selected_batch_datasets(&submission.inputs)?;
    if datasets
        .iter()
        .any(|dataset| dataset.expected_version.is_none())
    {
        return Err(CanonicalApiError::from((
            StatusCode::INTERNAL_SERVER_ERROR,
            "batch admission did not pin a concrete dataset publication".into(),
        )));
    }
    let (_, _, mode) = job_contracts(&definition.id)?;
    if mode == JobBatchMode::MapEach && datasets.len() > JobStore::MAX_BATCH_JOBS {
        return Err(CanonicalApiError::new(
            StatusCode::BAD_REQUEST,
            format!(
                "a batch may create at most {} jobs",
                JobStore::MAX_BATCH_JOBS
            ),
        ));
    }
    let output_placement = submission.output.clone();
    let requests = match mode {
        JobBatchMode::MapEach => datasets
            .iter()
            .map(|dataset| {
                Ok(JobSubmission {
                    definition_id: definition.id.clone(),
                    input_dataset: dataset.dataset_id.clone(),
                    input_dataset_version: dataset.expected_version,
                    payload: submission.payload.clone(),
                    output: batch_output_target(
                        &output_placement,
                        &dataset.dataset_id.0,
                        datasets.len() > 1,
                    )?,
                })
            })
            .collect::<Result<Vec<_>, CanonicalApiError>>()?,
        JobBatchMode::Reduce
            if crate::jobs::store::DEFINITION_REGISTRY
                .submission_policy(&definition.id)
                .is_ok_and(|policy| {
                    policy == crate::jobs::store::SubmissionPolicy::Registration
                }) =>
        {
            let first = datasets.first().ok_or_else(|| {
                (
                    StatusCode::BAD_REQUEST,
                    "registration needs a fixed dataset".into(),
                )
            })?;
            let mut payload = submission.payload.clone();
            let object = payload.as_object_mut().ok_or_else(|| {
                (
                    StatusCode::BAD_REQUEST,
                    "registration payload must be an object".into(),
                )
            })?;
            object.insert(
                "movingDatasets".into(),
                serde_json::to_value(
                    datasets
                        .iter()
                        .skip(1)
                        .map(|dataset| dataset.dataset_id.0.clone())
                        .collect::<Vec<_>>(),
                )
                .unwrap(),
            );
            vec![JobSubmission {
                definition_id: definition.id,
                input_dataset: first.dataset_id.clone(),
                input_dataset_version: first.expected_version,
                payload,
                output: batch_output_target(&output_placement, &first.dataset_id.0, false)?,
            }]
        }
        JobBatchMode::Reduce => {
            return Err(CanonicalApiError::from((
                StatusCode::NOT_IMPLEMENTED,
                "this reduce job still requires its definition-specific V1 payload".into(),
            )));
        }
        JobBatchMode::CoupledMap | JobBatchMode::Single => {
            return Err(CanonicalApiError::from((
                StatusCode::NOT_IMPLEMENTED,
                "batch mode is not implemented".into(),
            )));
        }
    };
    // Validate every dataset, payload and output location before the first child is admitted.
    for request in &requests {
        let root = state.resolve_dataset(&request.input_dataset)?;
        state
            .jobs
            .preflight_submission(request, &root)
            .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    }
    Ok((mode, requests))
}

pub(crate) async fn submit_job_batch(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    Json(submission): Json<JobBatchSubmission>,
) -> Result<(StatusCode, Json<JobBatchSubmissionResult>), CanonicalApiError> {
    // The coordinator owns every admission capability and journal transition. Disconnecting or
    // timing out the HTTP request drops only this JoinHandle; Tokio continues the owned task to a
    // durable commit or rollback boundary.
    let recovery = state.jobs.clone();
    let (result_tx, result_rx) = tokio::sync::oneshot::channel();
    // The supervisor is independently owned too: dropping the HTTP future drops only the result
    // receiver. It still observes coordinator panic and reconciles its durable journal live.
    tokio::spawn(async move {
        let result = match tokio::spawn(coordinate_job_batch(state, identity, submission)).await {
            Ok(result) => result,
            Err(error) => {
                let recovery_error =
                    bounded_storage(move || recovery.recover_incomplete_batch_admissions())
                        .await
                        .err()
                        .map(|message| format!("; live reconciliation also failed: {message}"))
                        .unwrap_or_default();
                Err(CanonicalApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("batch admission coordinator stopped: {error}{recovery_error}"),
                ))
            }
        };
        let _ = result_tx.send(result);
    });
    result_rx.await.map_err(|_| {
        CanonicalApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "batch admission supervisor stopped".to_owned(),
        )
    })?
}

async fn coordinate_job_batch(
    state: AppState,
    identity: Identity,
    mut submission: JobBatchSubmission,
) -> Result<(StatusCode, Json<JobBatchSubmissionResult>), CanonicalApiError> {
    pin_current_dataset_versions(&state, &mut submission.inputs)?;
    if submission.launch_draft_id.is_some() != submission.launch_draft_revision.is_some() {
        return Err(CanonicalApiError::from((
            StatusCode::BAD_REQUEST,
            "launchDraftId and launchDraftRevision must be supplied together".into(),
        )));
    }
    if let (Some(id), Some(revision)) = (
        &submission.launch_draft_id,
        submission.launch_draft_revision,
    ) {
        let draft = state
            .jobs
            .launch_draft(&identity.0, &id.0)
            .map_err(|message| CanonicalApiError::new(StatusCode::NOT_FOUND, message))?;
        if draft.revision != revision
            || draft.definition_id != submission.definition_id
            || draft.definition_version != submission.definition_version
            || draft.inputs != submission.inputs
            || draft.payload != submission.payload
        {
            return Err((
                StatusCode::CONFLICT,
                "launch draft changed before submission".into(),
            )
                .into());
        }
        let recomputed = resolve_compatibility(
            state.clone(),
            &identity,
            &JobCompatibilityRequest {
                definition_id: submission.definition_id.clone(),
                definition_version: submission.definition_version,
                inputs: submission.inputs.clone(),
                payload: submission.payload.clone(),
            },
        )
        .await?;
        if recomputed.compatibility_token != draft.compatibility.compatibility_token {
            return Err((
                StatusCode::CONFLICT,
                "launch compatibility changed before submission".into(),
            )
                .into());
        }
    }
    let (mode, requests) = batch_requests(&state, &submission)?;
    let planned_children = requests
        .iter()
        .map(|request| {
            (
                uuid::Uuid::new_v4().to_string(),
                Some(request.input_dataset.0.clone()),
            )
        })
        .collect::<Vec<_>>();
    let planned_child_ids = planned_children
        .iter()
        .map(|child| child.0.clone())
        .collect::<Vec<_>>();
    state
        .jobs
        .claim_batch_capacity(&identity.0, &planned_child_ids)
        .map_err(|message| CanonicalApiError::new(StatusCode::TOO_MANY_REQUESTS, message))?;
    struct CapacityRelease {
        jobs: JobStore,
        ids: Vec<String>,
    }
    impl Drop for CapacityRelease {
        fn drop(&mut self) {
            self.jobs.release_batch_capacity(&self.ids);
        }
    }
    let _capacity_release = CapacityRelease {
        jobs: state.jobs.clone(),
        ids: planned_child_ids.clone(),
    };
    let planned_output_reservations = planned_children
        .iter()
        .zip(&requests)
        .map(|((job_id, _), request)| {
            Ok((
                job_id.clone(),
                request.clone(),
                state.resolve_dataset(&request.input_dataset)?,
            ))
        })
        .collect::<Result<Vec<_>, CanonicalApiError>>()?;
    // The Preparing journal must precede every durable reservation so live/startup recovery knows
    // the complete owner set for any side effect the coordinator can leave behind.
    let admission_jobs = state.jobs.clone();
    let admission_owner = identity.0.clone();
    let admission_definition = submission.definition_id.0.clone();
    let admission_version = submission.definition_version.0;
    let admission_children = planned_children.clone();
    let admission = match bounded_storage(move || {
        admission_jobs.begin_batch_admission(
            &admission_owner,
            &admission_definition,
            admission_version,
            mode,
            admission_children,
        )
    })
    .await
    .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?
    {
        Ok(admission) => admission,
        Err(message) => {
            let _ = state
                .jobs
                .release_batch_output_reservations(&planned_child_ids);
            return Err(CanonicalApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                message,
            ));
        }
    };
    let reservation_jobs = state.jobs.clone();
    let reservation_result = match bounded_storage(move || {
        reservation_jobs.reserve_batch_outputs(&planned_output_reservations)
    })
    .await
    {
        Ok(result) => result,
        Err(message) => {
            let _ = state.jobs.discard_batch(&identity.0, &admission.batch_id.0);
            return Err(CanonicalApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                message,
            ));
        }
    };
    if let Err(message) = reservation_result {
        let _ = state.jobs.discard_batch(&identity.0, &admission.batch_id.0);
        return Err(CanonicalApiError::new(StatusCode::CONFLICT, message));
    }
    let mut children = Vec::with_capacity(requests.len());
    for (request, (reserved_job_id, _)) in requests.into_iter().zip(&planned_children) {
        let input = request.input_dataset.clone();
        let summary = match submit_job_impl(
            state.clone(),
            identity.0.clone(),
            request,
            true,
            Some(reserved_job_id.clone()),
        )
        .await
        {
            Ok(result) => result,
            Err(error) => {
                state.jobs.discard_deferred(
                    &children
                        .iter()
                        .map(|(id, _): &(String, Option<String>)| id.clone())
                        .collect::<Vec<_>>(),
                );
                let _ = state
                    .jobs
                    .release_batch_output_reservations(&planned_child_ids);
                let _ = state.jobs.discard_batch(&identity.0, &admission.batch_id.0);
                return Err(job_admission_error_to_api(error));
            }
        };
        children.push((summary.id, Some(input.0)));
    }
    let child_ids = children
        .iter()
        .map(|(id, _)| id.clone())
        .collect::<Vec<_>>();
    debug_assert_eq!(
        children.iter().map(|child| &child.0).collect::<Vec<_>>(),
        planned_children
            .iter()
            .map(|child| &child.0)
            .collect::<Vec<_>>()
    );
    let commit_jobs = state.jobs.clone();
    let commit_owner = identity.0.clone();
    let commit_batch = admission.batch_id.0.clone();
    let result = match bounded_storage(move || {
        commit_jobs.commit_batch_admission(&commit_owner, &commit_batch)
    })
    .await
    .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?
    {
        Ok(result) => result,
        Err(message) => {
            state.jobs.discard_deferred(&child_ids);
            let _ = state
                .jobs
                .release_batch_output_reservations(&planned_child_ids);
            let _ = state.jobs.discard_batch(&identity.0, &admission.batch_id.0);
            return Err(CanonicalApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                message,
            ));
        }
    };
    if let (Some(id), Some(revision)) =
        (submission.launch_draft_id, submission.launch_draft_revision)
    {
        let draft_jobs = state.jobs.clone();
        let draft_owner = identity.0.clone();
        let draft_id = id.0.clone();
        let draft_batch = result.batch_id.clone();
        let linked = bounded_storage(move || {
            draft_jobs.mark_launch_draft_submitted(&draft_owner, &draft_id, revision, draft_batch)
        })
        .await;
        if let Err(message) = linked.and_then(|result| result) {
            // Admission is already durably committed. Never expose a pre-commit error that invites
            // duplicate submission; the batch remains authoritative and recovery will dispatch it.
            eprintln!(
                "launch draft {} could not be linked to committed batch {}: {message}",
                id.0, result.batch_id.0
            );
        }
    }
    let dispatcher = state.jobs.clone();
    tokio::task::spawn_blocking(move || dispatcher.dispatch_committed_batch(&child_ids));
    Ok((StatusCode::ACCEPTED, Json(result)))
}

fn summarize_batch(
    state: &AppState,
    owner: &str,
    id: &str,
) -> Result<JobBatchSummary, CanonicalApiError> {
    state
        .jobs
        .batch_summary(owner, id)
        .map_err(|message| CanonicalApiError::new(StatusCode::NOT_FOUND, message))
}

pub(crate) async fn job_batch_summary(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<Json<JobBatchSummary>, CanonicalApiError> {
    let id = path.id;
    summarize_batch(&state, &identity.0, &id)
        .map(Json)
        .map_err(CanonicalApiError::from)
}

pub(crate) async fn cancel_job_batch(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<Json<JobBatchSummary>, CanonicalApiError> {
    let id = path.id;
    let jobs = state.jobs.clone();
    let owner = identity.0.clone();
    let batch_id = id.clone();
    bounded_storage(move || -> Result<(), String> {
        jobs.coordinator().cancel_batch(&owner, &batch_id)
    })
    .await
    .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?
    .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    summarize_batch(&state, &identity.0, &id)
        .map(Json)
        .map_err(CanonicalApiError::from)
}
