use std::collections::BTreeMap;

use newvolim_protocol::{
    CompatibilityIssue, CompatibleJobDefinition, CompatibleJobDefinitions,
    CompatibleJobDefinitionsRequest, DatasetCompatibility, DatasetInputRef, DatasetKind,
    JobBatchMode, JobCompatibilityRequest, JobCompatibilityResult, JobDefinitionContractSummary,
    JobDefinitionId, JobDefinitionVersion, JobInputContract, JobInputSelection, JobOutputContract,
    JobOutputTarget, JobSubmission, ResolvedDatasetBindings,
};
use sha2::{Digest, Sha256};

use crate::jobs::admission::resolve_submission;
use crate::AppState;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CompatibilityErrorKind {
    Invalid,
    Conflict,
    Unavailable,
    Internal,
}

#[derive(Debug)]
pub(crate) struct CompatibilityError {
    pub(crate) kind: CompatibilityErrorKind,
    pub(crate) message: String,
}

impl CompatibilityError {
    fn invalid(message: impl Into<String>) -> Self {
        Self {
            kind: CompatibilityErrorKind::Invalid,
            message: message.into(),
        }
    }

    fn conflict(message: impl Into<String>) -> Self {
        Self {
            kind: CompatibilityErrorKind::Conflict,
            message: message.into(),
        }
    }
}

/// Resolve floating dataset inputs to immutable publication versions before drafts or batches
/// cross a persistence boundary.
pub(crate) fn pin_current_dataset_versions(
    state: &AppState,
    inputs: &mut JobInputSelection,
) -> Result<(), CompatibilityError> {
    let JobInputSelection::Datasets { datasets } = inputs else {
        return Ok(());
    };
    for input in datasets.iter_mut() {
        input.dataset_id = state
            .resolve_dataset_record(&input.dataset_id)
            .map_err(|error| CompatibilityError::invalid(error.into_message()))?
            .0;
    }
    let versions = state
        .sessions
        .dataset_versions
        .versions_for(datasets.iter().map(|input| input.dataset_id.0.as_str()))
        .map_err(|message| CompatibilityError {
            kind: CompatibilityErrorKind::Internal,
            message,
        })?;
    for input in datasets {
        if input.expected_version.is_none() {
            input.expected_version = Some(versions[&input.dataset_id.0]);
        }
    }
    Ok(())
}

pub(crate) fn job_contracts(
    definition_id: &str,
) -> Result<(JobInputContract, JobOutputContract, JobBatchMode), CompatibilityError> {
    crate::jobs::store::DEFINITION_REGISTRY
        .contracts(definition_id)
        .map_err(CompatibilityError::invalid)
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

pub(crate) fn compatibility_for(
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
) -> Result<JobSubmission, CompatibilityError> {
    let definition = state
        .jobs
        .definitions()
        .into_iter()
        .find(|definition| definition.id == request.definition_id.0)
        .ok_or_else(|| CompatibilityError::invalid("unknown job definition"))?;
    if definition.version != request.definition_version.0 {
        return Err(CompatibilityError::conflict(
            "job definition version changed",
        ));
    }
    let policy = crate::jobs::store::DEFINITION_REGISTRY
        .submission_policy(&definition.id)
        .map_err(CompatibilityError::invalid)?;
    let (input_dataset, input_dataset_version) = match &request.inputs {
        JobInputSelection::Datasets { datasets } => {
            let primary = datasets
                .iter()
                .min_by_key(|dataset| dataset.ordinal)
                .ok_or_else(|| CompatibilityError::invalid("a dataset input is required"))?;
            (primary.dataset_id.clone(), primary.expected_version)
        }
        JobInputSelection::Uploads { uploads } => {
            let primary = uploads
                .iter()
                .min_by_key(|upload| upload.ordinal)
                .ok_or_else(|| CompatibilityError::invalid("an upload input is required"))?;
            (
                newvolim_protocol::DatasetId(format!("upload:{}", primary.upload_id.0)),
                None,
            )
        }
        JobInputSelection::None => {
            return Err(CompatibilityError::invalid("a job input is required"))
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

pub(crate) async fn resolve_compatibility(
    state: AppState,
    actor: &str,
    request: &JobCompatibilityRequest,
) -> Result<JobCompatibilityResult, CompatibilityError> {
    let basic = compatibility_for(&state, request);
    if !basic.compatible {
        return Ok(basic);
    }
    let policy = crate::jobs::store::DEFINITION_REGISTRY
        .submission_policy(&request.definition_id.0)
        .map_err(CompatibilityError::invalid)?;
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
        let actor_token = serde_json::to_vec(&(actor, &basic.compatibility_token))
            .expect("identity and compatibility digest are serializable");
        basic.compatibility_token = format!("sha256:{:x}", Sha256::digest(actor_token));
        return Ok(basic);
    }
    let submission = compatibility_submission(&state, request)?;
    resolve_submission(state, actor, submission)
        .await
        .map(|resolved| resolved.compatibility)
        .map_err(|error| {
            let (status, message) = error.into_parts();
            let kind = match status.as_u16() {
                400 | 404 => CompatibilityErrorKind::Invalid,
                409 => CompatibilityErrorKind::Conflict,
                503 => CompatibilityErrorKind::Unavailable,
                _ => CompatibilityErrorKind::Internal,
            };
            CompatibilityError { kind, message }
        })
}

pub(crate) fn compatible_job_definitions(
    state: &AppState,
    request: &CompatibleJobDefinitionsRequest,
) -> CompatibleJobDefinitions {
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
    CompatibleJobDefinitions { definitions }
}
