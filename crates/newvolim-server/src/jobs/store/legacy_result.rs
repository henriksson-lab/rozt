//! Explicit adapters for persisted V1 job results and execution events.

use newvolim_protocol::{
    DatasetId, JobExecutionEvent, JobLifecycleState, JobResultDocument, JobSummary, JobViewerLink,
};
use serde_json::Value;

use crate::jobs::definitions::registry::DefinitionRegistry;

/// The deliberately narrow installed-definition authority needed while reading V1 records.
///
/// Keeping this handle beside the compatibility codec prevents persistence adapters from
/// reaching back into the job-store composition module for its process-global registry.
#[derive(Clone, Copy)]
pub(super) struct LegacyDefinitionAuthority {
    registry: &'static DefinitionRegistry,
}

impl LegacyDefinitionAuthority {
    pub(super) const fn new(registry: &'static DefinitionRegistry) -> Self {
        Self { registry }
    }

    fn decode_result(self, id: &str, value: Value) -> Result<JobResultDocument, String> {
        self.registry.decode_result(id, value)
    }

    fn publishes_viewer_output(self, id: &str) -> Result<bool, String> {
        self.registry
            .descriptor(id)
            .map(|descriptor| descriptor.publishes_viewer_output)
    }
}

pub(super) fn viewer_links(
    definitions: LegacyDefinitionAuthority,
    summary: &JobSummary,
    result: Option<&JobResultDocument>,
) -> Vec<JobViewerLink> {
    let emitted = result
        .map(JobResultDocument::viewer_links)
        .unwrap_or_default();
    if !emitted.is_empty() {
        return emitted.to_vec();
    }
    if summary.state != JobLifecycleState::Succeeded
        || definitions
            .publishes_viewer_output(&summary.definition_id)
            .is_ok_and(|publishes| !publishes)
    {
        return Vec::new();
    }
    let dataset_id = result
        .and_then(JobResultDocument::output_dataset)
        .map(DatasetId::as_str)
        .unwrap_or(summary.input_dataset.as_str())
        .to_owned();
    vec![JobViewerLink {
        label: "Open output in ROZT".into(),
        dataset_id,
        collection_id: None,
        shared_view_url: None,
    }]
}

pub(crate) fn legacy_string(value: &Value, field: &str) -> Option<String> {
    value.get(field).and_then(Value::as_str).map(str::to_owned)
}

pub(crate) fn legacy_u64(value: &Value, field: &str) -> Option<u64> {
    value.get(field).and_then(Value::as_u64)
}

pub(crate) fn legacy_dataset(value: &Value, field: &str) -> Option<DatasetId> {
    legacy_string(value, field).map(DatasetId)
}

pub(super) fn decode_legacy_result(
    definitions: LegacyDefinitionAuthority,
    definition_id: &str,
    value: Value,
) -> Result<JobResultDocument, String> {
    if definitions.registry.descriptor(definition_id).is_ok() {
        return definitions.decode_result(definition_id, value);
    }
    Ok(JobResultDocument::ExternalPlugin {
        definition_id: definition_id.to_owned(),
        opaque: newvolim_protocol::OpaquePluginPayload {
            schema: legacy_string(&value, "schema")
                .unwrap_or_else(|| "legacy.external-result/v1".into()),
            payload: value,
        },
    })
}

pub(crate) fn legacy_viewer_links(value: &Value) -> Result<Vec<JobViewerLink>, String> {
    value
        .get("viewerLinks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|item| serde_json::from_value(item.clone()).map_err(|error| error.to_string()))
        .collect()
}

fn legacy_event_index(value: &Value) -> Option<[u64; 3]> {
    let values = value.get("index")?.as_array()?;
    (values.len() == 3)
        .then(|| std::array::from_fn(|axis| values[axis].as_u64().unwrap_or_default()))
}

pub(super) fn decode_legacy_execution_event(
    value: Value,
    external_definition: Option<&str>,
) -> JobExecutionEvent {
    if let Some(definition_id) = external_definition {
        let schema = value
            .get("schema")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| format!("legacy.{definition_id}.event/v1"));
        return JobExecutionEvent::ExternalPlugin {
            opaque: newvolim_protocol::OpaquePluginPayload {
                schema,
                payload: value,
            },
        };
    }
    let event_type = value
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_owned();
    let phase = value.get("phase").and_then(Value::as_u64);
    let index = legacy_event_index(&value);
    match (event_type.as_str(), phase, index) {
        ("task_admitted", Some(phase), Some(index)) => {
            JobExecutionEvent::TaskAdmitted { phase, index }
        }
        ("task_completed", Some(phase), Some(index)) => {
            JobExecutionEvent::TaskCompleted { phase, index }
        }
        ("block_written", Some(phase), Some(index)) => {
            JobExecutionEvent::BlockWritten { phase, index }
        }
        _ => JobExecutionEvent::BuiltinEvent {
            event_type,
            phase,
            index,
        },
    }
}
