//! Transactional multi-job admission and submission.
use super::compatibility::{
    compatibility_for, job_contracts, pin_current_dataset_versions, CompatibilityError,
    CompatibilityErrorKind,
};
use super::resolution::resolve_compatibility;
use crate::jobs::admission::service::submit_job_impl;
use crate::jobs::admission_error::JobAdmissionErrorKind;
use newvolim_protocol::{
    DatasetInputRef, JobBatchMode, JobBatchSubmission, JobBatchSubmissionResult, JobBatchSummary,
    JobCompatibilityRequest, JobInputSelection, JobOutputTarget, JobSubmission,
    RequestedOutputPlacement,
};

use crate::jobs::application::context::{JobBatchContext, JobBatchControlContext};
use crate::jobs::store::owner::JobStore;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BatchErrorKind {
    Invalid,
    Conflict,
    NotFound,
    Capacity,
    Unavailable,
    Unsupported,
    Internal,
}

#[derive(Debug)]
pub(crate) struct BatchError {
    pub(crate) kind: BatchErrorKind,
    pub(crate) message: String,
}

impl BatchError {
    fn new(kind: BatchErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl From<(BatchErrorKind, String)> for BatchError {
    fn from((kind, message): (BatchErrorKind, String)) -> Self {
        Self::new(kind, message)
    }
}

impl From<CompatibilityError> for BatchError {
    fn from(error: CompatibilityError) -> Self {
        let kind = match error.kind {
            CompatibilityErrorKind::Invalid => BatchErrorKind::Invalid,
            CompatibilityErrorKind::Conflict => BatchErrorKind::Conflict,
            CompatibilityErrorKind::Unavailable => BatchErrorKind::Unavailable,
            CompatibilityErrorKind::Internal => BatchErrorKind::Internal,
        };
        Self::new(kind, error.message)
    }
}

fn batch_output_target(
    placement: &RequestedOutputPlacement,
    dataset: &str,
    multiple: bool,
) -> Result<JobOutputTarget, BatchError> {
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
                return Err(BatchError::from((
                    BatchErrorKind::Invalid,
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

fn selected_batch_datasets(inputs: &JobInputSelection) -> Result<Vec<DatasetInputRef>, BatchError> {
    let JobInputSelection::Datasets { datasets } = inputs else {
        return Err(BatchError::from((
            BatchErrorKind::Invalid,
            "this batch endpoint currently accepts catalog datasets".into(),
        )));
    };
    let mut datasets = datasets.clone();
    datasets.sort_by_key(|dataset| dataset.ordinal);
    if datasets
        .windows(2)
        .any(|pair| pair[0].ordinal == pair[1].ordinal)
    {
        return Err(BatchError::new(
            BatchErrorKind::Invalid,
            "duplicate input ordinal",
        ));
    }
    Ok(datasets)
}

fn batch_requests(
    state: &JobBatchContext,
    submission: &JobBatchSubmission,
) -> Result<(JobBatchMode, Vec<JobSubmission>), BatchError> {
    let definition = state
        .jobs()
        .definitions()
        .into_iter()
        .find(|definition| definition.id == submission.definition_id.0)
        .ok_or_else(|| (BatchErrorKind::Invalid, "unknown job definition".into()))?;
    if definition.version != submission.definition_version.0 {
        return Err(BatchError::from((
            BatchErrorKind::Conflict,
            "job definition version changed".into(),
        )));
    }
    if submission.resources.profile_id != definition.profile.profile_id
        || submission
            .resources
            .maximum_memory_per_node
            .is_some_and(|memory| memory > definition.profile.maximum_memory_per_node)
    {
        return Err(BatchError::from((
            BatchErrorKind::Invalid,
            "requested resources exceed the selected server profile".into(),
        )));
    }
    let compatibility = compatibility_for(
        state.compatibility(),
        &JobCompatibilityRequest {
            definition_id: submission.definition_id.clone(),
            definition_version: submission.definition_version,
            inputs: submission.inputs.clone(),
            payload: submission.payload.clone(),
        },
    );
    if !compatibility.compatible {
        return Err(BatchError::from((
            BatchErrorKind::Conflict,
            serde_json::to_string(&compatibility)
                .unwrap_or_else(|_| "inputs are incompatible".into()),
        )));
    }
    let datasets = selected_batch_datasets(&submission.inputs)?;
    if datasets
        .iter()
        .any(|dataset| dataset.expected_version.is_none())
    {
        return Err(BatchError::from((
            BatchErrorKind::Internal,
            "batch admission did not pin a concrete dataset publication".into(),
        )));
    }
    let (_, _, mode) = job_contracts(&definition.id)?;
    if mode == JobBatchMode::MapEach
        && datasets.len() > crate::jobs::admission::scheduler::JobAdmissionScheduler::MAX_BATCH_JOBS
    {
        return Err(BatchError::new(
            BatchErrorKind::Invalid,
            format!(
                "a batch may create at most {} jobs",
                crate::jobs::admission::scheduler::JobAdmissionScheduler::MAX_BATCH_JOBS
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
            .collect::<Result<Vec<_>, BatchError>>()?,
        JobBatchMode::Reduce => {
            let callback = crate::jobs::definitions::DEFINITION_REGISTRY
                .reduce_batch_callback(&definition.id)
                .map_err(|message| BatchError::new(BatchErrorKind::Invalid, message))?
                .ok_or_else(|| {
                    BatchError::new(
                        BatchErrorKind::Unsupported,
                        "this reduce job still requires its definition-specific V1 payload",
                    )
                })?;
            let (first, payload) = callback(submission.payload.clone(), &datasets)
                .map_err(|message| BatchError::new(BatchErrorKind::Invalid, message))?;
            let output = batch_output_target(&output_placement, &first.dataset_id.0, false)?;
            vec![JobSubmission {
                definition_id: definition.id,
                input_dataset: first.dataset_id,
                input_dataset_version: first.expected_version,
                payload,
                output,
            }]
        }
        JobBatchMode::CoupledMap | JobBatchMode::Single => {
            return Err(BatchError::from((
                BatchErrorKind::Unsupported,
                "batch mode is not implemented".into(),
            )));
        }
    };
    // Validate every dataset, payload and output location before the first child is admitted.
    for request in &requests {
        let root = state
            .resolution()
            .resolver()
            .resolve_dataset(&request.input_dataset)
            .map_err(|error| BatchError::new(BatchErrorKind::Invalid, error.into_message()))?;
        crate::jobs::admission::scheduler::JobAdmissionScheduler::from_store(state.jobs().clone())
            .preflight_submission(request, &root)
            .map_err(|message| BatchError::new(BatchErrorKind::Invalid, message))?;
    }
    Ok((mode, requests))
}

pub(crate) async fn submit_job_batch(
    state: JobBatchContext,
    actor: String,
    submission: JobBatchSubmission,
) -> Result<JobBatchSubmissionResult, BatchError> {
    // The coordinator owns every admission capability and journal transition. Disconnecting or
    // timing out the HTTP request drops only this JoinHandle; Tokio continues the owned task to a
    // durable commit or rollback boundary.
    let recovery = state.jobs().clone();
    let recovery_work = state.blocking_work().clone();
    let (result_tx, result_rx) = tokio::sync::oneshot::channel();
    // The supervisor is independently owned too: dropping the HTTP future drops only the result
    // receiver. It still observes coordinator panic and reconciles its durable journal live.
    tokio::spawn(async move {
        let result = match tokio::spawn(coordinate_job_batch(state, actor, submission)).await {
            Ok(result) => result,
            Err(error) => {
                let recovery_error = recovery_work.run(move || {
                    crate::jobs::recovery::service::JobRecovery::recover_incomplete_batch_admissions(
                        &recovery,
                    )
                })
                        .await
                        .err()
                        .map(|message| format!("; live reconciliation also failed: {message}"))
                        .unwrap_or_default();
                Err(BatchError::new(
                    BatchErrorKind::Internal,
                    format!("batch admission coordinator stopped: {error}{recovery_error}"),
                ))
            }
        };
        let _ = result_tx.send(result);
    });
    result_rx.await.map_err(|_| {
        BatchError::new(
            BatchErrorKind::Internal,
            "batch admission supervisor stopped".to_owned(),
        )
    })?
}

#[derive(Clone, Copy)]
enum BatchAdmissionCheckpoint {
    OutputsReserved,
    ChildrenAdmitted,
    Committed,
}

async fn checkpoint_batch_admission(
    state: &JobBatchContext,
    owner: &str,
    batch_id: &str,
    checkpoint: BatchAdmissionCheckpoint,
) -> Result<JobBatchSubmissionResult, String> {
    let jobs = state.jobs().clone();
    let owner = owner.to_owned();
    let batch_id = batch_id.to_owned();
    state
        .blocking_work()
        .run(move || {
            let batches = crate::jobs::application::batch_store::JobBatchStore::from_store(&jobs);
            match checkpoint {
                BatchAdmissionCheckpoint::OutputsReserved => {
                    batches.mark_batch_outputs_reserved(&owner, &batch_id)
                }
                BatchAdmissionCheckpoint::ChildrenAdmitted => {
                    batches.mark_batch_children_admitted(&owner, &batch_id)
                }
                BatchAdmissionCheckpoint::Committed => {
                    batches.commit_batch_admission(&owner, &batch_id)
                }
            }
        })
        .await?
}

async fn rollback_batch_admission(state: &JobBatchContext, batch_id: &str) -> Result<(), String> {
    let jobs = state.jobs().clone();
    let batch_id = batch_id.to_owned();
    state
        .blocking_work()
        .run(move || {
            crate::jobs::recovery::service::JobRecovery::rollback_batch_admission(&jobs, &batch_id)
        })
        .await?
}

fn with_rollback_error(message: String, rollback: Result<(), String>) -> String {
    match rollback {
        Ok(()) => message,
        Err(error) => format!("{message}; batch rollback also failed: {error}"),
    }
}

async fn coordinate_job_batch(
    state: JobBatchContext,
    actor: String,
    mut submission: JobBatchSubmission,
) -> Result<JobBatchSubmissionResult, BatchError> {
    pin_current_dataset_versions(state.compatibility(), &mut submission.inputs)?;
    if submission.launch_draft_id.is_some() != submission.launch_draft_revision.is_some() {
        return Err(BatchError::from((
            BatchErrorKind::Invalid,
            "launchDraftId and launchDraftRevision must be supplied together".into(),
        )));
    }
    if let (Some(id), Some(revision)) = (
        &submission.launch_draft_id,
        submission.launch_draft_revision,
    ) {
        let draft = crate::jobs::application::batch_store::JobBatchStore::from_store(state.jobs())
            .launch_draft(&actor, &id.0)
            .map_err(|message| BatchError::new(BatchErrorKind::NotFound, message))?;
        if draft.revision != revision
            || draft.definition_id != submission.definition_id
            || draft.definition_version != submission.definition_version
            || draft.inputs != submission.inputs
            || draft.payload != submission.payload
        {
            return Err((
                BatchErrorKind::Conflict,
                "launch draft changed before submission".into(),
            )
                .into());
        }
        let recomputed = resolve_compatibility(
            state.resolution().clone(),
            &actor,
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
                BatchErrorKind::Conflict,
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
    crate::jobs::admission::scheduler::JobAdmissionScheduler::from_store(state.jobs().clone())
        .claim_batch_capacity(&actor, &planned_child_ids)
        .map_err(|message| BatchError::new(BatchErrorKind::Capacity, message))?;
    struct CapacityRelease {
        jobs: JobStore,
        ids: Vec<String>,
    }
    impl Drop for CapacityRelease {
        fn drop(&mut self) {
            crate::jobs::admission::scheduler::JobAdmissionScheduler::from_store(self.jobs.clone())
                .release_batch_capacity(&self.ids);
        }
    }
    let _capacity_release = CapacityRelease {
        jobs: state.jobs().clone(),
        ids: planned_child_ids.clone(),
    };
    let planned_output_reservations = planned_children
        .iter()
        .zip(&requests)
        .map(|((job_id, _), request)| {
            Ok((
                job_id.clone(),
                request.clone(),
                state
                    .resolution()
                    .resolver()
                    .resolve_dataset(&request.input_dataset)
                    .map_err(|error| {
                        BatchError::new(BatchErrorKind::Invalid, error.into_message())
                    })?,
            ))
        })
        .collect::<Result<Vec<_>, BatchError>>()?;
    // The Preparing journal must precede every durable reservation so live/startup recovery knows
    // the complete owner set for any side effect the coordinator can leave behind.
    let admission_jobs = state.jobs().clone();
    let admission_owner = actor.clone();
    let admission_definition = submission.definition_id.0.clone();
    let admission_version = submission.definition_version.0;
    let admission_children = planned_children.clone();
    let admission = match state
        .blocking_work()
        .run(move || {
            crate::jobs::application::batch_store::JobBatchStore::from_store(&admission_jobs)
                .begin_batch_admission(
                    &admission_owner,
                    &admission_definition,
                    admission_version,
                    mode,
                    admission_children,
                )
        })
        .await
        .map_err(|message| BatchError::new(BatchErrorKind::Unavailable, message))?
    {
        Ok(admission) => admission,
        Err(message) => {
            let _ = crate::jobs::application::store_service::JobApplicationStore::new(
                state.jobs().clone(),
            )
            .release_batch_output_reservations(&planned_child_ids);
            return Err(BatchError::new(BatchErrorKind::Internal, message));
        }
    };
    let reservation_jobs = state.jobs().clone();
    let reservation_result = match state
        .blocking_work()
        .run(move || {
            crate::jobs::application::store_service::JobApplicationStore::new(
                reservation_jobs.clone(),
            )
            .reserve_batch_outputs(&planned_output_reservations)
        })
        .await
    {
        Ok(result) => result,
        Err(message) => {
            let rollback = rollback_batch_admission(&state, &admission.batch_id.0).await;
            return Err(BatchError::new(
                BatchErrorKind::Unavailable,
                with_rollback_error(message, rollback),
            ));
        }
    };
    if let Err(message) = reservation_result {
        let rollback = rollback_batch_admission(&state, &admission.batch_id.0).await;
        return Err(BatchError::new(
            BatchErrorKind::Conflict,
            with_rollback_error(message, rollback),
        ));
    }
    if let Err(message) = checkpoint_batch_admission(
        &state,
        &actor,
        &admission.batch_id.0,
        BatchAdmissionCheckpoint::OutputsReserved,
    )
    .await
    {
        let rollback = rollback_batch_admission(&state, &admission.batch_id.0).await;
        return Err(BatchError::new(
            BatchErrorKind::Internal,
            with_rollback_error(message, rollback),
        ));
    }
    let mut children = Vec::with_capacity(requests.len());
    for (request, (reserved_job_id, _)) in requests.into_iter().zip(&planned_children) {
        let input = request.input_dataset.clone();
        let summary = match submit_job_impl(
            state.admission_context(),
            actor.clone(),
            request,
            true,
            Some(reserved_job_id.clone()),
        )
        .await
        {
            Ok(result) => result,
            Err(error) => {
                let (kind, message) = error.into_parts();
                let kind = match kind {
                    JobAdmissionErrorKind::Invalid => BatchErrorKind::Invalid,
                    JobAdmissionErrorKind::Conflict => BatchErrorKind::Conflict,
                    JobAdmissionErrorKind::Unavailable => BatchErrorKind::Unavailable,
                    JobAdmissionErrorKind::Internal => BatchErrorKind::Internal,
                };
                let rollback = rollback_batch_admission(&state, &admission.batch_id.0).await;
                return Err(BatchError::new(
                    kind,
                    with_rollback_error(message, rollback),
                ));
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
    if let Err(message) = checkpoint_batch_admission(
        &state,
        &actor,
        &admission.batch_id.0,
        BatchAdmissionCheckpoint::ChildrenAdmitted,
    )
    .await
    {
        let rollback = rollback_batch_admission(&state, &admission.batch_id.0).await;
        return Err(BatchError::new(
            BatchErrorKind::Internal,
            with_rollback_error(message, rollback),
        ));
    }
    let result = match checkpoint_batch_admission(
        &state,
        &actor,
        &admission.batch_id.0,
        BatchAdmissionCheckpoint::Committed,
    )
    .await
    {
        Ok(result) => result,
        Err(message) => {
            let rollback = rollback_batch_admission(&state, &admission.batch_id.0).await;
            return Err(BatchError::new(
                BatchErrorKind::Internal,
                with_rollback_error(message, rollback),
            ));
        }
    };
    if let (Some(id), Some(revision)) =
        (submission.launch_draft_id, submission.launch_draft_revision)
    {
        let draft_jobs = state.jobs().clone();
        let draft_owner = actor.clone();
        let draft_id = id.0.clone();
        let draft_batch = result.batch_id.clone();
        let linked = state
            .blocking_work()
            .run(move || {
                crate::jobs::application::batch_store::JobBatchStore::from_store(&draft_jobs)
                    .mark_launch_draft_submitted(&draft_owner, &draft_id, revision, draft_batch)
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
    let dispatcher = state.jobs().clone();
    tokio::task::spawn_blocking(move || {
        crate::jobs::admission::scheduler::JobAdmissionScheduler::from_store(dispatcher.clone())
            .dispatch_committed_batch(&child_ids)
    });
    Ok(result)
}

pub(crate) fn summarize_batch(
    state: &JobBatchControlContext,
    owner: &str,
    id: &str,
) -> Result<JobBatchSummary, BatchError> {
    crate::jobs::application::batch_store::JobBatchStore::from_store(state.jobs())
        .batch_summary(owner, id)
        .map_err(|message| BatchError::new(BatchErrorKind::NotFound, message))
}

pub(crate) async fn cancel_job_batch(
    state: &JobBatchControlContext,
    owner: &str,
    id: &str,
) -> Result<JobBatchSummary, BatchError> {
    let jobs = state.jobs().clone();
    let cancel_jobs = jobs.clone();
    let owner = owner.to_owned();
    let cancel_owner = owner.clone();
    let batch_id = id.to_owned();
    state
        .blocking_work()
        .run(move || -> Result<(), String> {
            crate::jobs::application::store_service::JobApplicationStore::new(cancel_jobs)
                .coordinator()
                .cancel_batch(&cancel_owner, &batch_id)
        })
        .await
        .map_err(|message| BatchError::new(BatchErrorKind::Unavailable, message))?
        .map_err(|message| BatchError::new(BatchErrorKind::Invalid, message))?;
    summarize_batch(state, &owner, id)
}
