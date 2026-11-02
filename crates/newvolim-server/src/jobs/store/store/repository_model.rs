//! Durable repository records and the in-memory job projection owned by the repository layer.

use std::sync::{atomic::AtomicBool, Arc, Mutex};

use newvolim_protocol::{JobBatchSubmissionResult, JobLaunchDraft, JobManifest, JobSummary};
use serde::{Deserialize, Serialize};

use super::JobMonitor;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct PersistedLaunchDraft {
    pub(super) owner: String,
    pub(super) draft: JobLaunchDraft,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct PersistedJobBatch {
    pub(super) owner: String,
    pub(super) definition_id: String,
    pub(super) definition_version: u32,
    #[serde(default = "committed_batch_admission")]
    pub(super) admission: BatchAdmissionState,
    #[serde(default)]
    pub(super) cancellation: Option<BatchCancellationIntent>,
    pub(super) result: JobBatchSubmissionResult,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct BatchCancellationIntent {
    pub(super) remaining_job_ids: Vec<String>,
    pub(super) requested_at_ms: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum BatchAdmissionState {
    Preparing,
    Committed,
}

const fn committed_batch_admission() -> BatchAdmissionState {
    BatchAdmissionState::Committed
}

#[derive(Clone)]
pub(in crate::jobs::store) struct StoredJob {
    pub(in crate::jobs::store) manifest: JobManifest,
    pub(in crate::jobs::store) summary: JobSummary,
    pub(in crate::jobs::store) cancel: Arc<AtomicBool>,
    pub(in crate::jobs::store) monitor: Arc<Mutex<JobMonitor>>,
}
