//! Independent background-job request, projection, and socket lifecycle.
//!
//! This transport remains compiled when the Jobs page is absent: dataset opening can submit a
//! pyramid job, movie tools submit render jobs, and retained jobs must keep receiving projection
//! events. Optional forms and diagnostics live in `components.rs`; revision ordering belongs to
//! the native `job_projection` reducer.
use super::requests::SessionRequestAuthority;
use super::resources::JobContextAuthority;
use super::shell_controller::SessionShellController;
use crate::app::core::job_support::{
    close_job_diagnostic_sections, dataset_ids_from_inputs, job_dataset_inputs,
};
use crate::app::services::http_client::{delete_route, download_bytes, get_route, post_route};
use crate::app::services::job_store::{JobStore, PendingJobSubmission, PyramidJobView};
use crate::app::services::socket::Socket;
use crate::catalog_choices::job_kind_for_definition;
use crate::transport::jobs::jobs_socket_url;
use crate::workspace_route::{update_workspace_url, WorkspacePage};
use leptos::prelude::*;
use leptos::task::spawn_local;
use newvolim_protocol::{
    AuthSession, BuildCollectionJob, BuildPyramidJob, CellposeJob, DatasetList, JobDefinition,
    JobProjectionEvent, RegisterMergeJob, SamWholeImageJob, StardistJob, TrainSamDecoderJob,
};
use newvolim_protocol::{
    BuildCollectionJobPayload, CellposeJobPayload, JobBatchSubmission, JobDefinitionId,
    JobDefinitionVersion, JobLaunchDraft, JobLifecycleState, JobOutputConflictPolicy,
    JobOutputTarget, JobSummary, ModelAliasRequest, ModelArchiveRequest, RegisterMergeJobPayload,
    RequestedJobResources, RequestedOutputPlacement, SamWholeImageJobPayload, StardistJobPayload,
    TrainSamDecoderJobPayload,
};
use std::{cell::RefCell, collections::HashSet, rc::Rc};
use wasm_bindgen::prelude::*;

#[derive(Clone)]
pub(in crate::app) enum JobEffect {
    ApplyDatasetList(DatasetList),
    RefreshObjectReviews,
    RefreshLabelReviews,
    RefreshSegmentMaps,
    RefreshLayers,
    RefreshFeatures,
    ReloadDataset,
    OpenDataset(String),
}

#[derive(Clone, Copy)]
pub(in crate::app) struct JobController {
    origin: ReadSignal<String>,
    dataset: ReadSignal<Option<String>>,
    auth_session: ReadSignal<Option<AuthSession>>,
    requests: SessionRequestAuthority,
    contexts: JobContextAuthority,
    store: JobStore,
    shell: SessionShellController,
    effects: Callback<JobEffect>,
}

impl JobController {
    pub(in crate::app) fn new(
        origin: ReadSignal<String>,
        dataset: ReadSignal<Option<String>>,
        auth_session: ReadSignal<Option<AuthSession>>,
        requests: SessionRequestAuthority,
        contexts: JobContextAuthority,
        store: JobStore,
        shell: SessionShellController,
        effects: Callback<JobEffect>,
    ) -> Self {
        Self {
            origin,
            dataset,
            auth_session,
            requests,
            contexts,
            store,
            shell,
            effects,
        }
    }

    fn accepts_connection(self, generation: u64, origin: &str) -> bool {
        self.requests.accepts_connection(generation) && self.origin.get_untracked() == origin
    }

    fn fail(self, message: impl Into<String>) {
        self.shell.fail(message);
    }

    fn clear_ui_error(self) {
        self.shell.clear_error();
    }

    fn set_ui_status(self, message: impl Into<String>) {
        self.shell.status(message);
    }

    fn emit(self, effect: JobEffect) {
        self.effects.run(effect);
    }

    pub(in crate::app) fn refresh_jobs(self) {
        let context = self.contexts.capture();
        if !self.store.requests().begin_refresh() {
            return;
        }
        let origin = self.origin.get_untracked();
        let connection_generation = self.requests.connection_generation();
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let definitions = match crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::JobDefinitions,
            >(&origin, &empty, &empty)
            {
                Ok(target) => get_route(&target).await,
                Err(error) => Err(error.into()),
            };
            let output_roots = match crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::JobsOutputRoots,
            >(&origin, &empty, &empty)
            {
                Ok(target) => get_route(&target).await,
                Err(error) => Err(error.into()),
            };
            let datasets = match crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::ListDatasets,
            >(&origin, &empty, &empty)
            {
                Ok(target) => get_route(&target).await,
                Err(error) => Err(error.into()),
            };
            let models = match crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::ModelsList,
            >(&origin, &empty, &empty)
            {
                Ok(target) => get_route(&target).await,
                Err(error) => Err(error.into()),
            };
            // Fetch volatile summaries last. Definitions, the catalog and models can take much
            // longer, and an early job snapshot must not overwrite newer websocket state.
            let projection = match crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::JobProjection,
            >(&origin, &empty, &empty)
            {
                Ok(target) => get_route(&target).await,
                Err(error) => Err(error.into()),
            };
            if !self.accepts_connection(connection_generation, &origin) {
                return;
            }
            match (projection, definitions, output_roots, datasets, models) {
                (Ok(projection), Ok(definitions), Ok(output_roots), Ok(datasets), Ok(models)) => {
                    let jobs = self
                        .store
                        .apply_projection(projection)
                        .unwrap_or_else(|| self.store.domain().jobs().get_untracked());
                    let active_preview = self
                        .store
                        .presentation()
                        .label_preview()
                        .get_untracked()
                        .map(|preview| preview.job_id);
                    let active_preview_state = active_preview
                        .as_ref()
                        .and_then(|id| jobs.iter().find(|job| &job.id == id).map(|job| job.state));
                    if self
                        .store
                        .domain()
                        .pending_submission()
                        .get_untracked()
                        .is_some_and(|pending| {
                            !pending.expected_job_ids.is_empty()
                                && pending
                                    .expected_job_ids
                                    .iter()
                                    .all(|id| jobs.iter().any(|job| &job.id == id))
                        })
                    {
                        self.store.domain().clear_submission();
                    }
                    self.track_pyramid_job(&jobs);
                    self.refresh_completed_in_place_job_outputs(&jobs);
                    self.store
                        .domain()
                        .catalog_loaded(definitions, output_roots);
                    context.segmentation().apply(
                        crate::app::services::segmentation_store::SegmentationCommand::ModelsLoaded(
                            models,
                        ),
                    );
                    self.emit(JobEffect::ApplyDatasetList(datasets));
                    if let Some(id) = active_preview {
                        if matches!(
                            active_preview_state,
                            Some(
                                JobLifecycleState::Starting
                                    | JobLifecycleState::Running
                                    | JobLifecycleState::Paused
                                    | JobLifecycleState::AwaitingReview
                            )
                        ) {
                            if active_preview_state == Some(JobLifecycleState::AwaitingReview) {
                                let preview = crate::transport::core::route_target::<
                                    newvolim_api_contracts::endpoints::JobsPreview,
                                >(
                                    &origin,
                                    &newvolim_api_contracts::endpoints::JobPath { id: id.clone() },
                                    &newvolim_protocol::NoParameters {},
                                );
                                if let Ok(preview) = match preview {
                                    Ok(target) => get_route(&target).await,
                                    Err(error) => Err(error.into()),
                                } {
                                    if self.accepts_connection(connection_generation, &origin) {
                                        self.store.presentation().label_preview_opened(preview);
                                    } else {
                                        return;
                                    }
                                }
                            }
                            context
                                .runtime()
                                .apply(crate::app::services::dataset_tab_session::DatasetRuntimeCommand::TilesInvalidated);
                        } else {
                            self.store.presentation().clear_label_preview();
                        }
                    }
                    // A selected job has its own lightweight progress/detail poll. Re-selecting it
                    // here would restart that poll and re-download its logs on every notification.
                }
                (Err(message), _, _, _, _)
                | (_, Err(message), _, _, _)
                | (_, _, Err(message), _, _)
                | (_, _, _, Err(message), _)
                | (_, _, _, _, Err(message)) => self.fail(message.to_string()),
            }
            self.store.requests().finish_refresh();
        });
    }

    /// Recover the authoritative revisioned projection after reconnect. Normal updates arrive as
    /// websocket deltas and never trigger a list/detail poll.
    pub(in crate::app) fn refresh_job_projection(self) {
        let origin = self.origin.get_untracked();
        let connection_generation = self.requests.connection_generation();
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let result = match crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::JobProjection,
            >(&origin, &empty, &empty)
            {
                Ok(target) => get_route(&target).await,
                Err(error) => Err(error.into()),
            };
            if !self.accepts_connection(connection_generation, &origin) {
                return;
            }
            match result {
                Ok(event) => self.apply_job_projection(event),
                Err(message) => self.fail(message.to_string()),
            }
        });
    }

    pub(in crate::app) fn apply_job_projection(self, event: JobProjectionEvent) {
        let context = self.contexts.capture();
        let dataset_changes = event.dataset_changes.clone();
        if let Some(identity) = context.workspace().identity.get_untracked() {
            let mut object_reviews = false;
            let mut label_reviews = false;
            let mut segment_maps = false;
            for change in dataset_changes
                .into_iter()
                .filter(|change| change.dataset_id == identity.dataset_id)
            {
                match change.kind {
                    newvolim_protocol::DatasetChangeKind::ObjectReview => object_reviews = true,
                    newvolim_protocol::DatasetChangeKind::LabelReview => label_reviews = true,
                    newvolim_protocol::DatasetChangeKind::SegmentMap => segment_maps = true,
                }
            }
            if object_reviews {
                self.emit(JobEffect::RefreshObjectReviews);
            }
            if label_reviews {
                self.emit(JobEffect::RefreshLabelReviews);
            }
            if segment_maps {
                self.emit(JobEffect::RefreshSegmentMaps);
            }
        }
        // Dataset invalidations are idempotent audits, not job-list deltas. Process them even when
        // a racing HTTP projection already advanced the job revision past this socket frame.
        let Some(jobs) = self.store.apply_projection(event) else {
            return;
        };
        if self
            .store
            .domain()
            .pending_submission()
            .get_untracked()
            .is_some_and(|pending| {
                !pending.expected_job_ids.is_empty()
                    && pending
                        .expected_job_ids
                        .iter()
                        .all(|id| jobs.iter().any(|job| &job.id == id))
            })
        {
            self.store.domain().clear_submission();
        }
        self.track_pyramid_job(&jobs);
        self.refresh_completed_in_place_job_outputs(&jobs);
    }

    /// Reconcile an active dataset after any job which mutates it in place. Output placement is
    /// the contract; enumerating definition IDs here made new producers silently miss refreshes.
    pub(in crate::app) fn refresh_completed_in_place_job_outputs(self, jobs: &[JobSummary]) {
        let Some(active) = self.dataset.get_untracked() else {
            return;
        };
        let mut refresh = false;
        for job in jobs {
            if job.state != JobLifecycleState::Succeeded
                || job.input_dataset.0 != active
                || !matches!(job.output, JobOutputTarget::InInputDataset { .. })
                || self.store.domain().output_seen(&job.id)
            {
                continue;
            }
            self.store.domain().mark_output_seen(job.id.clone());
            refresh = true;
        }
        if !refresh {
            return;
        }
        self.emit(JobEffect::RefreshLayers);
        self.emit(JobEffect::RefreshFeatures);

        // Publication and cache invalidation are ordered on the server, but a proxy or an older
        // server can briefly return the prior manifest. One bounded reconciliation pass avoids
        // leaving the tab stale without introducing an ongoing poll.
        spawn_local(async move {
            gloo_timers::future::TimeoutFuture::new(750).await;
            if self.dataset.get_untracked().as_deref() == Some(active.as_str()) {
                self.emit(JobEffect::RefreshFeatures);
            }
        });
    }

    pub(in crate::app) fn set_model_alias(self, alias: String, revision_id: String) {
        let context = self.contexts.capture();
        let origin = self.origin.get_untracked();
        let connection_generation = self.requests.connection_generation();
        let mutation_generation = self.store.requests().begin_model_mutation();
        self.clear_ui_error();
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let target = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::ModelsAliasSet,
            >(&origin, &empty, &empty);
            let result = match target {
                Ok(target) => post_route(&target, &ModelAliasRequest { alias, revision_id }).await,
                Err(error) => Err(error.into()),
            };
            if !self.accepts_connection(connection_generation, &origin)
                || !self
                    .store
                    .requests()
                    .model_mutation_matches(mutation_generation)
            {
                return;
            }
            match result {
                Ok(models) => context.segmentation().apply(
                    crate::app::services::segmentation_store::SegmentationCommand::ModelsLoaded(
                        models,
                    ),
                ),
                Err(message) => self.fail(message.to_string()),
            }
        });
    }

    pub(in crate::app) fn set_model_archived(
        self,
        model_id: String,
        revision_id: String,
        archived: bool,
    ) {
        let context = self.contexts.capture();
        let origin = self.origin.get_untracked();
        let connection_generation = self.requests.connection_generation();
        let mutation_generation = self.store.requests().begin_model_mutation();
        self.clear_ui_error();
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let target = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::ModelsArchiveSet,
            >(
                &origin,
                &newvolim_api_contracts::endpoints::ModelRevisionPath {
                    model_id,
                    revision_id,
                },
                &empty,
            );
            let result = match target {
                Ok(target) => post_route(&target, &ModelArchiveRequest { archived }).await,
                Err(error) => Err(error.into()),
            };
            if !self.accepts_connection(connection_generation, &origin)
                || !self
                    .store
                    .requests()
                    .model_mutation_matches(mutation_generation)
            {
                return;
            }
            match result {
                Ok(models) => context.segmentation().apply(
                    crate::app::services::segmentation_store::SegmentationCommand::ModelsLoaded(
                        models,
                    ),
                ),
                Err(message) => self.fail(message.to_string()),
            }
        });
    }

    pub(in crate::app) fn open_jobs_socket(self) {
        let generation = self.store.requests().advance_socket_generation();
        self.store.requests().disconnect_socket();
        let origin = self.origin.get_untracked();
        let connection_generation = self.requests.connection_generation();
        let url = jobs_socket_url(&origin);
        let Ok(ws) = web_sys::WebSocket::new(&url) else {
            return;
        };
        let socket = Rc::new(RefCell::new(Socket {
            ws: ws.clone(),
            open: false,
            queued_binary: Vec::new(),
            _closures: Vec::new(),
        }));
        let mut closures = Vec::new();
        let open_origin = origin.clone();
        let on_open = Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {
            if self.accepts_connection(connection_generation, &open_origin)
                && self.dataset.get_untracked().is_some()
            {
                // Reconnect auditing closes the only gap in the event stream. Ordinary live
                // updates arrive as dataset-change projections and require no polling loop.
                self.emit(JobEffect::RefreshObjectReviews);
                self.emit(JobEffect::RefreshLabelReviews);
                self.emit(JobEffect::RefreshSegmentMaps);
            }
        });
        ws.set_onopen(Some(on_open.as_ref().unchecked_ref()));
        closures.push(on_open);
        let message_origin = origin.clone();
        let on_message = Closure::<dyn FnMut(JsValue)>::new(move |event: JsValue| {
            if self.store.requests().socket_generation() != generation
                || !self.accepts_connection(connection_generation, &message_origin)
            {
                return;
            }
            let Ok(event) = event.dyn_into::<web_sys::MessageEvent>() else {
                return;
            };
            if let Some(projection) = event.data().as_string().and_then(|text| {
                crate::transport::core::decode_websocket_text::<
                    newvolim_api_contracts::endpoints::JobsProjections,
                >(&text)
                .ok()
            }) {
                self.apply_job_projection(projection);
            }
        });
        ws.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
        closures.push(on_message);
        let on_close = Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {
            if self.store.requests().socket_generation() != generation {
                return;
            }
            self.store.requests().socket_closed();
            let origin = origin.clone();
            spawn_local(async move {
                gloo_timers::future::TimeoutFuture::new(1_500).await;
                if self.store.requests().socket_generation() == generation
                    && self.accepts_connection(connection_generation, &origin)
                    && self
                        .auth_session
                        .get_untracked()
                        .is_some_and(|auth| !auth.required || auth.authenticated)
                {
                    self.open_jobs_socket();
                }
            });
        });
        ws.set_onclose(Some(on_close.as_ref().unchecked_ref()));
        closures.push(on_close);
        socket.borrow_mut()._closures = closures;
        self.store.requests().install_socket(socket);
    }

    /// Close the editor synchronously and put an acknowledgement in the job list before the
    /// network request starts. Returning false makes repeated clicks harmless even if a browser
    /// delivers two click events before it redraws the disabled button.
    pub(in crate::app) fn begin_job_submission(self, definition_id: &str, count: usize) -> bool {
        if self
            .store
            .domain()
            .pending_submission()
            .get_untracked()
            .is_some()
        {
            return false;
        }
        let display_name = self
            .store
            .domain()
            .definitions()
            .get_untracked()
            .into_iter()
            .find(|definition| definition.id == definition_id)
            .map(|definition| definition.name)
            .unwrap_or_else(|| definition_id.to_owned());
        let form_kind = job_kind_for_definition(definition_id);
        self.store.domain().begin_submission(PendingJobSubmission {
            display_name,
            message: format!(
                "Submitting {count} job{}…",
                if count == 1 { "" } else { "s" }
            ),
            count,
            expected_job_ids: Vec::new(),
            form_kind,
        });
        self.store.presentation().close_form();
        self.store.clear_selection();
        self.clear_ui_error();
        true
    }

    pub(in crate::app) fn job_submission_failed(self, message: String) {
        if let Some(form) = self
            .store
            .domain()
            .pending_submission()
            .get_untracked()
            .and_then(|pending| pending.form_kind)
        {
            self.store.presentation().select_form(form);
        }
        self.store.domain().clear_submission();
        self.fail(message.to_string());
    }

    /// Submit one homogeneous map job per selected image. Catalog handoffs, direct Jobs-page
    /// selection, immutable definition versions, draft revisions, and optimistic UI state all go
    /// through this path so bulk-capable forms cannot drift apart.
    pub(in crate::app) fn submit_job_batch(
        self,
        definition_id: &'static str,
        ids: Vec<String>,
        payload: serde_json::Value,
        draft: Option<JobLaunchDraft>,
    ) {
        let Some(definition) = self
            .store
            .domain()
            .definitions()
            .get_untracked()
            .into_iter()
            .find(|definition| definition.id == definition_id)
        else {
            self.fail(format!("Job definition {definition_id} is unavailable."));
            return;
        };
        if ids.is_empty() || !self.begin_job_submission(definition_id, ids.len()) {
            return;
        }
        let draft_matches = draft.as_ref().is_some_and(|draft| {
            draft.definition_id.0 == definition_id && dataset_ids_from_inputs(&draft.inputs) == ids
        });
        let request = JobBatchSubmission {
            definition_id: JobDefinitionId(definition.id),
            definition_version: JobDefinitionVersion(definition.version),
            launch_draft_id: draft_matches.then(|| draft.as_ref().unwrap().id.clone()),
            launch_draft_revision: draft_matches.then(|| draft.as_ref().unwrap().revision),
            inputs: if draft_matches {
                draft
                    .as_ref()
                    .expect("matching draft exists")
                    .inputs
                    .clone()
            } else {
                job_dataset_inputs(definition_id, &ids)
            },
            payload,
            output: if definition_id == "analysis.bead-layer-distance" {
                RequestedOutputPlacement::InputDataset {
                    namespace: String::new(),
                    conflict_policy: JobOutputConflictPolicy::Replace,
                }
            } else {
                RequestedOutputPlacement::DefinitionDefault
            },
            resources: RequestedJobResources {
                profile_id: definition.profile.profile_id,
                maximum_memory_per_node: Some(definition.profile.maximum_memory_per_node),
            },
        };
        let origin = self.origin.get_untracked();
        let connection_generation = self.requests.connection_generation();
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let result = match crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::SubmitJobBatch,
            >(&origin, &empty, &empty)
            {
                Ok(target) => post_route(&target, &request).await,
                Err(error) => Err(error.into()),
            };
            if !self.accepts_connection(connection_generation, &origin) {
                return;
            }
            match result {
                Ok(batch) => {
                    self.store.domain().accept_submission(
                        batch.jobs.iter().map(|job| job.job_id.0.clone()).collect(),
                        format!(
                            "Accepted {} job{}; loading status…",
                            batch.jobs.len(),
                            if batch.jobs.len() == 1 { "" } else { "s" }
                        ),
                    );
                    self.refresh_job_projection();
                }
                Err(message) => self.job_submission_failed(message.to_string()),
            }
        });
    }

    /// Follow the viewer's pyramid job through a fresh job list: progress while it runs, and on
    /// success reopen the dataset (the server has already dropped its cached session).
    pub(in crate::app) fn track_pyramid_job(self, jobs: &[JobSummary]) {
        let Some(tracked) = self.store.presentation().pyramid().get_untracked() else {
            return;
        };
        let Some(job) = jobs.iter().find(|job| {
            job.id == tracked.id
                || (tracked.id.is_empty()
                    && job.definition_id == BuildPyramidJob::KIND.id()
                    && job.input_dataset.0 == tracked.dataset)
        }) else {
            return;
        };
        let tracked = if tracked.id.is_empty() {
            PyramidJobView {
                id: job.id.clone(),
                ..tracked
            }
        } else {
            tracked
        };
        if job.state == JobLifecycleState::Succeeded {
            self.store.presentation().clear_pyramid();
            self.shell
                .notice(Some(format!("Pyramid built: {}", job.progress.message)));
            if self.dataset.get_untracked().as_deref() == Some(tracked.dataset.as_str()) {
                self.emit(JobEffect::ReloadDataset);
            }
            return;
        }
        self.store.presentation().track_pyramid(PyramidJobView {
            state: job.state,
            percent: (job.progress.total > 0)
                .then(|| job.progress.completed as f64 / job.progress.total as f64),
            message: job
                .error
                .clone()
                .unwrap_or_else(|| job.progress.message.clone()),
            ..tracked
        });
    }

    pub(in crate::app) fn whole_image_sam_job(
        self,
        dataset: String,
        payload: SamWholeImageJobPayload,
        output: JobOutputTarget,
    ) {
        self.submit_typed_job::<SamWholeImageJob>(dataset, payload, output);
    }

    pub(in crate::app) fn train_sam_decoder_job(
        self,
        dataset: String,
        payload: TrainSamDecoderJobPayload,
    ) {
        self.submit_typed_job::<TrainSamDecoderJob>(dataset, payload, JobOutputTarget::default());
    }

    pub(in crate::app) fn cellpose_job(
        self,
        dataset: String,
        payload: CellposeJobPayload,
        output: JobOutputTarget,
    ) {
        self.submit_typed_job::<CellposeJob>(dataset, payload, output);
    }

    pub(in crate::app) fn stardist_job(
        self,
        dataset: String,
        payload: StardistJobPayload,
        output: JobOutputTarget,
    ) {
        self.submit_typed_job::<StardistJob>(dataset, payload, output);
    }

    pub(in crate::app) fn register_merge_job(
        self,
        dataset: String,
        payload: RegisterMergeJobPayload,
        output: JobOutputTarget,
    ) {
        self.submit_typed_job::<RegisterMergeJob>(dataset, payload, output);
    }

    pub(in crate::app) fn build_collection_job(
        self,
        dataset: String,
        payload: BuildCollectionJobPayload,
        output: JobOutputTarget,
    ) {
        self.submit_typed_job::<BuildCollectionJob>(dataset, payload, output);
    }

    pub(in crate::app) fn submit_typed_job<D: JobDefinition>(
        self,
        dataset: String,
        payload: D::Payload,
        output: JobOutputTarget,
    ) -> bool {
        let definition_id = D::KIND.id();
        if !self.begin_job_submission(definition_id, 1) {
            return false;
        }
        let Some(definition) = self
            .store
            .domain()
            .definitions()
            .get_untracked()
            .into_iter()
            .find(|definition| definition.id == definition_id)
        else {
            self.job_submission_failed(format!("Job definition {definition_id} is unavailable."));
            return false;
        };
        let origin = self.origin.get_untracked();
        let connection_generation = self.requests.connection_generation();
        let payload = match serde_json::to_value(&payload) {
            Ok(payload) => payload,
            Err(error) => {
                self.job_submission_failed(format!(
                    "Could not serialize {definition_id} payload: {error}"
                ));
                return false;
            }
        };
        let request = JobBatchSubmission {
            definition_id: JobDefinitionId(definition.id.clone()),
            definition_version: JobDefinitionVersion(definition.version),
            launch_draft_id: None,
            launch_draft_revision: None,
            inputs: job_dataset_inputs(definition_id, std::slice::from_ref(&dataset)),
            payload,
            output: match output {
                JobOutputTarget::InInputDataset {
                    group_name,
                    conflict_policy,
                } => RequestedOutputPlacement::InputDataset {
                    namespace: group_name.unwrap_or_default(),
                    conflict_policy,
                },
                JobOutputTarget::SeparateDataset {
                    configured_root_id,
                    relative_name,
                    conflict_policy,
                } => RequestedOutputPlacement::ConfiguredRoot {
                    root_id: newvolim_protocol::OutputRootId(configured_root_id),
                    relative_name_template: relative_name,
                    conflict_policy,
                },
            },
            resources: RequestedJobResources {
                profile_id: definition.profile.profile_id,
                maximum_memory_per_node: Some(definition.profile.maximum_memory_per_node),
            },
        };
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let result = match crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::SubmitJobBatch,
            >(&origin, &empty, &empty)
            {
                Ok(target) => post_route(&target, &request).await,
                Err(error) => Err(error.into()),
            };
            if !self.accepts_connection(connection_generation, &origin) {
                return;
            }
            match result {
                Ok(batch) => {
                    self.store.domain().accept_submission(
                        batch.jobs.iter().map(|job| job.job_id.0.clone()).collect(),
                        "Accepted job; loading status…".into(),
                    );
                    self.refresh_job_projection();
                }
                Err(message) => self.job_submission_failed(message.to_string()),
            }
        });
        true
    }

    pub(in crate::app) fn select_job(self, id: String) {
        update_workspace_url(WorkspacePage::Jobs, None, Some(&id));
        close_job_diagnostic_sections();
        let generation = self.store.requests().begin_selected_request(id.clone());
        self.store.clear_selected_detail();
        let origin = self.origin.get_untracked();
        let detail_id = id.clone();
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let result = match crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::JobDetailRoute,
            >(
                &origin,
                &newvolim_api_contracts::endpoints::JobPath {
                    id: detail_id.clone(),
                },
                &empty,
            ) {
                Ok(target) => get_route(&target).await,
                Err(error) => Err(error.into()),
            };
            match result {
                Ok(mut detail)
                    if self
                        .store
                        .requests()
                        .selected_request_matches(generation, &detail_id) =>
                {
                    // The projection can advance while static detail is in flight. Never let its
                    // embedded snapshot roll lifecycle/progress/capabilities back.
                    if let Some(summary) = self
                        .store
                        .domain()
                        .jobs()
                        .get_untracked()
                        .into_iter()
                        .find(|summary| summary.id == detail_id)
                    {
                        detail.summary = summary;
                    }
                    self.store.presentation().selected_detail_loaded(detail);
                    request_animation_frame(close_job_diagnostic_sections);
                }
                Err(message)
                    if self
                        .store
                        .requests()
                        .selected_request_matches(generation, &detail_id) =>
                {
                    self.fail(message.to_string())
                }
                _ => {}
            }
        });
    }

    /// Diagnostics are intentionally lazy. Merely selecting a job transfers only its static
    /// detail; logs and Blockflow events load when the user opens the corresponding panel.
    pub(in crate::app) fn load_job_diagnostics(self, id: String) {
        if !self.store.requests().selection_targets(&id) {
            return;
        }
        if self.store.requests().diagnostics_loaded(&id) {
            return;
        }
        self.store.requests().claim_diagnostics(id.clone());
        let generation = self.store.requests().selected_request_generation();
        let origin = self.origin.get_untracked();
        spawn_local(async move {
            let path = newvolim_api_contracts::endpoints::JobPath { id: id.clone() };
            let events = match crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::JobsEvents,
            >(
                &origin,
                &path,
                &newvolim_api_contracts::endpoints::JobEventsQuery {
                    since: 0,
                    limit: 200,
                },
            ) {
                Ok(target) => get_route(&target).await,
                Err(error) => Err(error.into()),
            };
            let log_query = newvolim_api_contracts::endpoints::JobLogQuery {
                offset: 0,
                limit: 1024 * 1024,
            };
            let stdout = match crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::JobsStdout,
            >(&origin, &path, &log_query)
            {
                Ok(target) => get_route(&target).await,
                Err(error) => Err(error.into()),
            };
            let stderr = match crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::JobsStderr,
            >(&origin, &path, &log_query)
            {
                Ok(target) => get_route(&target).await,
                Err(error) => Err(error.into()),
            };
            if self
                .store
                .requests()
                .selected_request_matches(generation, &id)
            {
                self.store.presentation().diagnostics_completed(
                    events.map(|page| page.events).unwrap_or_default(),
                    stdout.map(|slice| slice.text).unwrap_or_default(),
                    stderr.map(|slice| slice.text).unwrap_or_default(),
                );
            }
        });
    }

    pub(in crate::app) fn download_job_log(self, id: String, stream: &'static str) {
        let origin = self.origin.get_untracked();
        spawn_local(async move {
            let path = newvolim_api_contracts::endpoints::JobPath { id: id.clone() };
            let query = newvolim_api_contracts::endpoints::JobLogQuery {
                offset: 0,
                limit: 1024 * 1024,
            };
            let result = if stream == "stderr" {
                match crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::JobsStderr,
                >(&origin, &path, &query)
                {
                    Ok(target) => get_route(&target).await,
                    Err(error) => Err(error.into()),
                }
            } else {
                match crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::JobsStdout,
                >(&origin, &path, &query)
                {
                    Ok(target) => get_route(&target).await,
                    Err(error) => Err(error.into()),
                }
            };
            match result {
                Ok(slice) => {
                    if let Err(message) = download_bytes(
                        slice.text.as_bytes(),
                        &format!("rozt-job-{id}-{stream}.log"),
                    ) {
                        self.fail(message.to_string());
                    }
                }
                Err(message) => self.fail(message.to_string()),
            }
        });
    }

    pub(in crate::app) fn open_job_label_preview(self, id: String) {
        let context = self.contexts.capture();
        let origin = self.origin.get_untracked();
        let connection_generation = self.requests.connection_generation();
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let result = match crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::JobsPreview,
            >(
                &origin,
                &newvolim_api_contracts::endpoints::JobPath { id: id.clone() },
                &empty,
            ) {
                Ok(target) => get_route(&target).await,
                Err(error) => Err(error.into()),
            };
            if !self.accepts_connection(connection_generation, &origin) {
                return;
            }
            match result {
                Ok(preview) => {
                    let level_zero_tiles = preview.shape_xyz[0].div_ceil(512) as u64
                        * preview.shape_xyz[1].div_ceil(512) as u64;
                    self.emit(JobEffect::OpenDataset(preview.input_dataset.0.clone()));
                    self.store.presentation().label_preview_opened(preview);
                    context
                        .runtime()
                        .apply(crate::app::services::dataset_tab_session::DatasetRuntimeCommand::TilesInvalidated);
                    self.set_ui_status(if level_zero_tiles > 64 {
                        "SAM preview opened; zoom in to load completed regions (at most 64 live tiles at once)"
                    } else {
                        "Showing the staged SAM result; Publish or Reject it from Jobs"
                    });
                }
                Err(message) => self.fail(message.to_string()),
            }
        });
    }

    pub(in crate::app) fn job_action(self, id: String, action: &'static str) {
        let context = self.contexts.capture();
        let origin = self.origin.get_untracked();
        let connection_generation = self.requests.connection_generation();
        spawn_local(async move {
            let path = newvolim_api_contracts::endpoints::JobPath { id: id.clone() };
            let empty = newvolim_protocol::NoParameters {};
            let result = match action {
                "cancel" => {
                    match crate::transport::core::route_target::<
                        newvolim_api_contracts::endpoints::JobsCancel,
                    >(&origin, &path, &empty)
                    {
                        Ok(target) => post_route(&target, &()).await,
                        Err(error) => Err(error.into()),
                    }
                }
                "pause" => match crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::JobsPause,
                >(&origin, &path, &empty)
                {
                    Ok(target) => post_route(&target, &()).await,
                    Err(error) => Err(error.into()),
                },
                "resume" => {
                    match crate::transport::core::route_target::<
                        newvolim_api_contracts::endpoints::JobsResume,
                    >(&origin, &path, &empty)
                    {
                        Ok(target) => post_route(&target, &()).await,
                        Err(error) => Err(error.into()),
                    }
                }
                "approve" => {
                    match crate::transport::core::route_target::<
                        newvolim_api_contracts::endpoints::JobsApprove,
                    >(&origin, &path, &empty)
                    {
                        Ok(target) => post_route(&target, &()).await,
                        Err(error) => Err(error.into()),
                    }
                }
                "reject" => {
                    match crate::transport::core::route_target::<
                        newvolim_api_contracts::endpoints::JobsReject,
                    >(&origin, &path, &empty)
                    {
                        Ok(target) => post_route(&target, &()).await,
                        Err(error) => Err(error.into()),
                    }
                }
                "retry" => match crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::JobsRetry,
                >(&origin, &path, &empty)
                {
                    Ok(target) => post_route(&target, &()).await,
                    Err(error) => Err(error.into()),
                },
                "retry-cleanup" => match crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::JobsRetryCleanup,
                >(&origin, &path, &empty)
                {
                    Ok(target) => post_route(&target, &()).await,
                    Err(error) => Err(error.into()),
                },
                _ => Err(format!("unsupported job action {action:?}").into()),
            };
            if !self.accepts_connection(connection_generation, &origin) {
                return;
            }
            match result {
                Ok(_) => {
                    if self
                        .store
                        .presentation()
                        .label_preview()
                        .get_untracked()
                        .as_ref()
                        .is_some_and(|preview| preview.job_id == id)
                    {
                        self.store.presentation().clear_label_preview();
                        context
                            .runtime()
                            .apply(crate::app::services::dataset_tab_session::DatasetRuntimeCommand::TilesInvalidated);
                    }
                    self.store.clear_selection();
                    self.refresh_jobs();
                }
                Err(message) => self.fail(message.to_string()),
            }
        });
    }

    pub(in crate::app) fn clear_job(self, id: String) {
        let origin = self.origin.get_untracked();
        let connection_generation = self.requests.connection_generation();
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let result = match crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::JobsClear,
            >(
                &origin,
                &newvolim_api_contracts::endpoints::JobPath { id },
                &empty,
            ) {
                Ok(target) => delete_route(&target).await,
                Err(error) => Err(error.into()),
            };
            if !self.accepts_connection(connection_generation, &origin) {
                return;
            }
            match result {
                Ok(_) => {
                    self.store.clear_selection();
                    self.refresh_jobs();
                }
                Err(message) => self.fail(message.to_string()),
            }
        });
    }

    pub(in crate::app) fn clear_completed_jobs(self) {
        let context = self.contexts.capture();
        let origin = self.origin.get_untracked();
        let connection_generation = self.requests.connection_generation();
        let completed = self
            .store
            .domain()
            .jobs()
            .get_untracked()
            .iter()
            .filter(|job| job.capabilities.can_clear)
            .map(|job| job.id.clone())
            .collect::<HashSet<_>>();
        if completed.is_empty() {
            return;
        }

        // Clearing job directories can involve substantial diagnostic output. Reflect the
        // requested state immediately; the DELETE response is authoritative and carries the IDs
        // that were actually retired, so a second broad jobs/datasets/models refresh is needless.
        self.store.domain().jobs_retired(&completed);
        let selected_was_cleared = self
            .store
            .presentation()
            .selected()
            .get_untracked()
            .as_ref()
            .is_some_and(|detail| completed.contains(&detail.summary.id));
        if selected_was_cleared {
            self.store.clear_selection();
            self.store.clear_selected_detail();
        }
        let preview_was_cleared = self
            .store
            .presentation()
            .label_preview()
            .get_untracked()
            .as_ref()
            .is_some_and(|preview| completed.contains(&preview.job_id));
        if preview_was_cleared {
            self.store.presentation().clear_label_preview();
            context.runtime().apply(
                crate::app::services::dataset_tab_session::DatasetRuntimeCommand::TilesInvalidated,
            );
        }
        self.clear_ui_error();
        self.shell
            .status(format!("Clearing {} completed jobs…", completed.len()));
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let result = match crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::JobsClearCompleted,
            >(&origin, &empty, &empty)
            {
                Ok(target) => delete_route(&target).await,
                Err(error) => Err(error.into()),
            };
            if !self.accepts_connection(connection_generation, &origin) {
                return;
            }
            match result {
                Ok(cleared) => {
                    let cleared = cleared.into_iter().collect::<HashSet<_>>();
                    self.store.domain().jobs_retired(&cleared);
                    self.shell
                        .status(format!("Cleared {} completed jobs", cleared.len()));
                }
                Err(message) => {
                    // The request may have failed after a partial server-side change. Re-read
                    // authoritative state instead of restoring a stale optimistic snapshot.
                    self.fail(message.to_string());
                    self.refresh_jobs();
                }
            }
        });
    }
}
