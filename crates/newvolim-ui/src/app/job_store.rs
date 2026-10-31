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
    pub(super) jobs: RwSignal<Vec<JobSummary>>,
    pub(super) pending_submission: RwSignal<Option<PendingJobSubmission>>,
    pub(super) definitions: RwSignal<Vec<JobDefinitionSummary>>,
    pub(super) output_roots: RwSignal<Vec<JobOutputRootSummary>>,
    pub(super) new_kind: RwSignal<String>,
    pub(super) selected: RwSignal<Option<JobDetail>>,
    pub(super) selected_generation: StoredValue<u64>,
    pub(super) selected_target: StoredValue<Option<String>>,
    pub(super) selected_events: RwSignal<Vec<newvolim_protocol::SequencedJobExecutionEvent>>,
    pub(super) selected_stdout: RwSignal<String>,
    pub(super) selected_stderr: RwSignal<String>,
    pub(super) diagnostics_loaded_for: StoredValue<Option<String>>,
    pub(super) label_preview: RwSignal<Option<JobLabelPreviewSummary>>,
    pub(super) pyramid: RwSignal<Option<PyramidJobView>>,
    pub(super) outputs_seen: StoredValue<HashSet<String>>,
    pub(super) refresh_inflight: StoredValue<bool>,
    projection: StoredValue<JobProjection>,
    pub(super) socket: StoredValue<Option<Rc<RefCell<Socket>>>, LocalStorage>,
    pub(super) socket_generation: StoredValue<u64>,
}

impl JobStore {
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
        if let Some(socket) = self.socket.get_value() {
            let _ = socket.borrow().ws.close();
        }
        self.socket.set_value(None);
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
