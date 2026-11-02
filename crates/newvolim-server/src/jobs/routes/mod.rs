use crate::MAX_SOCKET_REQUEST_BYTES;
use crate::{
    bounded_storage, canonical_internal, endpoints, header, object_table_revision,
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

pub(crate) async fn job_definitions(
    State(state): State<AppState>,
) -> Json<Vec<newvolim_protocol::JobDefinitionSummary>> {
    Json(state.jobs.definitions())
}

fn job_contracts(
    definition_id: &str,
) -> Result<(JobInputContract, JobOutputContract, JobBatchMode), CanonicalApiError> {
    crate::jobs::store::DEFINITION_REGISTRY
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
    let Ok(bindings) = crate::jobs::store::DEFINITION_REGISTRY
        .payload_bindings(&request.definition_id.0, &request.payload)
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
        if let Err(message) = crate::jobs::store::DEFINITION_REGISTRY.validate_launch_payload(
            &request.definition_id.0,
            request.definition_version,
            request.payload.clone(),
        ) {
            group_issues.push(CompatibilityIssue::IncompatibleGroup { message });
        }
    }
    let input_contract = definition
        .and_then(|definition| {
            crate::jobs::store::DEFINITION_REGISTRY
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
        match crate::jobs::store::DEFINITION_REGISTRY.resolve_submission_payload(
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
    let policy = crate::jobs::store::DEFINITION_REGISTRY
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
        crate::jobs::store::SubmissionPolicy::Collection
        | crate::jobs::store::SubmissionPolicy::Conversion
        | crate::jobs::store::SubmissionPolicy::Registration => JobOutputTarget::SeparateDataset {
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
    let policy = crate::jobs::store::DEFINITION_REGISTRY
        .submission_policy(&request.definition_id.0)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    if !matches!(
        policy,
        crate::jobs::store::SubmissionPolicy::Movie
            | crate::jobs::store::SubmissionPolicy::Training
            | crate::jobs::store::SubmissionPolicy::Collection
            | crate::jobs::store::SubmissionPolicy::Conversion
            | crate::jobs::store::SubmissionPolicy::Registration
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
    resolve_submission(state, &identity.0, submission)
        .await
        .map(|resolved| resolved.compatibility)
}

pub(crate) async fn job_definition_compatibility(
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

pub(crate) async fn compatible_job_definitions(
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
            let catalog_advertised = crate::jobs::store::DEFINITION_REGISTRY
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

pub(crate) async fn create_job_launch_draft(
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

pub(crate) async fn get_job_launch_draft(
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

pub(crate) async fn patch_job_launch_draft(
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

pub(crate) async fn delete_job_launch_draft(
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

mod batch;
pub(crate) use batch::cancel_job_batch;
pub(crate) use batch::job_batch_summary;
pub(crate) use batch::submit_job_batch;

pub(crate) async fn job_output_roots(
    State(state): State<AppState>,
) -> Json<Vec<JobOutputRootSummary>> {
    Json(state.jobs.output_roots())
}

pub(crate) async fn create_upload(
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

pub(crate) async fn get_upload(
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

pub(crate) async fn append_upload(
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

pub(crate) async fn complete_upload(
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

pub(crate) async fn delete_upload(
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

pub(crate) async fn list_jobs(
    State(state): State<AppState>,
) -> Result<Json<Vec<JobSummary>>, CanonicalApiError> {
    state.jobs.list().map(Json).map_err(canonical_internal)
}

pub(crate) async fn job_projection(
    State(state): State<AppState>,
) -> Result<Json<newvolim_protocol::JobProjectionEvent>, CanonicalApiError> {
    state
        .jobs
        .job_projection()
        .map(Json)
        .map_err(canonical_internal)
}

pub(crate) async fn job_projection_notifications(
    upgrade: WebSocketUpgrade,
    State(state): State<AppState>,
) -> Response {
    upgrade
        .on_upgrade(move |socket| serve_job_projection_notifications(socket, state.jobs))
        .into_response()
}

async fn serve_job_projection_notifications(mut socket: WebSocket, jobs: JobStore) {
    use crate::http::websocket::{receive_ws, send_ws_text, InboundWebSocket};
    let mut changes = jobs.subscribe_projection();
    let Ok(initial) = jobs.job_projection() else {
        return;
    };
    if send_ws_text::<endpoints::JobsProjections>(&mut socket, &initial)
        .await
        .is_err()
    {
        return;
    }
    loop {
        let event = tokio::select! {
            message = receive_ws::<endpoints::JobsProjections>(&mut socket, MAX_SOCKET_REQUEST_BYTES) => match message {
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
        if send_ws_text::<endpoints::JobsProjections>(&mut socket, &event)
            .await
            .is_err()
        {
            break;
        }
    }
}

pub(crate) async fn submit_job(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    Json(request): Json<JobSubmission>,
) -> Result<(StatusCode, Json<JobSummary>), CanonicalApiError> {
    submit_job_impl(state, identity, request, false, None)
        .await
        .map(|summary| (StatusCode::ACCEPTED, Json(summary)))
        .map_err(job_admission_error_to_api)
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

#[derive(Clone, Copy, Debug)]
enum JobAdmissionErrorKind {
    Invalid,
    Conflict,
    Unavailable,
    Internal,
}

#[derive(Debug)]
struct JobAdmissionError {
    kind: JobAdmissionErrorKind,
    message: String,
}

fn job_admission_error_from_api(error: CanonicalApiError) -> JobAdmissionError {
    let (status, message) = error.into_parts();
    let kind = match status {
        StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND => JobAdmissionErrorKind::Invalid,
        StatusCode::CONFLICT => JobAdmissionErrorKind::Conflict,
        StatusCode::SERVICE_UNAVAILABLE => JobAdmissionErrorKind::Unavailable,
        _ => JobAdmissionErrorKind::Internal,
    };
    JobAdmissionError { kind, message }
}

fn job_admission_error_to_api(error: JobAdmissionError) -> CanonicalApiError {
    let status = match error.kind {
        JobAdmissionErrorKind::Invalid => StatusCode::BAD_REQUEST,
        JobAdmissionErrorKind::Conflict => StatusCode::CONFLICT,
        JobAdmissionErrorKind::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        JobAdmissionErrorKind::Internal => StatusCode::INTERNAL_SERVER_ERROR,
    };
    CanonicalApiError::new(status, error.message)
}

#[derive(Clone)]
struct JobAdmissionService {
    jobs: JobStore,
    auth: crate::auth_store::AuthStore,
}

impl JobAdmissionService {
    fn new(jobs: JobStore, auth: crate::auth_store::AuthStore) -> Self {
        Self { jobs, auth }
    }

    async fn admit(
        self,
        actor: String,
        resolved: ResolvedSubmission,
        deferred: bool,
        reserved_job_id: Option<String>,
    ) -> Result<JobSummary, JobAdmissionError> {
        let _admission_evidence = (
            &resolved.compatibility.compatibility_token,
            &resolved.digest,
        );
        let jobs = self.jobs.clone();
        let persisted_actor = actor.clone();
        let job = bounded_storage(move || {
            jobs.coordinator().submit_resolved(
                resolved.request,
                resolved.input_root,
                resolved.feature_root,
                resolved.additional_input_roots,
                resolved.additional_inputs,
                resolved.movie_annotations,
                persisted_actor,
                None,
                deferred,
                reserved_job_id,
            )
        })
        .await
        .map_err(|message| JobAdmissionError {
            kind: JobAdmissionErrorKind::Unavailable,
            message,
        })?
        .map_err(|message| JobAdmissionError {
            kind: JobAdmissionErrorKind::Invalid,
            message,
        })?;
        if let Err(message) = self.auth.audit(&actor, "job.submit", &job.id) {
            eprintln!("job submit audit failed after commit: {message}");
        }
        Ok(job)
    }
}

async fn resolve_submission(
    state: AppState,
    actor: &str,
    mut request: JobSubmission,
) -> Result<ResolvedSubmission, CanonicalApiError> {
    let policy = crate::jobs::store::DEFINITION_REGISTRY
        .submission_policy(&request.definition_id)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    if policy == crate::jobs::store::SubmissionPolicy::Movie {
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
                .get(actor, request.input_dataset.as_str(), &payload.project_id)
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
    if policy == crate::jobs::store::SubmissionPolicy::Training {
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
    if policy == crate::jobs::store::SubmissionPolicy::Collection {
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
    let conversion_upload = if policy == crate::jobs::store::SubmissionPolicy::Conversion {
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
                .completed_root(&payload.upload_id, actor)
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
        if policy == crate::jobs::store::SubmissionPolicy::Collection {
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
        } else if policy == crate::jobs::store::SubmissionPolicy::Registration {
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
        } else if policy == crate::jobs::store::SubmissionPolicy::Movie {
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
    let feature_root = if policy == crate::jobs::store::SubmissionPolicy::Conversion {
        root.clone()
    } else {
        state.resolve_features(&request.input_dataset)?
    };
    let movie_annotations = if policy == crate::jobs::store::SubmissionPolicy::Movie {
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
    let resolved_payload = crate::jobs::store::DEFINITION_REGISTRY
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
        actor,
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
) -> Result<JobSummary, JobAdmissionError> {
    let actor = identity.0;
    let resolved = resolve_submission(state.clone(), &actor, request)
        .await
        .map_err(job_admission_error_from_api)?;
    JobAdmissionService::new(state.jobs.clone(), state.auth.clone())
        .admit(actor, resolved, deferred, reserved_job_id)
        .await
}

pub(crate) async fn job_detail(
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

pub(crate) async fn job_progress(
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

pub(crate) async fn job_events(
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

pub(crate) async fn job_stdout(
    State(state): State<AppState>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
    Query(query): Query<newvolim_api_contracts::endpoints::JobLogQuery>,
) -> Result<Json<JobLogSlice>, CanonicalApiError> {
    let id = path.id;
    job_log(&state, &id, "stdout", query).map(Json)
}

pub(crate) async fn job_stderr(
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

pub(crate) async fn job_artifact(
    State(state): State<AppState>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobArtifactPath>,
) -> Result<BinaryRouteResponse<endpoints::JobsArtifact>, CanonicalApiError> {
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
    BinaryRouteResponse::<endpoints::JobsArtifact>::from_response(response)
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

pub(crate) async fn cancel_job(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<Json<JobSummary>, CanonicalApiError> {
    let id = path.id;
    let jobs = state.jobs.clone();
    let mutation_id = id.clone();
    let summary = persisted_job_mutation(&state, identity, id, "job.cancel", move || {
        jobs.coordinator().cancel(&mutation_id)
    })
    .await?;
    Ok(Json(summary))
}

pub(crate) async fn pause_job(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<Json<JobSummary>, CanonicalApiError> {
    let id = path.id;
    let jobs = state.jobs.clone();
    let mutation_id = id.clone();
    let summary = persisted_job_mutation(&state, identity, id, "job.pause", move || {
        jobs.coordinator().pause(&mutation_id)
    })
    .await?;
    Ok(Json(summary))
}

pub(crate) async fn resume_job(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<Json<JobSummary>, CanonicalApiError> {
    let id = path.id;
    let jobs = state.jobs.clone();
    let mutation_id = id.clone();
    let summary = persisted_job_mutation(&state, identity, id, "job.resume", move || {
        jobs.coordinator().resume(&mutation_id)
    })
    .await?;
    Ok(Json(summary))
}

pub(crate) async fn approve_job_review(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<Json<JobSummary>, CanonicalApiError> {
    let id = path.id;
    let jobs = state.jobs.clone();
    let mutation_id = id.clone();
    let summary = persisted_job_mutation(&state, identity, id, "job.review_approve", move || {
        jobs.coordinator().approve_review(&mutation_id)
    })
    .await?;
    Ok(Json(summary))
}

pub(crate) async fn reject_job_review(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<Json<JobSummary>, CanonicalApiError> {
    let id = path.id;
    let jobs = state.jobs.clone();
    let mutation_id = id.clone();
    let summary = persisted_job_mutation(&state, identity, id, "job.review_reject", move || {
        jobs.coordinator().reject_review(&mutation_id)
    })
    .await?;
    Ok(Json(summary))
}

pub(crate) async fn job_label_preview(
    State(state): State<AppState>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<Json<JobLabelPreviewSummary>, CanonicalApiError> {
    let id = path.id;
    let (staging, input_dataset) = state
        .jobs
        .coordinator()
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

pub(crate) async fn job_label_preview_tile(
    State(state): State<AppState>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPreviewTilePath>,
    Query(query): Query<LabelTileQuery>,
) -> Result<BinaryRouteResponse<endpoints::JobsPreviewTile>, CanonicalApiError> {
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
    BinaryRouteResponse::<endpoints::JobsPreviewTile>::from_parts(
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("image/png")),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
        png,
    )
}

pub(crate) async fn job_label_preview_plane_tile(
    State(state): State<AppState>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPreviewPlaneTilePath>,
    Query(query): Query<LabelTileQuery>,
) -> Result<BinaryRouteResponse<endpoints::JobsPreviewPlaneTile>, CanonicalApiError> {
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
    BinaryRouteResponse::<endpoints::JobsPreviewPlaneTile>::from_parts(
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("image/png")),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
        png,
    )
}

pub(crate) async fn retry_job_cleanup(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<Json<JobSummary>, CanonicalApiError> {
    let id = path.id;
    let jobs = state.jobs.clone();
    let mutation_id = id.clone();
    let summary = persisted_job_mutation(&state, identity, id, "job.retry_cleanup", move || {
        jobs.coordinator().retry_cleanup(&mutation_id)
    })
    .await?;
    Ok(Json(summary))
}

pub(crate) async fn retry_job(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<(StatusCode, Json<JobSummary>), CanonicalApiError> {
    let id = path.id;
    let (request, _, _legacy_additional_inputs) = state
        .jobs
        .coordinator()
        .retry_request(&id)
        .map_err(|message| CanonicalApiError::from((StatusCode::BAD_REQUEST, message)))?;
    // Compatibility-only V1 retry pins are intentionally ignored here.  Their dataset IDs remain
    // in the canonical payload, and the same definition evaluator used for new submissions
    // resolves fresh immutable pins and rejects changed/incompatible publications.
    let resolved = resolve_submission(state.clone(), &identity.0, request)
        .await
        .map_err(CanonicalApiError::from)?;
    let jobs = state.jobs.clone();
    let submitter = identity.0.clone();
    let retry_id = id.clone();
    let job = bounded_storage(move || {
        jobs.coordinator().submit(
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

pub(crate) async fn clear_job(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<StatusCode, CanonicalApiError> {
    let id = path.id;
    let coordinator = state.jobs.coordinator();
    let auth = state.auth.clone();
    let owner = identity.0;
    let clear_id = id.clone();
    let completion = bounded_storage(move || {
        coordinator.clear_one(&clear_id, |transaction, details| {
            let detail = details
                .first()
                .ok_or_else(|| "clear transaction has no job".to_owned())?;
            auth.record_job_tombstone(transaction, detail, &owner)
        })
    })
    .await
    .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?
    .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    state
        .jobs
        .coordinator()
        .finish_clear_in_background(completion);
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn clear_completed_jobs(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
) -> Result<Json<Vec<String>>, CanonicalApiError> {
    let coordinator = state.jobs.coordinator();
    let auth = state.auth.clone();
    let owner = identity.0;
    let completion = bounded_storage(move || {
        coordinator.clear_completed(|transaction, planned| {
            auth.record_job_tombstones(transaction, planned, &owner)
        })
    })
    .await
    .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?
    .map_err(|message: String| {
        CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message)
    })?;
    let cleared = completion
        .cleared
        .iter()
        .map(|detail| detail.summary.id.clone())
        .collect();
    state
        .jobs
        .coordinator()
        .finish_clear_in_background(completion);
    Ok(Json(cleared))
}
