//! Background-job service state ownership.
//!
//! Network methods remain on `Session` while they still need catalog/dataset coordination, but
//! their mutable state and latest-only refresh/socket generations have one explicit owner.

use std::{cell::RefCell, collections::HashSet, rc::Rc};

use crate::job_projection::JobProjection;
use crate::latest_request::LatestRequestAuthority;
use leptos::prelude::*;
use newvolim_protocol::{
    JobDefinitionSummary, JobDetail, JobLabelPreviewSummary, JobOutputRootSummary,
    JobProjectionEvent, JobSummary,
};

use crate::app::services::socket::Socket;
use crate::ui_capabilities::JobFormCapability;

#[derive(Clone, Debug, PartialEq)]
pub(in crate::app) struct PyramidJobView {
    pub(in crate::app) id: String,
    pub(in crate::app) dataset: String,
    pub(in crate::app) state: newvolim_protocol::JobLifecycleState,
    pub(in crate::app) percent: Option<f64>,
    pub(in crate::app) message: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::app) struct PendingJobSubmission {
    pub(in crate::app) display_name: String,
    pub(in crate::app) message: String,
    pub(in crate::app) count: usize,
    /// Empty until the server accepts a batch. Once populated, the pending row remains until
    /// every child is present in the normal job list.
    pub(in crate::app) expected_job_ids: Vec<String>,
    pub(in crate::app) form_kind: Option<JobFormCapability>,
}

#[derive(Clone, Copy)]
pub(in crate::app) struct JobDomainProjection {
    jobs: RwSignal<Vec<JobSummary>>,
    pending_submission: RwSignal<Option<PendingJobSubmission>>,
    definitions: RwSignal<Vec<JobDefinitionSummary>>,
    output_roots: RwSignal<Vec<JobOutputRootSummary>>,
    outputs_seen: StoredValue<HashSet<String>>,
    projection: StoredValue<JobProjection>,
}

#[derive(Clone, Copy)]
pub(in crate::app) struct JobRequestLifecycle {
    selected_request: StoredValue<LatestRequestAuthority<String>, LocalStorage>,
    diagnostics_loaded_for: StoredValue<Option<String>>,
    refresh_inflight: StoredValue<bool>,
    socket: StoredValue<Option<Rc<RefCell<Socket>>>, LocalStorage>,
    socket_generation: StoredValue<u64>,
    model_mutation: StoredValue<LatestRequestAuthority<()>, LocalStorage>,
}

#[derive(Clone, Copy)]
pub(in crate::app) struct JobPresentationState {
    new_kind: RwSignal<Option<JobFormCapability>>,
    selected: RwSignal<Option<JobDetail>>,
    selected_events: RwSignal<Vec<newvolim_protocol::SequencedJobExecutionEvent>>,
    selected_stdout: RwSignal<String>,
    selected_stderr: RwSignal<String>,
    label_preview: RwSignal<Option<JobLabelPreviewSummary>>,
    pyramid: RwSignal<Option<PyramidJobView>>,
}

/// Copyable composition root for job state. Each role owns its signals and behavior; this type
/// only coordinates transitions which genuinely cross those roles.
#[derive(Clone, Copy)]
pub(in crate::app) struct JobStore {
    domain: JobDomainProjection,
    requests: JobRequestLifecycle,
    presentation: JobPresentationState,
}

impl JobDomainProjection {
    fn new() -> Self {
        Self {
            jobs: RwSignal::new(Vec::new()),
            pending_submission: RwSignal::new(None),
            definitions: RwSignal::new(Vec::new()),
            output_roots: RwSignal::new(Vec::new()),
            outputs_seen: StoredValue::new(HashSet::new()),
            projection: StoredValue::new(JobProjection::default()),
        }
    }

    pub(in crate::app) fn jobs(self) -> ReadSignal<Vec<JobSummary>> {
        self.jobs.read_only()
    }
    pub(in crate::app) fn pending_submission(self) -> ReadSignal<Option<PendingJobSubmission>> {
        self.pending_submission.read_only()
    }
    pub(in crate::app) fn definitions(self) -> ReadSignal<Vec<JobDefinitionSummary>> {
        self.definitions.read_only()
    }
    pub(in crate::app) fn output_roots(self) -> ReadSignal<Vec<JobOutputRootSummary>> {
        self.output_roots.read_only()
    }
    pub(in crate::app) fn catalog_loaded(
        self,
        definitions: Vec<JobDefinitionSummary>,
        roots: Vec<JobOutputRootSummary>,
    ) {
        self.definitions.set(definitions);
        self.output_roots.set(roots);
    }
    pub(in crate::app) fn begin_submission(self, pending: PendingJobSubmission) {
        self.pending_submission.set(Some(pending));
    }
    pub(in crate::app) fn clear_submission(self) {
        self.pending_submission.set(None);
    }
    pub(in crate::app) fn accept_submission(self, ids: Vec<String>, message: String) {
        self.pending_submission.update(|pending| {
            if let Some(pending) = pending {
                pending.expected_job_ids = ids;
                pending.message = message;
            }
        });
    }
    pub(in crate::app) fn jobs_retired(self, ids: &HashSet<String>) {
        self.jobs
            .update(|jobs| jobs.retain(|job| !ids.contains(&job.id)));
    }
    pub(in crate::app) fn output_seen(self, id: &str) -> bool {
        self.outputs_seen.get_value().contains(id)
    }
    pub(in crate::app) fn mark_output_seen(self, id: String) {
        self.outputs_seen.update_value(|seen| {
            seen.insert(id);
        });
    }

    fn apply_projection(self, event: JobProjectionEvent) -> Option<Vec<JobSummary>> {
        let jobs = self.projection.try_update_value(|projection| {
            projection.apply(event).then(|| projection.jobs().to_vec())
        })??;
        self.jobs.set(jobs.clone());
        Some(jobs)
    }

    fn clear_server_state(self) {
        self.projection.set_value(JobProjection::default());
        self.jobs.set(Vec::new());
        self.definitions.set(Vec::new());
        self.output_roots.set(Vec::new());
        self.pending_submission.set(None);
        self.outputs_seen.set_value(HashSet::new());
    }
}

impl JobRequestLifecycle {
    fn new() -> Self {
        Self {
            selected_request: StoredValue::new_local(LatestRequestAuthority::default()),
            diagnostics_loaded_for: StoredValue::new(None),
            refresh_inflight: StoredValue::new(false),
            socket: StoredValue::new_local(None),
            socket_generation: StoredValue::new(0),
            model_mutation: StoredValue::new_local(LatestRequestAuthority::default()),
        }
    }

    pub(in crate::app) fn begin_model_mutation(self) -> u64 {
        let mut generation = 0;
        self.model_mutation.update_value(|requests| {
            generation = requests.issue(()).generation();
        });
        generation
    }

    pub(in crate::app) fn model_mutation_matches(self, generation: u64) -> bool {
        self.model_mutation
            .with_value(|requests| requests.accepts_parts(generation, &()))
    }

    pub(in crate::app) fn begin_selected_request(self, id: String) -> u64 {
        let mut generation = 0;
        self.selected_request.update_value(|requests| {
            generation = requests.issue(id).generation();
        });
        generation
    }
    pub(in crate::app) fn selected_request_matches(self, generation: u64, id: &str) -> bool {
        self.selected_request
            .with_value(|requests| requests.accepts_parts(generation, id))
    }
    pub(in crate::app) fn selected_request_generation(self) -> u64 {
        self.selected_request
            .with_value(LatestRequestAuthority::current_generation)
    }
    pub(in crate::app) fn selection_targets(self, id: &str) -> bool {
        self.selected_request.with_value(|requests| {
            requests
                .current_key()
                .is_some_and(|selected| selected == id)
        })
    }
    pub(in crate::app) fn diagnostics_loaded(self, id: &str) -> bool {
        self.diagnostics_loaded_for.get_value().as_deref() == Some(id)
    }
    pub(in crate::app) fn claim_diagnostics(self, id: String) {
        self.diagnostics_loaded_for.set_value(Some(id));
    }
    pub(in crate::app) fn install_socket(self, socket: Rc<RefCell<Socket>>) {
        self.socket.set_value(Some(socket));
    }

    pub(in crate::app) fn socket_closed(self) {
        self.socket.set_value(None);
    }

    pub(in crate::app) fn disconnect_socket(self) {
        if let Some(socket) = self.socket.get_value() {
            let _ = socket.borrow().ws.close();
        }
        self.socket.set_value(None);
    }

    pub(in crate::app) fn socket_generation(self) -> u64 {
        self.socket_generation.get_value()
    }

    pub(in crate::app) fn advance_socket_generation(self) -> u64 {
        let generation = self.socket_generation.get_value().wrapping_add(1);
        self.socket_generation.set_value(generation);
        generation
    }

    pub(in crate::app) fn begin_refresh(self) -> bool {
        if self.refresh_inflight.get_value() {
            return false;
        }
        self.refresh_inflight.set_value(true);
        true
    }

    pub(in crate::app) fn finish_refresh(self) {
        self.refresh_inflight.set_value(false);
    }

    pub(in crate::app) fn invalidate_selected_request(self) {
        self.selected_request
            .update_value(LatestRequestAuthority::cancel);
    }

    fn clear_diagnostics_claim(self) {
        self.diagnostics_loaded_for.set_value(None);
    }

    fn reset_authority(self) {
        self.socket_generation
            .update_value(|generation| *generation = generation.wrapping_add(1));
        self.disconnect_socket();
        self.refresh_inflight.set_value(false);
        self.invalidate_selected_request();
        self.model_mutation
            .update_value(LatestRequestAuthority::cancel);
        self.clear_diagnostics_claim();
    }
}

impl JobPresentationState {
    fn new() -> Self {
        Self {
            new_kind: RwSignal::new(None),
            selected: RwSignal::new(None),
            selected_events: RwSignal::new(Vec::new()),
            selected_stdout: RwSignal::new(String::new()),
            selected_stderr: RwSignal::new(String::new()),
            label_preview: RwSignal::new(None),
            pyramid: RwSignal::new(None),
        }
    }

    pub(in crate::app) fn form_kind(self) -> ReadSignal<Option<JobFormCapability>> {
        self.new_kind.read_only()
    }
    pub(in crate::app) fn selected(self) -> ReadSignal<Option<JobDetail>> {
        self.selected.read_only()
    }
    pub(in crate::app) fn selected_events(
        self,
    ) -> ReadSignal<Vec<newvolim_protocol::SequencedJobExecutionEvent>> {
        self.selected_events.read_only()
    }
    pub(in crate::app) fn selected_stdout(self) -> ReadSignal<String> {
        self.selected_stdout.read_only()
    }
    pub(in crate::app) fn selected_stderr(self) -> ReadSignal<String> {
        self.selected_stderr.read_only()
    }
    pub(in crate::app) fn label_preview(self) -> ReadSignal<Option<JobLabelPreviewSummary>> {
        self.label_preview.read_only()
    }
    pub(in crate::app) fn pyramid(self) -> ReadSignal<Option<PyramidJobView>> {
        self.pyramid.read_only()
    }
    pub(in crate::app) fn select_form(self, kind: JobFormCapability) {
        self.new_kind.set(Some(kind));
    }
    pub(in crate::app) fn close_form(self) {
        self.new_kind.set(None);
    }
    pub(in crate::app) fn clear_selection(self) {
        self.selected.set(None);
    }
    pub(in crate::app) fn selected_detail_loaded(self, detail: JobDetail) {
        self.selected.set(Some(detail));
    }
    pub(in crate::app) fn clear_selected_detail(self) {
        self.selected.set(None);
        self.selected_events.set(Vec::new());
        self.selected_stdout.set(String::new());
        self.selected_stderr.set(String::new());
    }
    pub(in crate::app) fn diagnostics_completed(
        self,
        events: Vec<newvolim_protocol::SequencedJobExecutionEvent>,
        stdout: String,
        stderr: String,
    ) {
        self.selected_events.set(events);
        self.selected_stdout.set(stdout);
        self.selected_stderr.set(stderr);
    }

    pub(in crate::app) fn label_preview_opened(self, preview: JobLabelPreviewSummary) {
        self.label_preview.set(Some(preview));
    }
    pub(in crate::app) fn clear_label_preview(self) {
        self.label_preview.set(None);
    }
    pub(in crate::app) fn track_pyramid(self, view: PyramidJobView) {
        self.pyramid.set(Some(view));
    }
    pub(in crate::app) fn clear_pyramid(self) {
        self.pyramid.set(None);
    }

    fn synchronize_selected(self, jobs: &[JobSummary]) -> bool {
        let Some(mut detail) = self.selected.get_untracked() else {
            return true;
        };
        let Some(summary) = jobs.iter().find(|job| job.id == detail.summary.id) else {
            self.selected.set(None);
            return false;
        };
        detail.summary = summary.clone();
        self.selected.set(Some(detail));
        true
    }

    fn clear_server_state(self) {
        self.new_kind.set(None);
        self.selected.set(None);
        self.selected_events.set(Vec::new());
        self.selected_stdout.set(String::new());
        self.selected_stderr.set(String::new());
        self.label_preview.set(None);
        self.pyramid.set(None);
    }
}

impl JobStore {
    pub(in crate::app) fn domain(self) -> JobDomainProjection {
        self.domain
    }
    pub(in crate::app) fn requests(self) -> JobRequestLifecycle {
        self.requests
    }
    pub(in crate::app) fn presentation(self) -> JobPresentationState {
        self.presentation
    }

    pub(in crate::app) fn new() -> Self {
        Self {
            domain: JobDomainProjection::new(),
            requests: JobRequestLifecycle::new(),
            presentation: JobPresentationState::new(),
        }
    }

    /// Invalidate every network owner tied to the previous connection. On an authority change,
    /// also drop server-owned projections so coincident job/model IDs cannot leak across servers.
    pub(in crate::app) fn reset_authority(self, clear_projection: bool) {
        self.requests.reset_authority();
        self.domain.clear_submission();
        if !clear_projection {
            return;
        }
        self.domain.clear_server_state();
        self.presentation.clear_server_state();
    }

    pub(in crate::app) fn clear_selection(self) {
        self.presentation.clear_selection();
        self.requests.invalidate_selected_request();
    }

    pub(in crate::app) fn clear_selected_detail(self) {
        self.presentation.clear_selected_detail();
        self.requests.clear_diagnostics_claim();
    }

    pub(in crate::app) fn apply_projection(
        self,
        event: JobProjectionEvent,
    ) -> Option<Vec<JobSummary>> {
        let jobs = self.domain.apply_projection(event)?;
        if !self.presentation.synchronize_selected(&jobs) {
            self.requests.invalidate_selected_request();
        }
        Some(jobs)
    }
}
