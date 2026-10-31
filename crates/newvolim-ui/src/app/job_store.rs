//! Jobs-page state ownership.
//!
//! Network methods remain on `Session` while they still need catalog/dataset coordination, but
//! their mutable state and latest-only refresh/socket generations have one explicit owner.

use std::{cell::RefCell, collections::HashSet, rc::Rc};

use crate::job_projection::JobProjection;
use leptos::prelude::*;
use newvolim_protocol::{
    JobDefinitionSummary, JobDetail, JobLabelPreviewSummary, JobOutputRootSummary,
    JobProjectionEvent, JobSummary,
};

use super::{PyramidJobView, Socket};

#[derive(Clone, Debug, PartialEq)]
pub(super) struct PendingJobSubmission {
    pub(super) display_name: String,
    pub(super) message: String,
    pub(super) count: usize,
    /// Empty until the server accepts a batch. Once populated, the pending row remains until
    /// every child is present in the normal job list.
    pub(super) expected_job_ids: Vec<String>,
    pub(super) form_kind: String,
}

/// Copyable handle to all mutable job state. This makes ownership visible without forcing DOM
/// closures to borrow a monolithic root object.
#[derive(Clone, Copy)]
pub(super) struct JobStore {
    jobs: RwSignal<Vec<JobSummary>>,
    pending_submission: RwSignal<Option<PendingJobSubmission>>,
    definitions: RwSignal<Vec<JobDefinitionSummary>>,
    output_roots: RwSignal<Vec<JobOutputRootSummary>>,
    new_kind: RwSignal<String>,
    selected: RwSignal<Option<JobDetail>>,
    selected_generation: StoredValue<u64>,
    selected_target: StoredValue<Option<String>>,
    selected_events: RwSignal<Vec<newvolim_protocol::SequencedJobExecutionEvent>>,
    selected_stdout: RwSignal<String>,
    selected_stderr: RwSignal<String>,
    diagnostics_loaded_for: StoredValue<Option<String>>,
    label_preview: RwSignal<Option<JobLabelPreviewSummary>>,
    pyramid: RwSignal<Option<PyramidJobView>>,
    outputs_seen: StoredValue<HashSet<String>>,
    refresh_inflight: StoredValue<bool>,
    projection: StoredValue<JobProjection>,
    socket: StoredValue<Option<Rc<RefCell<Socket>>>, LocalStorage>,
    socket_generation: StoredValue<u64>,
}

impl JobStore {
    pub(super) fn jobs(self) -> ReadSignal<Vec<JobSummary>> {
        self.jobs.read_only()
    }
    pub(super) fn pending_submission(self) -> ReadSignal<Option<PendingJobSubmission>> {
        self.pending_submission.read_only()
    }
    pub(super) fn definitions(self) -> ReadSignal<Vec<JobDefinitionSummary>> {
        self.definitions.read_only()
    }
    pub(super) fn output_roots(self) -> ReadSignal<Vec<JobOutputRootSummary>> {
        self.output_roots.read_only()
    }
    pub(super) fn form_kind(self) -> ReadSignal<String> {
        self.new_kind.read_only()
    }
    pub(super) fn selected(self) -> ReadSignal<Option<JobDetail>> {
        self.selected.read_only()
    }
    pub(super) fn selected_events(
        self,
    ) -> ReadSignal<Vec<newvolim_protocol::SequencedJobExecutionEvent>> {
        self.selected_events.read_only()
    }
    pub(super) fn selected_stdout(self) -> ReadSignal<String> {
        self.selected_stdout.read_only()
    }
    pub(super) fn selected_stderr(self) -> ReadSignal<String> {
        self.selected_stderr.read_only()
    }
    pub(super) fn label_preview(self) -> ReadSignal<Option<JobLabelPreviewSummary>> {
        self.label_preview.read_only()
    }
    pub(super) fn pyramid(self) -> ReadSignal<Option<PyramidJobView>> {
        self.pyramid.read_only()
    }

    pub(super) fn select_form(self, kind: impl Into<String>) {
        self.new_kind.set(kind.into());
    }
    pub(super) fn close_form(self) {
        self.new_kind.set(String::new());
    }
    pub(super) fn clear_selection(self) {
        self.selected.set(None);
        self.invalidate_selected_request();
    }
    pub(super) fn selected_detail_loaded(self, detail: JobDetail) {
        self.selected.set(Some(detail));
    }
    pub(super) fn catalog_loaded(
        self,
        definitions: Vec<JobDefinitionSummary>,
        roots: Vec<JobOutputRootSummary>,
    ) {
        self.definitions.set(definitions);
        self.output_roots.set(roots);
    }
    pub(super) fn begin_submission(self, pending: PendingJobSubmission) {
        self.pending_submission.set(Some(pending));
    }
    pub(super) fn clear_submission(self) {
        self.pending_submission.set(None);
    }
    pub(super) fn accept_submission(self, ids: Vec<String>, message: String) {
        self.pending_submission.update(|pending| {
            if let Some(pending) = pending {
                pending.expected_job_ids = ids;
                pending.message = message;
            }
        });
    }
    pub(super) fn job_submitted(self, summary: JobSummary) {
        self.jobs.update(|jobs| {
            if !jobs.iter().any(|job| job.id == summary.id) {
                jobs.insert(0, summary);
            }
        });
    }
    pub(super) fn jobs_retired(self, ids: &HashSet<String>) {
        self.jobs
            .update(|jobs| jobs.retain(|job| !ids.contains(&job.id)));
    }
    pub(super) fn label_preview_opened(self, preview: JobLabelPreviewSummary) {
        self.label_preview.set(Some(preview));
    }
    pub(super) fn clear_label_preview(self) {
        self.label_preview.set(None);
    }
    pub(super) fn track_pyramid(self, view: PyramidJobView) {
        self.pyramid.set(Some(view));
    }
    pub(super) fn clear_pyramid(self) {
        self.pyramid.set(None);
    }
    pub(super) fn output_seen(self, id: &str) -> bool {
        self.outputs_seen.get_value().contains(id)
    }
    pub(super) fn mark_output_seen(self, id: String) {
        self.outputs_seen.update_value(|seen| {
            seen.insert(id);
        });
    }
    pub(super) fn begin_selected_request(self, id: String) -> u64 {
        self.selected_target.set_value(Some(id));
        let generation = self.selected_generation.get_value().wrapping_add(1);
        self.selected_generation.set_value(generation);
        generation
    }
    pub(super) fn selected_request_matches(self, generation: u64, id: &str) -> bool {
        self.selected_generation.get_value() == generation
            && self.selected_target.get_value().as_deref() == Some(id)
    }
    pub(super) fn selected_request_generation(self) -> u64 {
        self.selected_generation.get_value()
    }
    pub(super) fn selection_targets(self, id: &str) -> bool {
        self.selected_target.get_value().as_deref() == Some(id)
    }
    pub(super) fn clear_selected_detail(self) {
        self.selected.set(None);
        self.selected_events.set(Vec::new());
        self.selected_stdout.set(String::new());
        self.selected_stderr.set(String::new());
        self.diagnostics_loaded_for.set_value(None);
    }
    pub(super) fn diagnostics_loaded(self, id: &str) -> bool {
        self.diagnostics_loaded_for.get_value().as_deref() == Some(id)
    }
    pub(super) fn claim_diagnostics(self, id: String) {
        self.diagnostics_loaded_for.set_value(Some(id));
    }
    pub(super) fn diagnostics_completed(
        self,
        events: Vec<newvolim_protocol::SequencedJobExecutionEvent>,
        stdout: String,
        stderr: String,
    ) {
        self.selected_events.set(events);
        self.selected_stdout.set(stdout);
        self.selected_stderr.set(stderr);
    }
    pub(super) fn install_socket(self, socket: Rc<RefCell<Socket>>) {
        self.socket.set_value(Some(socket));
    }

    pub(super) fn socket_closed(self) {
        self.socket.set_value(None);
    }

    pub(super) fn disconnect_socket(self) {
        if let Some(socket) = self.socket.get_value() {
            let _ = socket.borrow().ws.close();
        }
        self.socket.set_value(None);
    }

    pub(super) fn socket_generation(self) -> u64 {
        self.socket_generation.get_value()
    }

    pub(super) fn advance_socket_generation(self) -> u64 {
        let generation = self.socket_generation.get_value().wrapping_add(1);
        self.socket_generation.set_value(generation);
        generation
    }

    pub(super) fn new() -> Self {
        Self {
            jobs: RwSignal::new(Vec::new()),
            pending_submission: RwSignal::new(None),
            definitions: RwSignal::new(Vec::new()),
            output_roots: RwSignal::new(Vec::new()),
            new_kind: RwSignal::new(String::new()),
            selected: RwSignal::new(None),
            selected_generation: StoredValue::new(0),
            selected_target: StoredValue::new(None),
            selected_events: RwSignal::new(Vec::new()),
            selected_stdout: RwSignal::new(String::new()),
            selected_stderr: RwSignal::new(String::new()),
            diagnostics_loaded_for: StoredValue::new(None),
            label_preview: RwSignal::new(None),
            pyramid: RwSignal::new(None),
            outputs_seen: StoredValue::new(HashSet::new()),
            refresh_inflight: StoredValue::new(false),
            projection: StoredValue::new(JobProjection::default()),
            socket: StoredValue::new_local(None),
            socket_generation: StoredValue::new(0),
        }
    }

    pub(super) fn begin_refresh(self) -> bool {
        if self.refresh_inflight.get_value() {
            return false;
        }
        self.refresh_inflight.set_value(true);
        true
    }

    /// Invalidate every network owner tied to the previous connection. On an authority change,
    /// also drop server-owned projections so coincident job/model IDs cannot leak across servers.
    pub(super) fn reset_authority(self, clear_projection: bool) {
        self.socket_generation
            .update_value(|generation| *generation = generation.wrapping_add(1));
        self.disconnect_socket();
        self.refresh_inflight.set_value(false);
        self.pending_submission.set(None);
        self.invalidate_selected_request();
        if !clear_projection {
            return;
        }
        self.projection.set_value(JobProjection::default());
        self.jobs.set(Vec::new());
        self.definitions.set(Vec::new());
        self.output_roots.set(Vec::new());
        self.new_kind.set(String::new());
        self.selected.set(None);
        self.selected_events.set(Vec::new());
        self.selected_stdout.set(String::new());
        self.selected_stderr.set(String::new());
        self.diagnostics_loaded_for.set_value(None);
        self.label_preview.set(None);
        self.pyramid.set(None);
        self.outputs_seen.set_value(HashSet::new());
    }

    pub(super) fn finish_refresh(self) {
        self.refresh_inflight.set_value(false);
    }

    pub(super) fn apply_projection(self, event: JobProjectionEvent) -> Option<Vec<JobSummary>> {
        let jobs = self.projection.try_update_value(|projection| {
            projection.apply(event).then(|| projection.jobs().to_vec())
        })??;
        self.jobs.set(jobs.clone());
        if let Some(mut detail) = self.selected.get_untracked() {
            if let Some(summary) = jobs.iter().find(|job| job.id == detail.summary.id) {
                detail.summary = summary.clone();
                self.selected.set(Some(detail));
            } else {
                self.selected.set(None);
                self.selected_target.set_value(None);
            }
        }
        Some(jobs)
    }

    pub(super) fn invalidate_selected_request(self) {
        self.selected_target.set_value(None);
        self.selected_generation
            .update_value(|generation| *generation = generation.wrapping_add(1));
    }
}
