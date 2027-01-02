use super::legacy_result::decode_legacy_execution_event;
use super::records::JobMonitor;
use serde_json::Value;
use std::path::PathBuf;

impl JobMonitor {
    pub(crate) fn new(path: PathBuf, definition_id: &str, definition_registered: bool) -> Self {
        Self {
            tail: blockflow_progress::Tail::new(path),
            fold: Default::default(),
            has_grid: false,
            events: Default::default(),
            last_heartbeat_at_ms: None,
            external_definition: (!definition_registered).then(|| definition_id.to_owned()),
        }
    }

    pub(crate) fn poll(&mut self) -> Result<(), String> {
        for record in self.tail.poll().map_err(|error| error.to_string())? {
            if let blockflow_progress::Record::Header(header) = &record {
                self.has_grid = !header.phases.is_empty();
                self.last_heartbeat_at_ms = None;
            }
            if let blockflow_progress::Record::Heartbeat(heartbeat) = &record {
                self.last_heartbeat_at_ms = Some(heartbeat.t_unix_ms);
            }
            self.fold.feed(&record);
            if let blockflow_progress::Record::Event(event) = &record {
                let value: Value = record
                    .json()
                    .ok()
                    .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                    .unwrap_or(Value::Null);
                self.events.push_back((
                    event.seq,
                    decode_legacy_execution_event(value, self.external_definition.as_deref()),
                ));
                while self.events.len() > 10_000 {
                    self.events.pop_front();
                }
            }
        }
        Ok(())
    }
}

impl JobMonitor {
    fn work_summary(&self) -> Option<rozt_protocol::JobProgress> {
        let w = self.fold.work()?;
        let completed = match w.total {
            Some(n) => format!("{}/{n}", w.completed),
            None => w.completed.to_string(),
        };
        let mut message = format!("{} · {completed} {} completed", w.stage, w.unit);
        for (n, label) in [
            (w.pending, "pending"),
            (w.dispatched, "dispatched"),
            (w.cached, "cached"),
            (w.failed, "failed"),
            (w.reissued, "reissued"),
            (
                w.workers_live,
                if w.workers_live == 1 {
                    "registered worker"
                } else {
                    "registered workers"
                },
            ),
        ] {
            if n > 0 {
                message.push_str(&format!(" · {n} {label}"));
            }
        }
        Some(rozt_protocol::JobProgress {
            phase: w.stage.clone(),
            completed: w.completed,
            total: w.total.unwrap_or(0),
            message,
        })
    }
}

impl super::owner::JobRepository {
    /// Sample the job's stream without holding the repository lock during file IO.
    /// The lifecycle owns the final message even if a last heartbeat arrives late.
    pub(crate) fn refresh_work(&self, id: &str) -> Result<(), String> {
        use rozt_protocol::JobLifecycleState;
        let monitor = {
            let jobs = self.lock()?;
            let job = jobs.get(id).ok_or("job disappeared")?;
            if job.summary.state != JobLifecycleState::Running {
                return Ok(());
            }
            job.monitor.clone()
        };
        let (sample, heartbeat, workers) = {
            let mut monitor = monitor.lock().map_err(|_| "job monitor lock poisoned")?;
            if monitor.has_grid {
                return Ok(());
            }
            monitor.poll()?;
            let Some(sample) = monitor.work_summary() else {
                return Ok(());
            };
            (
                sample,
                monitor.last_heartbeat_at_ms,
                monitor
                    .fold
                    .work()
                    .map(|w| w.workers.clone())
                    .unwrap_or_default(),
            )
        };
        // A sample is already recoverable from the progress stream. Appending a
        // lifecycle transition here would also scan the entire history every tick.
        {
            let mut jobs = self.lock()?;
            let Some(job) = jobs.get_mut(id) else {
                return Ok(());
            };
            if !std::sync::Arc::ptr_eq(&monitor, &job.monitor)
                || job.summary.state != JobLifecycleState::Running
                || job.cancel.load(std::sync::atomic::Ordering::Acquire)
            {
                return Ok(());
            }
            let summary = &mut job.summary;
            if summary.last_heartbeat_at_ms == heartbeat
                && summary.progress == sample
                && summary.worker_samples == workers
            {
                return Ok(());
            }
            summary.progress = sample;
            summary.worker_samples = workers;
            summary.last_heartbeat_at_ms = heartbeat;
        }
        self.notify().map_err(|error| error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use blockflow_progress::{Outcome, WorkSnapshot, WorkWriter};

    #[test]
    fn report_dynamic_work_without_making_the_queue_a_total() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("progress.jsonl");
        let mut monitor = JobMonitor::new(path.clone(), "search", true);
        let mut writer = WorkWriter::create(&path, "run").unwrap();
        writer
            .update(WorkSnapshot {
                stage: "Search".into(),
                unit: "tasks".into(),
                completed: 100,
                pending: 3,
                workers_live: 2,
                ..Default::default()
            })
            .unwrap();
        monitor.poll().unwrap();
        let summary = monitor.work_summary().unwrap();
        assert_eq!((summary.completed, summary.total), (100, 0));
        assert!(summary.message.contains("3 pending"));
        assert!(summary.message.contains("2 registered workers"));
        assert!(monitor.last_heartbeat_at_ms.is_some());
        writer
            .update(WorkSnapshot {
                stage: "Export".into(),
                unit: "pieces".into(),
                completed: 2,
                total: Some(7),
                ..Default::default()
            })
            .unwrap();
        writer.finish(Outcome::Ok, None).unwrap();
        monitor.poll().unwrap();
        let summary = monitor.work_summary().unwrap();
        assert_eq!((summary.completed, summary.total), (2, 7));
        assert_eq!(monitor.fold.progress().unwrap().outcome, Some(Outcome::Ok));
    }
}
