//! Background-job views.
use crate::api::{
    job_artifact_url, BuildCollectionJobPayload, CatalogSource, CellposeJobPayload,
    CollectionEmbeddingComputation, CollectionId, CollectionJobEmbedding, CollectionJobSource,
    DatasetId, DatasetInputRef, DatasetListEntry, EmbeddingId, InputRole, JobInputSelection,
    JobLaunchDraft, JobLifecycleState, JobOutputConflictPolicy, JobOutputTarget, JobSummary,
    LocatorCoordinateSpace, MeasureLabelsJobPayload, ModelTrainingScope, OrthogonalPlane,
    RegisterMergeJobPayload, RequestedJobResources, RequestedOutputPlacement,
    SamWholeImageJobPayload, SamWorkArea, StardistJobPayload, TrainSamDecoderJobPayload,
    UploadCreateRequest, UploadFileSpec, UploadSessionSummary,
};
use crate::app::http_client::{get_route, post_route, put_route_binary};
use crate::app::{
    api, capability, conversion_output_path, image_dataset_choices, job_kind_for_definition,
    js_error, spawn_local, unique_conversion_output_paths, update_workspace_url,
    valid_output_directory, ActiveLearningItem, CollectionSourceDraft, HashMap, HashSet, Session,
    UiCapability, UiCapabilityClass, ViewMode, WorkspacePage, WorkspaceRoute,
};
use crate::ui_capabilities::JobFormCapability;
use crate::ui_capabilities::{compiled_capabilities, job_form_available, job_form_for_key};
use leptos::prelude::*;
use newvolim_protocol::UploadInputRef;
use wasm_bindgen::prelude::*;

fn selected_job_output(
    root: RwSignal<String>,
    name: RwSignal<String>,
    replace: RwSignal<bool>,
) -> JobOutputTarget {
    let configured_root_id = root.get_untracked();
    if configured_root_id.is_empty() {
        JobOutputTarget::default()
    } else {
        JobOutputTarget::SeparateDataset {
            configured_root_id,
            relative_name: name.get_untracked(),
            conflict_policy: if replace.get_untracked() {
                JobOutputConflictPolicy::Replace
            } else {
                JobOutputConflictPolicy::Fail
            },
        }
    }
}

async fn upload_and_submit_conversion_v2(
    session: Session,
    origin: String,
    file: web_sys::File,
    output: JobOutputTarget,
    progress: RwSignal<String>,
    batch_index: usize,
    batch_total: usize,
) -> Result<newvolim_protocol::JobId, String> {
    let empty = newvolim_protocol::NoParameters {};
    let request = UploadCreateRequest {
        files: vec![UploadFileSpec {
            name: file.name(),
            size: file.size() as u64,
        }],
    };
    let create = api::route_target::<newvolim_api_contracts::endpoints::LegacyUploadsCreate>(
        &origin, &empty, &empty,
    )?;
    let upload: UploadSessionSummary = post_route(&create, &request)
        .await
        .map_err(|error| error.to_string())?;
    let total_bytes = (file.size() as u64).max(1);
    let mut offset = 0_u64;
    while offset < file.size() as u64 {
        let end = (offset + upload.chunk_size as u64).min(file.size() as u64);
        let blob = file
            .slice_with_f64_and_f64(offset as f64, end as f64)
            .map_err(js_error)?;
        let buffer = wasm_bindgen_futures::JsFuture::from(blob.array_buffer())
            .await
            .map_err(js_error)?;
        let target = api::route_target::<newvolim_api_contracts::endpoints::LegacyUploadsAppend>(
            &origin,
            &newvolim_api_contracts::endpoints::UploadChunkPath {
                id: upload.id.clone(),
                index: 0,
            },
            &newvolim_api_contracts::endpoints::UploadOffsetQuery { offset },
        )?;
        let _: UploadSessionSummary =
            put_route_binary(&target, js_sys::Uint8Array::new(&buffer).to_vec())
                .await
                .map_err(|error| error.to_string())?;
        offset = end;
        progress.set(format!(
            "Image {batch_index}/{batch_total}: uploading {} · {:.1}%",
            file.name(),
            100.0 * offset as f64 / total_bytes as f64
        ));
    }
    let complete = api::route_target::<newvolim_api_contracts::endpoints::LegacyUploadsComplete>(
        &origin,
        &newvolim_api_contracts::endpoints::UploadPath {
            id: upload.id.clone(),
        },
        &empty,
    )?;
    let _: UploadSessionSummary = post_route(&complete, &())
        .await
        .map_err(|error| error.to_string())?;

    let definition = session
        .job_store
        .definitions()
        .get_untracked()
        .into_iter()
        .find(|definition| definition.id == "image.convert-omezarr")
        .ok_or("OME-Zarr conversion job definition is unavailable")?;
    let payload = newvolim_protocol::ConvertOmeZarrJobPayload {
        upload_id: upload.id.clone(),
        input_file: file.name(),
        series: Vec::new(),
        chunk_zyx: [32, 64, 64],
        target_min_size: 256,
        compression: newvolim_protocol::ConversionCompression::Zstd,
        compression_level: 3,
        downsampling: newvolim_protocol::ConversionDownsampling::Average,
    };
    let output = match output {
        JobOutputTarget::SeparateDataset {
            configured_root_id,
            relative_name,
            conflict_policy,
        } => RequestedOutputPlacement::ConfiguredRoot {
            root_id: newvolim_protocol::OutputRootId(configured_root_id),
            relative_name_template: relative_name,
            conflict_policy,
        },
        _ => return Err("conversion requires a configured output dataset".into()),
    };
    progress.set(format!(
        "Image {batch_index}/{batch_total}: upload complete · submitting conversion…"
    ));
    let request = newvolim_protocol::JobBatchSubmission {
        definition_id: newvolim_protocol::JobDefinitionId(definition.id),
        definition_version: newvolim_protocol::JobDefinitionVersion(definition.version),
        launch_draft_id: None,
        launch_draft_revision: None,
        inputs: JobInputSelection::Uploads {
            uploads: vec![UploadInputRef {
                upload_id: newvolim_protocol::UploadId(upload.id),
                expected_version: 1,
                file_name: file.name(),
                ordinal: 0,
            }],
        },
        payload: serde_json::to_value(payload).map_err(|error| error.to_string())?,
        output,
        resources: RequestedJobResources {
            profile_id: definition.profile.profile_id,
            maximum_memory_per_node: Some(definition.profile.maximum_memory_per_node),
        },
    };
    let submit = api::route_target::<newvolim_api_contracts::endpoints::SubmitJobBatch>(
        &origin, &empty, &empty,
    )?;
    let submitted: newvolim_protocol::JobBatchSubmissionResult = post_route(&submit, &request)
        .await
        .map_err(|error| error.to_string())?;
    submitted
        .jobs
        .into_iter()
        .next()
        .map(|child| child.job_id)
        .ok_or_else(|| "conversion submission returned no child job".into())
}

fn short_id(value: &str) -> &str {
    value.get(..12).unwrap_or(value)
}

fn weighted_dice(values: &[newvolim_protocol::ModelEvaluationClass]) -> Option<f64> {
    let count = values.iter().map(|value| value.object_count).sum::<u64>();
    (count > 0).then(|| {
        values
            .iter()
            .map(|value| value.mean_dice * value.object_count as f64)
            .sum::<f64>()
            / count as f64
    })
}

/// Derive a stable review queue from durable work areas. Low proposal confidence and substantial
/// manual correction dominate; the smaller class-frequency term keeps rare named annotation types
/// from disappearing when users work through a long queue.
fn active_learning_items(areas: Vec<SamWorkArea>) -> Vec<ActiveLearningItem> {
    let mut class_counts = HashMap::<u32, u64>::new();
    for area in &areas {
        for result in &area.published_results {
            if let Some(class) = &result.annotation_class {
                *class_counts.entry(class.class_id).or_default() += 1;
            }
        }
    }
    let largest_class = class_counts.values().copied().max().unwrap_or(1) as f64;
    let mut queue = Vec::new();
    for area in areas {
        if let Some(preview) = &area.preview {
            let accepted = area
                .published_results
                .iter()
                .any(|result| result.prompt_revision == preview.prompt_revision);
            if !accepted {
                let uncertainty =
                    1.0 - f64::from(preview.selected_score.unwrap_or(0.5)).clamp(0.0, 1.0);
                queue.push(ActiveLearningItem {
                    area_id: area.id.clone(),
                    area_name: area.name.clone(),
                    class_name: area
                        .active_class_id
                        .and_then(|id| {
                            area.label_schema
                                .as_ref()?
                                .classes
                                .iter()
                                .find(|class| class.class_id == id)
                        })
                        .map(|class| class.name.clone())
                        .unwrap_or_else(|| "Unassigned".into()),
                    priority: 0.55 + uncertainty * 0.45,
                    reason: format!(
                        "unaccepted proposal · uncertainty {:.0}%",
                        uncertainty * 100.0
                    ),
                });
            }
        }
        let mut latest =
            HashMap::<(String, u64), newvolim_protocol::SamWorkAreaPublishedResult>::new();
        for result in area.published_results.iter().cloned() {
            latest.insert((result.result_name.clone(), result.label_id), result);
        }
        for result in latest.into_values() {
            let uncertainty = 1.0 - f64::from(result.selected_score.unwrap_or(0.5)).clamp(0.0, 1.0);
            let edits = result.added_pixels.saturating_add(result.removed_pixels) as f64;
            let correction = edits / (result.foreground_voxels as f64 + edits).max(1.0);
            let (class_name, balance) = result
                .annotation_class
                .as_ref()
                .map(|class| {
                    let count = class_counts.get(&class.class_id).copied().unwrap_or(0) as f64;
                    (class.name.clone(), 1.0 - count / largest_class)
                })
                .unwrap_or_else(|| ("Unassigned".into(), 1.0));
            queue.push(ActiveLearningItem {
                area_id: area.id.clone(),
                area_name: area.name.clone(),
                class_name,
                priority: uncertainty * 0.45 + correction.min(1.0) * 0.45 + balance * 0.10,
                reason: format!(
                    "uncertainty {:.0}% · corrected {:.0}%",
                    uncertainty * 100.0,
                    correction.min(1.0) * 100.0
                ),
            });
        }
    }
    queue.sort_by(|left, right| {
        right
            .priority
            .total_cmp(&left.priority)
            .then(left.area_name.cmp(&right.area_name))
            .then(left.area_id.cmp(&right.area_id))
    });
    queue.truncate(50);
    queue
}

fn refresh_registration_channels(
    origin: String,
    datasets: Vec<String>,
    choices: RwSignal<Vec<String>>,
    selected: RwSignal<String>,
    revision: RwSignal<u64>,
) {
    let request_revision = revision.get_untracked().wrapping_add(1);
    revision.set(request_revision);
    choices.set(Vec::new());
    selected.set(String::new());
    if datasets.is_empty() || datasets.iter().any(String::is_empty) {
        return;
    }
    spawn_local(async move {
        let mut common: Option<Vec<String>> = None;
        for dataset in datasets {
            let result = async {
                let target =
                    api::route_target::<newvolim_api_contracts::endpoints::LegacyDisplayChannels>(
                        &origin,
                        &newvolim_api_contracts::endpoints::DatasetPath {
                            dataset: dataset.clone(),
                        },
                        &newvolim_protocol::NoParameters {},
                    )?;
                get_route(&target).await
            }
            .await;
            let Ok(layers) = result else {
                return;
            };
            let names = layers
                .first()
                .map(|layer| {
                    layer
                        .channels
                        .iter()
                        .filter_map(|channel| channel.label.clone())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            common = Some(match common {
                None => names,
                Some(old) => old
                    .into_iter()
                    .filter(|name| names.contains(name))
                    .collect(),
            });
        }
        if revision.get_untracked() != request_revision {
            return;
        }
        let common = common.unwrap_or_default();
        selected.set(common.first().cloned().unwrap_or_default());
        choices.set(common);
    });
}

fn indexed_strings(values: Vec<String>) -> Vec<(usize, String)> {
    values.into_iter().enumerate().collect()
}

pub(in crate::app) fn job_dataset_inputs(
    definition_id: &str,
    dataset_ids: &[String],
) -> JobInputSelection {
    let datasets = dataset_ids
        .iter()
        .enumerate()
        .map(|(ordinal, dataset_id)| DatasetInputRef {
            dataset_id: DatasetId(dataset_id.clone()),
            // Zero asks the server to pin the current catalog revision. The returned draft carries
            // the authoritative version and submission revalidates it.
            expected_version: None,
            role: InputRole(
                if definition_id == "dataset.register-merge" {
                    if ordinal == 0 {
                        "fixed"
                    } else {
                        "moving"
                    }
                } else {
                    "source"
                }
                .to_owned(),
            ),
            ordinal: ordinal as u32,
        })
        .collect();
    JobInputSelection::Datasets { datasets }
}

pub(in crate::app) fn dataset_ids_from_inputs(inputs: &JobInputSelection) -> Vec<String> {
    let JobInputSelection::Datasets { datasets } = inputs else {
        return Vec::new();
    };
    let mut datasets = datasets.clone();
    datasets.sort_by_key(|input| input.ordinal);
    datasets
        .into_iter()
        .map(|input| input.dataset_id.0)
        .collect()
}

#[component]
pub(in crate::app) fn JobsPage() -> impl IntoView {
    let session = expect_context::<Session>();
    let initial_choices = image_dataset_choices(&session.catalog.get_untracked().entries);
    let current_dataset = session.dataset.get_untracked();
    let initial_dataset = current_dataset
        .filter(|current| {
            initial_choices
                .iter()
                .any(|choice| &choice.dataset_id == current)
        })
        .or_else(|| {
            initial_choices
                .first()
                .map(|choice| choice.dataset_id.clone())
        })
        .unwrap_or_default();
    let selected_dataset = RwSignal::new(initial_dataset.clone());
    let selected_inputs = RwSignal::new(if initial_dataset.is_empty() {
        Vec::new()
    } else {
        vec![initial_dataset.clone()]
    });
    let launch_draft = RwSignal::new(None::<JobLaunchDraft>);
    let launch_error = RwSignal::new(None::<String>);
    let launch_loading = RwSignal::new(false);
    if !initial_dataset.is_empty() {
        session.refresh_annotation_snapshots(initial_dataset.clone());
    }
    let sam_channel = RwSignal::new(0_u32);
    let sam_timepoint = RwSignal::new(0_u32);
    let sam_points = RwSignal::new(32_u32);
    let sam_batch = RwSignal::new(32_u32);
    let sam_window = RwSignal::new(1024_u32);
    let sam_overlap = RwSignal::new(128_u32);
    let sam_minimum_area = RwSignal::new(0_u32);
    let sam_z_start = RwSignal::new(String::new());
    let sam_z_end = RwSignal::new(String::new());
    let sam_review_before_publish = RwSignal::new(true);
    let bead_distance_cap = RwSignal::new(600.0_f64);
    let bead_stained = RwSignal::new(false);
    let measure_label = RwSignal::new(String::new());
    let measure_result = RwSignal::new(String::new());
    let measure_channel = RwSignal::new(0_u32);
    let measure_timepoint = RwSignal::new(0_u32);
    let measure_replace = RwSignal::new(false);
    let cellpose_result = RwSignal::new("cellpose".to_owned());
    let cellpose_channel = RwSignal::new(0_u32);
    let stardist_result = RwSignal::new("stardist".to_owned());
    let stardist_channel = RwSignal::new(0_u32);
    let output_root = RwSignal::new(String::new());
    let output_name = RwSignal::new(String::new());
    let output_replace = RwSignal::new(false);
    let training_snapshot = RwSignal::new(String::new());
    let training_parent = RwSignal::new(String::new());
    let training_model_id = RwSignal::new("sam-custom".to_owned());
    let training_display_name = RwSignal::new("SAM custom".to_owned());
    let training_epochs = RwSignal::new(5_u32);
    let training_learning_rate = RwSignal::new(1e-5_f64);
    let training_weight_decay = RwSignal::new(1e-4_f64);
    let deployment_alias = RwSignal::new("interactive-default".to_owned());
    let deployment_revision = RwSignal::new(String::new());
    let registration_moving = RwSignal::new(vec![String::new()]);
    let registration_channels = RwSignal::new(Vec::<String>::new());
    let registration_channel = RwSignal::new(String::new());
    let registration_channel_revision = RwSignal::new(0_u64);
    let registration_level = RwSignal::new(6_usize);
    let collection_id = RwSignal::new("cross-dataset-analysis".to_owned());
    let collection_name = RwSignal::new("Cross-dataset analysis".to_owned());
    let collection_sources = RwSignal::new(vec![CollectionSourceDraft {
        dataset: initial_dataset,
        table: String::new(),
        identity_domain: String::new(),
        radius_column: String::new(),
    }]);
    let collection_measurements = RwSignal::new(String::new());
    let collection_embedding_method = RwSignal::new("umap".to_owned());
    let collection_embedding_features = RwSignal::new(String::new());
    let collection_embedding_x = RwSignal::new("umap_x".to_owned());
    let collection_embedding_y = RwSignal::new("umap_y".to_owned());
    let collection_umap_neighbors = RwSignal::new(15_usize);
    let collection_umap_min_dist = RwSignal::new(0.1_f32);
    let collection_umap_pca_dimensions = RwSignal::new(50_usize);
    let collection_embedding_dimensions = RwSignal::new(2_usize);
    let collection_pca_components = RwSignal::new(10_usize);
    let conversion_files = StoredValue::new_local(Vec::<web_sys::File>::new());
    let conversion_file_names = RwSignal::new(Vec::<String>::new());
    let conversion_busy = RwSignal::new(false);
    let conversion_progress = RwSignal::new(String::new());
    let new_job_kind = session.job_store.form_kind();
    if let Some(launch_id) =
        WorkspaceRoute::parse(&window().location().search().unwrap_or_default()).launch
    {
        launch_loading.set(true);
        let origin = session.origin.get_untracked();
        spawn_local(async move {
            let result = async {
                let target =
                    api::route_target::<newvolim_api_contracts::endpoints::LegacyJobsDraftsGet>(
                        &origin,
                        &newvolim_api_contracts::endpoints::JobPath {
                            id: launch_id.clone(),
                        },
                        &newvolim_protocol::NoParameters {},
                    )?;
                get_route(&target).await
            }
            .await;
            match result {
                Ok(draft) => {
                    let dataset_ids = dataset_ids_from_inputs(&draft.inputs);
                    if let Some(kind) = job_kind_for_definition(&draft.definition_id.0) {
                        session.job_store.select_form(kind);
                    } else {
                        launch_error.set(Some(format!(
                            "Job definition {} has no form in this viewer.",
                            draft.definition_id.0
                        )));
                    }
                    selected_inputs.set(dataset_ids.clone());
                    if let Some(first) = dataset_ids.first() {
                        selected_dataset.set(first.clone());
                        session.refresh_annotation_snapshots(first.clone());
                    }
                    if draft.definition_id.0 == "dataset.register-merge" {
                        registration_moving.set(dataset_ids.iter().skip(1).cloned().collect());
                        refresh_registration_channels(
                            origin.clone(),
                            dataset_ids,
                            registration_channels,
                            registration_channel,
                            registration_channel_revision,
                        );
                    }
                    launch_draft.set(Some(draft));
                    launch_loading.set(false);
                }
                Err(message) => {
                    launch_error.set(Some(message.to_string()));
                    launch_loading.set(false);
                }
            }
        });
    }
    let selected_job_form = move || new_job_kind.get();
    Effect::new(move |_| {
        if matches!(
            selected_job_form(),
            Some(JobFormCapability::Convert | JobFormCapability::Beads)
        ) && output_root.get().is_empty()
        {
            if let Some(root) = session.job_store.output_roots().get().first() {
                output_root.set(root.id.clone());
            }
        }
    });
    view! {
        <div class="jobs-page">
            <div class="jobs-toolbar">
                <div>
                    <h1>"Jobs"</h1>
                    <Show when=move || session.readonly()>
                        <div class="hint readonly-note">"Read-only account: you can follow jobs but not run or change them."</div>
                    </Show>
                </div>
                <span class="spacer"></span>
                <label class="new-job-picker"><span>"New job"</span>
                    <select prop:value=move || new_job_kind.get().map(JobFormCapability::key).unwrap_or_default() on:change=move |ev| {
                        let kind = event_target_value(&ev);
                        if let Some(form) = job_form_for_key(&kind) {
                            session.job_store.select_form(form);
                        } else {
                            session.job_store.close_form();
                        }
                        if !kind.is_empty() {
                            session.job_store.clear_selection();
                        }
                        if kind == "beads" {
                            if output_root.get_untracked().is_empty() {
                                if let Some(root) = session.job_store.output_roots().get_untracked().first() {
                                    output_root.set(root.id.clone());
                                }
                            }
                            output_name.set("bead-analysis.ome.zarr".into());
                        }
                        if kind == "register" {
                            if output_root.get_untracked().is_empty() {
                                if let Some(root) = session.job_store.output_roots().get_untracked().first() {
                                    output_root.set(root.id.clone());
                                }
                            }
                            if output_name.get_untracked().is_empty() {
                                output_name.set("merged_registered.ome.zarr".into());
                            }
                        }
                        if kind == "collection" {
                            if output_root.get_untracked().is_empty() {
                                if let Some(root) = session.job_store.output_roots().get_untracked().first() {
                                    output_root.set(root.id.clone());
                                }
                            }
                            output_name.set(format!("{}.rozt-analysis", collection_id.get_untracked()));
                        }
                        if kind == "convert" {
                            if output_root.get_untracked().is_empty() {
                                if let Some(root) = session.job_store.output_roots().get_untracked().first() {
                                    output_root.set(root.id.clone());
                                }
                            }
                            output_name.set(String::new());
                        }
                    }>
                        <option value="">"Choose task…"</option>
                        {compiled_capabilities(UiCapabilityClass::JobForm)
                            .filter_map(|entry| match entry.capability {
                                UiCapability::JobForm(form) if !matches!(form, JobFormCapability::Models | JobFormCapability::Review) => Some((entry, form)),
                                _ => None,
                            })
                            .map(|(entry, form)| view! {
                                <option value=form.key() disabled=move || {
                                    let definitions = session.job_store.definitions().get();
                                    !entry.job_definitions.iter().any(|required| definitions.iter().any(|definition| definition.id == *required))
                                }>{entry.label}</option>
                            })
                            .collect_view()}
                    </select>
                </label>
                <Show when=move || capability(UiCapability::JobForm(JobFormCapability::Models)).compiled()>
                    <button class="plain-button" on:click=move |_| { session.job_store.select_form(JobFormCapability::Models); session.job_store.clear_selection(); }>{capability(UiCapability::JobForm(JobFormCapability::Models)).label}</button>
                    <button class="plain-button" on:click=move |_| { session.job_store.select_form(JobFormCapability::Review); session.job_store.clear_selection(); }>{capability(UiCapability::JobForm(JobFormCapability::Review)).label}</button>
                </Show>
                <button class="plain-button" on:click=move |_| session.refresh_jobs()>"Refresh"</button>
                <Show when=move || session.job_store.jobs().get().iter().any(|job| job.capabilities.can_clear)>
                    <button class="plain-button danger"
                        title="Remove completed job records and logs; published outputs remain"
                        on:click=move |_| session.clear_completed_jobs()>"Clear completed"</button>
                </Show>
            </div>
            <div class="jobs-layout">
                <div class="job-list">
                    <Show when=move || session.job_store.pending_submission().get().is_some()>
                        {move || session.job_store.pending_submission().get().map(|pending| view! {
                            <div class="job-row job-row-pending" aria-live="polite">
                                <span class="job-main">
                                    <strong>{pending.display_name}</strong>
                                    <span class="job-meta">{format!("{} image{}", pending.count, if pending.count == 1 { "" } else { "s" })}</span>
                                    <span class="job-message">{pending.message}</span>
                                </span>
                                <span class="job-state starting">{if pending.expected_job_ids.is_empty() { "submitting" } else { "accepted" }}</span>
                                <progress max="100"></progress>
                            </div>
                        })}
                    </Show>
                    <Show when=move || session.job_store.jobs().get().is_empty() && session.job_store.pending_submission().get().is_none()>
                        <div class="jobs-empty">"No jobs yet."</div>
                    </Show>
                    <For each=move || session.job_store.jobs().get() key=|job| (
                        job.id.clone(),
                        job_state_name(job.state),
                        job.progress.completed,
                        job.progress.total,
                        job.progress.message.clone(),
                    ) children=move |job| {
                            // `For` preserves a child whose key is unchanged. Never capture the
                            // summary supplied when that child was first created: lifecycle and
                            // progress updates deliberately retain the same job ID. Resolve the
                            // row from the canonical jobs signal instead, so the list and detail
                            // pane cannot display different revisions of one job.
                            let id = job.id.clone();
                            let row_job = Memo::new(move |_| {
                                session.job_store.jobs().get().into_iter().find(|job| job.id == id)
                            });
                            let active_id = job.id.clone();
                            let select_id = job.id.clone();
                            view! {
                                <button class="job-row" class:active=move || session.job_store.selected().get().as_ref().is_some_and(|detail| detail.summary.id == active_id) on:click={
                                    move |_| {
                                        session.job_store.close_form();
                                        session.select_job(select_id.clone());
                                    }
                                }>
                                    <span class="job-main">
                                        <strong>{move || row_job.get().map(|job| job.display_name).unwrap_or_default()}</strong>
                                        <span class="job-meta">{move || row_job.get().map(|job| format!("{} · {} · {} · {} → {}", job.definition_id, job.backend, job.submitter,
                                            job.input_dataset, job_output_name(&job.output))).unwrap_or_default()}</span>
                                        <span class="job-message">{move || row_job.get().map(|job| job.progress.message).unwrap_or_default()}</span>
                                        <span class="job-meta">{move || row_job.get().map(|job| format!("{}{}", job_timing_summary(&job),
                                            job.last_heartbeat_at_ms.map(|at| format!(" · heartbeat {}", format_job_timestamp(at))).unwrap_or_default())).unwrap_or_default()}</span>
                                    </span>
                                    <span class=move || row_job.get().map(|job| format!("job-state {}", job_state_name(job.state))).unwrap_or_else(|| "job-state".into())>
                                        {move || row_job.get().map(|job| job_state_name(job.state)).unwrap_or_default()}
                                    </span>
                                    <progress max="100" value=move || row_job.get().map(|job| {
                                        if job.progress.total == 0 { 0 } else { (100 * job.progress.completed / job.progress.total).min(100) }
                                    }).unwrap_or_default().to_string()></progress>
                                </button>
                            }
                    }/>
                </div>
                <div class="job-detail">
                    <Show when=move || launch_loading.get()>
                        <div class="job-new-detail"><p class="hint">"Loading selected images…"</p></div>
                    </Show>
                    <Show when=move || launch_error.get().is_some()>
                        <div class="error">{move || launch_error.get().unwrap_or_default()}</div>
                    </Show>
                    <Show when=move || session.error.get().is_some()>
                        <div class="error job-submission-error" role="alert">
                            {move || session.error.get().unwrap_or_default()}
                        </div>
                    </Show>
                    <Show when=move || new_job_kind.get().is_some_and(|form| {
                        job_form_available(form, session.job_store.definitions().get().iter().map(|definition| definition.id.as_str()))
                    })>
                        <div class="job-new-detail">
                    <Show when=move || matches!(selected_job_form(), Some(JobFormCapability::Sam | JobFormCapability::Cellpose | JobFormCapability::Stardist | JobFormCapability::Measure | JobFormCapability::Train | JobFormCapability::Register | JobFormCapability::Collection | JobFormCapability::Beads))>
                        <fieldset class="job-form-section">
                            <legend>"Input"</legend>
                            <p>"Choose the image this job reads. Registration uses this as the fixed reference round."</p>
                            <label class="job-wide-field">{move || if matches!(selected_job_form(), Some(JobFormCapability::Beads | JobFormCapability::Measure)) { "Add image" } else { "Dataset" }}
                                <select on:change=move |ev| {
                                    let dataset = event_target_value(&ev);
                                    selected_dataset.set(dataset.clone());
                                    if matches!(new_job_kind.get_untracked(), Some(JobFormCapability::Beads | JobFormCapability::Measure)) && !dataset.is_empty() {
                                        selected_inputs.update(|inputs| if !inputs.contains(&dataset) { inputs.push(dataset.clone()); });
                                    }
                                    if new_job_kind.get_untracked() == Some(JobFormCapability::Collection) {
                                        collection_sources.update(|sources| {
                                            if let Some(first) = sources.first_mut() { first.dataset = dataset.clone(); }
                                        });
                                    }
                                    if !dataset.is_empty() { session.refresh_annotation_snapshots(dataset.clone()); }
                                    if new_job_kind.get_untracked() == Some(JobFormCapability::Register) {
                                        let mut datasets = vec![dataset];
                                        datasets.extend(registration_moving.get_untracked());
                                        refresh_registration_channels(session.origin.get_untracked(), datasets,
                                            registration_channels, registration_channel, registration_channel_revision);
                                    }
                                }>
                                    <option value="" prop:selected=move || selected_dataset.get().is_empty()>"Select dataset…"</option>
                                    <For each=move || image_dataset_choices(&session.catalog.get().entries) key=|choice| choice.dataset_id.clone() children=move |choice| {
                                        let selected_name = choice.dataset_id.clone();
                                        view! { <option value=choice.dataset_id prop:selected=move || selected_dataset.get() == selected_name>{choice.label}</option> }
                                    }/>
                                </select>
                            </label>
                            <Show when=move || matches!(selected_job_form(), Some(JobFormCapability::Beads | JobFormCapability::Measure))>
                                <div class="job-input-list">
                                    <For each=move || selected_inputs.get() key=|dataset| dataset.clone() children=move |dataset| {
                                        let dataset_id = StoredValue::new(dataset.clone());
                                        view! {
                                            <span class="job-input-chip">
                                                {move || image_dataset_choices(&session.catalog.get().entries).into_iter()
                                                    .find(|choice| choice.dataset_id == dataset_id.get_value())
                                                    .map(|choice| choice.label).unwrap_or_else(|| dataset_id.get_value())}
                                                <button type="button" title="Remove input" on:click=move |_| {
                                                    let id = dataset_id.get_value();
                                                    selected_inputs.update(|inputs| inputs.retain(|dataset| dataset != &id));
                                                    if selected_dataset.get_untracked() == id {
                                                        selected_dataset.set(selected_inputs.get_untracked().first().cloned().unwrap_or_default());
                                                    }
                                                }>"×"</button>
                                            </span>
                                        }
                                    }/>
                                </div>
                                <p class="hint">{move || {
                                    let count = selected_inputs.get().len();
                                    format!("{count} independent job{} will be submitted as one batch.", if count == 1 { "" } else { "s" })
                                }}</p>
                            </Show>
                        </fieldset>
                    </Show>
                    <Show when=move || !session.job_store.output_roots().get().is_empty()
                        && matches!(selected_job_form(), Some(JobFormCapability::Sam | JobFormCapability::Cellpose | JobFormCapability::Stardist | JobFormCapability::Register | JobFormCapability::Collection | JobFormCapability::Convert))>
                        <fieldset class="job-form-section">
                            <legend>"Output"</legend>
                            <p>{move || match selected_job_form() { Some(JobFormCapability::Register) => "A merged image is always written as a new dataset.", Some(JobFormCapability::Collection) => "The analysis is published as a separate portable collection.", Some(JobFormCapability::Convert) => "The converted image is atomically published as a new OME-Zarr dataset.", _ => "Store the result with the input image, or create a separate dataset copy." }}</p>
                        <div class="job-output-target">
                            <label>"Output"
                                <select prop:value=move || output_root.get() on:change=move |ev| output_root.set(event_target_value(&ev))>
                                    <option value="" disabled=move || matches!(selected_job_form(), Some(JobFormCapability::Register | JobFormCapability::Collection | JobFormCapability::Convert))>{move || if matches!(selected_job_form(), Some(JobFormCapability::Register | JobFormCapability::Collection | JobFormCapability::Convert)) { "Select output location…" } else { "Input dataset" }}</option>
                                    <For each=move || session.job_store.output_roots().get() key=|root| root.id.clone() children=move |root| view! {
                                        <option value=root.id.clone()>{root.display_name}</option>
                                    }/>
                                </select>
                            </label>
                            <Show when=move || !output_root.get().is_empty()>
                                <label>{move || match selected_job_form() { Some(JobFormCapability::Collection) => "Collection directory", Some(JobFormCapability::Convert) => "Directory beneath output", _ => "Dataset name" }}
                                    <input placeholder=move || match selected_job_form() { Some(JobFormCapability::Collection) => "analysis.rozt-analysis", Some(JobFormCapability::Convert) => "optional, e.g. incoming/nedal", _ => "result.ome.zarr" } prop:value=move || output_name.get()
                                        on:input=move |ev| output_name.set(event_target_value(&ev))/>
                                </label>
                                <label><input type="checkbox" prop:checked=move || output_replace.get()
                                    on:change=move |ev| output_replace.set(event_target_checked(&ev))/>" Replace existing dataset"</label>
                            </Show>
                        </div>
                        </fieldset>
                    </Show>
                    <Show when=move || session.job_store.definitions().get().iter().any(|definition| definition.id == "image.convert-omezarr")>
                        <div class="job-submit-panel selected" class:hidden=move || selected_job_form() != Some(JobFormCapability::Convert)><h2>"Upload and convert image"</h2>
                            <p class="job-form-intro">"Select one or more microscopy images. Each image is uploaded and queued as a separate OME-Zarr conversion job."</p>
                            <fieldset class="job-form-section">
                                <legend>"Source files"</legend>
                                <input class="job-file-input" type="file" multiple
                                    on:change=move |ev| {
                                        let files = ev.target().and_then(|target| target.dyn_into::<web_sys::HtmlInputElement>().ok())
                                            .and_then(|input| input.files())
                                            .map(|list| (0..list.length()).filter_map(|index| list.item(index)).collect::<Vec<_>>())
                                            .unwrap_or_default();
                                        let names = files.iter().map(web_sys::File::name).collect::<Vec<_>>();
                                        conversion_files.set_value(files);
                                        conversion_file_names.set(names);
                                        conversion_progress.set(String::new());
                                    }/>
                                <div class="job-upload-files">{move || {
                                    let directory = output_name.get();
                                    conversion_file_names.get().into_iter().map(|name| {
                                        let destination = conversion_output_path(&directory, &name);
                                        view! { <span>{format!("{name} → {destination}")}</span> }
                                    }).collect_view()
                                }}</div>
                            </fieldset>
                            <button class="accent-button" disabled=move || session.readonly() || conversion_busy.get()
                                || conversion_file_names.get().is_empty() || output_root.get().is_empty()
                                || !valid_output_directory(&output_name.get())
                                || !unique_conversion_output_paths(&conversion_file_names.get(), &output_name.get())
                                on:click=move |_| {
                                    let files = conversion_files.get_value();
                                    let root = output_root.get_untracked();
                                    let directory = output_name.get_untracked();
                                    let replace = output_replace.get_untracked();
                                    let origin = session.origin.get_untracked();
                                    conversion_busy.set(true);
                                    conversion_progress.set("Starting upload…".into());
                                    spawn_local(async move {
                                        let total = files.len();
                                        let mut queued = Vec::new();
                                        let mut errors = Vec::new();
                                        for (index, file) in files.into_iter().enumerate() {
                                            let source_name = file.name();
                                            let output = JobOutputTarget::SeparateDataset {
                                                configured_root_id: root.clone(),
                                                relative_name: conversion_output_path(&directory, &source_name),
                                                conflict_policy: if replace { JobOutputConflictPolicy::Replace } else { JobOutputConflictPolicy::Fail },
                                            };
                                            match upload_and_submit_conversion_v2(session, origin.clone(), file, output, conversion_progress, index + 1, total).await {
                                                Ok(job) => queued.push(job),
                                                Err(message) => errors.push(format!("{source_name}: {message}")),
                                            }
                                        }
                                        conversion_busy.set(false);
                                        session.refresh_jobs();
                                        if errors.is_empty() {
                                            conversion_progress.set(format!("Queued {} conversion job{}", queued.len(), if queued.len() == 1 { "" } else { "s" }));
                                            session.job_store.close_form();
                                        } else {
                                            let message = format!("Queued {} of {} conversions. {}", queued.len(), total, errors.join(" · "));
                                            conversion_progress.set(message.clone());
                                            session.fail(message.to_string());
                                        }
                                        if let Some(job) = queued.last() {
                                            if errors.is_empty() {
                                            session.select_job(job.0.clone());
                                            }
                                        }
                                    });
                                }>{move || if conversion_busy.get() { "Uploading…" } else { "Upload and queue conversions" }}</button>
                            <Show when=move || !unique_conversion_output_paths(&conversion_file_names.get(), &output_name.get())>
                                <div class="error">"Two selected files would produce the same OME-Zarr path. Rename one source file before uploading."</div>
                            </Show>
                            <Show when=move || !conversion_progress.get().is_empty()><div class="job-upload-progress">{move || conversion_progress.get()}</div></Show>
                        </div>
                    </Show>
                    <Show when=move || session.job_store.definitions().get().iter().any(|definition| definition.id == "analysis.build-collection")>
                        <div class="job-submit-panel selected" class:hidden=move || selected_job_form() != Some(JobFormCapability::Collection)><h2>"Build cross-dataset analysis"</h2>
                            <p class="job-form-intro">"Materialize compatible object tables from several images into one analysis collection. Compute PCA or UMAP from shared numeric features, or import existing coordinates."</p>
                            <fieldset class="job-form-section">
                                <legend>"Collection"</legend>
                                <div class="job-submit-grid">
                                    <label>"Stable ID"<input prop:value=move || collection_id.get() on:input=move |ev| collection_id.set(event_target_value(&ev))/></label>
                                    <label>"Display name"<input prop:value=move || collection_name.get() on:input=move |ev| collection_name.set(event_target_value(&ev))/></label>
                                </div>
                            </fieldset>
                            <fieldset class="job-form-section">
                                <legend>"Source object tables"</legend>
                                <p>"Add each dataset and native object table participating in the analysis. Identity domains distinguish equal numeric IDs belonging to different segmentations."</p>
                                <div class="job-round-list">
                                    <For each=move || { collection_sources.get().into_iter().enumerate().collect::<Vec<_>>() }
                                        key=|(index, _): &(usize, CollectionSourceDraft)| *index children=move |(index, source)| {
                                        view! { <div class="job-round-row collection-source-row">
                                            <label>"Dataset"<select on:change=move |ev| collection_sources.update(|sources| if let Some(source) = sources.get_mut(index) { source.dataset = event_target_value(&ev); })>
                                                <option value="">"Select dataset…"</option>
                                                <For each=move || image_dataset_choices(&session.catalog.get().entries) key=|choice| choice.dataset_id.clone() children={ let chosen=source.dataset.clone(); move |choice| { let selected=choice.dataset_id==chosen; view!{<option value=choice.dataset_id prop:selected=selected>{choice.label}</option>} } }/>
                                            </select></label>
                                            <label>"Object table"<input placeholder="cells" prop:value=source.table.clone() on:input=move |ev| collection_sources.update(|sources| if let Some(source) = sources.get_mut(index) { source.table = event_target_value(&ev); })/></label>
                                            <label>"Identity domain"<input placeholder="labels/cells" prop:value=source.identity_domain.clone() on:input=move |ev| collection_sources.update(|sources| if let Some(source) = sources.get_mut(index) { source.identity_domain = event_target_value(&ev); })/></label>
                                            <label>"Radius column"<input placeholder="optional, e.g. radius" prop:value=source.radius_column.clone() on:input=move |ev| collection_sources.update(|sources| if let Some(source) = sources.get_mut(index) { source.radius_column = event_target_value(&ev); })/></label>
                                            <button class="plain-button" disabled=move || collection_sources.get().len() == 1 on:click=move |_| collection_sources.update(|sources| { if index < sources.len() { sources.remove(index); } })>"Remove"</button>
                                        </div> }
                                    }/>
                                    <button class="plain-button" on:click=move |_| collection_sources.update(|sources| sources.push(CollectionSourceDraft { dataset: String::new(), table: String::new(), identity_domain: String::new(), radius_column: String::new() }))>"Add source"</button>
                                </div>
                            </fieldset>
                            <fieldset class="job-form-section">
                                <legend>"Embedding and measurements"</legend>
                                <p>"Computed embeddings use one shared z-score normalization across every source. UMAP first reduces wide feature sets with PCA, then builds approximate nearest neighbours."</p>
                                <div class="job-submit-grid">
                                    <label>"Method"<select on:change=move |ev| {
                                        let method = event_target_value(&ev);
                                        collection_embedding_method.set(method.clone());
                                        match method.as_str() {
                                            "pca" => { collection_embedding_x.set("pca_1".into()); collection_embedding_y.set("pca_2".into()); }
                                            "umap" => { collection_embedding_x.set("umap_x".into()); collection_embedding_y.set("umap_y".into()); }
                                            _ => {}
                                        }
                                    }>
                                        <option value="umap">"Compute UMAP"</option>
                                        <option value="pca">"Compute PCA"</option>
                                        <option value="existing">"Use existing columns"</option>
                                    </select></label>
                                    <Show when=move || collection_embedding_method.get() != "existing">
                                        <label class="job-wide-field">"Feature columns"<input placeholder="area, mean_dapi, eccentricity" prop:value=move || collection_embedding_features.get()
                                            on:input=move |ev| collection_embedding_features.set(event_target_value(&ev))/></label>
                                    </Show>
                                    <Show when=move || collection_embedding_method.get() == "existing">
                                        <label>"Embedding X column"<input prop:value=move || collection_embedding_x.get() on:input=move |ev| collection_embedding_x.set(event_target_value(&ev))/></label>
                                        <label>"Embedding Y column"<input prop:value=move || collection_embedding_y.get() on:input=move |ev| collection_embedding_y.set(event_target_value(&ev))/></label>
                                    </Show>
                                    <Show when=move || collection_embedding_method.get() == "pca">
                                        <label>"Stored PCA components"<input type="number" min="2" max="64" prop:value=move || collection_pca_components.get().to_string()
                                            on:input=move |ev| { if let Ok(value) = event_target_value(&ev).parse::<usize>() { collection_pca_components.set(value.clamp(2,64)); } } /></label>
                                    </Show>
                                    <Show when=move || collection_embedding_method.get() == "umap">
                                        <label>"UMAP dimensions"<select on:change=move |ev| collection_embedding_dimensions.set(event_target_value(&ev).parse().unwrap_or(2))>
                                            <option value="2" prop:selected=move || collection_embedding_dimensions.get()==2>"2D"</option>
                                            <option value="3" prop:selected=move || collection_embedding_dimensions.get()==3>"3D"</option>
                                        </select></label>
                                        <label>"Neighbours"<input type="number" min="2" prop:value=move || collection_umap_neighbors.get().to_string()
                                            on:input=move |ev| if let Ok(value) = event_target_value(&ev).parse() { collection_umap_neighbors.set(value); }/></label>
                                        <label>"Minimum distance"<input type="number" min="0" step="0.01" prop:value=move || collection_umap_min_dist.get().to_string()
                                            on:input=move |ev| if let Ok(value) = event_target_value(&ev).parse() { collection_umap_min_dist.set(value); }/></label>
                                        <label>"PCA preprocessing dimensions"<input type="number" min="2" prop:value=move || collection_umap_pca_dimensions.get().to_string()
                                            on:input=move |ev| if let Ok(value) = event_target_value(&ev).parse() { collection_umap_pca_dimensions.set(value); }/></label>
                                    </Show>
                                    <label class="job-wide-field">"Measurement columns"<input placeholder="area, mean_dapi, eccentricity" prop:value=move || collection_measurements.get() on:input=move |ev| collection_measurements.set(event_target_value(&ev))/></label>
                                </div>
                            </fieldset>
                            <button class="accent-button" disabled=move || session.readonly()
                                || collection_id.get().trim().is_empty() || collection_name.get().trim().is_empty()
                                || output_root.get().is_empty() || !output_name.get().ends_with(".rozt-analysis")
                                || collection_embedding_x.get().trim().is_empty() || collection_embedding_y.get().trim().is_empty()
                                || (collection_embedding_method.get() != "existing" && collection_embedding_features.get().trim().is_empty())
                                || (collection_embedding_method.get() == "pca" && collection_embedding_features.get().split(',').filter(|value| !value.trim().is_empty()).count() < collection_pca_components.get())
                                || (collection_embedding_method.get() == "umap" && collection_embedding_features.get().split(',').filter(|value| !value.trim().is_empty()).count() < collection_embedding_dimensions.get())
                                || collection_sources.get().is_empty() || collection_sources.get().iter().any(|source| source.dataset.is_empty() || source.table.trim().is_empty() || source.identity_domain.trim().is_empty())
                                on:click=move |_| {
                                    let drafts = collection_sources.get_untracked();
                                    let Some(first_dataset) = drafts.first().map(|source| source.dataset.clone()) else { return; };
                                    let sources = drafts.into_iter().map(|source| CollectionJobSource {
                                        dataset_id: DatasetId(source.dataset), table_id: newvolim_protocol::ObjectTableId(source.table),
                                        identity_domain: newvolim_protocol::IdentityDomain(source.identity_domain), identity_column: "label_id".into(),
                                        x_column: "centroid_x".into(), y_column: "centroid_y".into(), z_column: "centroid_z".into(),
                                        timepoint_column: None, bounds_columns: None,
                                        radius_column: (!source.radius_column.trim().is_empty()).then(|| source.radius_column.trim().to_owned()),
                                        fallback_radius: 4.0,
                                        locator_space: LocatorCoordinateSpace::Voxel, resolved_revision: None,
                                        resolved_authority: None,
                                        resolved_image_metadata_revision: None,
                                        resolved_image_metadata: Default::default(),
                                    }).collect();
                                    let measurements = collection_measurements.get_untracked().split(',').map(str::trim).filter(|value| !value.is_empty()).map(str::to_owned).collect();
                                    let feature_columns = collection_embedding_features.get_untracked().split(',').map(str::trim).filter(|value| !value.is_empty()).map(str::to_owned).collect();
                                    let method = collection_embedding_method.get_untracked();
                                    let computation = match method.as_str() {
                                        "pca" => CollectionEmbeddingComputation::Pca { feature_columns },
                                        "umap" => CollectionEmbeddingComputation::Umap { feature_columns,
                                            n_neighbors: collection_umap_neighbors.get_untracked(), min_dist: collection_umap_min_dist.get_untracked(),
                                            spread: 1.0, epochs: None, pca_dimensions: collection_umap_pca_dimensions.get_untracked(), initialization_seed: 42 },
                                        _ => CollectionEmbeddingComputation::ExistingColumns,
                                    };
                                    let imported = matches!(&computation, CollectionEmbeddingComputation::ExistingColumns);
                                    let coordinate_names = match method.as_str() {
                                        "pca" => (1..=collection_pca_components.get_untracked()).map(|index| format!("pca_{index}")).collect::<Vec<_>>(),
                                        "umap" => (1..=collection_embedding_dimensions.get_untracked()).map(|index| format!("umap_{index}")).collect::<Vec<_>>(),
                                        _ => vec![collection_embedding_x.get_untracked(), collection_embedding_y.get_untracked()],
                                    };
                                    session.build_collection_job(first_dataset, BuildCollectionJobPayload {
                                        collection_id: CollectionId(collection_id.get_untracked()), display_name: collection_name.get_untracked(), sources,
                                        measurement_columns: measurements,
                                        embedding: CollectionJobEmbedding { id: EmbeddingId(method.clone()), display_name: method.to_uppercase(),
                                            x_column: coordinate_names[0].clone(), y_column: coordinate_names[1].clone(), z_column: coordinate_names.get(2).cloned(),
                                            additional_columns: coordinate_names.into_iter().skip(3).collect(),
                                            algorithm: imported.then(|| "external".into()), parameters: None, random_seed: None, computation },
                                        display_recipes: Vec::new(), dataset_display_recipes: Vec::new(),
                                    }, selected_job_output(output_root, output_name, output_replace));
                                }>"Build analysis collection"</button>
                        </div>
                    </Show>
                    <div class="job-submit-panel selected" class:hidden=move || selected_job_form() != Some(JobFormCapability::Models)><h2>"Models"</h2>
                        <p class="job-form-intro">"Model versions are immutable. An alias gives an interactive tool or future job a stable name that can be moved to a newer revision. Archive hides a custom revision without deleting its files; built-in pretrained models cannot be archived."</p>
                        <div class="job-submit-grid">
                            <label>"Deployment alias"<input prop:value=move || deployment_alias.get()
                                on:input=move |ev| deployment_alias.set(event_target_value(&ev))/></label>
                            <label>"Revision"
                                <select on:change=move |ev| deployment_revision.set(event_target_value(&ev))>
                                    <option value="">"Select model revision"</option>
                                    <For each=move || {
                                        session.segmentation_store().models().get().into_iter()
                                            .filter(|model| !model.archived)
                                            .collect::<Vec<_>>()
                                    }
                                        key=|model| model.revision_id.clone() children=move |model| {
                                        let revision = model.revision_id.clone();
                                        view! { <option value=revision>{format!("{} · {}", model.display_name, short_id(&model.revision_id))}</option> }
                                    }/>
                                </select>
                            </label>
                            <button class="plain-button" disabled=move || session.readonly() || deployment_alias.get().trim().is_empty() || deployment_revision.get().is_empty()
                                on:click=move |_| session.set_model_alias(deployment_alias.get_untracked(), deployment_revision.get_untracked())>"Set alias"</button>
                        </div>
                        <div class="model-revision-list">
                            <For each=move || session.segmentation_store().models().get() key=|model| model.revision_id.clone() children=move |model| {
                                let model_id = model.model_id.clone();
                                let revision_id = model.revision_id.clone();
                                let archived = model.archived;
                                let pretrained = model.pretrained;
                                let aliases = if model.deployment_aliases.is_empty() { String::new() } else { format!(" · {}", model.deployment_aliases.join(", ")) };
                                let preview = model.evaluation.as_ref().and_then(|report| report.qualitative_preview.clone());
                                let evaluation = model.evaluation.as_ref().and_then(|report| {
                                    let candidate = weighted_dice(&report.candidate)?;
                                    let parent = weighted_dice(&report.parent)?;
                                    Some(format!(" · Dice {candidate:.3} (parent {parent:.3}) · {}", report.snapshot_id))
                                }).unwrap_or_default();
                                view! {
                                    <div class="model-revision-card">
                                        <div class="model-revision-row">
                                            <span>{format!("{} · {}{}{}{}", model.display_name, short_id(&model.revision_id), aliases, evaluation, if archived { " · archived" } else { "" })}</span>
                                            <button class="plain-button" disabled=move || session.readonly() || pretrained
                                                on:click=move |_| session.set_model_archived(model_id.clone(), revision_id.clone(), !archived)>
                                                {if archived { "Restore" } else { "Archive" }}
                                            </button>
                                        </div>
                                        {preview.map(|preview| view! {
                                            <div class="model-preview-strip">
                                                <figure><img src=preview.target_url alt="Held-out target label"/><figcaption>"Target"</figcaption></figure>
                                                <figure><img src=preview.parent_url alt="Parent model label"/><figcaption>"Parent"</figcaption></figure>
                                                <figure><img src=preview.candidate_url alt="Candidate model label"/><figcaption>"Candidate"</figcaption></figure>
                                                <span class="hint">{preview.sample_id}</span>
                                            </div>
                                        })}
                                    </div>
                                }
                            }/>
                        </div>
                    </div>
                    <Show when=move || session.job_store.definitions().get().iter().any(|definition| definition.id == "dataset.register-merge")>
                        <div class="job-submit-panel selected" class:hidden=move || selected_job_form() != Some(JobFormCapability::Register)><h2>"Register and merge rounds"</h2>
                            <p class="job-form-intro">"Align each round to the preceding round from their shared stain, chain the transforms back to the reference, and combine all channels into one OME-Zarr. This is the workflow used for 2079_merged_registered."</p>
                            <fieldset class="job-form-section">
                                <legend>"Rounds to align"</legend>
                                <p>"Add any number of moving rounds in acquisition order. Each round is registered to the preceding one."</p>
                                <p class="hint">{move || {
                                    let count = 1 + registration_moving.get().iter().filter(|dataset| !dataset.is_empty()).count();
                                    format!("{count} ordered inputs → one registered dataset")
                                }}</p>
                                <div class="job-round-list">
                                    <For each=move || indexed_strings(registration_moving.get())
                                        key=|(index, selected): &(usize, String)| (*index, selected.clone()) children=move |(index, selected)| {
                                        view! { <div class="job-round-row">
                                            <label>{format!("Round {}", index + 2)}<select on:change=move |ev| {
                                                let value = event_target_value(&ev);
                                                registration_moving.update(|rounds| if let Some(round) = rounds.get_mut(index) { *round = value; });
                                                let mut datasets = vec![selected_dataset.get_untracked()];
                                                datasets.extend(registration_moving.get_untracked());
                                                refresh_registration_channels(session.origin.get_untracked(), datasets,
                                                    registration_channels, registration_channel, registration_channel_revision);
                                            }>
                                                <option value="" prop:selected=selected.is_empty()>"Select dataset…"</option>
                                                <For each=move || image_dataset_choices(&session.catalog.get().entries) key=|choice| choice.dataset_id.clone() children={
                                                    let selected = selected.clone();
                                                    move |choice| { let chosen = choice.dataset_id == selected; view! { <option value=choice.dataset_id prop:selected=chosen>{choice.label}</option> } }
                                                }/>
                                            </select></label>
                                            <button class="plain-button" disabled=move || registration_moving.get().len() == 1 on:click=move |_| {
                                                registration_moving.update(|rounds| { if index < rounds.len() { rounds.remove(index); } });
                                                let mut datasets = vec![selected_dataset.get_untracked()];
                                                datasets.extend(registration_moving.get_untracked());
                                                refresh_registration_channels(session.origin.get_untracked(), datasets,
                                                    registration_channels, registration_channel, registration_channel_revision);
                                            }>"Remove"</button>
                                        </div> }
                                    }/>
                                    <button class="plain-button" on:click=move |_| {
                                        registration_moving.update(|rounds| rounds.push(String::new()));
                                        registration_channels.set(Vec::new());
                                        registration_channel.set(String::new());
                                    }>"Add round"</button>
                                </div>
                            </fieldset>
                            <fieldset class="job-form-section">
                                <legend>"Registration signal"</legend>
                                <p>"Only channel names present in every selected dataset are offered. ROZT validates the name and resolves its source index separately in every round before accepting the job."</p>
                                <label class="job-wide-field">"Channel"
                                    <select on:change=move |ev| registration_channel.set(event_target_value(&ev))>
                                        <option value="" prop:selected=move || registration_channel.get().is_empty()>
                                            {move || if registration_moving.get().iter().any(String::is_empty) { "Select all datasets first…" } else { "No common named channels" }}
                                        </option>
                                        <For each=move || registration_channels.get() key=|name| name.clone() children=move |name| {
                                            let selected_name = name.clone();
                                            view! { <option value=name.clone() prop:selected=move || registration_channel.get() == selected_name>{name.clone()}</option> }
                                        }/>
                                    </select>
                                </label>
                            </fieldset>
                            <details class="job-advanced"><summary>"Advanced registration settings"</summary>
                                <p>"The pyramid level controls estimation scale. Defaults match the established 2079 workflow."</p>
                                <div class="job-submit-grid">
                                    <label>"Pyramid level"<input type="number" min="0" prop:value=move || registration_level.get().to_string()
                                        on:change=move |ev| if let Ok(value) = event_target_value(&ev).parse() { registration_level.set(value); }/></label>
                                    <label>"Window"<input value="512" disabled/></label>
                                    <label>"Grid step"<input value="512" disabled/></label>
                                    <label>"Search radius"<input value="64" disabled/></label>
                                </div>
                            </details>
                            <button class="accent-button" disabled=move || session.readonly() || selected_dataset.get().is_empty()
                                || registration_moving.get().iter().any(String::is_empty) || registration_channel.get().is_empty()
                                || output_root.get().is_empty() || output_name.get().trim().is_empty()
                                on:click=move |_| {
                                    session.register_merge_job(selected_dataset.get_untracked(), RegisterMergeJobPayload {
                                        moving_datasets: registration_moving.get_untracked(), registration_channel: registration_channel.get_untracked(),
                                        resolved_channel_indices: None,
                                        level: registration_level.get_untracked(), window: 512, step: 512,
                                        maximum_shift: 64, bspline_grid: 6, bspline_lambda: 0.001, chunk_size: 512,
                                    }, selected_job_output(output_root, output_name, output_replace));
                                }>"Register and merge"</button>
                        </div>
                    </Show>
                    <div class="job-submit-panel selected" class:hidden=move || selected_job_form() != Some(JobFormCapability::Review)><h2>"Active learning queue"</h2>
                        <Show
                            when=move || session.dataset.get().as_ref() == Some(&selected_dataset.get())
                            fallback=move || view! { <div class="hint">"Open this dataset to build its review queue from durable SAM work areas."</div> }
                        >
                            <div class="active-learning-list">
                                <For
                                    each=move || active_learning_items(session.segmentation_store().work_areas().get())
                                    key=|item| format!("{}:{}", item.area_id, item.reason)
                                    children=move |item| {
                                        let area_id = item.area_id.clone();
                                        view! {
                                            <div class="active-learning-row">
                                                <div>
                                                    <strong>{item.area_name}</strong>
                                                    <span>{format!(" · {} · priority {:.0}%", item.class_name, item.priority * 100.0)}</span>
                                                    <div class="hint">{item.reason}</div>
                                                </div>
                                                <button class="plain-button" on:click=move |_| {
                                                    let view = session.segmentation_store().work_areas().get_untracked().iter()
                                                        .find(|area| area.id == area_id)
                                                        .map(|area| match area.plane { OrthogonalPlane::Xy => ViewMode::Xy, OrthogonalPlane::Xz => ViewMode::Xz, OrthogonalPlane::Yz => ViewMode::Yz })
                                                        .unwrap_or(ViewMode::Xy);
                                                    session.select_sam_work_area(Some(area_id.clone()));
                                                    session.set_view_mode(view);
                                                    session.route.apply(crate::app::RouteCommand::PageOpened(WorkspacePage::Dataset));
                                                    if let Some(dataset) = session.dataset.get_untracked() {
                                                        update_workspace_url(WorkspacePage::Dataset, Some(&dataset), None);
                                                    }
                                                }>"Review"</button>
                                            </div>
                                        }
                                    }
                                />
                                <Show when=move || active_learning_items(session.segmentation_store().work_areas().get()).is_empty()>
                                    <div class="hint">"No saved SAM proposals or accepted labels are available to rank yet."</div>
                                </Show>
                            </div>
                        </Show>
                    </div>
                    <Show when=move || session.job_store.definitions().get().iter().any(|definition| matches!(definition.id.as_str(), "model.train-sam-decoder" | "model.train-sam2-decoder"))>
                        <div class="job-submit-panel selected" class:hidden=move || selected_job_form() != Some(JobFormCapability::Train)><h2>"Train SAM decoder"</h2>
                            <p class="job-form-intro">"Create a new model revision from an immutable set of corrected labels. The parent supplies the encoder and starting decoder weights."</p>
                            <div class="job-submit-grid">
                                <label>"Snapshot"
                                    <select on:change=move |ev| training_snapshot.set(event_target_value(&ev))>
                                        <option value="">"Select immutable snapshot"</option>
                                        <For each=move || session.segmentation_store().snapshots().get() key=|snapshot| snapshot.snapshot_id.clone() children=move |snapshot| {
                                            let id = snapshot.snapshot_id.clone();
                                            view! { <option value=id>{format!("{} · {} objects · {}", snapshot.name, snapshot.sample_count, snapshot.annotation_type_names.join(", "))}</option> }
                                        }/>
                                    </select>
                                </label>
                                <label>"Parent model"
                                    <select on:change=move |ev| training_parent.set(event_target_value(&ev))>
                                        <option value="">"Select model revision"</option>
                                        <For each=move || {
                                            session.segmentation_store().models().get().into_iter()
                                                .filter(|model| model.training_scopes.contains(&ModelTrainingScope::MaskDecoder))
                                                .collect::<Vec<_>>()
                                        }
                                            key=|model| model.revision_id.clone() children=move |model| {
                                            let revision = model.revision_id.clone();
                                            view! { <option value=revision>{model.display_name}</option> }
                                        }/>
                                    </select>
                                </label>
                                <label>"Model ID"<input prop:value=move || training_model_id.get()
                                    on:input=move |ev| training_model_id.set(event_target_value(&ev))/></label>
                                <label>"Display name"<input prop:value=move || training_display_name.get()
                                    on:input=move |ev| training_display_name.set(event_target_value(&ev))/></label>
                                <label>"Epochs"<input type="number" min="1" max="10000" prop:value=move || training_epochs.get().to_string()
                                    on:change=move |ev| set_u32_signal(training_epochs, &ev)/></label>
                                <label>"Learning rate"<input type="number" min="0" step="0.000001" prop:value=move || training_learning_rate.get().to_string()
                                    on:change=move |ev| { if let Ok(value) = event_target_value(&ev).parse::<f64>() { training_learning_rate.set(value); } }/></label>
                                <label>"Weight decay"<input type="number" min="0" step="0.00001" prop:value=move || training_weight_decay.get().to_string()
                                    on:change=move |ev| { if let Ok(value) = event_target_value(&ev).parse::<f64>() { training_weight_decay.set(value); } }/></label>
                            </div>
                            <div class="hint">"Snapshots preserve corrected labels, prompts, image settings, and user-named annotation types. The trained revision is installed only after evaluation and bundle validation succeed."</div>
                            <button class="accent-button"
                                disabled=move || session.readonly() || training_snapshot.get().is_empty() || training_parent.get().is_empty()
                                    || training_model_id.get().trim().is_empty() || training_display_name.get().trim().is_empty()
                                    || training_epochs.get() == 0 || training_learning_rate.get() <= 0.0 || training_weight_decay.get() < 0.0
                                on:click=move |_| {
                                    let dataset = match selected_dataset.get_untracked() {
                                        value if !value.is_empty() => value,
                                        _ => session.dataset.get_untracked().unwrap_or_default(),
                                    };
                                    if !dataset.is_empty() {
                                        session.train_sam_decoder_job(dataset, TrainSamDecoderJobPayload {
                                            snapshot_id: training_snapshot.get_untracked(),
                                            base_model_revision_id: training_parent.get_untracked(),
                                            output_model_id: training_model_id.get_untracked(),
                                            output_display_name: training_display_name.get_untracked(),
                                            epochs: training_epochs.get_untracked(),
                                            learning_rate: training_learning_rate.get_untracked(),
                                            weight_decay: training_weight_decay.get_untracked(),
                                            random_seed: 0,
                                            snapshot: None,
                                            base_model_family: None,
                                            base_runtime_id: None,
                                        });
                                    }
                                }>"Train model"</button>
                        </div>
                    </Show>
                    <Show when=move || session.job_store.definitions().get().iter().any(|definition| definition.id == "sam.whole-image")>
                        <div class="job-submit-panel selected" class:hidden=move || selected_job_form() != Some(JobFormCapability::Sam)><h2>"Whole-image SAM"</h2>
                            <p class="job-form-intro">"Segment a channel across a Z range with overlapping windows. Review keeps the result private until it is accepted."</p>
                            <div class="job-submit-grid">
                                <h3 class="job-grid-heading">"Image and result"</h3>
                                <label>"Result"<input aria-label="SAM result name" prop:value=move || session.segmentation_store().result_name().get() on:input=move |ev| session.segmentation_store().apply(crate::app::SegmentationCommand::ResultNamed(event_target_value(&ev)))/></label>
                                <label>"Channel"<input type="number" min="0" prop:value=move || sam_channel.get().to_string() on:change=move |ev| set_u32_signal(sam_channel, &ev)/></label>
                                <label>"Time"<input type="number" min="0" prop:value=move || sam_timepoint.get().to_string() on:change=move |ev| set_u32_signal(sam_timepoint, &ev)/></label>
                                <h3 class="job-grid-heading">"Sampling"</h3>
                                <label>"Points/side"<input type="number" min="1" prop:value=move || sam_points.get().to_string() on:change=move |ev| set_u32_signal(sam_points, &ev)/></label>
                                <label>"Batch"<input type="number" min="1" prop:value=move || sam_batch.get().to_string() on:change=move |ev| set_u32_signal(sam_batch, &ev)/></label>
                                <h3 class="job-grid-heading">"Tiling and scope"</h3>
                                <label>"Window"<input type="number" min="256" max="2048" prop:value=move || sam_window.get().to_string() on:change=move |ev| set_u32_signal(sam_window, &ev)/></label>
                                <label>"Overlap"<input type="number" min="0" prop:value=move || sam_overlap.get().to_string() on:change=move |ev| set_u32_signal(sam_overlap, &ev)/></label>
                                <label>"Min area"<input type="number" min="0" prop:value=move || sam_minimum_area.get().to_string() on:change=move |ev| set_u32_signal(sam_minimum_area, &ev)/></label>
                                <label>"Z start"<input type="number" min="0" placeholder="first" prop:value=move || sam_z_start.get() on:input=move |ev| sam_z_start.set(event_target_value(&ev))/></label>
                                <label>"Z end"<input type="number" min="1" placeholder="last + 1" prop:value=move || sam_z_end.get() on:input=move |ev| sam_z_end.set(event_target_value(&ev))/></label>
                                <label><input type="checkbox" prop:checked=move || sam_review_before_publish.get()
                                    on:change=move |ev| sam_review_before_publish.set(event_target_checked(&ev))/>" Review before publishing"</label>
                            </div>
                            <button class="accent-button" disabled=move || session.readonly() || session.dataset_locators.get().is_empty() || session.segmentation_store().result_name().get().trim().is_empty()
                                || (!output_root.get().is_empty() && output_name.get().trim().is_empty())
                                on:click=move |_| {
                                    let dataset = match selected_dataset.get_untracked() {
                                        value if !value.is_empty() => value,
                                        _ => session.dataset_locators.get_untracked().into_iter().next().unwrap_or_default(),
                                    };
                                    if !dataset.is_empty() { session.whole_image_sam_job(dataset, SamWholeImageJobPayload {
                                        result_name: session.segmentation_store().result_name().get_untracked(), channel: sam_channel.get_untracked(),
                                        timepoint: sam_timepoint.get_untracked(), points_per_side: sam_points.get_untracked(),
                                        points_per_batch: sam_batch.get_untracked(), window_size: sam_window.get_untracked(),
                                        overlap: sam_overlap.get_untracked(), minimum_area: sam_minimum_area.get_untracked(),
                                        z_start: sam_z_start.get_untracked().parse().ok(), z_end: sam_z_end.get_untracked().parse().ok(),
                                        review_before_publish: sam_review_before_publish.get_untracked(),
                                    }, selected_job_output(output_root, output_name, output_replace)); }
                                }>"Run whole-image SAM"</button>
                        </div>
                    </Show>
                    <Show when=move || session.job_store.definitions().get().iter().any(|definition| definition.id == "cellpose.segment")>
                        <div class="job-submit-panel selected" class:hidden=move || selected_job_form() != Some(JobFormCapability::Cellpose)><h2>"Cellpose"</h2>
                            <p class="job-form-intro">"Run the server-configured Cellpose model and save its instance labels and object table."</p>
                            <div class="job-submit-grid">
                                <label>"Result"<input prop:value=move || cellpose_result.get()
                                    on:input=move |ev| cellpose_result.set(event_target_value(&ev))/></label>
                                <label>"Channel"<input type="number" min="0" prop:value=move || cellpose_channel.get().to_string()
                                    on:change=move |ev| set_u32_signal(cellpose_channel, &ev)/></label>
                            </div>
                            <button class="accent-button" disabled=move || session.readonly() || session.dataset_locators.get().is_empty() || cellpose_result.get().trim().is_empty()
                                || (!output_root.get().is_empty() && output_name.get().trim().is_empty())
                                on:click=move |_| {
                                    let dataset = match selected_dataset.get_untracked() { value if !value.is_empty() => value,
                                        _ => session.dataset_locators.get_untracked().into_iter().next().unwrap_or_default() };
                                    if !dataset.is_empty() { session.cellpose_job(dataset, CellposeJobPayload {
                                        result_name: cellpose_result.get_untracked(), channel: cellpose_channel.get_untracked(),
                                        halo: 64, blocks: vec![512,1024,2048], diameter: None,
                                        cellprob_threshold: 0.0, flow_threshold: 0.4, minimum_size: 15,
                                        batch_size: 8, empty_below: 0.0, replace: false,
                                    }, selected_job_output(output_root, output_name, output_replace)); }
                                }>"Run Cellpose"</button>
                        </div>
                    </Show>
                    <Show when=move || session.job_store.definitions().get().iter().any(|definition| definition.id == "stardist.segment")>
                        <div class="job-submit-panel selected" class:hidden=move || selected_job_form() != Some(JobFormCapability::Stardist)><h2>"StarDist"</h2>
                            <p class="job-form-intro">"Run the server-configured StarDist model and save its instance labels and object table."</p>
                            <div class="job-submit-grid">
                                <label>"Result"<input prop:value=move || stardist_result.get()
                                    on:input=move |ev| stardist_result.set(event_target_value(&ev))/></label>
                                <label>"Channel"<input type="number" min="0" prop:value=move || stardist_channel.get().to_string()
                                    on:change=move |ev| set_u32_signal(stardist_channel, &ev)/></label>
                            </div>
                            <button class="accent-button" disabled=move || session.readonly() || session.dataset_locators.get().is_empty() || stardist_result.get().trim().is_empty()
                                || (!output_root.get().is_empty() && output_name.get().trim().is_empty())
                                on:click=move |_| {
                                    let dataset = match selected_dataset.get_untracked() { value if !value.is_empty() => value,
                                        _ => session.dataset_locators.get_untracked().into_iter().next().unwrap_or_default() };
                                    if !dataset.is_empty() { session.stardist_job(dataset, StardistJobPayload {
                                        result_name: stardist_result.get_untracked(), channel: stardist_channel.get_untracked(),
                                        halo: 64, blocks: vec![512,1024,2048], low: 0.0, high: 255.0,
                                        probability_threshold: None, nms_threshold: None,
                                        empty_below: 0.0, replace: false,
                                    }, selected_job_output(output_root, output_name, output_replace)); }
                                }>"Run StarDist"</button>
                        </div>
                    </Show>
                    <Show when=move || session.job_store.definitions().get().iter().any(|definition| definition.id == "analysis.bead-layer-distance")>
                        <div class="job-submit-panel selected" class:hidden=move || selected_job_form() != Some(JobFormCapability::Beads)>
                            <h2>"Bead to epithelium distance"</h2>
                            <p class="job-form-intro">"Fit the mucus top and epithelium, detect fluorescent beads, and measure vertical and closest 3D distances. Use an image with C-Blue beads in channel 0, AF488 epithelium in channel 1, and AF594 mucus in channel 2. The first timepoint is analyzed."</p>
                            <div class="job-form-grid">
                                <label>"Distance limit (µm)"<input type="number" min="1" max="100000" step="1"
                                    prop:value=move || bead_distance_cap.get().to_string()
                                    on:change=move |ev| { if let Ok(value) = event_target_value(&ev).parse::<f64>() { bead_distance_cap.set(value); } }/></label>
                                <label><input type="checkbox" prop:checked=move || bead_stained.get()
                                    on:change=move |ev| bead_stained.set(event_target_checked(&ev))/>" Also measure stained epithelium (experimental)"</label>
                            </div>
                            <p class="hint">"The fitted surface is the default reference. AF488 structures in mucus can distort the experimental stained distance. Labels, tables and reports are stored in the input image."</p>
                            <button class="accent-button" disabled=move || { session.readonly() || session.job_store.pending_submission().get().is_some() || selected_inputs.get().is_empty()
                                || !bead_distance_cap.get().is_finite() || bead_distance_cap.get() <= 0.0 || bead_distance_cap.get() > 100000.0 }
                                on:click=move |_| {
                                    session.submit_job_batch(
                                        "analysis.bead-layer-distance",
                                        selected_inputs.get_untracked(),
                                        serde_json::json!({"distanceCapUm":bead_distance_cap.get_untracked(), "stainedEpithelium":bead_stained.get_untracked()}),
                                        launch_draft.get_untracked(),
                                    );
                                }>{move || format!("Analyze {} image{}", selected_inputs.get().len(), if selected_inputs.get().len() == 1 { "" } else { "s" })}</button>
                        </div>
                    </Show>
                    <Show when=move || session.job_store.definitions().get().iter().any(|definition| definition.id == "labels.measure")>
                        <div class="job-submit-panel selected" class:hidden=move || selected_job_form() != Some(JobFormCapability::Measure)><h2>"Measure label objects"</h2>
                            <p class="job-form-intro">"Read an existing label image and create a spatial object table with per-object measurements from the chosen intensity channel."</p>
                            <div class="job-submit-grid">
                                <label>"Label result"<input placeholder="cellpose" prop:value=move || measure_label.get()
                                    on:input=move |ev| measure_label.set(event_target_value(&ev))/></label>
                                <label>"Table result"<input placeholder="cellpose-measurements" prop:value=move || measure_result.get()
                                    on:input=move |ev| measure_result.set(event_target_value(&ev))/></label>
                                <label>"Channel"<input type="number" min="0" prop:value=move || measure_channel.get().to_string()
                                    on:change=move |ev| set_u32_signal(measure_channel, &ev)/></label>
                                <label>"Time"<input type="number" min="0" prop:value=move || measure_timepoint.get().to_string()
                                    on:change=move |ev| set_u32_signal(measure_timepoint, &ev)/></label>
                                <label><input type="checkbox" prop:checked=move || measure_replace.get()
                                    on:change=move |ev| measure_replace.set(event_target_checked(&ev))/>" Replace existing table"</label>
                            </div>
                            <button class="accent-button" disabled=move || session.readonly() || session.job_store.pending_submission().get().is_some() || selected_inputs.get().is_empty()
                                || measure_label.get().trim().is_empty() || measure_result.get().trim().is_empty()
                                on:click=move |_| {
                                    let payload = MeasureLabelsJobPayload {
                                        label_name: measure_label.get_untracked(), result_name: measure_result.get_untracked(),
                                        channel: measure_channel.get_untracked(), timepoint: measure_timepoint.get_untracked(),
                                        replace: measure_replace.get_untracked(),
                                    };
                                    match serde_json::to_value(payload) {
                                        Ok(payload) => session.submit_job_batch(
                                            "labels.measure",
                                            selected_inputs.get_untracked(),
                                            payload,
                                            launch_draft.get_untracked(),
                                        ),
                                        Err(error) => session.fail(format!("Could not serialize measurement job: {error}")),
                                    }
                                }>{move || format!("Measure labels in {} image{}", selected_inputs.get().len(), if selected_inputs.get().len() == 1 { "" } else { "s" })}</button>
                        </div>
                    </Show>
                        </div>
                    </Show>
                    <Show when=move || new_job_kind.get().is_some_and(|form|
                        !job_form_available(form, session.job_store.definitions().get().iter().map(|definition| definition.id.as_str()))
                    )>
                        <div class="capability-unavailable" data-capability=move || new_job_kind.get().map(|form| format!("job-form.{}", form.key())).unwrap_or_default()>
                            <h2>"Unavailable job form"</h2>
                            <p>"This saved form is not included in this browser build or its server job definition is not installed."</p>
                            <code>{move || new_job_kind.get().map(|form| format!("job-form.{}", form.key())).unwrap_or_default()}</code>
                        </div>
                    </Show>
                    <Show when=move || new_job_kind.get().is_none()>
                    {move || session.job_store.selected().get().map(|detail| {
                        let id_cancel = detail.summary.id.clone();
                        let id_pause = detail.summary.id.clone();
                        let id_resume = detail.summary.id.clone();
                        let id_approve = detail.summary.id.clone();
                        let id_reject = detail.summary.id.clone();
                        let id_preview = detail.summary.id.clone();
                        let id_retry = detail.summary.id.clone();
                        let id_retry_cleanup = detail.summary.id.clone();
                        let id_clear = detail.summary.id.clone();
                        let id_stdout = detail.summary.id.clone();
                        let id_stderr = detail.summary.id.clone();
                        let id_stdout_load = detail.summary.id.clone();
                        let id_stderr_load = detail.summary.id.clone();
                        let id_events_load = detail.summary.id.clone();
                        let terminal = detail.summary.state.terminal();
                        let capabilities = detail.summary.capabilities;
                        let previewable = detail.summary.definition_id == "sam.whole-image"
                            && matches!(detail.summary.state, JobLifecycleState::Starting
                                | JobLifecycleState::Running | JobLifecycleState::Paused
                                | JobLifecycleState::AwaitingReview);
                        let preview_button = previewable.then(|| view! {
                            <button class="plain-button" on:click=move |_| session.open_job_label_preview(id_preview.clone())>"Preview in viewer"</button>
                        });
                        let approve_button = capabilities.can_approve_review.then(|| view! {
                            <button class="accent-button" disabled=move || session.readonly() on:click=move |_| session.job_action(id_approve.clone(), "approve")>"Publish"</button>
                        });
                        let reject_button = capabilities.can_reject_review.then(|| view! {
                            <button class="plain-button danger" disabled=move || session.readonly() on:click=move |_| session.job_action(id_reject.clone(), "reject")>"Reject"</button>
                        });
                        let pause_button = capabilities.can_pause.then(|| view! {
                            <button class="plain-button" disabled=move || session.readonly() on:click=move |_| session.job_action(id_pause.clone(), "pause")>"Pause"</button>
                        });
                        let resume_button = capabilities.can_resume.then(|| view! {
                            <button class="plain-button" disabled=move || session.readonly() on:click=move |_| session.job_action(id_resume.clone(), "resume")>"Resume"</button>
                        });
                        let training_retry = matches!(detail.summary.definition_id.as_str(), "model.train-sam-decoder" | "model.train-sam2-decoder");
                        let retry_label = if training_retry {
                            "Resume / retry"
                        } else {
                            "Retry"
                        };
                        let succeeded = detail.summary.state == JobLifecycleState::Succeeded;
                        let kill_button = capabilities.can_cancel.then(|| view! {
                            <button class="plain-button danger"
                                title="Stop the job and remove partial output created by it"
                                disabled=move || session.readonly()
                                on:click=move |_| session.job_action(id_cancel.clone(), "cancel")>"Kill job"</button>
                        });
                        let retry_button = capabilities.can_retry.then(|| view! {
                            <button class="plain-button" title=if training_retry { "Continues from the latest completed epoch when a checkpoint is available" } else { "Submit this job again" } disabled=move || session.readonly() on:click=move |_| session.job_action(id_retry.clone(), "retry")>{retry_label}</button>
                        });
                        let clear_button = capabilities.can_clear.then(|| view! {
                            <button class="plain-button danger" disabled=move || session.readonly()
                                on:click=move |_| session.clear_job(id_clear.clone())>"Clear"</button>
                        });
                        let has_result = detail.result.is_some();
                        let can_open_result = has_result && detail.summary.state == JobLifecycleState::Succeeded && detail.summary.definition_id != "movie.render";
                        let bead_downloads = (succeeded && detail.summary.definition_id == "analysis.bead-layer-distance").then(|| {
                            ["beads.csv", "distance_summary.csv", "large_af488_objects.csv", "qc_xz.png", "qc_xz_objects.png", "job-provenance.json"]
                                .into_iter().map(|name| (name, job_artifact_url(&session.origin.get_untracked(), &detail.summary.id, name))).collect::<Vec<_>>()
                        });
                        let movie_artifact = (detail.summary.definition_id == "movie.render" && detail.summary.state == JobLifecycleState::Succeeded)
                            .then(|| detail.result.as_ref()?.artifact()?.strip_prefix("artifacts/").map(str::to_owned)).flatten();
                        let movie_download = movie_artifact.as_ref().map(|name| job_artifact_url(&session.origin.get_untracked(), &detail.summary.id, name));
                        let movie_manifest = movie_artifact.as_ref().map(|_| job_artifact_url(&session.origin.get_untracked(), &detail.summary.id, "movie.json"));
                        let movie_poster = movie_artifact.as_ref().map(|_| job_artifact_url(&session.origin.get_untracked(), &detail.summary.id, "poster.png"));
                        let movie_live_preview = (detail.summary.definition_id == "movie.render" && !terminal).then(|| {
                            format!("{}?v={}", job_artifact_url(&session.origin.get_untracked(), &detail.summary.id, "preview.png"), detail.summary.progress.completed)
                        });
                        let result_text = detail.result.as_ref().map(|result| serde_json::to_string_pretty(result).unwrap_or_default());
                        let has_result_text = result_text.is_some();
                        let output_dataset = StoredValue::new(
                            detail
                                .result
                                .as_ref()
                                .and_then(newvolim_protocol::JobResultDocument::output_dataset)
                                .map(newvolim_protocol::DatasetId::as_str)
                                .unwrap_or(&detail.summary.input_dataset.0)
                                .to_owned(),
                        );
                        let cleanup = detail.cleanup.clone();
                        let viewer_links = detail.viewer_links.clone();
                        let viewer_links_view = (!viewer_links.is_empty()).then(|| view! {
                            <section class="job-viewer-links">
                                <h3>"View results"</h3>
                                <div class="row">{viewer_links.into_iter().map(|link| {
                                    if let Some(url)=link.shared_view_url { view!{<a class="accent-button" href=url>{link.label}</a>}.into_any() }
                                    else if let Some(collection)=link.collection_id { view!{<button class="accent-button" on:click=move |_|session.open_collection(collection.clone())>{link.label}</button>}.into_any() }
                                    else { let dataset=link.dataset_id; view!{<button class="accent-button" on:click=move |_|session.open(dataset.clone())>{link.label}</button>}.into_any() }
                                }).collect_view()}</div>
                            </section>
                        });
                        let retry_cleanup_button = capabilities.can_retry_cleanup.then(|| view! {
                            <button class="plain-button" disabled=move || session.readonly() on:click=move |_| session.job_action(id_retry_cleanup.clone(), "retry-cleanup")>"Retry cleanup"</button>
                        });
                        let cleanup_view = cleanup.map(|status| {
                            let removed_count = status.removed_artifacts.len();
                            let owned_count = status.owned_artifacts.len();
                            let remaining = (!status.remaining_artifacts.is_empty()).then(|| {
                                let artifacts = status.remaining_artifacts;
                                view! {
                                    <div class="error">"Still present or unverified:"</div>
                                    <ul>{artifacts.into_iter().map(|artifact| view! { <li><code>{artifact}</code></li> }).collect_view()}</ul>
                                }
                            });
                            let cleanup_error = status.error.map(|error| view! { <div class="error">{error}</div> });
                            view! {
                                <section class="job-cleanup-detail">
                                    <h3>"Cancellation cleanup"</h3>
                                    <div class="hint">{format!("{removed_count} of {owned_count} owned artifacts removed")}</div>
                                    {remaining}
                                    {cleanup_error}
                                </section>
                            }
                        });
                        view! {
                            <div class="job-detail-header">
                                <div><h2>{detail.summary.display_name.clone()}</h2><code>{detail.summary.id.clone()}</code></div>
                                <span class="spacer"></span>
                                {preview_button}
                                {approve_button}
                                {reject_button}
                                {pause_button}
                                {resume_button}
                                {kill_button}
                                {retry_cleanup_button}
                                {retry_button}
                                {clear_button}
                            </div>
                            <dl class="job-facts">
                                <dt>"State"</dt><dd>{job_state_name(detail.summary.state)}</dd>
                                <dt>"Phase"</dt><dd>{detail.summary.progress.phase.clone()}</dd>
                                <dt>"Dataset"</dt><dd>{detail.summary.input_dataset.0.clone()}</dd>
                                <dt>"Profile"</dt><dd>{detail.summary.resources.profile_id.clone()}</dd>
                                <dt>"Backend"</dt><dd>{detail.summary.resources.backend.clone()}</dd>
                                <dt>"CPU / GPU"</dt><dd>{format!("{} / {}{}", detail.summary.resources.cpus_per_node,
                                    detail.summary.resources.gpus_per_node, detail.summary.resources.gpu_kind.as_ref().map(|kind| format!(" ({kind})")).unwrap_or_default())}</dd>
                                <dt>"Memory ceiling"</dt><dd>{format_bytes(detail.summary.resources.maximum_memory_per_node)}</dd>
                                <dt>"Scratch"</dt><dd>{format_bytes(detail.summary.resources.scratch_bytes)}</dd>
                                <dt>"Wall time"</dt><dd>{format!("{} s", detail.summary.resources.wall_time_seconds)}</dd>
                                <dt>"Submitted"</dt><dd>{format_job_timestamp(detail.summary.submitted_at_ms)}</dd>
                                <dt>"Started"</dt><dd>{detail.summary.started_at_ms.map(format_job_timestamp).unwrap_or_else(|| "waiting".into())}</dd>
                                <dt>"Finished"</dt><dd>{detail.summary.finished_at_ms.map(format_job_timestamp).unwrap_or_else(|| "—".into())}</dd>
                                <dt>"Last heartbeat"</dt><dd>{detail.summary.last_heartbeat_at_ms.map(format_job_timestamp).unwrap_or_else(|| "—".into())}</dd>
                            </dl>
                            {viewer_links_view}
                            {cleanup_view}
                            {bead_downloads.map(|downloads| view! {
                                <section><h3>"Bead measurements and QC"</h3>
                                    <div class="row">{downloads.into_iter().map(|(name, url)| view! {
                                        <a class="plain-button" href=url download>{name}</a>
                                    }).collect_view()}</div>
                                </section>
                            })}
                            {movie_download.map(|download| view! {
                                <section class="job-movie-result">
                                    <h3>"Rendered movie"</h3>
                                    {movie_poster.map(|poster| view!{<img src=poster alt="First movie frame"/>})}
                                    <div class="row"><a class="accent-button" href=download download>"Download movie"</a>{movie_manifest.map(|manifest|view!{<a class="plain-button" href=manifest download>"Download manifest"</a>})}</div>
                                </section>
                            })}
                            {movie_live_preview.map(|preview| view! {
                                <section class="job-movie-result">
                                    <h3>"Current rendered frame"</h3>
                                    <img src=preview alt="Most recently completed movie frame"/>
                                </section>
                            })}
                            <details class="job-log-section"><summary>"Output"</summary>
                                <Show when=move || can_open_result>
                                    <button class="accent-button" on:click=move |_| session.open(output_dataset.get_value())>"Open published dataset"</button>
                                    <button class="plain-button" on:click=move |_| session.refresh_features()>"Refresh dataset layers"</button>
                                </Show>
                                <Show when=move || has_result_text>
                                    <pre>{result_text.clone().unwrap_or_default()}</pre>
                                </Show>
                            </details>
                            <details class="job-log-section" on:toggle=move |_| session.load_job_diagnostics(id_stdout_load.clone())>
                                <summary>"Standard output"</summary>
                                <div class="job-section-heading">
                                    <button class="plain-button" on:click=move |_| session.download_job_log(id_stdout.clone(), "stdout")>"Download"</button>
                                </div>
                                <pre>{move || session.job_store.selected_stdout().get()}</pre>
                            </details>
                            <details class="job-log-section" on:toggle=move |_| session.load_job_diagnostics(id_stderr_load.clone())>
                                <summary>"Standard error"</summary>
                                <div class="job-section-heading">
                                    <button class="plain-button" on:click=move |_| session.download_job_log(id_stderr.clone(), "stderr")>"Download"</button>
                                </div>
                                <Show when=move || !session.job_store.selected_stderr().get().is_empty() fallback=|| view! { <div class="hint">"No error output."</div> }>
                                    <pre class="error">{move || session.job_store.selected_stderr().get()}</pre>
                                </Show>
                            </details>
                            <details on:toggle=move |_| session.load_job_diagnostics(id_events_load.clone())><summary>"Blockflow events"</summary>
                                <ol class="job-event-list">{move || session.job_store.selected_events().get().into_iter().map(|event| {
                                    let kind = event.event.kind_name().to_owned();
                                    let detail = serde_json::to_string(&event).unwrap_or_default();
                                    view! { <li><strong>{kind}</strong><code>{detail}</code></li> }
                                }).collect_view()}</ol>
                            </details>
                            <details><summary>"Manifest"</summary><pre>{serde_json::to_string_pretty(&detail.manifest).unwrap_or_default()}</pre></details>
                        }.into_any()
                    }).unwrap_or_else(|| view! { <div class="jobs-empty">"Select a job to inspect its progress, logs, and manifest."</div> }.into_any())}
                    </Show>
                </div>
            </div>
        </div>
    }
}

fn set_u32_signal(signal: RwSignal<u32>, event: &web_sys::Event) {
    if let Ok(value) = event_target_value(event).parse() {
        signal.set(value);
    }
}

fn format_duration_ms(milliseconds: u64) -> String {
    let seconds = milliseconds / 1_000;
    let hours = seconds / 3_600;
    let minutes = seconds % 3_600 / 60;
    let seconds = seconds % 60;
    if hours > 0 {
        format!("{hours}h {minutes:02}m")
    } else if minutes > 0 {
        format!("{minutes}m {seconds:02}s")
    } else {
        format!("{seconds}s")
    }
}

pub(in crate::app) fn format_job_timestamp(milliseconds: u64) -> String {
    js_sys::Date::new(&JsValue::from_f64(milliseconds as f64))
        .to_locale_string("en-GB", &JsValue::UNDEFINED)
        .as_string()
        .unwrap_or_else(|| milliseconds.to_string())
}

fn job_timing_summary(job: &JobSummary) -> String {
    let now = js_sys::Date::now().max(0.0) as u64;
    let queued_until = job.started_at_ms.or(job.finished_at_ms).unwrap_or(now);
    let queue = format_duration_ms(queued_until.saturating_sub(job.submitted_at_ms));
    let mut parts = vec![format!("queued {queue}")];
    if let Some(started) = job.started_at_ms {
        let run_until = job.finished_at_ms.unwrap_or(now);
        parts.push(format!(
            "run {}",
            format_duration_ms(run_until.saturating_sub(started))
        ));
    }
    parts.push(format!(
        "submitted {}",
        format_job_timestamp(job.submitted_at_ms)
    ));
    parts.join(" · ")
}

fn job_output_name(output: &JobOutputTarget) -> String {
    match output {
        JobOutputTarget::InInputDataset { group_name, .. } => group_name
            .as_deref()
            .map(|name| format!("input dataset/{name}"))
            .unwrap_or_else(|| "input dataset".into()),
        JobOutputTarget::SeparateDataset {
            configured_root_id,
            relative_name,
            ..
        } => format!("{configured_root_id}:{relative_name}"),
    }
}

pub(in crate::app) fn job_state_name(state: JobLifecycleState) -> &'static str {
    match state {
        JobLifecycleState::Accepted => "accepted",
        JobLifecycleState::Starting => "starting",
        JobLifecycleState::Running => "running",
        JobLifecycleState::Paused => "paused",
        JobLifecycleState::AwaitingReview => "awaiting-review",
        JobLifecycleState::Cancelling => "cancelling",
        JobLifecycleState::Cleaning => "cleaning",
        JobLifecycleState::CleanupFailed => "cleanup-failed",
        JobLifecycleState::Cancelled => "cancelled",
        JobLifecycleState::Succeeded => "succeeded",
        JobLifecycleState::Failed => "failed",
        JobLifecycleState::Lost => "lost",
    }
}

/// Native `<details>` elements retain their open property when Leptos reuses the detail subtree
/// for another selected job. Reset diagnostics after selection; subsequent user clicks still
/// control the elements normally.
pub(in crate::app) fn close_job_diagnostic_sections() {
    while let Ok(Some(element)) = document().query_selector(".job-detail details[open]") {
        let _ = element.remove_attribute("open");
    }
}

fn format_bytes(bytes: u64) -> String {
    const GIB: u64 = 1024 * 1024 * 1024;
    const MIB: u64 = 1024 * 1024;
    if bytes >= GIB {
        format!("{:.1} GiB", bytes as f64 / GIB as f64)
    } else {
        format!("{:.1} MiB", bytes as f64 / MIB as f64)
    }
}

pub(in crate::app) fn saved_metadata_columns() -> HashSet<String> {
    window()
        .local_storage()
        .ok()
        .flatten()
        .and_then(|storage| {
            storage
                .get_item("rozt.catalogMetadataColumns")
                .ok()
                .flatten()
        })
        .and_then(|value| serde_json::from_str(&value).ok())
        .unwrap_or_default()
}

pub(in crate::app) fn saved_catalog_source() -> Option<String> {
    window()
        .local_storage()
        .ok()
        .flatten()
        .and_then(|storage| storage.get_item("rozt.catalogSource").ok().flatten())
}

pub(in crate::app) fn saved_open_datasets() -> Vec<crate::catalog::CatalogDatasetKey> {
    window()
        .local_storage()
        .ok()
        .flatten()
        .and_then(|storage| storage.get_item("rozt.openDatasets").ok().flatten())
        .and_then(|value| serde_json::from_str(&value).ok())
        .unwrap_or_default()
}

pub(in crate::app) fn save_open_datasets(datasets: &[crate::catalog::CatalogDatasetKey]) {
    if let (Ok(Some(storage)), Ok(value)) =
        (window().local_storage(), serde_json::to_string(datasets))
    {
        let _ = storage.set_item("rozt.openDatasets", &value);
    }
}

pub(in crate::app) fn saved_catalog_expanded_paths() -> HashMap<String, HashSet<String>> {
    window()
        .local_storage()
        .ok()
        .flatten()
        .and_then(|storage| storage.get_item("rozt.catalogExpandedPaths").ok().flatten())
        .and_then(|value| serde_json::from_str(&value).ok())
        .unwrap_or_default()
}

pub(in crate::app) fn save_catalog_expanded_paths(paths: &HashMap<String, HashSet<String>>) {
    if let (Ok(Some(storage)), Ok(value)) = (window().local_storage(), serde_json::to_string(paths))
    {
        let _ = storage.set_item("rozt.catalogExpandedPaths", &value);
    }
}

pub(in crate::app) fn save_catalog_source(source: &str) {
    if let Ok(Some(storage)) = window().local_storage() {
        let _ = storage.set_item("rozt.catalogSource", source);
    }
}

pub(in crate::app) fn save_metadata_columns(columns: &HashSet<String>) {
    if let (Ok(Some(storage)), Ok(value)) =
        (window().local_storage(), serde_json::to_string(columns))
    {
        let _ = storage.set_item("rozt.catalogMetadataColumns", &value);
    }
}

/// Human-facing tab text and its unabridged catalog location. Dataset IDs remain the stable keys
/// used by routes and caches; they are often flattened or prefixed and make poor tab labels.
pub(in crate::app) fn dataset_tab_identity(
    entries: &[DatasetListEntry],
    sources: &[CatalogSource],
    dataset: &crate::catalog::CatalogDatasetKey,
) -> (String, String) {
    let Some(entry) = entries.iter().find(|entry| {
        entry.source_id == dataset.source_id && entry.dataset_id == dataset.dataset_id
    }) else {
        let id = dataset.dataset_id.as_str().to_owned();
        return (id.clone(), id);
    };
    let label = entry
        .path
        .last()
        .filter(|part| !part.is_empty())
        .cloned()
        .unwrap_or_else(|| entry.name.clone());
    if let Some(path) = entry.absolute_path.as_ref() {
        return (label, path.clone());
    }
    let path = entry.path.join("/");
    let source = sources
        .iter()
        .find(|source| source.id == entry.source_id)
        .map(|source| source.display_name.as_str())
        .unwrap_or(entry.source_id.as_str());
    let title = if path.is_empty() {
        source.to_owned()
    } else {
        format!("{source}/{path}")
    };
    (label, title)
}
