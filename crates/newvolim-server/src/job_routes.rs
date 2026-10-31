// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use super::*;

pub(super) async fn job_definitions(
    State(state): State<AppState>,
) -> Json<Vec<newvolim_protocol::JobDefinitionSummary>> {
    Json(state.jobs.definitions())
}

fn job_contracts(definition_id: &str) -> (JobInputContract, JobOutputContract, JobBatchMode) {
    job_store::definition_contracts(definition_id).unwrap_or_else(|_| {
        job_store::definition_contracts(BuiltinJobDefinition::InspectDataset.id())
            .expect("built-in inspect contract")
    })
}

pub(super) async fn job_definitions_v2(
    State(state): State<AppState>,
) -> Json<Vec<JobDefinitionV2>> {
    Json(
        state
            .jobs
            .definitions()
            .into_iter()
            .map(|summary| {
                let (input_contract, output_contract, _) = job_contracts(&summary.id);
                JobDefinitionV2 {
                    summary,
                    input_contract,
                    output_contract,
                }
            })
            .collect(),
    )
}

fn compatibility_for(
    state: &AppState,
    request: &JobCompatibilityRequest,
) -> JobCompatibilityResult {
    let definitions = state.jobs.definitions();
    let definition = definitions
        .iter()
        .find(|definition| definition.id == request.definition_id.0);
    let (_, _, _) = definition
        .map(|definition| job_contracts(&definition.id))
        .unwrap_or_else(|| job_contracts("unknown"));
    let mut group_issues = Vec::new();
    if definition.is_none() {
        group_issues.push(CompatibilityIssue::IncompatibleGroup {
            message: "unknown job definition".into(),
        });
    } else if definition
        .is_some_and(|definition| definition.version != request.definition_version.0)
    {
        group_issues.push(CompatibilityIssue::IncompatibleGroup {
            message: "job definition version changed".into(),
        });
    }
    let (input_contract, _, _) = definition
        .map(|definition| job_contracts(&definition.id))
        .unwrap_or_else(|| job_contracts("unknown"));
    let selected = match &request.inputs {
        JobInputSelection::Datasets { datasets } => datasets.as_slice(),
        _ => &[],
    };
    match &input_contract {
        JobInputContract::Datasets { cardinality, .. } => {
            if !cardinality.count_range().contains(selected.len()) {
                group_issues.push(CompatibilityIssue::IncompatibleGroup {
                    message: format!(
                        "{} selected dataset(s) do not satisfy this job's cardinality",
                        selected.len()
                    ),
                });
            }
        }
        JobInputContract::Uploads { .. }
            if !matches!(request.inputs, JobInputSelection::Uploads { .. }) =>
        {
            group_issues.push(CompatibilityIssue::IncompatibleGroup {
                message: "this job accepts uploads, not catalog datasets".into(),
            });
        }
        _ => {}
    }
    let entries = state.catalog_snapshot().ok();
    let current_versions = match state
        .sessions
        .dataset_versions
        .versions_for(selected.iter().map(|input| input.dataset_id.0.as_str()))
    {
        Ok(versions) => versions,
        Err(message) => {
            group_issues.push(CompatibilityIssue::IncompatibleGroup {
                message: format!("dataset versions are unavailable: {message}"),
            });
            BTreeMap::new()
        }
    };
    let datasets = selected
        .iter()
        .map(|selected| {
            let mut issues = Vec::new();
            let current_version = current_versions
                .get(&selected.dataset_id.0)
                .copied()
                .unwrap_or_default();
            let entry = entries.as_ref().and_then(|snapshot| {
                snapshot
                    .entries
                    .iter()
                    .find(|entry| entry.name == selected.dataset_id.0)
            });
            if entry.is_some_and(|entry| entry.overlay_of.is_some()) {
                issues.push(CompatibilityIssue::IncompatibleGroup {
                    message: "overlay catalog entries are not job input datasets".into(),
                });
            }
            if state.resolve_dataset(&selected.dataset_id.0).is_err() {
                issues.push(CompatibilityIssue::IncompatibleGroup {
                    message: "dataset is no longer available".into(),
                });
            }
            if selected
                .expected_version
                .is_some_and(|expected| expected != current_version)
            {
                issues.push(CompatibilityIssue::VersionChanged {
                    expected: selected.expected_version.unwrap(),
                    current: current_version,
                });
            }
            DatasetCompatibility {
                dataset_id: selected.dataset_id.clone(),
                version: current_version,
                eligible: issues.is_empty(),
                issues,
                resolved: ResolvedDatasetBindings::default(),
            }
        })
        .collect::<Vec<_>>();
    JobCompatibilityResult {
        definition_id: request.definition_id.clone(),
        definition_version: request.definition_version,
        compatible: group_issues.is_empty() && datasets.iter().all(|dataset| dataset.eligible),
        datasets,
        group_issues,
    }
}

pub(super) async fn job_definition_compatibility(
    State(state): State<AppState>,
    Json(request): Json<JobCompatibilityRequest>,
) -> Json<JobCompatibilityResult> {
    Json(compatibility_for(&state, &request))
}

pub(super) async fn compatible_job_definitions(
    State(state): State<AppState>,
    Json(request): Json<CompatibleJobDefinitionsRequest>,
) -> Json<CompatibleJobDefinitions> {
    let selected_count = match &request.inputs {
        JobInputSelection::Datasets { datasets } => datasets.len(),
        JobInputSelection::Uploads { uploads } => uploads.len(),
        JobInputSelection::None => 0,
    };
    let definitions = state
        .jobs
        .definitions()
        .into_iter()
        .filter_map(|summary| {
            let (input, output, mode) = job_contracts(&summary.id);
            let catalog_advertised = !matches!(
                summary.id.as_str(),
                "dataset.inspect"
                    | "dataset.inspect-process"
                    | job_store::CONVERT_OMEZARR_DEFINITION
                    | job_store::MOVIE_RENDER_DEFINITION
                    | job_store::BUILD_COLLECTION_DEFINITION
                    | "model.train-sam-decoder"
                    | "model.train-sam2-decoder"
            );
            if !catalog_advertised {
                return None;
            }
            let compatibility = compatibility_for(
                &state,
                &JobCompatibilityRequest {
                    definition_id: JobDefinitionId(summary.id.clone()),
                    definition_version: JobDefinitionVersion(summary.version),
                    inputs: request.inputs.clone(),
                    payload: serde_json::Value::Null,
                },
            );
            let mut issues = compatibility.group_issues;
            issues.extend(
                compatibility
                    .datasets
                    .into_iter()
                    .flat_map(|dataset| dataset.issues),
            );
            Some(CompatibleJobDefinition {
                definition: JobDefinitionContractSummary {
                    id: JobDefinitionId(summary.id),
                    version: JobDefinitionVersion(summary.version),
                    name: summary.name,
                    description: summary.description,
                    input,
                    output,
                    catalog_advertised,
                },
                compatible: compatibility.compatible,
                issues,
                child_job_count: match mode {
                    JobBatchMode::MapEach | JobBatchMode::CoupledMap => {
                        selected_count.try_into().unwrap_or(u32::MAX)
                    }
                    JobBatchMode::Reduce | JobBatchMode::Single => 1,
                },
            })
        })
        .collect();
    Json(CompatibleJobDefinitions { definitions })
}

pub(super) async fn create_job_launch_draft(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    Json(mut request): Json<CreateJobLaunchDraftRequest>,
) -> Result<(StatusCode, Json<JobLaunchDraft>), ApiError> {
    pin_current_dataset_versions(&state, &mut request.inputs)?;
    let compatibility = compatibility_for(
        &state,
        &JobCompatibilityRequest {
            definition_id: request.definition_id.clone(),
            definition_version: request.definition_version,
            inputs: request.inputs.clone(),
            payload: request.payload.clone(),
        },
    );
    state
        .jobs
        .create_launch_draft(&identity.0, request, compatibility)
        .map(|draft| (StatusCode::CREATED, Json(draft)))
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

/// Zero is a client-side request to resolve the current publication generation. Persist and
/// submit only concrete versions so a draft cannot silently float to newer pixels.
fn pin_current_dataset_versions(
    state: &AppState,
    inputs: &mut JobInputSelection,
) -> Result<(), ApiError> {
    let JobInputSelection::Datasets { datasets } = inputs else {
        return Ok(());
    };
    for input in datasets.iter_mut() {
        input.dataset_id = state.resolve_dataset_record(&input.dataset_id)?.0;
    }
    let versions = state
        .sessions
        .dataset_versions
        .versions_for(datasets.iter().map(|input| input.dataset_id.0.as_str()))
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    for input in datasets {
        if input.expected_version.is_none() {
            input.expected_version = Some(versions[&input.dataset_id.0]);
        }
    }
    Ok(())
}

pub(super) async fn get_job_launch_draft(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<JobLaunchDraft>, ApiError> {
    state
        .jobs
        .launch_draft(&identity.0, &id)
        .map(Json)
        .map_err(|message| (StatusCode::NOT_FOUND, message))
}

pub(super) async fn patch_job_launch_draft(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(id): AxumPath<String>,
    Json(patch): Json<PatchJobLaunchDraftRequest>,
) -> Result<Json<JobLaunchDraft>, ApiError> {
    let current = state
        .jobs
        .launch_draft(&identity.0, &id)
        .map_err(|message| (StatusCode::NOT_FOUND, message))?;
    let compatibility = compatibility_for(
        &state,
        &JobCompatibilityRequest {
            definition_id: current.definition_id.clone(),
            definition_version: current.definition_version,
            inputs: patch
                .inputs
                .clone()
                .unwrap_or_else(|| current.inputs.clone()),
            payload: patch
                .payload
                .clone()
                .unwrap_or_else(|| current.payload.clone()),
        },
    );
    state
        .jobs
        .patch_launch_draft(&identity.0, &id, patch, compatibility)
        .map(Json)
        .map_err(|message| (StatusCode::CONFLICT, message))
}

pub(super) async fn delete_job_launch_draft(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(id): AxumPath<String>,
) -> Result<StatusCode, ApiError> {
    state
        .jobs
        .delete_launch_draft(&identity.0, &id)
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(|message| (StatusCode::NOT_FOUND, message))
}

fn batch_output_target(
    placement: &RequestedOutputPlacement,
    dataset: &str,
    multiple: bool,
) -> Result<JobOutputTarget, ApiError> {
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
                return Err((
                    StatusCode::BAD_REQUEST,
                    "per-dataset output templates must contain {dataset}".into(),
                ));
            }
            Ok(JobOutputTarget::SeparateDataset {
                configured_root_id: root_id.0.clone(),
                relative_name: relative_name_template.replace("{dataset}", dataset),
                conflict_policy: *conflict_policy,
            })
        }
    }
}

fn selected_batch_datasets(inputs: &JobInputSelection) -> Result<Vec<DatasetInputRef>, ApiError> {
    let JobInputSelection::Datasets { datasets } = inputs else {
        return Err((
            StatusCode::BAD_REQUEST,
            "this batch endpoint currently accepts catalog datasets".into(),
        ));
    };
    let mut datasets = datasets.clone();
    datasets.sort_by_key(|dataset| dataset.ordinal);
    if datasets
        .windows(2)
        .any(|pair| pair[0].ordinal == pair[1].ordinal)
    {
        return Err((StatusCode::BAD_REQUEST, "duplicate input ordinal".into()));
    }
    Ok(datasets)
}

fn batch_requests(
    state: &AppState,
    submission: &JobBatchSubmission,
) -> Result<(JobBatchMode, Vec<JobSubmission>), ApiError> {
    let definition = state
        .jobs
        .definitions()
        .into_iter()
        .find(|definition| definition.id == submission.definition_id.0)
        .ok_or_else(|| (StatusCode::BAD_REQUEST, "unknown job definition".into()))?;
    if definition.version != submission.definition_version.0 {
        return Err((
            StatusCode::CONFLICT,
            "job definition version changed".into(),
        ));
    }
    if submission.resources.profile_id != definition.profile.profile_id
        || submission
            .resources
            .maximum_memory_per_node
            .is_some_and(|memory| memory > definition.profile.maximum_memory_per_node)
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "requested resources exceed the selected server profile".into(),
        ));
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
        return Err((
            StatusCode::CONFLICT,
            serde_json::to_string(&compatibility)
                .unwrap_or_else(|_| "inputs are incompatible".into()),
        ));
    }
    let datasets = selected_batch_datasets(&submission.inputs)?;
    if datasets
        .iter()
        .any(|dataset| dataset.expected_version.is_none())
    {
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            "batch admission did not pin a concrete dataset publication".into(),
        ));
    }
    let (_, _, mode) = job_contracts(&definition.id);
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
            .collect::<Result<Vec<_>, ApiError>>()?,
        JobBatchMode::Reduce if definition.id == BuiltinJobDefinition::RegisterMerge.id() => {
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
            return Err((
                StatusCode::NOT_IMPLEMENTED,
                "this reduce job still requires its definition-specific V1 payload".into(),
            ));
        }
        JobBatchMode::CoupledMap | JobBatchMode::Single => {
            return Err((
                StatusCode::NOT_IMPLEMENTED,
                "batch mode is not implemented".into(),
            ));
        }
    };
    // Validate every dataset, payload and output location before the first child is admitted.
    for request in &requests {
        let root = state.resolve_dataset(&request.input_dataset)?;
        state
            .jobs
            .preflight_submission(request, &root)
            .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    }
    Ok((mode, requests))
}

pub(super) async fn submit_job_batch(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    Json(mut submission): Json<JobBatchSubmission>,
) -> Result<(StatusCode, Json<JobBatchSubmissionResult>), ApiError> {
    pin_current_dataset_versions(&state, &mut submission.inputs)?;
    if submission.launch_draft_id.is_some() != submission.launch_draft_revision.is_some() {
        return Err((
            StatusCode::BAD_REQUEST,
            "launchDraftId and launchDraftRevision must be supplied together".into(),
        ));
    }
    if let (Some(id), Some(revision)) = (
        &submission.launch_draft_id,
        submission.launch_draft_revision,
    ) {
        let draft = state
            .jobs
            .launch_draft(&identity.0, &id.0)
            .map_err(|message| (StatusCode::NOT_FOUND, message))?;
        if draft.revision != revision
            || draft.definition_id != submission.definition_id
            || draft.definition_version != submission.definition_version
            || draft.inputs != submission.inputs
        {
            return Err((
                StatusCode::CONFLICT,
                "launch draft changed before submission".into(),
            ));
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
        .collect::<Result<Vec<_>, ApiError>>()?;
    state
        .jobs
        .reserve_batch_outputs(&planned_output_reservations)
        .map_err(|message| (StatusCode::CONFLICT, message))?;
    let planned_child_ids = planned_children
        .iter()
        .map(|child| child.0.clone())
        .collect::<Vec<_>>();
    let admission = match state.jobs.begin_batch_admission(
        &identity.0,
        &submission.definition_id.0,
        submission.definition_version.0,
        mode,
        planned_children.clone(),
    ) {
        Ok(admission) => admission,
        Err(message) => {
            state
                .jobs
                .release_batch_output_reservations(&planned_child_ids);
            return Err((StatusCode::INTERNAL_SERVER_ERROR, message));
        }
    };
    let mut children = Vec::with_capacity(requests.len());
    for (request, (reserved_job_id, _)) in requests.into_iter().zip(&planned_children) {
        let input = request.input_dataset.clone();
        let (_, Json(summary)) = match submit_job_impl(
            state.clone(),
            identity.clone(),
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
                state
                    .jobs
                    .release_batch_output_reservations(&planned_child_ids);
                let _ = state.jobs.discard_batch(&identity.0, &admission.batch_id.0);
                return Err(error);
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
    let result = match state
        .jobs
        .commit_batch_admission(&identity.0, &admission.batch_id.0)
    {
        Ok(result) => result,
        Err(message) => {
            state.jobs.discard_deferred(&child_ids);
            state
                .jobs
                .release_batch_output_reservations(&planned_child_ids);
            let _ = state.jobs.discard_batch(&identity.0, &admission.batch_id.0);
            return Err((StatusCode::INTERNAL_SERVER_ERROR, message));
        }
    };
    if let (Some(id), Some(revision)) =
        (submission.launch_draft_id, submission.launch_draft_revision)
    {
        if let Err(message) = state.jobs.mark_launch_draft_submitted(
            &identity.0,
            &id.0,
            revision,
            result.batch_id.clone(),
        ) {
            state.jobs.discard_deferred(&child_ids);
            let _ = state.jobs.discard_batch(&identity.0, &result.batch_id.0);
            return Err((StatusCode::CONFLICT, message));
        }
    }
    for id in &child_ids {
        state
            .jobs
            .launch_deferred(id)
            .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    }
    Ok((StatusCode::ACCEPTED, Json(result)))
}

fn summarize_batch(state: &AppState, owner: &str, id: &str) -> Result<JobBatchSummary, ApiError> {
    state
        .jobs
        .batch_summary(owner, id)
        .map_err(|message| (StatusCode::NOT_FOUND, message))
}

pub(super) async fn job_batch_summary(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<JobBatchSummary>, ApiError> {
    summarize_batch(&state, &identity.0, &id).map(Json)
}

pub(super) async fn cancel_job_batch(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<JobBatchSummary>, ApiError> {
    let batch = state
        .jobs
        .batch(&identity.0, &id)
        .map_err(|message| (StatusCode::NOT_FOUND, message))?;
    for child in batch.jobs {
        if state
            .jobs
            .detail(&child.job_id.0)
            .is_ok_and(|detail| !detail.summary.state.terminal())
        {
            state
                .jobs
                .cancel(&child.job_id.0)
                .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
        }
    }
    summarize_batch(&state, &identity.0, &id).map(Json)
}

pub(super) async fn job_output_roots(
    State(state): State<AppState>,
) -> Json<Vec<JobOutputRootSummary>> {
    Json(state.jobs.output_roots())
}

pub(super) async fn create_upload(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    Json(request): Json<UploadCreateRequest>,
) -> Result<(StatusCode, Json<UploadSessionSummary>), ApiError> {
    state
        .uploads
        .create(&identity.0, request)
        .map(|upload| (StatusCode::CREATED, Json(upload)))
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

pub(super) async fn get_upload(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<UploadSessionSummary>, ApiError> {
    state
        .uploads
        .status(&id, &identity.0)
        .map(Json)
        .map_err(|message| (StatusCode::NOT_FOUND, message))
}

pub(super) async fn append_upload(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((id, index)): AxumPath<(String, usize)>,
    Query(query): Query<UploadOffsetQuery>,
    bytes: Bytes,
) -> Result<Json<UploadSessionSummary>, ApiError> {
    state
        .uploads
        .append(&id, &identity.0, index, query.offset, &bytes)
        .map(Json)
        .map_err(|message| (StatusCode::CONFLICT, message))
}

pub(super) async fn complete_upload(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<UploadSessionSummary>, ApiError> {
    state
        .uploads
        .complete(&id, &identity.0)
        .map(Json)
        .map_err(|message| (StatusCode::CONFLICT, message))
}

pub(super) async fn delete_upload(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(id): AxumPath<String>,
) -> Result<StatusCode, ApiError> {
    state
        .uploads
        .remove(&id, &identity.0)
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

pub(super) async fn list_jobs(
    State(state): State<AppState>,
) -> Result<Json<Vec<JobSummary>>, ApiError> {
    state
        .jobs
        .list()
        .map(Json)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))
}

pub(super) async fn job_projection(
    State(state): State<AppState>,
) -> Result<Json<newvolim_protocol::JobProjectionEvent>, ApiError> {
    state
        .jobs
        .job_projection()
        .map(Json)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))
}

pub(super) async fn job_projection_notifications(
    upgrade: WebSocketUpgrade,
    State(state): State<AppState>,
) -> impl IntoResponse {
    upgrade.on_upgrade(move |socket| serve_job_projection_notifications(socket, state.jobs))
}

async fn serve_job_projection_notifications(mut socket: WebSocket, jobs: JobStore) {
    let mut changes = jobs.subscribe_projection();
    let Ok(initial) = jobs.job_projection() else {
        return;
    };
    if socket
        .send(Message::Text(
            serde_json::to_string(&initial).unwrap().into(),
        ))
        .await
        .is_err()
    {
        return;
    }
    loop {
        let event = tokio::select! {
            message = socket.recv() => match message {
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                _ => None,
            },
            event = changes.recv() => match event {
                Ok(event) => Some(event),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => jobs.job_projection().ok(),
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            },
        };
        let Some(event) = event else { continue };
        if socket
            .send(Message::Text(serde_json::to_string(&event).unwrap().into()))
            .await
            .is_err()
        {
            break;
        }
    }
}

pub(super) async fn job_notifications(
    upgrade: WebSocketUpgrade,
    State(state): State<AppState>,
) -> impl IntoResponse {
    upgrade.on_upgrade(move |socket| serve_job_notifications(socket, state.jobs))
}

async fn serve_job_notifications(mut socket: WebSocket, jobs: JobStore) {
    let mut changes = jobs.subscribe();
    let mut progress_tick = tokio::time::interval(std::time::Duration::from_secs(1));
    let initial = serde_json::to_string(&JobNotification {
        revision: jobs.notification_revision(),
        reason: JobNotificationReason::Connected,
    })
    .unwrap();
    if socket.send(Message::Text(initial.into())).await.is_err() {
        return;
    }
    loop {
        let notification = tokio::select! {
            message = socket.recv() => match message {
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                _ => None,
            },
            revision = changes.recv() => match revision {
                Ok(revision) => Some((revision, JobNotificationReason::Lifecycle)),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    Some((jobs.notification_revision(), JobNotificationReason::Resync))
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            },
            _ = progress_tick.tick() => jobs.has_active_jobs().then(|| {
                (jobs.notification_revision(), JobNotificationReason::Progress)
            }),
        };
        let Some((revision, reason)) = notification else {
            continue;
        };
        let event = serde_json::to_string(&JobNotification { revision, reason }).unwrap();
        if socket.send(Message::Text(event.into())).await.is_err() {
            break;
        }
    }
}

pub(super) async fn submit_job(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    Json(request): Json<JobSubmission>,
) -> Result<(StatusCode, Json<JobSummary>), ApiError> {
    submit_job_impl(state, identity, request, false, None).await
}

async fn submit_job_impl(
    state: AppState,
    identity: Identity,
    mut request: JobSubmission,
    deferred: bool,
    reserved_job_id: Option<String>,
) -> Result<(StatusCode, Json<JobSummary>), ApiError> {
    if request.definition_id == job_store::MOVIE_RENDER_DEFINITION {
        let mut payload: MovieRenderJobPayload =
            serde_json::from_value(request.payload).map_err(|error| {
                (
                    StatusCode::BAD_REQUEST,
                    format!("invalid movie payload: {error}"),
                )
            })?;
        let project = state
            .movies
            .get(
                &identity.0,
                request.input_dataset.as_str(),
                &payload.project_id,
            )
            .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
        if project.revision != payload.project_revision {
            return Err((
                StatusCode::CONFLICT,
                format!(
                    "movie revision changed: expected {}, current {}",
                    payload.project_revision, project.revision
                ),
            ));
        }
        payload.project = Some(project);
        request.payload = serde_json::to_value(payload).map_err(|error| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("serialize frozen movie payload: {error}"),
            )
        })?;
    }
    if matches!(
        request.definition_id.as_str(),
        "model.train-sam-decoder" | "model.train-sam2-decoder"
    ) {
        let mut payload: TrainSamDecoderJobPayload = serde_json::from_value(request.payload)
            .map_err(|error| {
                (
                    StatusCode::BAD_REQUEST,
                    format!("invalid training payload: {error}"),
                )
            })?;
        let snapshot = state
            .annotation_snapshots
            .get(&payload.snapshot_id)
            .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
        if snapshot.dataset != request.input_dataset.as_str() {
            return Err((
                StatusCode::BAD_REQUEST,
                "training snapshot belongs to another input dataset".into(),
            ));
        }
        let parent = state
            .model_catalog
            .get(&payload.base_model_revision_id)
            .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?
            .ok_or_else(|| {
                (
                    StatusCode::BAD_REQUEST,
                    "training parent model revision is not installed".into(),
                )
            })?;
        if !parent
            .training_scopes
            .contains(&ModelTrainingScope::MaskDecoder)
        {
            return Err((
                StatusCode::BAD_REQUEST,
                "selected parent model cannot train its mask decoder".into(),
            ));
        }
        payload.base_model_family = Some(parent.family.clone());
        payload.base_runtime_id = Some(parent.runtime_id.clone());
        payload.snapshot = Some(snapshot);
        request.payload = serde_json::to_value(payload).map_err(|error| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("serialize training payload: {error}"),
            )
        })?;
    }
    if request.definition_id == job_store::BUILD_COLLECTION_DEFINITION {
        if !matches!(request.output, JobOutputTarget::SeparateDataset { .. }) {
            return Err((
                StatusCode::BAD_REQUEST,
                "cross-dataset analysis requires a separate .rozt-analysis output".into(),
            ));
        }
        let mut payload: newvolim_protocol::BuildCollectionJobPayload =
            serde_json::from_value(request.payload).map_err(|error| {
                (
                    StatusCode::BAD_REQUEST,
                    format!("invalid collection payload: {error}"),
                )
            })?;
        if payload
            .sources
            .first()
            .map(|source| source.dataset_id.0.as_str())
            != Some(request.input_dataset.as_str())
        {
            return Err((
                StatusCode::BAD_REQUEST,
                "the first collection source must be the selected input dataset".into(),
            ));
        }
        for source in &mut payload.sources {
            let feature_root = state.resolve_features(&source.dataset_id.0)?;
            source.dataset_id = state.resolve_dataset_record(&source.dataset_id)?.0;
            let table_root = feature_root.join("tables").join(&source.table_id.0);
            let reader = ngff_object_table::TableReader::open(&table_root).map_err(|error| {
                (
                    StatusCode::BAD_REQUEST,
                    format!(
                        "cannot open object table {}/{}: {error}",
                        source.dataset_id.0, source.table_id.0
                    ),
                )
            })?;
            let mut required = vec![
                source.identity_column.as_str(),
                source.x_column.as_str(),
                source.y_column.as_str(),
                source.z_column.as_str(),
            ];
            match &payload.embedding.computation {
                newvolim_protocol::CollectionEmbeddingComputation::ExistingColumns => {
                    required.push(payload.embedding.x_column.as_str());
                    required.push(payload.embedding.y_column.as_str());
                    required.extend(payload.embedding.z_column.as_deref());
                    required.extend(
                        payload
                            .embedding
                            .additional_columns
                            .iter()
                            .map(String::as_str),
                    );
                }
                computation => {
                    required.extend(computation.feature_columns().iter().map(String::as_str))
                }
            }
            required.extend(source.timepoint_column.as_deref());
            required.extend(source.radius_column.as_deref());
            required.extend(payload.measurement_columns.iter().map(String::as_str));
            required.extend(source.bounds_columns.iter().flat_map(|bounds| {
                [
                    bounds.min_x.as_str(),
                    bounds.min_y.as_str(),
                    bounds.min_z.as_str(),
                    bounds.max_x.as_str(),
                    bounds.max_y.as_str(),
                    bounds.max_z.as_str(),
                ]
            }));
            for column in required {
                if !reader
                    .spec()
                    .columns
                    .iter()
                    .any(|candidate| candidate.name == column)
                {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        format!(
                            "object table {}/{} has no column {column:?}",
                            source.dataset_id.0, source.table_id.0
                        ),
                    ));
                }
            }
            if reader.spec().identity != source.identity_column {
                return Err((
                    StatusCode::BAD_REQUEST,
                    format!(
                        "object table {}/{} identifies rows by {:?}, not {:?}",
                        source.dataset_id.0,
                        source.table_id.0,
                        reader.spec().identity,
                        source.identity_column
                    ),
                ));
            }
            source.resolved_revision = Some(
                object_table_revision(&feature_root, &source.table_id.0)
                    .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?,
            );
            let image_root = state.resolve_dataset(&source.dataset_id.0)?;
            let image_group = resolved_image_group(&image_root)
                .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
            let metadata = blockflow::image_metadata::read_image_metadata(&image_group)
                .map_err(|error| (StatusCode::BAD_REQUEST, error.to_string()))?;
            source.resolved_image_metadata_revision = Some(metadata.revision);
            source.resolved_image_metadata =
                protocol_metadata_document(metadata.document).properties;
        }
        // Capture one named recipe per source while the registry and image metadata are available.
        // This keeps channel meaning stable when a selected point switches between datasets with
        // different channel orders. Explicit recipes supplied by an API client take precedence.
        if payload.display_recipes.is_empty() && payload.dataset_display_recipes.is_empty() {
            let source_datasets = payload
                .sources
                .iter()
                .map(|source| source.dataset_id.clone())
                .collect::<std::collections::BTreeSet<_>>();
            for (index, dataset_id) in source_datasets.into_iter().enumerate() {
                let image_root = state.resolve_dataset(&dataset_id.0)?;
                let session = state
                    .sessions
                    .session_for(&dataset_id.0, &image_root)
                    .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
                let channels = session
                    .layer_channels()
                    .into_iter()
                    .next()
                    .map(|layer| {
                        layer
                            .channels
                            .into_iter()
                            .map(|channel| newvolim_protocol::ChannelDisplayRecipe {
                                channel_id: Some(channel.source_index.to_string()),
                                channel_name: channel.label,
                                fallback_names: Vec::new(),
                                color: channel.color_srgb,
                                inverted: channel.inverted,
                                visible: channel.enabled,
                                window: Some([channel.window_start, channel.window_end]),
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let recipe_id = newvolim_protocol::DisplayRecipeId(format!("source-{index}"));
                payload
                    .display_recipes
                    .push(newvolim_protocol::ImageDisplayRecipe {
                        id: recipe_id.clone(),
                        display_name: format!("{} collection view", dataset_id.0),
                        channels,
                        crop: newvolim_protocol::CropPolicy::default(),
                    });
                payload
                    .dataset_display_recipes
                    .push(newvolim_protocol::DatasetDisplayRecipe {
                        dataset_id,
                        recipe_id,
                    });
            }
        }
        request.payload = serde_json::to_value(payload).map_err(|error| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("serialize resolved collection payload: {error}"),
            )
        })?;
    }
    let conversion_upload = if request.definition_id == job_store::CONVERT_OMEZARR_DEFINITION {
        if !matches!(request.output, JobOutputTarget::SeparateDataset { .. }) {
            return Err((
                StatusCode::BAD_REQUEST,
                "image conversion requires a separate OME-Zarr output".into(),
            ));
        }
        let payload: newvolim_protocol::ConvertOmeZarrJobPayload =
            serde_json::from_value(request.payload.clone()).map_err(|error| {
                (
                    StatusCode::BAD_REQUEST,
                    format!("invalid conversion payload: {error}"),
                )
            })?;
        if request.input_dataset
            != newvolim_protocol::DatasetId(format!("upload:{}", payload.upload_id))
        {
            return Err((
                StatusCode::BAD_REQUEST,
                "conversion input must identify its upload session".into(),
            ));
        }
        Some(
            state
                .uploads
                .completed_root(&payload.upload_id, &identity.0)
                .map_err(|message| (StatusCode::BAD_REQUEST, message))?,
        )
    } else {
        None
    };
    let conversion_input = conversion_upload.is_some();
    if !conversion_input {
        request.input_dataset = state.resolve_dataset_record(&request.input_dataset)?.0;
    }
    let root = match conversion_upload {
        Some(root) => root,
        None => state.resolve_dataset(&request.input_dataset)?,
    };
    if !conversion_input && request.input_dataset_version.is_none() {
        request.input_dataset_version = Some(
            state
                .sessions
                .dataset_versions
                .version(request.input_dataset.as_str())
                .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?,
        );
    }
    let (additional_roots, additional_dataset_ids) = if request.definition_id
        == job_store::BUILD_COLLECTION_DEFINITION
    {
        let payload: newvolim_protocol::BuildCollectionJobPayload =
            serde_json::from_value(request.payload.clone()).map_err(|error| {
                (
                    StatusCode::BAD_REQUEST,
                    format!("invalid collection payload: {error}"),
                )
            })?;
        let dataset_ids = payload
            .sources
            .iter()
            .skip(1)
            .map(|source| source.dataset_id.0.clone())
            .collect::<Vec<_>>();
        let roots = payload
            .sources
            .iter()
            .skip(1)
            .map(|source| state.resolve_features(&source.dataset_id.0))
            .collect::<Result<Vec<_>, _>>()?;
        (roots, dataset_ids)
    } else if request.definition_id == BuiltinJobDefinition::RegisterMerge.id() {
        if !matches!(request.output, JobOutputTarget::SeparateDataset { .. }) {
            return Err((
                StatusCode::BAD_REQUEST,
                "register-and-merge requires a separate output dataset".into(),
            ));
        }
        let mut payload: newvolim_protocol::RegisterMergeJobPayload =
            serde_json::from_value(request.payload.clone()).map_err(|error| {
                (
                    StatusCode::BAD_REQUEST,
                    format!("invalid registration payload: {error}"),
                )
            })?;
        let moving_dataset_ids = payload
            .moving_datasets
            .iter()
            .map(|dataset| {
                state
                    .resolve_dataset_record(dataset)
                    .map(|record| record.0 .0)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let roots = payload
            .moving_datasets
            .iter()
            .map(|dataset| state.resolve_dataset(dataset))
            .collect::<Result<Vec<_>, _>>()?;
        let mut datasets = vec![(request.input_dataset.0.clone(), root.clone())];
        datasets.extend(
            payload
                .moving_datasets
                .iter()
                .cloned()
                .zip(roots.iter().cloned()),
        );
        let mut indices = Vec::with_capacity(datasets.len());
        for (name, dataset_root) in datasets {
            let layers = state
                .sessions
                .session_for(&name, &dataset_root)
                .map_err(|message| (StatusCode::BAD_REQUEST, message))?
                .layer_channels();
            let matches = layers
                .first()
                .into_iter()
                .flat_map(|layer| &layer.channels)
                .filter(|channel| {
                    channel.label.as_deref() == Some(payload.registration_channel.as_str())
                })
                .map(|channel| channel.source_index)
                .collect::<Vec<_>>();
            match matches.as_slice() {
                [index] => indices.push(*index),
                [] => {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        format!(
                            "dataset {name:?} has no channel named {:?}",
                            payload.registration_channel
                        ),
                    ));
                }
                _ => {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        format!(
                            "dataset {name:?} has more than one channel named {:?}",
                            payload.registration_channel
                        ),
                    ));
                }
            }
        }
        if indices.windows(2).any(|pair| pair[0] != pair[1]) {
            return Err((
                StatusCode::BAD_REQUEST,
                format!(
                    "channel {:?} exists in every dataset but has different source positions; this registration engine currently requires a consistent channel order",
                    payload.registration_channel
                ),
            ));
        }
        payload.resolved_channel_indices = Some(indices);
        payload.moving_datasets = moving_dataset_ids.clone();
        request.payload = serde_json::to_value(payload).map_err(|error| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("serialize registration payload: {error}"),
            )
        })?;
        (roots, moving_dataset_ids)
    } else if request.definition_id == job_store::MOVIE_RENDER_DEFINITION {
        let payload: MovieRenderJobPayload = serde_json::from_value(request.payload.clone())
            .map_err(|error| {
                (
                    StatusCode::BAD_REQUEST,
                    format!("invalid movie payload: {error}"),
                )
            })?;
        let project = payload.project.ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                "movie payload has no frozen project".to_owned(),
            )
        })?;
        let sources = project
            .scene_keyframes
            .first()
            .into_iter()
            .flat_map(|keyframe| &keyframe.scene.layers)
            .filter(|layer| layer.kind == newvolim_protocol::MovieLayerKind::Image)
            .filter_map(|layer| layer.source_dataset.clone())
            .collect::<Vec<_>>();
        let canonical_sources = sources
            .iter()
            .map(|dataset| {
                state
                    .resolve_dataset_record(dataset)
                    .map(|record| record.0 .0)
            })
            .collect::<Result<Vec<_>, _>>()?;
        if canonical_sources.first().map(String::as_str) != Some(request.input_dataset.as_str())
            || project.scene_keyframes.iter().any(|keyframe| {
                keyframe
                    .scene
                    .layers
                    .iter()
                    .filter(|layer| layer.kind == newvolim_protocol::MovieLayerKind::Image)
                    .filter_map(|layer| layer.source_dataset.as_deref())
                    .ne(sources.iter().map(String::as_str))
            })
        {
            return Err((
                StatusCode::BAD_REQUEST,
                "movie image layers changed between keyframes".into(),
            ));
        }
        let dataset_ids = canonical_sources.into_iter().skip(1).collect::<Vec<_>>();
        let roots = dataset_ids
            .iter()
            .map(|dataset| state.resolve_dataset(&dataset))
            .collect::<Result<Vec<_>, _>>()?;
        (roots, dataset_ids)
    } else {
        (Vec::new(), Vec::new())
    };
    let additional_versions = state
        .sessions
        .dataset_versions
        .versions_for(additional_dataset_ids.iter().map(String::as_str))
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    let additional_inputs = additional_dataset_ids
        .into_iter()
        .map(|dataset_id| {
            Ok(newvolim_protocol::PinnedDatasetInput {
                expected_version: additional_versions[&dataset_id].try_into().map_err(
                    |message: &'static str| (StatusCode::BAD_REQUEST, message.to_owned()),
                )?,
                dataset_id: newvolim_protocol::DatasetId(dataset_id),
                // JobStore binds the resolved immutable roots below before persistence.
                locator: newvolim_protocol::PinnedDatasetLocator::default(),
                source_revision: String::new(),
                access: newvolim_protocol::DatasetAccess::Read,
            })
        })
        .collect::<Result<Vec<_>, ApiError>>()?;
    let feature_root = if request.definition_id == job_store::CONVERT_OMEZARR_DEFINITION {
        root.clone()
    } else {
        state.resolve_features(&request.input_dataset)?
    };
    let movie_annotations = if request.definition_id == job_store::MOVIE_RENDER_DEFINITION {
        Some(
            state
                .annotations
                .layers(request.input_dataset.as_str(), &feature_root)
                .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?,
        )
    } else {
        None
    };
    let actor = identity.0;
    let job = if deferred {
        match reserved_job_id {
            Some(id) => state.jobs.submit_deferred_for_batch(
                request,
                root,
                feature_root,
                additional_roots,
                additional_inputs,
                movie_annotations,
                actor.clone(),
                None,
                id,
            ),
            None => state.jobs.submit_deferred(
                request,
                root,
                feature_root,
                additional_roots,
                additional_inputs,
                movie_annotations,
                actor.clone(),
                None,
            ),
        }
    } else {
        state.jobs.submit(
            request,
            root,
            feature_root,
            additional_roots,
            additional_inputs,
            movie_annotations,
            actor.clone(),
            None,
        )
    }
    .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    state
        .auth
        .audit(&actor, "job.submit", &job.id)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok((StatusCode::ACCEPTED, Json(job)))
}

pub(super) async fn job_detail(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<JobDetail>, ApiError> {
    state
        .jobs
        .detail(&id)
        .map(Json)
        .map_err(|message| (StatusCode::NOT_FOUND, message))
}

pub(super) async fn job_progress(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Option<JobRunProgress>>, ApiError> {
    state
        .jobs
        .progress(&id)
        .map(Json)
        .map_err(|message| (StatusCode::NOT_FOUND, message))
}

pub(super) async fn job_events(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<JobEventsQuery>,
) -> Result<Json<JobEventPage>, ApiError> {
    state
        .jobs
        .events(&id, query.since, query.limit)
        .map(Json)
        .map_err(|message| (StatusCode::NOT_FOUND, message))
}

pub(super) async fn job_stdout(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<JobLogQuery>,
) -> Result<Json<JobLogSlice>, ApiError> {
    job_log(&state, &id, "stdout", query).map(Json)
}

pub(super) async fn job_stderr(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<JobLogQuery>,
) -> Result<Json<JobLogSlice>, ApiError> {
    job_log(&state, &id, "stderr", query).map(Json)
}

fn job_log(
    state: &AppState,
    id: &str,
    stream: &str,
    query: JobLogQuery,
) -> Result<JobLogSlice, ApiError> {
    state
        .jobs
        .log(id, stream, query.offset, query.limit)
        .map_err(|message| (StatusCode::NOT_FOUND, message))
}

pub(super) async fn job_artifact(
    State(state): State<AppState>,
    AxumPath((id, name)): AxumPath<(String, String)>,
) -> Result<Response, ApiError> {
    let path = state
        .jobs
        .artifact_path(&id, &name)
        .map_err(|message| (StatusCode::NOT_FOUND, message))?;
    let file = tokio::fs::File::open(&path)
        .await
        .map_err(|error| (StatusCode::NOT_FOUND, error.to_string()))?;
    let length = file
        .metadata()
        .await
        .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?
        .len();
    let content_type = if name.ends_with(".mp4") {
        "video/mp4"
    } else if name.ends_with(".webm") {
        "video/webm"
    } else if name.ends_with(".png") {
        "image/png"
    } else if name.ends_with(".csv") {
        "text/csv; charset=utf-8"
    } else if name.ends_with(".json") {
        "application/json"
    } else {
        "application/octet-stream"
    };
    Response::builder()
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CONTENT_LENGTH, length)
        .header(header::CONTENT_DISPOSITION, "attachment")
        .body(Body::from_stream(ReaderStream::new(file)))
        .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))
}

pub(super) async fn cancel_job(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<JobSummary>, ApiError> {
    let summary = state
        .jobs
        .cancel(&id)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    state
        .auth
        .audit(&identity.0, "job.cancel", &id)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok(Json(summary))
}

pub(super) async fn pause_job(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<JobSummary>, ApiError> {
    let summary = state
        .jobs
        .pause(&id)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    state
        .auth
        .audit(&identity.0, "job.pause", &id)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok(Json(summary))
}

pub(super) async fn resume_job(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<JobSummary>, ApiError> {
    let summary = state
        .jobs
        .resume(&id)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    state
        .auth
        .audit(&identity.0, "job.resume", &id)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok(Json(summary))
}

pub(super) async fn approve_job_review(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<JobSummary>, ApiError> {
    let summary = state
        .jobs
        .approve_review(&id)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    state
        .auth
        .audit(&identity.0, "job.review_approve", &id)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok(Json(summary))
}

pub(super) async fn reject_job_review(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<JobSummary>, ApiError> {
    let summary = state
        .jobs
        .reject_review(&id)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    state
        .auth
        .audit(&identity.0, "job.review_reject", &id)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok(Json(summary))
}

pub(super) async fn job_label_preview(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<JobLabelPreviewSummary>, ApiError> {
    let (staging, input_dataset) = state
        .jobs
        .review_label_staging(&id)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    let features = state.features.clone();
    let levels = scoped_blocking(move || features.staged_label_levels(&staging))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "job label preview discovery task failed".into(),
            )
        })?
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    let shape_xyz = levels.first().copied().ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "job label preview has no arrays".into(),
        )
    })?;
    Ok(Json(JobLabelPreviewSummary {
        job_id: id,
        input_dataset: newvolim_protocol::DatasetId(input_dataset),
        shape_xyz,
        levels,
    }))
}

pub(super) async fn job_label_preview_tile(
    State(state): State<AppState>,
    AxumPath((id, level, tile_x, tile_y)): AxumPath<(String, usize, u32, u32)>,
    Query(query): Query<LabelTileQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let (staging, _) = state
        .jobs
        .review_label_staging(&id)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    let features = state.features.clone();
    let png = scoped_blocking(move || {
        features.staged_label_tile(
            &staging,
            level,
            tile_x,
            tile_y,
            XY_TILE_EDGE,
            query.outline,
            query.opacity,
            query.z,
        )
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "job label preview tile task failed".into(),
        )
    })?
    .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    Ok((
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("image/png")),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
        png,
    ))
}

pub(super) async fn job_label_preview_plane_tile(
    State(state): State<AppState>,
    AxumPath((id, plane, level, cut, tile_u, tile_v)): AxumPath<(
        String,
        String,
        usize,
        u32,
        u32,
        u32,
    )>,
    Query(query): Query<LabelTileQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let plane = OrthogonalPlane::from_route_token(&plane).ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "plane must be xy, xz, or yz".to_owned(),
        )
    })?;
    let (staging, _) = state
        .jobs
        .review_label_staging(&id)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    let features = state.features.clone();
    let png = scoped_blocking(move || {
        features.staged_label_plane_tile(
            &staging,
            plane,
            level,
            cut,
            tile_u,
            tile_v,
            XY_TILE_EDGE,
            query.outline,
            query.opacity,
        )
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "job label preview plane tile task failed".into(),
        )
    })?
    .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    Ok((
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("image/png")),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
        png,
    ))
}

pub(super) async fn retry_job_cleanup(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<JobSummary>, ApiError> {
    let summary = state
        .jobs
        .retry_cleanup(&id)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    state
        .auth
        .audit(&identity.0, "job.retry_cleanup", &id)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok(Json(summary))
}

pub(super) async fn retry_job(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(id): AxumPath<String>,
) -> Result<(StatusCode, Json<JobSummary>), ApiError> {
    let (request, _, additional_inputs) = state
        .jobs
        .retry_request(&id)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    let conversion_root = if request.definition_id == job_store::CONVERT_OMEZARR_DEFINITION {
        let payload: newvolim_protocol::ConvertOmeZarrJobPayload =
            serde_json::from_value(request.payload.clone()).map_err(|error| {
                (
                    StatusCode::BAD_REQUEST,
                    format!("invalid conversion payload: {error}"),
                )
            })?;
        Some(
            state
                .uploads
                .completed_root(&payload.upload_id, &identity.0)
                .map_err(|message| (StatusCode::BAD_REQUEST, message))?,
        )
    } else {
        None
    };
    let root = match conversion_root {
        Some(root) => root,
        None => state.resolve_dataset(&request.input_dataset)?,
    };
    let feature_root = if request.definition_id == job_store::CONVERT_OMEZARR_DEFINITION {
        root.clone()
    } else {
        state.resolve_features(&request.input_dataset)?
    };
    let additional_roots = if request.definition_id == job_store::BUILD_COLLECTION_DEFINITION {
        additional_inputs
            .iter()
            .map(|input| state.resolve_features(&input.dataset_id.0))
            .collect::<Result<Vec<_>, _>>()?
    } else if request.definition_id == BuiltinJobDefinition::RegisterMerge.id() {
        let payload: newvolim_protocol::RegisterMergeJobPayload =
            serde_json::from_value(request.payload.clone()).map_err(|error| {
                (
                    StatusCode::BAD_REQUEST,
                    format!("invalid registration payload: {error}"),
                )
            })?;
        payload
            .moving_datasets
            .iter()
            .map(|dataset| state.resolve_dataset(dataset))
            .collect::<Result<Vec<_>, _>>()?
    } else if request.definition_id == job_store::MOVIE_RENDER_DEFINITION {
        let payload: MovieRenderJobPayload = serde_json::from_value(request.payload.clone())
            .map_err(|error| {
                (
                    StatusCode::BAD_REQUEST,
                    format!("invalid movie payload: {error}"),
                )
            })?;
        let project = payload.project.ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                "movie payload has no frozen project".to_owned(),
            )
        })?;
        project
            .scene_keyframes
            .first()
            .into_iter()
            .flat_map(|keyframe| &keyframe.scene.layers)
            .filter(|layer| layer.kind == newvolim_protocol::MovieLayerKind::Image)
            .filter_map(|layer| layer.source_dataset.as_deref())
            .skip(1)
            .map(|dataset| state.resolve_dataset(dataset))
            .collect::<Result<Vec<_>, _>>()?
    } else {
        Vec::new()
    };
    let movie_annotations = if request.definition_id == job_store::MOVIE_RENDER_DEFINITION {
        Some(
            state
                .annotations
                .layers(request.input_dataset.as_str(), &feature_root)
                .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?,
        )
    } else {
        None
    };
    let job = state
        .jobs
        .submit(
            request,
            root,
            feature_root,
            additional_roots,
            additional_inputs,
            movie_annotations,
            identity.0,
            Some(id),
        )
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    state
        .auth
        .audit(&job.submitter, "job.retry", &job.id)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok((StatusCode::ACCEPTED, Json(job)))
}

pub(super) async fn clear_job(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(id): AxumPath<String>,
) -> Result<StatusCode, ApiError> {
    let detail = state
        .jobs
        .detail(&id)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    state
        .jobs
        .clear(&id)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    state
        .auth
        .record_job_tombstone(&detail, &identity.0)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    state
        .auth
        .audit(&identity.0, "job.clear", &id)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn clear_completed_jobs(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
) -> Result<Json<Vec<String>>, ApiError> {
    let (cleared, retired_directories) = state
        .jobs
        .clear_completed()
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    if !retired_directories.is_empty() {
        tokio::task::spawn_blocking(move || {
            for directory in retired_directories {
                if let Err(error) = std::fs::remove_dir_all(&directory) {
                    eprintln!(
                        "warning: could not remove retired job directory {}: {error}",
                        directory.display()
                    );
                }
            }
        });
    }
    state
        .auth
        .record_job_tombstones(&cleared, &identity.0)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok(Json(
        cleared
            .into_iter()
            .map(|detail| detail.summary.id)
            .collect(),
    ))
}
