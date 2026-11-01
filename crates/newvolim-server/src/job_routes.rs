use super::MAX_SOCKET_REQUEST_BYTES;
use super::{
    bounded_storage, canonical_internal, endpoints, header, job_store, object_table_revision,
    protocol_metadata_document, resolved_image_group, scoped_blocking, AnnotationLayer, AppState,
    AxumPath, BTreeMap, BinaryRouteResponse, Body, Bytes, CanonicalApiError, CompatibilityIssue,
    CompatibleJobDefinition, CompatibleJobDefinitions, CompatibleJobDefinitionsRequest,
    CreateJobLaunchDraftRequest, DatasetCompatibility, DatasetInputRef, DatasetKind, Extension,
    HeaderValue, Identity, JobBatchMode, JobBatchSubmission, JobBatchSubmissionResult,
    JobBatchSummary, JobCompatibilityRequest, JobCompatibilityResult, JobDefinitionContractSummary,
    JobDefinitionId, JobDefinitionVersion, JobDetail, JobEventPage, JobInputContract,
    JobInputSelection, JobLabelPreviewSummary, JobLaunchDraft, JobLogSlice, JobOutputContract,
    JobOutputRootSummary, JobOutputTarget, JobRunProgress, JobStore, JobSubmission, JobSummary,
    Json, LabelTileQuery, ModelTrainingScope, MovieRenderJobPayload, OrthogonalPlane,
    PatchJobLaunchDraftRequest, PathBuf, Query, ReaderStream, RequestedOutputPlacement,
    ResolvedDatasetBindings, Response, State, StatusCode, TrainSamDecoderJobPayload,
    UploadCreateRequest, UploadSessionSummary, WebSocket, WebSocketUpgrade, XY_TILE_EDGE,
};
use axum::response::IntoResponse;
use sha2::{Digest, Sha256};

pub(super) async fn job_definitions(
    State(state): State<AppState>,
) -> Json<Vec<newvolim_protocol::JobDefinitionSummary>> {
    Json(state.jobs.definitions())
}

fn job_contracts(
    definition_id: &str,
) -> Result<(JobInputContract, JobOutputContract, JobBatchMode), CanonicalApiError> {
    job_store::DEFINITION_REGISTRY
        .contracts(definition_id)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

fn resolve_dataset_bindings(
    state: &AppState,
    selected: &DatasetInputRef,
    requirements: &newvolim_protocol::DatasetRequirements,
) -> (ResolvedDatasetBindings, Vec<CompatibilityIssue>) {
    let mut resolved = ResolvedDatasetBindings::default();
    let mut issues = Vec::new();
    let Ok((dataset_id, _name, root)) = state.resolve_dataset_record(&selected.dataset_id) else {
        issues.push(CompatibilityIssue::IncompatibleGroup {
            message: "dataset is no longer available".into(),
        });
        return (resolved, issues);
    };
    let feature_root = state
        .resolve_features(&dataset_id)
        .unwrap_or_else(|_| root.clone());
    if !requirements.allowed_kinds.is_empty()
        && !requirements.allowed_kinds.contains(&DatasetKind::Image)
        && !requirements
            .allowed_kinds
            .contains(&DatasetKind::ImageGroup)
    {
        issues.push(CompatibilityIssue::IncompatibleGroup {
            message: "image datasets are not accepted".into(),
        });
    }
    let session = match state.sessions.session_for(&dataset_id.0, &root) {
        Ok(session) => session,
        Err(message) => {
            issues.push(CompatibilityIssue::IncompatibleGroup { message });
            return (resolved, issues);
        }
    };
    let summary = session.summary();
    let mut axes = BTreeMap::new();
    axes.insert(newvolim_protocol::AxisName("x".into()), 0);
    axes.insert(newvolim_protocol::AxisName("y".into()), 1);
    if summary.voxel_shape_xyz.is_some_and(|shape| shape[2] > 1) {
        axes.insert(newvolim_protocol::AxisName("z".into()), 2);
    }
    if summary.channel_count > 0 {
        axes.insert(newvolim_protocol::AxisName("c".into()), 3);
    }
    if session.timepoint_count() > 1 {
        axes.insert(newvolim_protocol::AxisName("t".into()), 4);
    }
    for axis in &requirements.required_axes {
        if let Some(index) = axes.get(axis) {
            resolved.axes.insert(axis.clone(), *index);
        } else {
            issues.push(CompatibilityIssue::MissingAxis { axis: axis.clone() });
        }
    }
    for axis in &requirements.forbidden_axes {
        if axes.contains_key(axis) {
            issues.push(CompatibilityIssue::UnsupportedAxis { axis: axis.clone() });
        }
    }

    let channels = session
        .layer_channels()
        .into_iter()
        .flat_map(|layer| layer.channels)
        .collect::<Vec<_>>();
    match &requirements.channel_requirement {
        newvolim_protocol::ChannelRequirement::Any => {}
        newvolim_protocol::ChannelRequirement::AtLeast { count }
            if channels.len() < *count as usize =>
        {
            issues.push(CompatibilityIssue::IncompatibleGroup {
                message: format!("dataset has {} channels; {count} required", channels.len()),
            });
        }
        newvolim_protocol::ChannelRequirement::AtLeast { .. } => {}
        newvolim_protocol::ChannelRequirement::Named {
            names,
            allow_aliases,
        } => {
            for requested in names {
                let candidates = channels
                    .iter()
                    .filter(|channel| {
                        channel.label.as_deref() == Some(requested.as_str())
                            || (*allow_aliases
                                && channel
                                    .label
                                    .as_deref()
                                    .is_some_and(|label| label.eq_ignore_ascii_case(requested)))
                    })
                    .collect::<Vec<_>>();
                match candidates.as_slice() {
                    [] => issues.push(CompatibilityIssue::MissingNamedChannel {
                        name: requested.clone(),
                    }),
                    [channel] => {
                        resolved
                            .channels
                            .insert(requested.clone(), channel.source_index as u32);
                    }
                    _ => issues.push(CompatibilityIssue::AmbiguousChannel {
                        requested: requested.clone(),
                        candidates: candidates
                            .iter()
                            .map(|channel| {
                                channel
                                    .label
                                    .clone()
                                    .unwrap_or_else(|| channel.source_index.to_string())
                            })
                            .collect(),
                    }),
                }
            }
        }
    }

    if !requirements.required_features.is_empty() {
        match state.features.manifest(&feature_root) {
            Ok(manifest) => {
                for requirement in &requirements.required_features {
                    use newvolim_protocol::FeatureRequirement as R;
                    if let R::AnnotationLayer { name } = requirement {
                        match state
                            .annotations
                            .layers(&selected.dataset_id.0, &feature_root)
                        {
                            Ok(layers) => {
                                let found = name
                                    .as_deref()
                                    .and_then(|requested| {
                                        layers.iter().find(|layer| layer.name == requested)
                                    })
                                    .or_else(|| name.is_none().then(|| layers.first()).flatten());
                                if let Some(found) = found {
                                    resolved.features.insert(
                                        name.clone().unwrap_or_else(|| "annotationLayer".into()),
                                        found.name.clone(),
                                    );
                                } else {
                                    issues.push(CompatibilityIssue::MissingFeature {
                                        feature: name.as_ref().map_or_else(
                                            || "annotationLayer".into(),
                                            |name| format!("annotationLayer:{name}"),
                                        ),
                                    });
                                }
                            }
                            Err(message) => {
                                issues.push(CompatibilityIssue::IncompatibleGroup { message })
                            }
                        }
                        continue;
                    }
                    let (kind, requested, available): (&str, &Option<String>, Vec<&str>) =
                        match requirement {
                            R::Label { name } => (
                                "label",
                                name,
                                manifest
                                    .labels
                                    .iter()
                                    .map(|item| item.name.as_str())
                                    .collect(),
                            ),
                            R::ObjectTable { name } => (
                                "objectTable",
                                name,
                                manifest
                                    .objects
                                    .iter()
                                    .map(|item| item.name.as_str())
                                    .collect(),
                            ),
                            R::MeasurementTable { name } => (
                                "measurementTable",
                                name,
                                manifest
                                    .tables
                                    .iter()
                                    .map(|item| item.name.as_str())
                                    .collect(),
                            ),
                            R::Tracking { name } => (
                                "tracking",
                                name,
                                manifest
                                    .tracking
                                    .iter()
                                    .map(|item| item.detections.as_str())
                                    .collect(),
                            ),
                            R::AnnotationLayer { .. } => unreachable!("handled above"),
                        };
                    let found = requested
                        .as_deref()
                        .map(|name| available.iter().copied().find(|item| *item == name))
                        .unwrap_or_else(|| available.first().copied());
                    if let Some(found) = found {
                        resolved.features.insert(
                            requested.clone().unwrap_or_else(|| kind.into()),
                            found.to_owned(),
                        );
                    } else {
                        issues.push(CompatibilityIssue::MissingFeature {
                            feature: requested
                                .as_ref()
                                .map_or_else(|| kind.to_owned(), |name| format!("{kind}:{name}")),
                        });
                    }
                }
            }
            Err(message) => issues.push(CompatibilityIssue::IncompatibleGroup { message }),
        }
    }
    (resolved, issues)
}

fn resolve_payload_bindings(
    state: &AppState,
    request: &JobCompatibilityRequest,
    selected: &DatasetInputRef,
    resolved: &mut ResolvedDatasetBindings,
    issues: &mut Vec<CompatibilityIssue>,
) {
    let Ok((dataset_id, _name, root)) = state.resolve_dataset_record(&selected.dataset_id) else {
        return;
    };
    let feature_root = state
        .resolve_features(&dataset_id)
        .unwrap_or_else(|_| root.clone());
    let Ok(session) = state.sessions.session_for(&dataset_id.0, &root) else {
        return;
    };
    let channel_count = session.summary().channel_count;
    let timepoint_count = session.timepoint_count();
    let Ok(bindings) =
        job_store::DEFINITION_REGISTRY.payload_bindings(&request.definition_id.0, &request.payload)
    else {
        return;
    };
    if let Some(channel) = bindings.channel {
        if channel as usize >= channel_count {
            issues.push(CompatibilityIssue::IncompatibleGroup {
                message: format!("channel {channel} is outside {channel_count} available channels"),
            });
        } else {
            resolved.channels.insert("channel".into(), channel);
        }
    }
    if let Some(timepoint) = bindings.timepoint {
        if timepoint >= timepoint_count as usize {
            issues.push(CompatibilityIssue::IncompatibleGroup {
                message: format!(
                    "timepoint {timepoint} is outside {timepoint_count} available timepoints"
                ),
            });
        }
    }
    if let Some(label) = bindings.label {
        match state.features.manifest(&feature_root) {
            Ok(manifest) if manifest.labels.iter().any(|item| item.name == label) => {
                resolved.features.insert("label".into(), label);
            }
            Ok(_) => issues.push(CompatibilityIssue::MissingFeature {
                feature: format!("label:{label}"),
            }),
            Err(message) => issues.push(CompatibilityIssue::IncompatibleGroup { message }),
        }
    }
    if let Some(named_channel) = bindings.named_channel {
        let matches = session
            .layer_channels()
            .into_iter()
            .flat_map(|layer| layer.channels)
            .filter(|channel| channel.label.as_deref() == Some(named_channel.as_str()))
            .collect::<Vec<_>>();
        match matches.as_slice() {
            [] => issues.push(CompatibilityIssue::MissingNamedChannel {
                name: named_channel,
            }),
            [channel] => {
                resolved
                    .channels
                    .insert(named_channel, channel.source_index as u32);
            }
            channels => issues.push(CompatibilityIssue::AmbiguousChannel {
                requested: named_channel,
                candidates: channels
                    .iter()
                    .map(|channel| channel.source_index.to_string())
                    .collect(),
            }),
        }
    }
}

fn compatibility_for(
    state: &AppState,
    request: &JobCompatibilityRequest,
) -> JobCompatibilityResult {
    compatibility_for_request(state, request, true)
}

/// Definition discovery has no parameter form yet, so it evaluates only whether the selected
/// inputs can be offered to a definition. Explicit preview and admission always set
/// `validate_payload`, and therefore share the registry's exact payload validator.
fn compatibility_for_request(
    state: &AppState,
    request: &JobCompatibilityRequest,
    validate_payload: bool,
) -> JobCompatibilityResult {
    let definitions = state.jobs.definitions();
    let definition = definitions
        .iter()
        .find(|definition| definition.id == request.definition_id.0);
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
    if definition.is_some() && validate_payload {
        if let Err(message) = job_store::DEFINITION_REGISTRY.validate_launch_payload(
            &request.definition_id.0,
            request.definition_version,
            request.payload.clone(),
        ) {
            group_issues.push(CompatibilityIssue::IncompatibleGroup { message });
        }
    }
    let input_contract = definition
        .and_then(|definition| {
            job_store::DEFINITION_REGISTRY
                .contracts(&definition.id)
                .ok()
        })
        .map(|contracts| contracts.0);
    let selected = match &request.inputs {
        JobInputSelection::Datasets { datasets } => datasets.as_slice(),
        _ => &[],
    };
    match &input_contract {
        Some(JobInputContract::Datasets { cardinality, .. }) => {
            if !cardinality.count_range().contains(selected.len()) {
                group_issues.push(CompatibilityIssue::IncompatibleGroup {
                    message: format!(
                        "{} selected dataset(s) do not satisfy this job's cardinality",
                        selected.len()
                    ),
                });
            }
        }
        Some(JobInputContract::Uploads { .. })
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
            if selected
                .expected_version
                .is_some_and(|expected| expected != current_version)
            {
                issues.push(CompatibilityIssue::VersionChanged {
                    expected: selected.expected_version.unwrap(),
                    current: current_version,
                });
            }
            let (mut resolved, semantic_issues) = match &input_contract {
                Some(JobInputContract::Datasets { requirements, .. }) => {
                    resolve_dataset_bindings(state, selected, requirements)
                }
                _ => (ResolvedDatasetBindings::default(), Vec::new()),
            };
            issues.extend(semantic_issues);
            if validate_payload {
                resolve_payload_bindings(state, request, selected, &mut resolved, &mut issues);
            }
            DatasetCompatibility {
                dataset_id: selected.dataset_id.clone(),
                version: current_version,
                eligible: issues.is_empty(),
                issues,
                resolved,
            }
        })
        .collect::<Vec<_>>();
    let canonical_payload = if validate_payload {
        match job_store::DEFINITION_REGISTRY.resolve_submission_payload(
            &request.definition_id.0,
            request.payload.clone(),
            &datasets,
        ) {
            Ok(payload) => Some(payload),
            Err(message) => {
                group_issues.push(CompatibilityIssue::IncompatibleGroup { message });
                None
            }
        }
    } else {
        Some(request.payload.clone())
    };
    let mut result = JobCompatibilityResult {
        definition_id: request.definition_id.clone(),
        definition_version: request.definition_version,
        compatible: group_issues.is_empty() && datasets.iter().all(|dataset| dataset.eligible),
        datasets,
        group_issues,
        compatibility_token: String::new(),
    };
    if !result.compatible {
        return result;
    }
    let canonical_payload = canonical_payload.expect("compatible payload was resolved");
    let resolved_locators = selected
        .iter()
        .map(|input| {
            state
                .resolve_dataset_record(&input.dataset_id)
                .map(|(id, _, image_root)| {
                    let feature_root = state
                        .resolve_features(&id)
                        .unwrap_or_else(|_| image_root.clone());
                    (id, image_root, feature_root)
                })
                .ok()
        })
        .collect::<Vec<_>>();
    let token_payload = serde_json::to_vec(&(
        &request.definition_id,
        request.definition_version,
        &request.inputs,
        &canonical_payload,
        &resolved_locators,
        &result.datasets,
        &result.group_issues,
    ))
    .expect("compatibility token inputs are serializable");
    result.compatibility_token = format!("sha256:{:x}", Sha256::digest(token_payload));
    result
}

fn compatibility_submission(
    state: &AppState,
    request: &JobCompatibilityRequest,
) -> Result<JobSubmission, CanonicalApiError> {
    let definition = state
        .jobs
        .definitions()
        .into_iter()
        .find(|definition| definition.id == request.definition_id.0)
        .ok_or_else(|| (StatusCode::BAD_REQUEST, "unknown job definition".into()))?;
    if definition.version != request.definition_version.0 {
        return Err(CanonicalApiError::from((
            StatusCode::CONFLICT,
            "job definition version changed".into(),
        )));
    }
    let policy = job_store::DEFINITION_REGISTRY
        .submission_policy(&definition.id)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    let (input_dataset, input_dataset_version) = match &request.inputs {
        JobInputSelection::Datasets { datasets } => {
            let primary = datasets
                .iter()
                .min_by_key(|dataset| dataset.ordinal)
                .ok_or_else(|| {
                    (
                        StatusCode::BAD_REQUEST,
                        "a dataset input is required".into(),
                    )
                })?;
            (primary.dataset_id.clone(), primary.expected_version)
        }
        JobInputSelection::Uploads { uploads } => {
            let primary = uploads
                .iter()
                .min_by_key(|upload| upload.ordinal)
                .ok_or_else(|| {
                    (
                        StatusCode::BAD_REQUEST,
                        "an upload input is required".into(),
                    )
                })?;
            (
                newvolim_protocol::DatasetId(format!("upload:{}", primary.upload_id.0)),
                None,
            )
        }
        JobInputSelection::None => {
            return Err(CanonicalApiError::new(
                StatusCode::BAD_REQUEST,
                "a job input is required".into(),
            ))
        }
    };
    // Compatibility resolution must exercise every scientific/stateful admission check, while
    // output reservation remains a launch-only side effect. Definitions which require a separate
    // output only inspect the variant during resolution, so use a non-reservable sentinel target.
    let output = match policy {
        job_store::SubmissionPolicy::Collection
        | job_store::SubmissionPolicy::Conversion
        | job_store::SubmissionPolicy::Registration => JobOutputTarget::SeparateDataset {
            configured_root_id: "__compatibility_preview__".into(),
            relative_name: "__compatibility_preview__".into(),
            conflict_policy: newvolim_protocol::JobOutputConflictPolicy::Fail,
        },
        _ => JobOutputTarget::default(),
    };
    Ok(JobSubmission {
        definition_id: definition.id,
        input_dataset,
        input_dataset_version,
        payload: request.payload.clone(),
        output,
    })
}

async fn resolve_compatibility(
    state: AppState,
    identity: &Identity,
    request: &JobCompatibilityRequest,
) -> Result<JobCompatibilityResult, CanonicalApiError> {
    let basic = compatibility_for(&state, request);
    if !basic.compatible {
        return Ok(basic);
    }
    let policy = job_store::DEFINITION_REGISTRY
        .submission_policy(&request.definition_id.0)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    if !matches!(
        policy,
        job_store::SubmissionPolicy::Movie
            | job_store::SubmissionPolicy::Training
            | job_store::SubmissionPolicy::Collection
            | job_store::SubmissionPolicy::Conversion
            | job_store::SubmissionPolicy::Registration
    ) {
        // Stateless map jobs are fully resolved by the registry compatibility evaluator. Keep the
        // complete per-dataset result instead of collapsing a multi-input preview to its first
        // future child; each child later recomputes this same evaluator at admission.
        let mut basic = basic;
        let actor_token = serde_json::to_vec(&(&identity.0, &basic.compatibility_token))
            .expect("identity and compatibility digest are serializable");
        basic.compatibility_token = format!("sha256:{:x}", Sha256::digest(actor_token));
        return Ok(basic);
    }
    let submission = compatibility_submission(&state, request)?;
    resolve_submission(state, identity, submission)
        .await
        .map(|resolved| resolved.compatibility)
}

pub(super) async fn job_definition_compatibility(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    Json(request): Json<JobCompatibilityRequest>,
) -> Result<Json<JobCompatibilityResult>, CanonicalApiError> {
    match resolve_compatibility(state.clone(), &identity, &request).await {
        Ok(result) => Ok(Json(result)),
        Err(error) => {
            let message = error.into_message();
            let mut result = compatibility_for(&state, &request);
            result.compatible = false;
            result
                .group_issues
                .push(CompatibilityIssue::IncompatibleGroup { message });
            result.compatibility_token.clear();
            Ok(Json(result))
        }
    }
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
            let Ok((input, output, mode)) = job_contracts(&summary.id) else {
                return None;
            };
            let catalog_advertised = job_store::DEFINITION_REGISTRY
                .catalog_advertised(&summary.id)
                .unwrap_or(false);
            if !catalog_advertised {
                return None;
            }
            let compatibility = compatibility_for_request(
                &state,
                &JobCompatibilityRequest {
                    definition_id: JobDefinitionId(summary.id.clone()),
                    definition_version: JobDefinitionVersion(summary.version),
                    inputs: request.inputs.clone(),
                    payload: serde_json::Value::Null,
                },
                false,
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
) -> Result<(StatusCode, Json<JobLaunchDraft>), CanonicalApiError> {
    pin_current_dataset_versions(&state, &mut request.inputs)?;
    let compatibility = resolve_compatibility(
        state.clone(),
        &identity,
        &JobCompatibilityRequest {
            definition_id: request.definition_id.clone(),
            definition_version: request.definition_version,
            inputs: request.inputs.clone(),
            payload: request.payload.clone(),
        },
    )
    .await?;
    let jobs = state.jobs.clone();
    let owner = identity.0;
    bounded_storage(move || jobs.create_launch_draft(&owner, request, compatibility))
        .await
        .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?
        .map(|draft| (StatusCode::CREATED, Json(draft)))
        .map_err(|message| CanonicalApiError::from((StatusCode::BAD_REQUEST, message)))
}

/// Zero is a client-side request to resolve the current publication generation. Persist and
/// submit only concrete versions so a draft cannot silently float to newer pixels.
fn pin_current_dataset_versions(
    state: &AppState,
    inputs: &mut JobInputSelection,
) -> Result<(), CanonicalApiError> {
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
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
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
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<Json<JobLaunchDraft>, CanonicalApiError> {
    let id = path.id;
    state
        .jobs
        .launch_draft(&identity.0, &id)
        .map(Json)
        .map_err(|message| CanonicalApiError::from((StatusCode::NOT_FOUND, message)))
}

pub(super) async fn patch_job_launch_draft(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
    Json(patch): Json<PatchJobLaunchDraftRequest>,
) -> Result<Json<JobLaunchDraft>, CanonicalApiError> {
    let id = path.id;
    let current = state
        .jobs
        .launch_draft(&identity.0, &id)
        .map_err(|message| CanonicalApiError::new(StatusCode::NOT_FOUND, message))?;
    let compatibility = resolve_compatibility(
        state.clone(),
        &identity,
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
    )
    .await?;
    let jobs = state.jobs.clone();
    let owner = identity.0;
    bounded_storage(move || jobs.patch_launch_draft(&owner, &id, patch, compatibility))
        .await
        .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?
        .map(Json)
        .map_err(|message| CanonicalApiError::from((StatusCode::CONFLICT, message)))
}

pub(super) async fn delete_job_launch_draft(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<StatusCode, CanonicalApiError> {
    let id = path.id;
    let jobs = state.jobs.clone();
    let owner = identity.0;
    bounded_storage(move || jobs.delete_launch_draft(&owner, &id))
        .await
        .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(|message| CanonicalApiError::new(StatusCode::NOT_FOUND, message))
}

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
            if job_store::DEFINITION_REGISTRY
                .submission_policy(&definition.id)
                .is_ok_and(|policy| policy == job_store::SubmissionPolicy::Registration) =>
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

pub(super) async fn submit_job_batch(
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
                let _ = state
                    .jobs
                    .release_batch_output_reservations(&planned_child_ids);
                let _ = state.jobs.discard_batch(&identity.0, &admission.batch_id.0);
                return Err(error.into());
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

pub(super) async fn job_batch_summary(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<Json<JobBatchSummary>, CanonicalApiError> {
    let id = path.id;
    summarize_batch(&state, &identity.0, &id)
        .map(Json)
        .map_err(CanonicalApiError::from)
}

pub(super) async fn cancel_job_batch(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<Json<JobBatchSummary>, CanonicalApiError> {
    let id = path.id;
    let jobs = state.jobs.clone();
    let owner = identity.0.clone();
    let batch_id = id.clone();
    bounded_storage(move || -> Result<(), String> {
        let batch = jobs.batch(&owner, &batch_id)?;
        for child in batch.jobs {
            if jobs
                .detail(&child.job_id.0)
                .is_ok_and(|detail| !detail.summary.state.terminal())
            {
                jobs.cancel(&child.job_id.0)?;
            }
        }
        Ok(())
    })
    .await
    .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?
    .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    summarize_batch(&state, &identity.0, &id)
        .map(Json)
        .map_err(CanonicalApiError::from)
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
) -> Result<(StatusCode, Json<UploadSessionSummary>), CanonicalApiError> {
    let uploads = state.uploads.clone();
    let owner = identity.0;
    bounded_storage(move || uploads.create(&owner, request))
        .await
        .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?
        .map(|upload| (StatusCode::CREATED, Json(upload)))
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(super) async fn get_upload(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::UploadPath>,
) -> Result<Json<UploadSessionSummary>, CanonicalApiError> {
    let id = path.id;
    let uploads = state.uploads.clone();
    let owner = identity.0;
    bounded_storage(move || uploads.status(&id, &owner))
        .await
        .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::NOT_FOUND, message))
}

pub(super) async fn append_upload(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::UploadChunkPath>,
    Query(query): Query<newvolim_api_contracts::endpoints::UploadOffsetQuery>,
    bytes: Bytes,
) -> Result<Json<UploadSessionSummary>, CanonicalApiError> {
    let newvolim_api_contracts::endpoints::UploadChunkPath { id, index } = path;
    let uploads = state.uploads.clone();
    let owner = identity.0;
    bounded_storage(move || uploads.append(&id, &owner, index, query.offset, &bytes))
        .await
        .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::CONFLICT, message))
}

pub(super) async fn complete_upload(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::UploadPath>,
) -> Result<Json<UploadSessionSummary>, CanonicalApiError> {
    let id = path.id;
    let uploads = state.uploads.clone();
    let owner = identity.0;
    bounded_storage(move || uploads.complete(&id, &owner))
        .await
        .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::CONFLICT, message))
}

pub(super) async fn delete_upload(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::UploadPath>,
) -> Result<StatusCode, CanonicalApiError> {
    let id = path.id;
    let uploads = state.uploads.clone();
    let owner = identity.0;
    bounded_storage(move || uploads.remove(&id, &owner))
        .await
        .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(super) async fn list_jobs(
    State(state): State<AppState>,
) -> Result<Json<Vec<JobSummary>>, CanonicalApiError> {
    state.jobs.list().map(Json).map_err(canonical_internal)
}

pub(super) async fn job_projection(
    State(state): State<AppState>,
) -> Result<Json<newvolim_protocol::JobProjectionEvent>, CanonicalApiError> {
    state
        .jobs
        .job_projection()
        .map(Json)
        .map_err(canonical_internal)
}

pub(super) async fn job_projection_notifications(
    upgrade: WebSocketUpgrade,
    State(state): State<AppState>,
) -> Response {
    upgrade
        .on_upgrade(move |socket| serve_job_projection_notifications(socket, state.jobs))
        .into_response()
}

async fn serve_job_projection_notifications(mut socket: WebSocket, jobs: JobStore) {
    use crate::websocket_contract::{receive_ws, send_ws_text, InboundWebSocket};
    let mut changes = jobs.subscribe_projection();
    let Ok(initial) = jobs.job_projection() else {
        return;
    };
    if send_ws_text::<endpoints::LegacyJobsProjections>(&mut socket, &initial)
        .await
        .is_err()
    {
        return;
    }
    loop {
        let event = tokio::select! {
            message = receive_ws::<endpoints::LegacyJobsProjections>(&mut socket, MAX_SOCKET_REQUEST_BYTES) => match message {
                None | Some(Err(_)) | Some(Ok(InboundWebSocket::Closed)) => break,
                _ => None,
            },
            event = changes.recv() => match event {
                Ok(event) => Some(event),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => jobs.job_projection().ok(),
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            },
        };
        let Some(event) = event else { continue };
        if send_ws_text::<endpoints::LegacyJobsProjections>(&mut socket, &event)
            .await
            .is_err()
        {
            break;
        }
    }
}

pub(super) async fn submit_job(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    Json(request): Json<JobSubmission>,
) -> Result<(StatusCode, Json<JobSummary>), CanonicalApiError> {
    submit_job_impl(state, identity, request, false, None)
        .await
        .map_err(Into::into)
}

/// The immutable result of definition evaluation.  No scheduler or persistence code is allowed
/// to rediscover inputs from the JSON payload: it consumes this value verbatim.  Keeping the
/// canonical request together with every resolved root also makes retry and batch admission use
/// the same authority as direct submission.
struct ResolvedSubmission {
    request: JobSubmission,
    input_root: PathBuf,
    feature_root: PathBuf,
    additional_input_roots: Vec<PathBuf>,
    additional_inputs: Vec<newvolim_protocol::PinnedDatasetInput>,
    movie_annotations: Option<Vec<AnnotationLayer>>,
    compatibility: JobCompatibilityResult,
    digest: String,
}

async fn resolve_submission(
    state: AppState,
    identity: &Identity,
    mut request: JobSubmission,
) -> Result<ResolvedSubmission, CanonicalApiError> {
    let policy = job_store::DEFINITION_REGISTRY
        .submission_policy(&request.definition_id)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    if policy == job_store::SubmissionPolicy::Movie {
        let mut payload: MovieRenderJobPayload =
            serde_json::from_value(request.payload).map_err(|error| {
                (
                    StatusCode::BAD_REQUEST,
                    format!("invalid movie payload: {error}"),
                )
            })?;
        let project = match payload.project.take() {
            // Retry uses the immutable project embedded at the original admission boundary.
            Some(project) => project,
            None => state
                .movies
                .get(
                    &identity.0,
                    request.input_dataset.as_str(),
                    &payload.project_id,
                )
                .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?,
        };
        if project.revision != payload.project_revision {
            return Err(CanonicalApiError::from((
                StatusCode::CONFLICT,
                format!(
                    "movie revision changed: expected {}, current {}",
                    payload.project_revision, project.revision
                ),
            )));
        }
        payload.project = Some(project);
        request.payload = serde_json::to_value(payload).map_err(|error| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("serialize frozen movie payload: {error}"),
            )
        })?;
    }
    if policy == job_store::SubmissionPolicy::Training {
        let mut payload: TrainSamDecoderJobPayload = serde_json::from_value(request.payload)
            .map_err(|error| {
                (
                    StatusCode::BAD_REQUEST,
                    format!("invalid training payload: {error}"),
                )
            })?;
        let snapshot = match payload.snapshot.take() {
            // Persisted retries retain the exact training examples originally admitted.
            Some(snapshot) => snapshot,
            None => state
                .annotation_snapshots
                .get(&payload.snapshot_id)
                .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?,
        };
        if snapshot.dataset != request.input_dataset.as_str() {
            return Err(CanonicalApiError::from((
                StatusCode::BAD_REQUEST,
                "training snapshot belongs to another input dataset".into(),
            )));
        }
        let parent = state
            .model_catalog
            .get(&payload.base_model_revision_id)
            .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?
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
            return Err(CanonicalApiError::from((
                StatusCode::BAD_REQUEST,
                "selected parent model cannot train its mask decoder".into(),
            )));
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
    if policy == job_store::SubmissionPolicy::Collection {
        if !matches!(request.output, JobOutputTarget::SeparateDataset { .. }) {
            return Err(CanonicalApiError::from((
                StatusCode::BAD_REQUEST,
                "cross-dataset analysis requires a separate .rozt-analysis output".into(),
            )));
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
            return Err(CanonicalApiError::from((
                StatusCode::BAD_REQUEST,
                "the first collection source must be the selected input dataset".into(),
            )));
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
                    return Err(CanonicalApiError::from((
                        StatusCode::BAD_REQUEST,
                        format!(
                            "object table {}/{} has no column {column:?}",
                            source.dataset_id.0, source.table_id.0
                        ),
                    )));
                }
            }
            if reader.spec().identity != source.identity_column {
                return Err(CanonicalApiError::from((
                    StatusCode::BAD_REQUEST,
                    format!(
                        "object table {}/{} identifies rows by {:?}, not {:?}",
                        source.dataset_id.0,
                        source.table_id.0,
                        reader.spec().identity,
                        source.identity_column
                    ),
                )));
            }
            source.resolved_revision = Some(
                object_table_revision(&feature_root, &source.table_id.0).map_err(|message| {
                    CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message)
                })?,
            );
            let (canonical_id, _, canonical_root) =
                state.resolve_canonical_dataset_record(&source.dataset_id.0)?;
            let record = state
                .dataset_list()?
                .records
                .into_iter()
                .find(|record| record.id == canonical_id)
                .ok_or_else(|| {
                    CanonicalApiError::new(
                        StatusCode::CONFLICT,
                        "collection source disappeared while its authority was pinned".into(),
                    )
                })?;
            source.resolved_authority = Some(newvolim_protocol::CollectionDatasetAuthority {
                source_id: record.source_id,
                dataset_id: record.id,
                publication: record.publication_version,
                source_revision: state
                    .sessions
                    .revision_for(canonical_id.as_str(), &canonical_root)
                    .map_err(|message| {
                        CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message)
                    })?,
            });
            let image_root = state.resolve_dataset(&source.dataset_id.0)?;
            let image_group = resolved_image_group(&image_root)
                .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
            let metadata =
                blockflow::image_metadata::read_image_metadata(&image_group).map_err(|error| {
                    CanonicalApiError::new(StatusCode::BAD_REQUEST, error.to_string())
                })?;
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
                    .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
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
    let conversion_upload = if policy == job_store::SubmissionPolicy::Conversion {
        if !matches!(request.output, JobOutputTarget::SeparateDataset { .. }) {
            return Err(CanonicalApiError::from((
                StatusCode::BAD_REQUEST,
                "image conversion requires a separate OME-Zarr output".into(),
            )));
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
            return Err(CanonicalApiError::from((
                StatusCode::BAD_REQUEST,
                "conversion input must identify its upload session".into(),
            )));
        }
        Some(
            state
                .uploads
                .completed_root(&payload.upload_id, &identity.0)
                .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?,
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
                .map_err(|message| {
                    CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message)
                })?,
        );
    }
    let (additional_roots, additional_dataset_ids) =
        if policy == job_store::SubmissionPolicy::Collection {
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
        } else if policy == job_store::SubmissionPolicy::Registration {
            if !matches!(request.output, JobOutputTarget::SeparateDataset { .. }) {
                return Err(CanonicalApiError::from((
                    StatusCode::BAD_REQUEST,
                    "register-and-merge requires a separate output dataset".into(),
                )));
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
            // Channel indices are produced once by compatibility evaluation below.  Never scan the
            // sessions again here: doing so was the source of preview/admission contract drift.
            payload.resolved_channel_indices = None;
            payload.moving_datasets = moving_dataset_ids.clone();
            request.payload = serde_json::to_value(payload).map_err(|error| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("serialize registration payload: {error}"),
                )
            })?;
            (roots, moving_dataset_ids)
        } else if policy == job_store::SubmissionPolicy::Movie {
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
                return Err(CanonicalApiError::from((
                    StatusCode::BAD_REQUEST,
                    "movie image layers changed between keyframes".into(),
                )));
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
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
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
        .collect::<Result<Vec<_>, CanonicalApiError>>()?;
    let feature_root = if policy == job_store::SubmissionPolicy::Conversion {
        root.clone()
    } else {
        state.resolve_features(&request.input_dataset)?
    };
    let movie_annotations = if policy == job_store::SubmissionPolicy::Movie {
        Some(
            state
                .annotations
                .layers(request.input_dataset.as_str(), &feature_root)
                .map_err(|message| {
                    CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message)
                })?,
        )
    } else {
        None
    };
    let definition = state
        .jobs
        .definitions()
        .into_iter()
        .find(|definition| definition.id == request.definition_id)
        .ok_or_else(|| (StatusCode::BAD_REQUEST, "unknown job definition".into()))?;
    let inputs = if conversion_input {
        let payload: newvolim_protocol::ConvertOmeZarrJobPayload =
            serde_json::from_value(request.payload.clone()).map_err(|error| {
                (
                    StatusCode::BAD_REQUEST,
                    format!("invalid conversion payload: {error}"),
                )
            })?;
        JobInputSelection::Uploads {
            uploads: vec![newvolim_protocol::UploadInputRef {
                upload_id: newvolim_protocol::UploadId(payload.upload_id),
                expected_version: 1,
                file_name: "resolved upload".into(),
                ordinal: 0,
            }],
        }
    } else {
        let mut datasets = vec![DatasetInputRef {
            dataset_id: request.input_dataset.clone(),
            expected_version: request.input_dataset_version,
            role: newvolim_protocol::InputRole("primary".into()),
            ordinal: 0,
        }];
        datasets.extend(additional_inputs.iter().enumerate().map(|(index, input)| {
            DatasetInputRef {
                dataset_id: input.dataset_id.clone(),
                expected_version: Some(newvolim_protocol::DatasetVersion(
                    input.expected_version.get(),
                )),
                role: newvolim_protocol::InputRole("additional".into()),
                ordinal: u32::try_from(index + 1).unwrap_or(u32::MAX),
            }
        }));
        JobInputSelection::Datasets { datasets }
    };
    let mut compatibility = compatibility_for(
        &state,
        &JobCompatibilityRequest {
            definition_id: JobDefinitionId(request.definition_id.clone()),
            definition_version: JobDefinitionVersion(definition.version),
            inputs: inputs.clone(),
            payload: request.payload.clone(),
        },
    );
    if !compatibility.compatible {
        return Err(CanonicalApiError::from((
            StatusCode::CONFLICT,
            serde_json::to_string(&compatibility)
                .unwrap_or_else(|_| "resolved inputs are incompatible".into()),
        )));
    }
    let resolved_payload = job_store::DEFINITION_REGISTRY
        .resolve_submission_payload(
            &request.definition_id,
            request.payload.clone(),
            &compatibility.datasets,
        )
        .map_err(|message| CanonicalApiError::new(StatusCode::CONFLICT, message))?;
    if resolved_payload != request.payload {
        request.payload = resolved_payload;
        compatibility = compatibility_for(
            &state,
            &JobCompatibilityRequest {
                definition_id: JobDefinitionId(request.definition_id.clone()),
                definition_version: JobDefinitionVersion(definition.version),
                inputs,
                payload: request.payload.clone(),
            },
        );
        if !compatibility.compatible {
            return Err(CanonicalApiError::from((
                StatusCode::CONFLICT,
                serde_json::to_string(&compatibility)
                    .unwrap_or_else(|_| "resolved inputs are incompatible".into()),
            )));
        }
    }
    // This is the compatibility authority shared by preview, drafts and admission. Output
    // placement is intentionally absent: it is validated/reserved after scientific admission and
    // cannot change the resolved pixels, tables, model snapshot or semantic bindings.
    let compatibility_payload = serde_json::to_vec(&(
        &identity.0,
        &request.definition_id,
        request.input_dataset.as_str(),
        request.input_dataset_version,
        &request.payload,
        &compatibility.datasets,
        &compatibility.group_issues,
        &root,
        &feature_root,
        &additional_roots,
        &additional_inputs,
        &movie_annotations,
    ))
    .map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("serialize compatibility evidence: {error}"),
        )
    })?;
    compatibility.compatibility_token =
        format!("sha256:{:x}", Sha256::digest(compatibility_payload));
    let digest_payload = serde_json::to_vec(&(
        &request,
        &compatibility,
        &root,
        &feature_root,
        &additional_roots,
        &additional_inputs,
        &movie_annotations,
    ))
    .map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("serialize resolved submission: {error}"),
        )
    })?;
    Ok(ResolvedSubmission {
        request,
        input_root: root,
        feature_root,
        additional_input_roots: additional_roots,
        additional_inputs,
        movie_annotations,
        compatibility,
        digest: format!("sha256:{:x}", Sha256::digest(digest_payload)),
    })
}

async fn submit_job_impl(
    state: AppState,
    identity: Identity,
    request: JobSubmission,
    deferred: bool,
    reserved_job_id: Option<String>,
) -> Result<(StatusCode, Json<JobSummary>), CanonicalApiError> {
    let resolved = resolve_submission(state.clone(), &identity, request).await?;
    // Reading these fields here is deliberate: they are admission evidence and must stay bound to
    // the exact immutable value passed to persistence, even when no external draft token exists.
    let _admission_evidence = (
        &resolved.compatibility.compatibility_token,
        &resolved.digest,
    );
    let actor = identity.0;
    let jobs = state.jobs.clone();
    let persisted_actor = actor.clone();
    let job = bounded_storage(move || {
        if deferred {
            match reserved_job_id {
                Some(id) => jobs.submit_deferred_for_batch(
                    resolved.request,
                    resolved.input_root,
                    resolved.feature_root,
                    resolved.additional_input_roots,
                    resolved.additional_inputs,
                    resolved.movie_annotations,
                    persisted_actor.clone(),
                    None,
                    id,
                ),
                None => jobs.submit_deferred(
                    resolved.request,
                    resolved.input_root,
                    resolved.feature_root,
                    resolved.additional_input_roots,
                    resolved.additional_inputs,
                    resolved.movie_annotations,
                    persisted_actor.clone(),
                    None,
                ),
            }
        } else {
            jobs.submit(
                resolved.request,
                resolved.input_root,
                resolved.feature_root,
                resolved.additional_input_roots,
                resolved.additional_inputs,
                resolved.movie_annotations,
                persisted_actor,
                None,
            )
        }
    })
    .await
    .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?
    .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    // The job is durably committed at this point. Audit failure must not make a client retry an
    // already accepted operation under false pre-commit semantics.
    if let Err(message) = state.auth.audit(&actor, "job.submit", &job.id) {
        eprintln!("job submit audit failed after commit: {message}");
    }
    Ok((StatusCode::ACCEPTED, Json(job)))
}

pub(super) async fn job_detail(
    State(state): State<AppState>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<Json<JobDetail>, CanonicalApiError> {
    let id = path.id;
    state
        .jobs
        .detail(&id)
        .map(Json)
        .map_err(|message| CanonicalApiError::from((StatusCode::NOT_FOUND, message)))
}

pub(super) async fn job_progress(
    State(state): State<AppState>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<Json<Option<JobRunProgress>>, CanonicalApiError> {
    let id = path.id;
    state
        .jobs
        .progress(&id)
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::NOT_FOUND, message))
}

pub(super) async fn job_events(
    State(state): State<AppState>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
    Query(query): Query<newvolim_api_contracts::endpoints::JobEventsQuery>,
) -> Result<Json<JobEventPage>, CanonicalApiError> {
    let id = path.id;
    state
        .jobs
        .events(&id, query.since, query.limit)
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::NOT_FOUND, message))
}

pub(super) async fn job_stdout(
    State(state): State<AppState>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
    Query(query): Query<newvolim_api_contracts::endpoints::JobLogQuery>,
) -> Result<Json<JobLogSlice>, CanonicalApiError> {
    let id = path.id;
    job_log(&state, &id, "stdout", query).map(Json)
}

pub(super) async fn job_stderr(
    State(state): State<AppState>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
    Query(query): Query<newvolim_api_contracts::endpoints::JobLogQuery>,
) -> Result<Json<JobLogSlice>, CanonicalApiError> {
    let id = path.id;
    job_log(&state, &id, "stderr", query).map(Json)
}

fn job_log(
    state: &AppState,
    id: &str,
    stream: &str,
    query: newvolim_api_contracts::endpoints::JobLogQuery,
) -> Result<JobLogSlice, CanonicalApiError> {
    state
        .jobs
        .log(id, stream, query.offset, query.limit)
        .map_err(|message| CanonicalApiError::new(StatusCode::NOT_FOUND, message))
}

pub(super) async fn job_artifact(
    State(state): State<AppState>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobArtifactPath>,
) -> Result<BinaryRouteResponse<endpoints::LegacyJobsArtifact>, CanonicalApiError> {
    let newvolim_api_contracts::endpoints::JobArtifactPath { id, name } = path;
    let path = state
        .jobs
        .artifact_path(&id, &name)
        .map_err(|message| CanonicalApiError::new(StatusCode::NOT_FOUND, message))?;
    let file = tokio::fs::File::open(&path)
        .await
        .map_err(|error| CanonicalApiError::new(StatusCode::NOT_FOUND, error.to_string()))?;
    let length = file
        .metadata()
        .await
        .map_err(|error| {
            CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
        })?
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
    let response = Response::builder()
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CONTENT_LENGTH, length)
        .header(header::CONTENT_DISPOSITION, "attachment")
        .body(Body::from_stream(ReaderStream::new(file)))
        .map_err(|error| {
            CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
        })?;
    BinaryRouteResponse::<endpoints::LegacyJobsArtifact>::from_response(response)
}

async fn persisted_job_mutation<R, F>(
    state: &AppState,
    identity: Identity,
    subject: String,
    action: &'static str,
    mutation: F,
) -> Result<R, CanonicalApiError>
where
    R: Send + 'static,
    F: FnOnce() -> Result<R, String> + Send + 'static,
{
    let auth = state.auth.clone();
    let actor = identity.0;
    bounded_storage(move || {
        let result = mutation();
        if result.is_ok() {
            if let Err(message) = auth.audit(&actor, action, &subject) {
                eprintln!("{action} audit failed after commit: {message}");
            }
        }
        result
    })
    .await
    .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?
    .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(super) async fn cancel_job(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<Json<JobSummary>, CanonicalApiError> {
    let id = path.id;
    let jobs = state.jobs.clone();
    let mutation_id = id.clone();
    let summary = persisted_job_mutation(&state, identity, id, "job.cancel", move || {
        jobs.cancel(&mutation_id)
    })
    .await?;
    Ok(Json(summary))
}

pub(super) async fn pause_job(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<Json<JobSummary>, CanonicalApiError> {
    let id = path.id;
    let jobs = state.jobs.clone();
    let mutation_id = id.clone();
    let summary = persisted_job_mutation(&state, identity, id, "job.pause", move || {
        jobs.pause(&mutation_id)
    })
    .await?;
    Ok(Json(summary))
}

pub(super) async fn resume_job(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<Json<JobSummary>, CanonicalApiError> {
    let id = path.id;
    let jobs = state.jobs.clone();
    let mutation_id = id.clone();
    let summary = persisted_job_mutation(&state, identity, id, "job.resume", move || {
        jobs.resume(&mutation_id)
    })
    .await?;
    Ok(Json(summary))
}

pub(super) async fn approve_job_review(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<Json<JobSummary>, CanonicalApiError> {
    let id = path.id;
    let jobs = state.jobs.clone();
    let mutation_id = id.clone();
    let summary = persisted_job_mutation(&state, identity, id, "job.review_approve", move || {
        jobs.approve_review(&mutation_id)
    })
    .await?;
    Ok(Json(summary))
}

pub(super) async fn reject_job_review(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<Json<JobSummary>, CanonicalApiError> {
    let id = path.id;
    let jobs = state.jobs.clone();
    let mutation_id = id.clone();
    let summary = persisted_job_mutation(&state, identity, id, "job.review_reject", move || {
        jobs.reject_review(&mutation_id)
    })
    .await?;
    Ok(Json(summary))
}

pub(super) async fn job_label_preview(
    State(state): State<AppState>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<Json<JobLabelPreviewSummary>, CanonicalApiError> {
    let id = path.id;
    let (staging, input_dataset) = state
        .jobs
        .review_label_staging(&id)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    let features = state.features.clone();
    let levels = scoped_blocking(move || features.staged_label_levels(&staging))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "job label preview discovery task failed".into(),
            )
        })?
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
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
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPreviewTilePath>,
    Query(query): Query<LabelTileQuery>,
) -> Result<BinaryRouteResponse<endpoints::LegacyJobsPreviewTile>, CanonicalApiError> {
    let newvolim_api_contracts::endpoints::JobPreviewTilePath {
        id,
        level,
        tile_x,
        tile_y,
    } = path;
    let (staging, _) = state
        .jobs
        .review_label_staging(&id)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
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
    .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    BinaryRouteResponse::<endpoints::LegacyJobsPreviewTile>::from_parts(
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("image/png")),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
        png,
    )
}

pub(super) async fn job_label_preview_plane_tile(
    State(state): State<AppState>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPreviewPlaneTilePath>,
    Query(query): Query<LabelTileQuery>,
) -> Result<BinaryRouteResponse<endpoints::LegacyJobsPreviewPlaneTile>, CanonicalApiError> {
    let newvolim_api_contracts::endpoints::JobPreviewPlaneTilePath {
        id,
        plane,
        level,
        cut,
        tile_u,
        tile_v,
    } = path;
    let plane = OrthogonalPlane::from_route_token(&plane).ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "plane must be xy, xz, or yz".to_owned(),
        )
    })?;
    let (staging, _) = state
        .jobs
        .review_label_staging(&id)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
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
    .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    BinaryRouteResponse::<endpoints::LegacyJobsPreviewPlaneTile>::from_parts(
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("image/png")),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
        png,
    )
}

pub(super) async fn retry_job_cleanup(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<Json<JobSummary>, CanonicalApiError> {
    let id = path.id;
    let jobs = state.jobs.clone();
    let mutation_id = id.clone();
    let summary = persisted_job_mutation(&state, identity, id, "job.retry_cleanup", move || {
        jobs.retry_cleanup(&mutation_id)
    })
    .await?;
    Ok(Json(summary))
}

pub(super) async fn retry_job(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<(StatusCode, Json<JobSummary>), CanonicalApiError> {
    let id = path.id;
    let (request, _, _legacy_additional_inputs) = state
        .jobs
        .retry_request(&id)
        .map_err(|message| CanonicalApiError::from((StatusCode::BAD_REQUEST, message)))?;
    // Compatibility-only V1 retry pins are intentionally ignored here.  Their dataset IDs remain
    // in the canonical payload, and the same definition evaluator used for new submissions
    // resolves fresh immutable pins and rejects changed/incompatible publications.
    let resolved = resolve_submission(state.clone(), &identity, request)
        .await
        .map_err(CanonicalApiError::from)?;
    let jobs = state.jobs.clone();
    let submitter = identity.0.clone();
    let retry_id = id.clone();
    let job = bounded_storage(move || {
        jobs.submit(
            resolved.request,
            resolved.input_root,
            resolved.feature_root,
            resolved.additional_input_roots,
            resolved.additional_inputs,
            resolved.movie_annotations,
            submitter,
            Some(retry_id),
        )
    })
    .await
    .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?
    .map_err(|message| CanonicalApiError::from((StatusCode::BAD_REQUEST, message)))?;
    if let Err(message) = state.auth.audit(&job.submitter, "job.retry", &job.id) {
        eprintln!("job retry audit failed after commit: {message}");
    }
    Ok((StatusCode::ACCEPTED, Json(job)))
}

pub(super) async fn clear_job(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<StatusCode, CanonicalApiError> {
    let id = path.id;
    let jobs = state.jobs.clone();
    let auth = state.auth.clone();
    let owner = identity.0;
    let clear_id = id.clone();
    let (clear_transaction, retired) =
        bounded_storage(move || -> Result<(String, Vec<PathBuf>), String> {
            let detail = jobs.detail(&clear_id)?;
            let transaction = jobs.prepare_clear(std::slice::from_ref(&detail))?;
            if let Err(error) = auth.record_job_tombstone(&transaction, &detail, &owner) {
                let _ = jobs.abort_prepared_clear(&transaction);
                return Err(error);
            }
            match jobs.commit_prepared_clear(&transaction, std::slice::from_ref(&detail)) {
                Ok((transaction, _, mut retired)) => retired
                    .pop()
                    .map(|path| (transaction, vec![path]))
                    .ok_or_else(|| "clear transaction did not retire its job".to_owned()),
                // The shared clear ID now durably owns both halves.  Never compensate by
                // deleting committed audit history; recovery resumes this retirement.
                Err(message) => {
                    eprintln!("clear {transaction} is committed and pending retirement: {message}");
                    Ok((transaction, Vec::new()))
                }
            }
        })
        .await
        .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    spawn_clear_completion(state.jobs.clone(), clear_transaction, retired);
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn clear_completed_jobs(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
) -> Result<Json<Vec<String>>, CanonicalApiError> {
    let jobs = state.jobs.clone();
    let auth = state.auth.clone();
    let owner = identity.0;
    let (clear_transaction, cleared, retired_directories) = bounded_storage(move || {
        let planned = jobs.completed_details_for_clear()?;
        let transaction = jobs.prepare_clear(&planned)?;
        if transaction.is_empty() {
            return Ok((String::new(), Vec::new(), Vec::new()));
        }
        if let Err(error) = auth.record_job_tombstones(&transaction, &planned, &owner) {
            let _ = jobs.abort_prepared_clear(&transaction);
            return Err(error);
        }
        match jobs.commit_prepared_clear(&transaction, &planned) {
            Ok(committed) => Ok(committed),
            Err(message) => {
                eprintln!("clear {transaction} is committed and pending retirement: {message}");
                Ok((transaction, planned, Vec::new()))
            }
        }
    })
    .await
    .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?
    .map_err(|message: String| {
        CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message)
    })?;
    if !clear_transaction.is_empty() {
        spawn_clear_completion(state.jobs.clone(), clear_transaction, retired_directories);
    }
    Ok(Json(
        cleared
            .into_iter()
            .map(|detail| detail.summary.id)
            .collect(),
    ))
}

/// Own an acknowledged clear until retirement and purge finish.  Empty `retired` means the
/// tombstone transaction committed but the first filesystem attempt failed; the durable shared
/// clear ID is resumed rather than exposed as a retryable request failure.
fn spawn_clear_completion(jobs: JobStore, clear_id: String, mut retired: Vec<PathBuf>) {
    tokio::spawn(async move {
        let mut attempts = 0_u32;
        loop {
            let worker = jobs.clone();
            let transaction = clear_id.clone();
            let known_retired = retired.clone();
            let result = tokio::task::spawn_blocking(move || {
                let paths = if known_retired.is_empty() {
                    let (_, _, paths) = worker.resume_prepared_clear(&transaction)?;
                    paths
                } else {
                    known_retired
                };
                worker.finish_clear(&transaction, &paths)?;
                Ok::<_, String>(paths)
            })
            .await;
            match result {
                Ok(Ok(_)) => return,
                Ok(Err(error)) => {
                    attempts = attempts.saturating_add(1);
                    eprintln!("clear {clear_id} completion attempt {attempts} failed: {error}");
                    retired.clear();
                }
                Err(error) => {
                    attempts = attempts.saturating_add(1);
                    eprintln!("clear {clear_id} completion task {attempts} failed: {error}");
                    retired.clear();
                }
            }
            let delay_ms = 250_u64.saturating_mul(1_u64 << attempts.min(5)).min(5_000);
            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
        }
    });
}
