//! Typed job result and event projections. Durable V1 JSON is decoded into these contracts by the
//! server; arbitrary JSON is retained only for explicitly schema-tagged external plugins.

use serde::{Deserialize, Serialize};

use crate::objects::collection::DatasetId;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum JobLifecycleState {
    Accepted,
    Starting,
    Running,
    Paused,
    AwaitingReview,
    Cancelling,
    Cleaning,
    CleanupFailed,
    Cancelled,
    Succeeded,
    Failed,
    Lost,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobViewerLink {
    pub label: String,
    pub dataset_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collection_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_view_url: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OpaquePluginPayload {
    pub schema: String,
    pub payload: serde_json::Value,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum JobResultDocument {
    DatasetInspection {
        files: u64,
        bytes: u64,
    },
    ImageConversion {
        series_written: Vec<usize>,
        input_file: String,
    },
    AnalysisCollection {
        collection_id: String,
        observations: u64,
        viewer_links: Vec<JobViewerLink>,
    },
    RegisteredMerge {
        reference_dataset: DatasetId,
        moving_datasets: Vec<DatasetId>,
        registration_channel: String,
        output_dataset: Option<DatasetId>,
    },
    LabelObjects {
        label: Option<String>,
        table: Option<String>,
        objects: Option<u64>,
        review_required: bool,
        reviewed_at_ms: Option<u64>,
        output_dataset: Option<DatasetId>,
        output_root_id: Option<String>,
    },
    Pyramid {
        added_levels: Vec<usize>,
        levels: u64,
        image_group: String,
        layout: String,
        uncompressed_bytes: u64,
    },
    Movie {
        movie_project_id: String,
        movie_project_revision: u64,
        frames: u64,
        artifact: String,
        manifest: String,
        poster: String,
    },
    ModelTraining {
        model_id: String,
        revision_id: String,
        snapshot_id: String,
        completed: u64,
        tasks: u64,
    },
    BuiltinCompletion {
        definition_id: String,
        output_dataset: Option<DatasetId>,
        viewer_links: Vec<JobViewerLink>,
    },
    ExternalPlugin {
        definition_id: String,
        opaque: OpaquePluginPayload,
    },
}

impl JobResultDocument {
    pub fn viewer_links(&self) -> &[JobViewerLink] {
        match self {
            Self::AnalysisCollection { viewer_links, .. } => viewer_links,
            Self::BuiltinCompletion { viewer_links, .. } => viewer_links,
            _ => &[],
        }
    }

    pub fn output_dataset(&self) -> Option<&DatasetId> {
        match self {
            Self::RegisteredMerge { output_dataset, .. }
            | Self::LabelObjects { output_dataset, .. }
            | Self::BuiltinCompletion { output_dataset, .. } => output_dataset.as_ref(),
            _ => None,
        }
    }

    pub fn artifact(&self) -> Option<&str> {
        match self {
            Self::Movie { artifact, .. } => Some(artifact),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum JobLifecycleEvent {
    Transition {
        at_ms: u64,
        state: JobLifecycleState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        phase: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        actor: Option<String>,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum JobExecutionEvent {
    TaskAdmitted {
        phase: u64,
        index: [u64; 3],
    },
    TaskCompleted {
        phase: u64,
        index: [u64; 3],
    },
    BlockWritten {
        phase: u64,
        index: [u64; 3],
    },
    BuiltinEvent {
        event_type: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        phase: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        index: Option<[u64; 3]>,
    },
    ExternalPlugin {
        opaque: OpaquePluginPayload,
    },
}

impl JobExecutionEvent {
    pub fn kind_name(&self) -> &str {
        match self {
            Self::TaskAdmitted { .. } => "taskAdmitted",
            Self::TaskCompleted { .. } => "taskCompleted",
            Self::BlockWritten { .. } => "blockWritten",
            Self::BuiltinEvent { event_type, .. } => event_type,
            Self::ExternalPlugin { .. } => "externalPlugin",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SequencedJobExecutionEvent {
    pub sequence: u64,
    pub event: JobExecutionEvent,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_results_and_events_reject_unknown_fields() {
        let mut result = serde_json::json!({"kind":"datasetInspection","files":2,"bytes":9});
        assert!(serde_json::from_value::<JobResultDocument>(result.clone()).is_ok());
        result["typo"] = serde_json::json!(true);
        assert!(serde_json::from_value::<JobResultDocument>(result).is_err());

        let event = serde_json::json!({
            "kind":"transition", "atMs":4, "state":"running", "surprise":1
        });
        assert!(serde_json::from_value::<JobLifecycleEvent>(event).is_err());
    }

    #[test]
    fn only_schema_tagged_plugin_results_preserve_opaque_json() {
        let document = JobResultDocument::ExternalPlugin {
            definition_id: "plugin.example".into(),
            opaque: OpaquePluginPayload {
                schema: "example.result/v2".into(),
                payload: serde_json::json!({"anything":[1,2,3]}),
            },
        };
        let encoded = serde_json::to_value(&document).unwrap();
        assert_eq!(encoded["opaque"]["schema"], "example.result/v2");
        assert_eq!(
            serde_json::from_value::<JobResultDocument>(encoded).unwrap(),
            document
        );
    }
}
