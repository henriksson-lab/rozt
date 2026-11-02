use super::definition_registry::DEFINITION_REGISTRY;
use super::legacy_result::decode_legacy_execution_event;
use super::{JobExecutionEvent, Value};
use std::{collections::VecDeque, path::PathBuf};

pub(super) struct JobMonitor {
    pub(super) tail: blockflow_progress::Tail,
    pub(super) fold: blockflow_progress::Fold,
    pub(super) events: VecDeque<(u64, JobExecutionEvent)>,
    pub(super) last_heartbeat_at_ms: Option<u64>,
    pub(super) external_definition: Option<String>,
}

impl JobMonitor {
    pub(super) fn new(path: PathBuf, definition_id: &str) -> Self {
        Self {
            tail: blockflow_progress::Tail::new(path),
            fold: Default::default(),
            events: Default::default(),
            last_heartbeat_at_ms: None,
            external_definition: DEFINITION_REGISTRY
                .descriptor(definition_id)
                .is_err()
                .then(|| definition_id.to_owned()),
        }
    }

    pub(super) fn poll(&mut self) -> Result<(), String> {
        for record in self.tail.poll().map_err(|error| error.to_string())? {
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
