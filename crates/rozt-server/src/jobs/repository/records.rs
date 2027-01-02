//! Durable repository records and the in-memory job projection owned by the repository layer.

use std::{
    collections::VecDeque,
    sync::{atomic::AtomicBool, Arc, Mutex},
};

use rozt_protocol::{
    JobBatchSubmissionResult, JobExecutionEvent, JobLaunchDraft, JobManifest, JobSummary,
};
use serde::{Deserialize, Serialize};

pub(crate) struct JobMonitor {
    pub(crate) tail: blockflow_progress::Tail,
    pub(crate) fold: blockflow_progress::Fold,
    pub(crate) has_grid: bool,
    pub(crate) events: VecDeque<(u64, JobExecutionEvent)>,
    pub(crate) last_heartbeat_at_ms: Option<u64>,
    pub(crate) external_definition: Option<String>,
}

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
    /// The complete child identity set is journaled, but no durable output reservation is
    /// acknowledged yet. The persisted spelling remains legacy `preparing` for compatibility.
    #[serde(rename = "preparing", alias = "planned")]
    Planned,
    /// Every output destination is durably reserved for its predeclared child.
    Reserved,
    /// Every child job is durably persisted in deferred (not dispatchable) form.
    Admitted,
    /// The atomic batch boundary is visible; its children may now be dispatched.
    Committed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BatchAdmissionEvent {
    OutputsReserved,
    ChildrenAdmitted,
    Commit,
}

impl BatchAdmissionState {
    /// The single authoritative transition table for durable batch admission. Replaying the event
    /// which produced the current state is idempotent; skipping or reversing a phase is rejected.
    pub(crate) fn apply(self, event: BatchAdmissionEvent) -> Result<Self, &'static str> {
        let next = match (self, event) {
            (Self::Planned, BatchAdmissionEvent::OutputsReserved) => Self::Reserved,
            (Self::Reserved, BatchAdmissionEvent::ChildrenAdmitted) => Self::Admitted,
            (Self::Admitted, BatchAdmissionEvent::Commit) => Self::Committed,
            (Self::Reserved, BatchAdmissionEvent::OutputsReserved)
            | (Self::Admitted, BatchAdmissionEvent::ChildrenAdmitted)
            | (Self::Committed, BatchAdmissionEvent::Commit) => self,
            _ => return Err("invalid batch admission transition"),
        };
        Ok(next)
    }

    pub(crate) const fn committed(self) -> bool {
        matches!(self, Self::Committed)
    }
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

#[cfg(test)]
mod tests {
    use super::{BatchAdmissionEvent as Event, BatchAdmissionState as State, PersistedJobBatch};
    use rozt_protocol::{JobBatchId, JobBatchMode, JobBatchSubmissionResult};

    #[test]
    fn batch_admission_transition_table_rejects_skips_and_reversals() {
        assert!(State::Planned.apply(Event::ChildrenAdmitted).is_err());
        assert!(State::Planned.apply(Event::Commit).is_err());
        let reserved = State::Planned.apply(Event::OutputsReserved).unwrap();
        assert_eq!(reserved.apply(Event::OutputsReserved).unwrap(), reserved);
        assert!(reserved.apply(Event::Commit).is_err());
        let admitted = reserved.apply(Event::ChildrenAdmitted).unwrap();
        assert!(admitted.apply(Event::OutputsReserved).is_err());
        let committed = admitted.apply(Event::Commit).unwrap();
        assert!(committed.committed());
        assert_eq!(committed.apply(Event::Commit).unwrap(), committed);
        assert!(committed.apply(Event::ChildrenAdmitted).is_err());
    }

    #[test]
    fn legacy_preparing_batch_state_decodes_as_planned() {
        assert_eq!(
            serde_json::from_str::<State>(r#""preparing""#).unwrap(),
            State::Planned
        );
        assert_eq!(
            serde_json::to_string(&State::Planned).unwrap(),
            r#""preparing""#
        );
    }

    #[test]
    fn legacy_batch_without_admission_state_remains_committed() {
        let result = JobBatchSubmissionResult {
            batch_id: JobBatchId("legacy".into()),
            mode: JobBatchMode::MapEach,
            jobs: Vec::new(),
        };
        let decoded: PersistedJobBatch = serde_json::from_value(serde_json::json!({
            "owner": "guest",
            "definitionId": "legacy-job",
            "definitionVersion": 1,
            "result": result,
        }))
        .unwrap();
        assert_eq!(decoded.admission, State::Committed);
    }
}
