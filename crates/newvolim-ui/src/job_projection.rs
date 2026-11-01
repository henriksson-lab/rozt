//! Revisioned client projection of the server-owned job list.

use newvolim_protocol::{JobProjectionEvent, JobSummary};

#[derive(Clone, Debug, Default)]
pub struct JobProjection {
    revision: Option<u64>,
    jobs: Vec<JobSummary>,
}

impl JobProjection {
    pub fn revision(&self) -> Option<u64> {
        self.revision
    }

    pub fn jobs(&self) -> &[JobSummary] {
        &self.jobs
    }

    /// Apply one authoritative delta. Duplicate and stale websocket frames are harmless.
    pub fn apply(&mut self, event: JobProjectionEvent) -> bool {
        if self
            .revision
            .is_some_and(|revision| event.revision <= revision)
        {
            return false;
        }
        for removed in event.removals {
            self.jobs.retain(|job| job.id != removed.0);
        }
        for summary in event.upserts {
            if let Some(current) = self.jobs.iter_mut().find(|job| job.id == summary.id) {
                *current = summary;
            } else {
                self.jobs.push(summary);
            }
        }
        self.jobs
            .sort_by_key(|job| std::cmp::Reverse(job.submitted_at_ms));
        self.revision = Some(event.revision);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(revision: u64, id: &str, submitted_at_ms: u64) -> JobProjectionEvent {
        let mut summary: JobSummary = serde_json::from_value(serde_json::json!({
            "id": id, "displayName": id, "definitionId": "test", "definitionVersion": 1,
            "inputDataset": "image", "output": {"kind":"inInputDataset"},
            "backend": "local", "state": "running", "submittedAtMs": submitted_at_ms,
            "startedAtMs": null, "finishedAtMs": null, "submitter": "guest",
            "progress": {"phase":"run", "completed":0, "total":1, "message":""},
            "resources": {"profileId":"default", "backend":"localProcess", "cpusPerNode":1,
                "maximumMemoryPerNode":1, "gpusPerNode":0}, "retryOf": null, "error": null
        }))
        .unwrap();
        summary.progress.completed = revision;
        JobProjectionEvent {
            revision,
            upserts: vec![summary],
            removals: Vec::new(),
            dataset_changes: Vec::new(),
        }
    }

    #[test]
    fn stale_projection_cannot_roll_back_newer_progress() {
        let mut projection = JobProjection::default();
        assert!(projection.apply(event(4, "a", 1)));
        assert!(!projection.apply(event(3, "a", 1)));
        assert_eq!(projection.revision(), Some(4));
        assert_eq!(projection.jobs()[0].progress.completed, 4);
    }

    #[test]
    fn removals_precede_upserts_and_order_is_stable() {
        let mut projection = JobProjection::default();
        projection.apply(event(1, "a", 1));
        let mut next = event(2, "b", 2);
        next.removals.push(newvolim_protocol::JobId("a".into()));
        projection.apply(next);
        assert_eq!(
            projection
                .jobs()
                .iter()
                .map(|job| job.id.as_str())
                .collect::<Vec<_>>(),
            vec!["b"]
        );
    }
}
