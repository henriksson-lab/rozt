//! Durable repository records and the in-memory job projection owned by the repository layer.

use std::sync::{atomic::AtomicBool, Arc, Mutex};

use newvolim_protocol::{JobBatchSubmissionResult, JobLaunchDraft, JobManifest, JobSummary};
use serde::{Deserialize, Serialize};

use super::monitor::JobMonitor;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PersistedLaunchDraft {
    pub(crate) owner: String,
    pub(crate) draft: JobLaunchDraft,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PersistedJobBatch {
    pub(crate) owner: String,
    pub(crate) definition_id: String,
    pub(crate) definition_version: u32,
    #[serde(default = "committed_batch_admission")]
    pub(crate) admission: BatchAdmissionState,
    #[serde(default)]
    pub(crate) cancellation: Option<BatchCancellationIntent>,
    pub(crate) result: JobBatchSubmissionResult,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct BatchCancellationIntent {
    pub(crate) remaining_job_ids: Vec<String>,
    pub(crate) requested_at_ms: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum BatchAdmissionState {
    Preparing,
    Committed,
}

const fn committed_batch_admission() -> BatchAdmissionState {
    BatchAdmissionState::Committed
}

#[derive(Clone)]
pub(crate) struct StoredJob {
    pub(crate) manifest: JobManifest,
    pub(crate) summary: JobSummary,
    pub(crate) cancel: Arc<AtomicBool>,
    pub(crate) monitor: Arc<Mutex<JobMonitor>>,
}
