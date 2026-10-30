//! Jobs-page state ownership.
//!
//! Network methods remain on `Session` while they still need catalog/dataset coordination, but
//! their mutable state and latest-only refresh/socket generations have one explicit owner.

use std::{cell::RefCell, collections::HashSet, rc::Rc};

use leptos::prelude::*;
use newvolim_protocol::{
    JobDefinitionSummary, JobDetail, JobLabelPreviewSummary, JobOutputRootSummary, JobRunProgress,
    JobSummary,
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
    pub(super) selected_progress: RwSignal<Option<JobRunProgress>>,
    pub(super) selected_poll_generation: StoredValue<u64>,
    pub(super) selected_poll_target: StoredValue<Option<String>>,
    pub(super) selected_events: RwSignal<Vec<serde_json::Value>>,
    pub(super) selected_stdout: RwSignal<String>,
    pub(super) selected_stderr: RwSignal<String>,
    pub(super) label_preview: RwSignal<Option<JobLabelPreviewSummary>>,
    pub(super) pyramid: RwSignal<Option<PyramidJobView>>,
    pub(super) outputs_seen: StoredValue<HashSet<String>>,
    pub(super) refresh_inflight: StoredValue<bool>,
    pub(super) summaries_refresh_inflight: StoredValue<bool>,
    pub(super) summaries_refresh_queued: StoredValue<bool>,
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
            selected_progress: RwSignal::new(None),
            selected_poll_generation: StoredValue::new(0),
            selected_poll_target: StoredValue::new(None),
            selected_events: RwSignal::new(Vec::new()),
            selected_stdout: RwSignal::new(String::new()),
            selected_stderr: RwSignal::new(String::new()),
            label_preview: RwSignal::new(None),
            pyramid: RwSignal::new(None),
            outputs_seen: StoredValue::new(HashSet::new()),
            refresh_inflight: StoredValue::new(false),
            summaries_refresh_inflight: StoredValue::new(false),
            summaries_refresh_queued: StoredValue::new(false),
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

    pub(super) fn finish_refresh(self) {
        self.refresh_inflight.set_value(false);
    }

    /// Coalesce summary invalidations while one request is in flight.
    pub(super) fn begin_summary_refresh(self) -> bool {
        if self.summaries_refresh_inflight.get_value() {
            self.summaries_refresh_queued.set_value(true);
            return false;
        }
        self.summaries_refresh_inflight.set_value(true);
        true
    }

    pub(super) fn finish_summary_refresh(self) -> bool {
        self.summaries_refresh_inflight.set_value(false);
        let queued = self.summaries_refresh_queued.get_value();
        self.summaries_refresh_queued.set_value(false);
        queued
    }

    pub(super) fn stop_selected_poll(self) {
        self.selected_poll_target.set_value(None);
        self.selected_poll_generation
            .update_value(|generation| *generation = generation.wrapping_add(1));
    }
}
