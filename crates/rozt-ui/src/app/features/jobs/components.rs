//! Background-job views.
use crate::app::application::jobs::launch_coordinator::JobLaunchCoordinator;
use crate::app::application::jobs::registration_coordinator::RegistrationChannelCoordinator;
use crate::app::application::jobs::upload_coordinator::UploadSubmissionCoordinator;
use crate::app::application::session::Session;
use crate::app::core::job_support::{
    dataset_ids_from_inputs, format_job_timestamp, job_state_name,
};
use crate::app::features::jobs::form_state::{CollectionSourceDraft, JobFormDraftState};
use crate::catalog_choices::{image_dataset_choices, job_kind_for_definition};
use crate::job_form_adapters::{job_form_adapter, JobFormFieldGroup};
use crate::transport::jobs::job_artifact_url;
use crate::ui_capabilities::JobFormCapability;
use crate::ui_capabilities::{
    capability, compiled_capabilities, job_form_available, job_form_for_key, UiCapability,
    UiCapabilityClass,
};
use crate::workspace_presentation::ViewMode;
use crate::workspace_route::{update_workspace_url, WorkspacePage, WorkspaceRoute};
use leptos::prelude::*;
use leptos::task::spawn_local;
use rozt_protocol::{
    JobLifecycleState, JobOutputConflictPolicy, JobOutputTarget, JobSummary, ModelTrainingScope,
    OrthogonalPlane, SamWorkArea,
};
use std::collections::HashMap;
use wasm_bindgen::prelude::*;

#[derive(Clone)]
struct ActiveLearningItem {
    area_id: String,
    area_name: String,
    class_name: String,
    priority: f64,
    reason: String,
}

fn conversion_dataset_name(source_name: &str) -> String {
    let lower = source_name.to_ascii_lowercase();
    let suffix = [
        ".ome.tiff",
        ".ome.tif",
        ".tiff",
        ".tif",
        ".nd2",
        ".czi",
        ".lif",
        ".ims",
        ".lsm",
    ]
    .into_iter()
    .find(|suffix| lower.ends_with(suffix));
    let stem = suffix
        .map(|suffix| &source_name[..source_name.len() - suffix.len()])
        .unwrap_or_else(|| {
            source_name
                .rsplit_once('.')
                .map_or(source_name, |(stem, _)| stem)
        });
    let safe = stem
        .trim()
        .chars()
        .map(|character| match character {
            '/' | '\\' => '_',
            character if character.is_control() => '_',
            character => character,
        })
        .collect::<String>();
    format!("{}.ome.zarr", if safe.is_empty() { "image" } else { &safe })
}

fn conversion_output_path(directory: &str, source_name: &str) -> String {
    let directory = directory.trim().trim_end_matches('/');
    let name = conversion_dataset_name(source_name);
    if directory.is_empty() {
        name
    } else {
        format!("{directory}/{name}")
    }
}

fn valid_output_directory(directory: &str) -> bool {
    let directory = directory.trim();
    let normalized = directory.trim_end_matches('/');
    directory.is_empty()
        || (!directory.starts_with('/')
            && !directory.contains('\\')
            && normalized
                .split('/')
                .all(|part| !part.is_empty() && part != "." && part != ".."))
}

fn unique_conversion_output_paths(names: &[String], directory: &str) -> bool {
    let mut paths = std::collections::HashSet::new();
    names
        .iter()
        .all(|name| paths.insert(conversion_output_path(directory, name)))
}

fn short_id(value: &str) -> &str {
    value.get(..12).unwrap_or(value)
}

fn weighted_dice(values: &[rozt_protocol::ModelEvaluationClass]) -> Option<f64> {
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
            HashMap::<(String, u64), rozt_protocol::SamWorkAreaPublishedResult>::new();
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

fn indexed_strings(values: Vec<String>) -> Vec<(usize, String)> {
    values.into_iter().enumerate().collect()
}

#[component]
pub(in crate::app) fn JobsPage() -> impl IntoView {
    let session = expect_context::<Session>();
    let initial_choices =
        image_dataset_choices(&session.identity.catalog().get_untracked().entries);
    let current_dataset = session.identity.dataset().get_untracked();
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
    let form = JobFormDraftState::new(initial_dataset.clone());
    let selected_dataset = form.input.selected_dataset;
    let selected_inputs = form.input.selected_inputs;
    let output_root = form.output.root;
    let output_name = form.output.name;
    let output_replace = form.output.replace;
    let conversion_files = form.conversion.files;
    let conversion_file_names = form.conversion.file_names;
    let conversion_busy = form.conversion.busy;
    let conversion_progress = form.conversion.progress;
    let launch = JobLaunchCoordinator::new();
    let upload_submission =
        UploadSubmissionCoordinator::new(session.job_store.domain().definitions());
    if !initial_dataset.is_empty() {
        session.refresh_annotation_snapshots(initial_dataset.clone());
    }
    let sam_channel = form.sam.channel;
    let sam_timepoint = form.sam.timepoint;
    let sam_points = form.sam.points;
    let sam_batch = form.sam.batch;
    let sam_window = form.sam.window;
    let sam_overlap = form.sam.overlap;
    let sam_minimum_area = form.sam.minimum_area;
    let sam_z_start = form.sam.z_start;
    let sam_z_end = form.sam.z_end;
    let sam_review_before_publish = form.sam.review_before_publish;
    let bead_distance_cap = form.beads.distance_cap;
    let bead_stained = form.beads.stained;
    let measure_label = form.measurement.label;
    let measure_result = form.measurement.result;
    let measure_channel = form.measurement.channel;
    let measure_timepoint = form.measurement.timepoint;
    let measure_replace = form.measurement.replace;
    let cellpose_result = form.segmentation.cellpose_result;
    let cellpose_channel = form.segmentation.cellpose_channel;
    let stardist_result = form.segmentation.stardist_result;
    let stardist_channel = form.segmentation.stardist_channel;
    let training_snapshot = form.training.snapshot;
    let training_parent = form.training.parent;
    let training_model_id = form.training.model_id;
    let training_display_name = form.training.display_name;
    let training_epochs = form.training.epochs;
    let training_learning_rate = form.training.learning_rate;
    let training_weight_decay = form.training.weight_decay;
    let deployment_alias = form.deployment.alias;
    let deployment_revision = form.deployment.revision;
    let registration_moving = form.registration.moving;
    let registration_channels = form.registration.channels;
    let registration_channel = form.registration.channel;
    let registration_level = form.registration.level;
    let registration_discovery = RegistrationChannelCoordinator::new(
        form.registration.channel_revision,
        form.registration.channels,
        form.registration.channel,
    );
    let collection_id = form.collection.id;
    let collection_name = form.collection.name;
    let collection_sources = form.collection.sources;
    let collection_measurements = form.collection.measurements;
    let collection_embedding_method = form.collection.embedding_method;
    let collection_embedding_features = form.collection.embedding_features;
    let collection_embedding_x = form.collection.embedding_x;
    let collection_embedding_y = form.collection.embedding_y;
    let collection_umap_neighbors = form.collection.umap_neighbors;
    let collection_umap_min_dist = form.collection.umap_min_dist;
    let collection_umap_pca_dimensions = form.collection.umap_pca_dimensions;
    let collection_embedding_dimensions = form.collection.embedding_dimensions;
    let collection_pca_components = form.collection.pca_components;
    let new_job_kind = session.job_store.presentation().form_kind();
    if let Some(launch_id) =
        WorkspaceRoute::parse(&window().location().search().unwrap_or_default()).launch
    {
        let origin = session.identity.origin().get_untracked();
        launch.load(origin.clone(), launch_id, move |draft| {
            let dataset_ids = dataset_ids_from_inputs(&draft.inputs);
            if let Some(kind) = job_kind_for_definition(&draft.definition_id.0) {
                session.job_store.presentation().select_form(kind);
            } else {
                launch.fail(format!(
                    "Job definition {} has no form in this viewer.",
                    draft.definition_id.0
                ));
            }
            form.input.replace_from_launch(dataset_ids.clone());
            if let Some(first) = dataset_ids.first() {
                session.refresh_annotation_snapshots(first.clone());
            }
            if job_kind_for_definition(&draft.definition_id.0) == Some(JobFormCapability::Register)
            {
                registration_moving.set(dataset_ids.iter().skip(1).cloned().collect());
                registration_discovery.refresh(origin, dataset_ids);
            }
        });
    }
    let selected_job_form = move || new_job_kind.get();
    Effect::new(move |_| {
        if selected_job_form().is_some_and(|form| {
            let adapter = job_form_adapter(form);
            adapter.requires_output_root() || adapter.default_output_name.is_some()
        }) && output_root.get().is_empty()
        {
            form.output
                .ensure_root(&session.job_store.domain().output_roots().get());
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
                        if let Some(selected_form) = job_form_for_key(&kind) {
                            session.job_store.presentation().select_form(selected_form);
                            form.select_form(
                                selected_form,
                                &session.job_store.domain().output_roots().get_untracked(),
                                &collection_id.get_untracked(),
                            );
                        } else {
                            session.job_store.presentation().close_form();
                        }
                        if !kind.is_empty() {
                            session.job_store.clear_selection();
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
                                    let definitions = session.job_store.domain().definitions().get();
                                    !entry.job_definitions.iter().any(|required| definitions.iter().any(|definition| definition.id == *required))
                                }>{entry.label}</option>
                            })
                            .collect_view()}
                    </select>
                </label>
                <Show when=move || capability(UiCapability::JobForm(JobFormCapability::Models)).compiled()>
                    <button class="plain-button" on:click=move |_| { session.job_store.presentation().select_form(JobFormCapability::Models); session.job_store.clear_selection(); }>{capability(UiCapability::JobForm(JobFormCapability::Models)).label}</button>
                    <button class="plain-button" on:click=move |_| { session.job_store.presentation().select_form(JobFormCapability::Review); session.job_store.clear_selection(); }>{capability(UiCapability::JobForm(JobFormCapability::Review)).label}</button>
                </Show>
                <button class="plain-button" on:click=move |_| session.refresh_jobs()>"Refresh"</button>
                <Show when=move || session.job_store.domain().jobs().get().iter().any(|job| job.capabilities.can_clear)>
                    <button class="plain-button danger"
                        title="Remove completed job records and logs; published outputs remain"
                        on:click=move |_| session.clear_completed_jobs()>"Clear completed"</button>
                </Show>
            </div>
            <div class="jobs-layout">
                <div class="job-list">
                    <Show when=move || session.job_store.domain().pending_submission().get().is_some()>
                        {move || session.job_store.domain().pending_submission().get().map(|pending| view! {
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
                    <Show when=move || session.job_store.domain().jobs().get().is_empty() && session.job_store.domain().pending_submission().get().is_none()>
                        <div class="jobs-empty">"No jobs yet."</div>
                    </Show>
                    <For each=move || session.job_store.domain().jobs().get() key=|job| (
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
                                session.job_store.domain().jobs().get().into_iter().find(|job| job.id == id)
                            });
                            let active_id = job.id.clone();
                            let select_id = job.id.clone();
                            view! {
                                <button class="job-row" class:active=move || session.job_store.presentation().selected().get().as_ref().is_some_and(|detail| detail.summary.id == active_id) on:click={
                                    move |_| {
                                        session.job_store.presentation().close_form();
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
                                    <progress max="1" value=move || row_job.get().and_then(|job| {
                                        let p = job.progress;
                                        (p.total > 0).then(|| (p.completed.min(p.total) as f64 / p.total as f64).to_string())
                                    })></progress>
                                </button>
                            }
                    }/>
                </div>
                <div class="job-detail">
                    <Show when=move || launch.loading.get()>
                        <div class="job-new-detail"><p class="hint">"Loading selected images…"</p></div>
                    </Show>
                    <Show when=move || launch.error.get().is_some()>
                        <div class="error">{move || launch.error.get().unwrap_or_default()}</div>
                    </Show>
                    <Show when=move || session.shell.error_projection().get().is_some()>
                        <div class="error job-submission-error" role="alert">
                            {move || session.shell.error_projection().get().unwrap_or_default()}
                        </div>
                    </Show>
                    <Show when=move || new_job_kind.get().is_some_and(|form| {
                        job_form_available(form, session.job_store.domain().definitions().get().iter().map(|definition| definition.id.as_str()))
                    })>
                        <div class="job-new-detail">
                    <Show when=move || selected_job_form().is_some_and(|form| job_form_adapter(form).has_field(JobFormFieldGroup::Input))>
                        <fieldset class="job-form-section">
                            <legend>"Input"</legend>
                            <p>"Choose the image this job reads. Registration uses this as the fixed reference round."</p>
                            <label class="job-wide-field">{move || if selected_job_form().is_some_and(|form| job_form_adapter(form).accepts_multiple_datasets()) { "Add image" } else { "Dataset" }}
                                <select on:change=move |ev| {
                                    let dataset = event_target_value(&ev);
                                    form.input.select(dataset.clone(), new_job_kind.get_untracked().is_some_and(|form| job_form_adapter(form).accepts_multiple_datasets()));
                                    if new_job_kind.get_untracked() == Some(JobFormCapability::Collection) {
                                        collection_sources.update(|sources| {
                                            if let Some(first) = sources.first_mut() { first.dataset = dataset.clone(); }
                                        });
                                    }
                                    if !dataset.is_empty() { session.refresh_annotation_snapshots(dataset.clone()); }
                                    if new_job_kind.get_untracked() == Some(JobFormCapability::Register) {
                                        let mut datasets = vec![dataset];
                                        datasets.extend(registration_moving.get_untracked());
                                        registration_discovery.refresh(session.identity.origin().get_untracked(), datasets);
                                    }
                                }>
                                    <option value="" prop:selected=move || selected_dataset.get().is_empty()>"Select dataset…"</option>
                                    <For each=move || image_dataset_choices(&session.identity.catalog().get().entries) key=|choice| choice.dataset_id.clone() children=move |choice| {
                                        let selected_name = choice.dataset_id.clone();
                                        view! { <option value=choice.dataset_id prop:selected=move || selected_dataset.get() == selected_name>{choice.label}</option> }
                                    }/>
                                </select>
                            </label>
                            <Show when=move || selected_job_form().is_some_and(|form| matches!(job_form_adapter(form).datasets, crate::job_form_adapters::DatasetCardinality::OneOrMoreIndependent))>
                                <div class="job-input-list">
                                    <For each=move || selected_inputs.get() key=|dataset| dataset.clone() children=move |dataset| {
                                        let dataset_id = StoredValue::new(dataset.clone());
                                        view! {
                                            <span class="job-input-chip">
                                                {move || image_dataset_choices(&session.identity.catalog().get().entries).into_iter()
                                                    .find(|choice| choice.dataset_id == dataset_id.get_value())
                                                    .map(|choice| choice.label).unwrap_or_else(|| dataset_id.get_value())}
                                                <button type="button" title="Remove input" on:click=move |_| {
                                                    let id = dataset_id.get_value();
                                                    form.input.remove(&id);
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
                    <Show when=move || !session.job_store.domain().output_roots().get().is_empty()
                        && selected_job_form().is_some_and(|form| job_form_adapter(form).has_field(JobFormFieldGroup::Output))>
                        <fieldset class="job-form-section">
                            <legend>"Output"</legend>
                            <p>{move || selected_job_form().and_then(|form| job_form_adapter(form).output_presentation).map(|output| output.description).unwrap_or_default()}</p>
                        <div class="job-output-target">
                            <label>"Output"
                                <select prop:value=move || output_root.get() on:change=move |ev| output_root.set(event_target_value(&ev))>
                                    <option value="" disabled=move || selected_job_form().is_some_and(|form| job_form_adapter(form).requires_output_root())>{move || if selected_job_form().is_some_and(|form| job_form_adapter(form).requires_output_root()) { "Select output location…" } else { "Input dataset" }}</option>
                                    <For each=move || session.job_store.domain().output_roots().get() key=|root| root.id.clone() children=move |root| view! {
                                        <option value=root.id.clone()>{root.display_name}</option>
                                    }/>
                                </select>
                            </label>
                            <Show when=move || !output_root.get().is_empty()>
                                <label>{move || selected_job_form().and_then(|form| job_form_adapter(form).output_presentation).map(|output| output.name_label).unwrap_or("Dataset name")}
                                    <input placeholder=move || selected_job_form().and_then(|form| job_form_adapter(form).output_presentation).map(|output| output.placeholder).unwrap_or("result.ome.zarr") prop:value=move || output_name.get()
                                        on:input=move |ev| output_name.set(event_target_value(&ev))/>
                                </label>
                                <label><input type="checkbox" prop:checked=move || output_replace.get()
                                    on:change=move |ev| output_replace.set(event_target_checked(&ev))/>" Replace existing dataset"</label>
                            </Show>
                        </div>
                        </fieldset>
                    </Show>
                    <Show when=move || job_form_available(JobFormCapability::Convert, session.job_store.domain().definitions().get().iter().map(|definition| definition.id.as_str()))>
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
                                    let origin = session.identity.origin().get_untracked();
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
                                            match upload_submission.submit_conversion(origin.clone(), file, output, conversion_progress, index + 1, total).await {
                                                Ok(job) => queued.push(job),
                                                Err(message) => errors.push(format!("{source_name}: {message}")),
                                            }
                                        }
                                        conversion_busy.set(false);
                                        session.refresh_jobs();
                                        if errors.is_empty() {
                                            conversion_progress.set(format!("Queued {} conversion job{}", queued.len(), if queued.len() == 1 { "" } else { "s" }));
                                            session.job_store.presentation().close_form();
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
                    <Show when=move || job_form_available(JobFormCapability::Collection, session.job_store.domain().definitions().get().iter().map(|definition| definition.id.as_str()))>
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
                                                <For each=move || image_dataset_choices(&session.identity.catalog().get().entries) key=|choice| choice.dataset_id.clone() children={ let chosen=source.dataset.clone(); move |choice| { let selected=choice.dataset_id==chosen; view!{<option value=choice.dataset_id prop:selected=selected>{choice.label}</option>} } }/>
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
                                    if let Some((first_dataset, payload)) = form.collection.payload() {
                                        session.build_collection_job(first_dataset, payload, form.output.target());
                                    }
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
                                        session.resources.segmentation().models().get().into_iter()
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
                            <For each=move || session.resources.segmentation().models().get() key=|model| model.revision_id.clone() children=move |model| {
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
                    <Show when=move || job_form_available(JobFormCapability::Register, session.job_store.domain().definitions().get().iter().map(|definition| definition.id.as_str()))>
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
                                                registration_discovery.refresh(session.identity.origin().get_untracked(), datasets);
                                            }>
                                                <option value="" prop:selected=selected.is_empty()>"Select dataset…"</option>
                                                <For each=move || image_dataset_choices(&session.identity.catalog().get().entries) key=|choice| choice.dataset_id.clone() children={
                                                    let selected = selected.clone();
                                                    move |choice| { let chosen = choice.dataset_id == selected; view! { <option value=choice.dataset_id prop:selected=chosen>{choice.label}</option> } }
                                                }/>
                                            </select></label>
                                            <button class="plain-button" disabled=move || registration_moving.get().len() == 1 on:click=move |_| {
                                                registration_moving.update(|rounds| { if index < rounds.len() { rounds.remove(index); } });
                                                let mut datasets = vec![selected_dataset.get_untracked()];
                                                datasets.extend(registration_moving.get_untracked());
                                                registration_discovery.refresh(session.identity.origin().get_untracked(), datasets);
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
                                    session.register_merge_job(selected_dataset.get_untracked(),
                                        form.registration.payload(), form.output.target());
                                }>"Register and merge"</button>
                        </div>
                    </Show>
                    <div class="job-submit-panel selected" class:hidden=move || selected_job_form() != Some(JobFormCapability::Review)><h2>"Active learning queue"</h2>
                        <Show
                            when=move || session.identity.dataset().get().as_ref() == Some(&selected_dataset.get())
                            fallback=move || view! { <div class="hint">"Open this dataset to build its review queue from durable SAM work areas."</div> }
                        >
                            <div class="active-learning-list">
                                <For
                                    each=move || active_learning_items(session.resources.segmentation().work_areas().get())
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
                                                    let view = session.resources.segmentation().work_areas().get_untracked().iter()
                                                        .find(|area| area.id == area_id)
                                                        .map(|area| match area.plane { OrthogonalPlane::Xy => ViewMode::Xy, OrthogonalPlane::Xz => ViewMode::Xz, OrthogonalPlane::Yz => ViewMode::Yz })
                                                        .unwrap_or(ViewMode::Xy);
                                                    session.sam_actions().select_sam_work_area(Some(area_id.clone()));
                                                    session.set_view_mode(view);
                                                    session.route.apply(crate::app::core::route_store::RouteCommand::PageOpened(WorkspacePage::Dataset));
                                                    if let Some(dataset) = session.identity.dataset().get_untracked() {
                                                        update_workspace_url(WorkspacePage::Dataset, Some(&dataset), None);
                                                    }
                                                }>"Review"</button>
                                            </div>
                                        }
                                    }
                                />
                                <Show when=move || active_learning_items(session.resources.segmentation().work_areas().get()).is_empty()>
                                    <div class="hint">"No saved SAM proposals or accepted labels are available to rank yet."</div>
                                </Show>
                            </div>
                        </Show>
                    </div>
                    <Show when=move || job_form_available(JobFormCapability::Train, session.job_store.domain().definitions().get().iter().map(|definition| definition.id.as_str()))>
                        <div class="job-submit-panel selected" class:hidden=move || selected_job_form() != Some(JobFormCapability::Train)><h2>"Train SAM decoder"</h2>
                            <p class="job-form-intro">"Create a new model revision from an immutable set of corrected labels. The parent supplies the encoder and starting decoder weights."</p>
                            <div class="job-submit-grid">
                                <label>"Snapshot"
                                    <select on:change=move |ev| training_snapshot.set(event_target_value(&ev))>
                                        <option value="">"Select immutable snapshot"</option>
                                        <For each=move || session.resources.segmentation().snapshots().get() key=|snapshot| snapshot.snapshot_id.clone() children=move |snapshot| {
                                            let id = snapshot.snapshot_id.clone();
                                            view! { <option value=id>{format!("{} · {} objects · {}", snapshot.name, snapshot.sample_count, snapshot.annotation_type_names.join(", "))}</option> }
                                        }/>
                                    </select>
                                </label>
                                <label>"Parent model"
                                    <select on:change=move |ev| training_parent.set(event_target_value(&ev))>
                                        <option value="">"Select model revision"</option>
                                        <For each=move || {
                                            session.resources.segmentation().models().get().into_iter()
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
                                        _ => session.identity.dataset().get_untracked().unwrap_or_default(),
                                    };
                                    if !dataset.is_empty() {
                                        session.train_sam_decoder_job(dataset, form.training.payload());
                                    }
                                }>"Train model"</button>
                        </div>
                    </Show>
                    <Show when=move || job_form_available(JobFormCapability::Sam, session.job_store.domain().definitions().get().iter().map(|definition| definition.id.as_str()))>
                        <div class="job-submit-panel selected" class:hidden=move || selected_job_form() != Some(JobFormCapability::Sam)><h2>"Whole-image SAM"</h2>
                            <p class="job-form-intro">"Segment a channel across a Z range with overlapping windows. Review keeps the result private until it is accepted."</p>
                            <div class="job-submit-grid">
                                <h3 class="job-grid-heading">"Image and result"</h3>
                                <label>"Result"<input aria-label="SAM result name" prop:value=move || session.resources.segmentation().result_name().get() on:input=move |ev| session.resources.segmentation().apply(crate::app::services::segmentation_store::SegmentationCommand::ResultNamed(event_target_value(&ev)))/></label>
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
                            <button class="accent-button" disabled=move || session.readonly() || session.identity.dataset_locators().get().is_empty() || session.resources.segmentation().result_name().get().trim().is_empty()
                                || (!output_root.get().is_empty() && output_name.get().trim().is_empty())
                                on:click=move |_| {
                                    let dataset = match selected_dataset.get_untracked() {
                                        value if !value.is_empty() => value,
                                        _ => session.identity.dataset_locators().get_untracked().into_iter().next().unwrap_or_default(),
                                    };
                                    if !dataset.is_empty() { session.whole_image_sam_job(dataset,
                                        form.sam.payload(session.resources.segmentation().result_name().get_untracked()),
                                        form.output.target()); }
                                }>"Run whole-image SAM"</button>
                        </div>
                    </Show>
                    <Show when=move || job_form_available(JobFormCapability::Cellpose, session.job_store.domain().definitions().get().iter().map(|definition| definition.id.as_str()))>
                        <div class="job-submit-panel selected" class:hidden=move || selected_job_form() != Some(JobFormCapability::Cellpose)><h2>"Cellpose"</h2>
                            <p class="job-form-intro">"Run the server-configured Cellpose model and save its instance labels and object table."</p>
                            <div class="job-submit-grid">
                                <label>"Result"<input prop:value=move || cellpose_result.get()
                                    on:input=move |ev| cellpose_result.set(event_target_value(&ev))/></label>
                                <label>"Channel"<input type="number" min="0" prop:value=move || cellpose_channel.get().to_string()
                                    on:change=move |ev| set_u32_signal(cellpose_channel, &ev)/></label>
                            </div>
                            <button class="accent-button" disabled=move || session.readonly() || session.identity.dataset_locators().get().is_empty() || cellpose_result.get().trim().is_empty()
                                || (!output_root.get().is_empty() && output_name.get().trim().is_empty())
                                on:click=move |_| {
                                    let dataset = match selected_dataset.get_untracked() { value if !value.is_empty() => value,
                                        _ => session.identity.dataset_locators().get_untracked().into_iter().next().unwrap_or_default() };
                                    if !dataset.is_empty() { session.cellpose_job(dataset,
                                        form.segmentation.cellpose_payload(), form.output.target()); }
                                }>"Run Cellpose"</button>
                        </div>
                    </Show>
                    <Show when=move || job_form_available(JobFormCapability::Stardist, session.job_store.domain().definitions().get().iter().map(|definition| definition.id.as_str()))>
                        <div class="job-submit-panel selected" class:hidden=move || selected_job_form() != Some(JobFormCapability::Stardist)><h2>"StarDist"</h2>
                            <p class="job-form-intro">"Run the server-configured StarDist model and save its instance labels and object table."</p>
                            <div class="job-submit-grid">
                                <label>"Result"<input prop:value=move || stardist_result.get()
                                    on:input=move |ev| stardist_result.set(event_target_value(&ev))/></label>
                                <label>"Channel"<input type="number" min="0" prop:value=move || stardist_channel.get().to_string()
                                    on:change=move |ev| set_u32_signal(stardist_channel, &ev)/></label>
                            </div>
                            <button class="accent-button" disabled=move || session.readonly() || session.identity.dataset_locators().get().is_empty() || stardist_result.get().trim().is_empty()
                                || (!output_root.get().is_empty() && output_name.get().trim().is_empty())
                                on:click=move |_| {
                                    let dataset = match selected_dataset.get_untracked() { value if !value.is_empty() => value,
                                        _ => session.identity.dataset_locators().get_untracked().into_iter().next().unwrap_or_default() };
                                    if !dataset.is_empty() { session.stardist_job(dataset,
                                        form.segmentation.stardist_payload(), form.output.target()); }
                                }>"Run StarDist"</button>
                        </div>
                    </Show>
                    <Show when=move || job_form_available(JobFormCapability::Beads, session.job_store.domain().definitions().get().iter().map(|definition| definition.id.as_str()))>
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
                            <button class="accent-button" disabled=move || { session.readonly() || session.job_store.domain().pending_submission().get().is_some() || selected_inputs.get().is_empty()
                                || !bead_distance_cap.get().is_finite() || bead_distance_cap.get() <= 0.0 || bead_distance_cap.get() > 100000.0 }
                                on:click=move |_| {
                                    let payload = serde_json::json!({"distanceCapUm":bead_distance_cap.get_untracked(), "stainedEpithelium":bead_stained.get_untracked()});
                                    match job_form_adapter(JobFormCapability::Beads).prepare_submission(selected_inputs.get_untracked(), &payload) {
                                        Ok(submission) => session.submit_job_batch(submission.definition_id, submission.datasets, submission.payload, launch.draft.get_untracked()),
                                        Err(error) => session.fail(error),
                                    }
                                }>{move || format!("Analyze {} image{}", selected_inputs.get().len(), if selected_inputs.get().len() == 1 { "" } else { "s" })}</button>
                        </div>
                    </Show>
                    <Show when=move || job_form_available(JobFormCapability::Measure, session.job_store.domain().definitions().get().iter().map(|definition| definition.id.as_str()))>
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
                            <button class="accent-button" disabled=move || session.readonly() || session.job_store.domain().pending_submission().get().is_some() || selected_inputs.get().is_empty()
                                || measure_label.get().trim().is_empty() || measure_result.get().trim().is_empty()
                                on:click=move |_| {
                                    let payload = form.measurement.payload();
                                    match job_form_adapter(JobFormCapability::Measure).prepare_submission(selected_inputs.get_untracked(), &payload) {
                                        Ok(submission) => session.submit_job_batch(submission.definition_id, submission.datasets, submission.payload, launch.draft.get_untracked()),
                                        Err(error) => session.fail(error),
                                    }
                                }>{move || format!("Measure labels in {} image{}", selected_inputs.get().len(), if selected_inputs.get().len() == 1 { "" } else { "s" })}</button>
                        </div>
                    </Show>
                        </div>
                    </Show>
                    <Show when=move || new_job_kind.get().is_some_and(|form|
                        !job_form_available(form, session.job_store.domain().definitions().get().iter().map(|definition| definition.id.as_str()))
                    )>
                        <div class="capability-unavailable" data-capability=move || new_job_kind.get().map(|form| format!("job-form.{}", form.key())).unwrap_or_default()>
                            <h2>"Unavailable job form"</h2>
                            <p>"This saved form is not included in this browser build or its server job definition is not installed."</p>
                            <code>{move || new_job_kind.get().map(|form| format!("job-form.{}", form.key())).unwrap_or_default()}</code>
                        </div>
                    </Show>
                    <Show when=move || new_job_kind.get().is_none()>
                    {move || session.job_store.presentation().selected().get().map(|detail| {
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
                                .into_iter().map(|name| (name, job_artifact_url(&session.identity.origin().get_untracked(), &detail.summary.id, name))).collect::<Vec<_>>()
                        });
                        let movie_artifact = (detail.summary.definition_id == "movie.render" && detail.summary.state == JobLifecycleState::Succeeded)
                            .then(|| detail.result.as_ref()?.artifact()?.strip_prefix("artifacts/").map(str::to_owned)).flatten();
                        let movie_download = movie_artifact.as_ref().map(|name| job_artifact_url(&session.identity.origin().get_untracked(), &detail.summary.id, name));
                        let movie_manifest = movie_artifact.as_ref().map(|_| job_artifact_url(&session.identity.origin().get_untracked(), &detail.summary.id, "movie.json"));
                        let movie_poster = movie_artifact.as_ref().map(|_| job_artifact_url(&session.identity.origin().get_untracked(), &detail.summary.id, "poster.png"));
                        let movie_live_preview = (detail.summary.definition_id == "movie.render" && !terminal).then(|| {
                            format!("{}?v={}", job_artifact_url(&session.identity.origin().get_untracked(), &detail.summary.id, "preview.png"), detail.summary.progress.completed)
                        });
                        let result_text = detail.result.as_ref().map(|result| serde_json::to_string_pretty(result).unwrap_or_default());
                        let has_result_text = result_text.is_some();
                        let output_dataset = StoredValue::new(
                            detail
                                .result
                                .as_ref()
                                .and_then(rozt_protocol::JobResultDocument::output_dataset)
                                .map(rozt_protocol::DatasetId::as_str)
                                .unwrap_or(&detail.summary.input_dataset.0)
                                .to_owned(),
                        );
                        let cleanup = detail.cleanup.clone();
                        let search_link = (detail.summary.definition_id == crate::app::application::search_status::SEARCH_JOB_DEFINITION
                            && capability(UiCapability::WorkspacePage(WorkspacePage::Search)).compiled())
                            .then(|| serde_json::from_value::<rozt_search_status::api::SearchJobPayload>(detail.manifest.payload.clone()).ok())
                            .flatten()
                            .map(|payload| {
                                let route = WorkspaceRoute::search_job(&payload, &detail.summary.id);
                                let href = format!("?{}", route.query());
                                view! { <a class="accent-button" href=href>"Open search run"</a> }
                            });
                        let viewer_links = detail.viewer_links.clone();
                        let viewer_links_view = (!viewer_links.is_empty()).then(|| view! {
                            <section class="job-viewer-links">
                                <h3>"View results"</h3>
                                <div class="row">{viewer_links.into_iter().map(|link| {
                                    if let Some(url)=link.shared_view_url { view!{<a class="accent-button" href=url>{link.label}</a>}.into_any() }
                                    else if let Some(collection)=link.collection_id { view!{<button class="accent-button" on:click=move |_|session.analysis_actions.open_collection(collection.clone())>{link.label}</button>}.into_any() }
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
                            {(!detail.summary.worker_samples.is_empty()).then(|| {
                                let workers = detail.summary.worker_samples.clone();
                                view! {
                                    <section class="job-workers">
                                        <h3>"Workers at last sample"</h3>
                                        <div style="overflow-x:auto">
                                            <table>
                                                <thead><tr>
                                                    <th>"Host"</th><th>"Worker"</th><th>"CPUs"</th>
                                                    <th>"Leased"</th><th>"Done"</th><th>"Failed attempts"</th><th>"Contact age"</th>
                                                </tr></thead>
                                                <tbody>{workers.into_iter().map(|w| view! {
                                                    <tr>
                                                        <td>{w.host}</td><td>{w.id}</td>
                                                        <td>{w.cpus.map(|n| n.to_string()).unwrap_or_else(|| "—".into())}</td>
                                                        <td>{w.leased}</td><td>{w.completed}</td><td>{w.failed_attempts}</td>
                                                        <td>{format!("{:.1} s", w.since_contact_ms as f64 / 1000.)}</td>
                                                    </tr>
                                                }).collect_view()}</tbody>
                                            </table>
                                        </div>
                                        <div class="hint">"Leases include prefetched tasks. Counts start when a worker joins."</div>
                                    </section>
                                }
                            })}
                            {search_link}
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
                                <pre>{move || session.job_store.presentation().selected_stdout().get()}</pre>
                            </details>
                            <details class="job-log-section" on:toggle=move |_| session.load_job_diagnostics(id_stderr_load.clone())>
                                <summary>"Standard error"</summary>
                                <div class="job-section-heading">
                                    <button class="plain-button" on:click=move |_| session.download_job_log(id_stderr.clone(), "stderr")>"Download"</button>
                                </div>
                                <Show when=move || !session.job_store.presentation().selected_stderr().get().is_empty() fallback=|| view! { <div class="hint">"No error output."</div> }>
                                    <pre class="error">{move || session.job_store.presentation().selected_stderr().get()}</pre>
                                </Show>
                            </details>
                            <details on:toggle=move |_| session.load_job_diagnostics(id_events_load.clone())><summary>"Blockflow events"</summary>
                                <ol class="job-event-list">{move || session.job_store.presentation().selected_events().get().into_iter().map(|event| {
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

fn format_bytes(bytes: u64) -> String {
    const GIB: u64 = 1024 * 1024 * 1024;
    const MIB: u64 = 1024 * 1024;
    if bytes >= GIB {
        format!("{:.1} GiB", bytes as f64 / GIB as f64)
    } else {
        format!("{:.1} MiB", bytes as f64 / MIB as f64)
    }
}
