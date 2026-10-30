//! Provider-neutral wire contracts for ROZT assistants.
//!
//! This crate intentionally contains no model provider, MCP, server, or UI logic. Both the
//! in-browser assistant and external agents use these contracts so that schemas and camel-case
//! wire names have one Rust source of truth.

use schemars::JsonSchema;
use serde::{de, Deserialize, Deserializer, Serialize};

pub const ASSISTANT_SCHEMA_VERSION: SchemaVersion = SchemaVersion(1);

#[derive(Clone, Copy, Debug, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(transparent)]
pub struct SchemaVersion(#[schemars(range(min = 1, max = 1))] pub u32);

impl<'de> Deserialize<'de> for SchemaVersion {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = u32::deserialize(deserializer)?;
        if value == ASSISTANT_SCHEMA_VERSION.0 {
            Ok(Self(value))
        } else {
            Err(de::Error::custom(format_args!(
                "unsupported assistant schema version {value}; expected {}",
                ASSISTANT_SCHEMA_VERSION.0
            )))
        }
    }
}

macro_rules! stable_id {
    ($name:ident) => {
        #[derive(
            Clone, Debug, Deserialize, Eq, Hash, JsonSchema, Ord, PartialEq, PartialOrd, Serialize,
        )]
        #[serde(transparent)]
        pub struct $name(pub String);

        impl $name {
            pub fn new(value: impl Into<String>) -> Self {
                Self(value.into())
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl From<String> for $name {
            fn from(value: String) -> Self {
                Self(value)
            }
        }

        impl From<&str> for $name {
            fn from(value: &str) -> Self {
                Self(value.to_owned())
            }
        }
    };
}

stable_id!(AssistantSessionId);
stable_id!(AssistantRunId);
stable_id!(ConversationId);
stable_id!(MessageId);
stable_id!(CommandId);
stable_id!(ConfirmationId);
stable_id!(ToolCallId);
stable_id!(ToolName);
stable_id!(DatasetId);
stable_id!(ImageInstanceId);
stable_id!(LayerId);
stable_id!(EntityId);
stable_id!(JobId);
stable_id!(ArtifactId);
stable_id!(SnapshotId);
stable_id!(ProviderId);
stable_id!(ModelId);

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AssistantSessionState {
    Pairing,
    Connected,
    Disconnected,
    Revoked,
    Expired,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AssistantSessionDescriptor {
    pub schema_version: SchemaVersion,
    pub session_id: AssistantSessionId,
    pub conversation_id: ConversationId,
    pub state: AssistantSessionState,
    pub ui_revision: u64,
    pub scoped_dataset_ids: Vec<DatasetId>,
    pub live_tab_control: bool,
    pub connected_at_ms: Option<u64>,
    pub last_heartbeat_at_ms: Option<u64>,
    pub expires_at_ms: Option<u64>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AssistantRisk {
    Observe,
    PixelEgress,
    ReversibleView,
    Draft,
    Commit,
    Job,
    DestructiveExternal,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AssistantAccess {
    PublicRead,
    AuthenticatedRead,
    TransientViewWrite,
    DatasetWrite,
    JobControl,
    Administration,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ExecutionTarget {
    Server,
    LiveTab,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ConfirmationRequirement {
    None,
    PixelEgressNotice,
    Explicit,
    RenderedDiff,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ConfirmationDisposition {
    Pending,
    Approved,
    Rejected,
    Expired,
    Superseded,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConfirmationRequest {
    pub confirmation_id: ConfirmationId,
    pub tool_call_id: ToolCallId,
    pub risk: AssistantRisk,
    pub requirement: ConfirmationRequirement,
    pub title: String,
    pub summary: String,
    pub affected_entity_ids: Vec<EntityId>,
    pub expires_at_ms: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConfirmationDecision {
    pub schema_version: SchemaVersion,
    pub confirmation_id: ConfirmationId,
    pub disposition: ConfirmationDisposition,
    pub decided_at_ms: u64,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RunBudget {
    pub wall_time_ms: u64,
    pub model_turns: u32,
    pub tool_calls: u32,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub image_bytes: u64,
    pub table_rows: u64,
    pub geometry_points: u64,
    pub estimated_cost_micros: Option<u64>,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RunUsage {
    pub elapsed_ms: u64,
    pub model_turns: u32,
    pub tool_calls: u32,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub image_bytes: u64,
    pub table_rows: u64,
    pub geometry_points: u64,
    pub estimated_cost_micros: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelCapabilities {
    pub native_tool_calling: bool,
    pub structured_output: bool,
    pub streaming: bool,
    pub cancellation: bool,
    pub image_mime_types: Vec<String>,
    pub max_context_tokens: Option<u64>,
    pub max_output_tokens: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelDescriptor {
    pub provider_id: ProviderId,
    pub model_id: ModelId,
    pub display_name: String,
    pub revision: Option<String>,
    pub capabilities: ModelCapabilities,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProviderDescriptor {
    pub provider_id: ProviderId,
    pub display_name: String,
    pub execution_host: ProviderExecutionHost,
    pub models: Vec<ModelDescriptor>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ProviderExecutionHost {
    DeploymentServer,
    PersonalConnector,
    LocalBrowser,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SourceRevisionRef {
    pub dataset_id: DatasetId,
    pub source_revision: String,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LayerRevisionRef {
    pub dataset_id: DatasetId,
    pub layer_id: LayerId,
    pub revision: u64,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RevisionExpectation {
    pub ui_revision: Option<u64>,
    pub sources: Vec<SourceRevisionRef>,
    pub layers: Vec<LayerRevisionRef>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AssistantPage {
    Catalog,
    Viewer,
    Analysis,
    Plates,
    Jobs,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Plane {
    Xy,
    Xz,
    Yz,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetContextRef {
    pub dataset_id: DatasetId,
    pub source_revision: String,
    pub display_name: String,
    pub image_instance_ids: Vec<ImageInstanceId>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PaneContextRef {
    pub pane_id: String,
    pub kind: PaneKind,
    pub dataset_id: Option<DatasetId>,
    pub image_instance_id: Option<ImageInstanceId>,
    pub focus_xyz: Option<[f64; 3]>,
    pub zoom: Option<f64>,
    pub timepoint: Option<u32>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    tag = "kind",
    deny_unknown_fields
)]
pub enum PaneKind {
    Plane { plane: Plane, slice: f64 },
    Volume,
    Analysis,
    LineProfile,
    Gate,
    Other { name: String },
}

#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SelectionContext {
    pub layer_ids: Vec<LayerId>,
    pub entity_ids: Vec<EntityId>,
    pub job_id: Option<JobId>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum LoadingState {
    Loading,
    Ready,
    Error,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LoadingSummary {
    pub subject: String,
    pub state: LoadingState,
    pub message: Option<String>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AssistantContextSnapshot {
    pub schema_version: SchemaVersion,
    pub session_id: AssistantSessionId,
    pub ui_revision: u64,
    pub page: AssistantPage,
    pub datasets: Vec<DatasetContextRef>,
    pub panes: Vec<PaneContextRef>,
    pub selection: SelectionContext,
    pub loading: Vec<LoadingSummary>,
    pub allowed_tools: Vec<ToolName>,
    pub remaining_budget: RunBudget,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AxisDescriptor {
    pub name: String,
    pub length: u64,
    pub unit: Option<String>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChannelDescriptor {
    pub index: u32,
    pub name: String,
    pub display_min: Option<f64>,
    pub display_max: Option<f64>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetDescription {
    pub dataset_id: DatasetId,
    pub source_revision: String,
    pub axes: Vec<AxisDescriptor>,
    pub channels: Vec<ChannelDescriptor>,
    pub pyramid_levels: u32,
    pub layer_ids: Vec<LayerId>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum RoiProduct {
    SourceRoi,
    RenderedView,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    tag = "kind",
    deny_unknown_fields
)]
pub enum RoiRegion {
    PlaneRect {
        plane: Plane,
        slice: f64,
        min_uv: [f64; 2],
        max_uv: [f64; 2],
    },
    Box3d {
        min_xyz: [f64; 3],
        max_xyz: [f64; 3],
    },
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageInspectRoiArgs {
    pub dataset_id: DatasetId,
    pub image_instance_id: Option<ImageInstanceId>,
    pub region: RoiRegion,
    pub product: RoiProduct,
    pub timepoint: u32,
    pub channels: Vec<u32>,
    pub output_size: [u32; 2],
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageArtifact {
    pub artifact_id: ArtifactId,
    pub mime_type: String,
    pub byte_length: u64,
    pub content_digest: String,
    pub expires_at_ms: u64,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    tag = "tool",
    content = "arguments",
    deny_unknown_fields
)]
pub enum ToolRequest {
    #[serde(rename = "rozt.context.get")]
    ContextGet,
    #[serde(rename = "rozt.dataset.describe")]
    DatasetDescribe { dataset_id: DatasetId },
    #[serde(rename = "rozt.selection.describe")]
    SelectionDescribe,
    #[serde(rename = "rozt.image.inspect_roi")]
    ImageInspectRoi(ImageInspectRoiArgs),
    #[serde(rename = "rozt.view.set_focus")]
    ViewSetFocus { focus_xyz: [f64; 3] },
    #[serde(rename = "rozt.view.set_slice")]
    ViewSetSlice { pane_id: String, slice: f64 },
    #[serde(rename = "rozt.view.set_timepoint")]
    ViewSetTimepoint { timepoint: u32 },
    #[serde(rename = "rozt.view.set_channel_display")]
    ViewSetChannelDisplay(ChannelDisplayCommand),
    #[serde(rename = "rozt.view.restore")]
    ViewRestore { snapshot_id: SnapshotId },
}

impl ToolRequest {
    pub fn name(&self) -> &'static str {
        match self {
            Self::ContextGet => "rozt.context.get",
            Self::DatasetDescribe { .. } => "rozt.dataset.describe",
            Self::SelectionDescribe => "rozt.selection.describe",
            Self::ImageInspectRoi(_) => "rozt.image.inspect_roi",
            Self::ViewSetFocus { .. } => "rozt.view.set_focus",
            Self::ViewSetSlice { .. } => "rozt.view.set_slice",
            Self::ViewSetTimepoint { .. } => "rozt.view.set_timepoint",
            Self::ViewSetChannelDisplay(_) => "rozt.view.set_channel_display",
            Self::ViewRestore { .. } => "rozt.view.restore",
        }
    }
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AssistantToolCall {
    pub schema_version: SchemaVersion,
    pub run_id: AssistantRunId,
    pub tool_call_id: ToolCallId,
    pub request: ToolRequest,
    pub expected_revisions: RevisionExpectation,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    tag = "kind",
    content = "value",
    deny_unknown_fields
)]
pub enum ToolResultPayload {
    ContextSnapshot(AssistantContextSnapshot),
    DatasetDescription(DatasetDescription),
    ImageArtifact(ImageArtifact),
    ViewChanged(ViewChangeResult),
    Acknowledgement { message: String },
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AssistantToolResult {
    pub schema_version: SchemaVersion,
    pub run_id: AssistantRunId,
    pub tool_call_id: ToolCallId,
    pub revisions: RevisionExpectation,
    pub outcome: ToolOutcome,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    tag = "status",
    content = "result",
    deny_unknown_fields
)]
pub enum ToolOutcome {
    Success(ToolResultPayload),
    Error(AssistantError),
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChannelDisplayCommand {
    pub dataset_id: DatasetId,
    pub image_instance_id: Option<ImageInstanceId>,
    pub channel: u32,
    pub visible: Option<bool>,
    pub window_min: Option<f64>,
    pub window_max: Option<f64>,
    pub opacity: Option<f64>,
    pub inverted: Option<bool>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    tag = "kind",
    content = "arguments",
    deny_unknown_fields
)]
pub enum UiCommand {
    SetFocus { focus_xyz: [f64; 3] },
    SetSlice { pane_id: String, slice: f64 },
    SetTimepoint { timepoint: u32 },
    SetChannelDisplay(ChannelDisplayCommand),
    Restore { snapshot_id: SnapshotId },
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UiCommandEnvelope {
    pub schema_version: SchemaVersion,
    pub session_id: AssistantSessionId,
    pub command_id: CommandId,
    pub expected_ui_revision: u64,
    pub command: UiCommand,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ViewChangeResult {
    pub before_ui_revision: u64,
    pub after_ui_revision: u64,
    pub undo_snapshot_id: SnapshotId,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AssistantRunRequest {
    pub schema_version: SchemaVersion,
    pub session_id: AssistantSessionId,
    pub conversation_id: ConversationId,
    pub run_id: AssistantRunId,
    pub user_message_id: MessageId,
    pub provider_id: ProviderId,
    pub model_id: ModelId,
    pub prompt: String,
    pub budget: RunBudget,
    pub expected_ui_revision: u64,
    pub requested_tools: Vec<ToolName>,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AssistantCancelRequest {
    pub schema_version: SchemaVersion,
    pub session_id: AssistantSessionId,
    pub run_id: AssistantRunId,
    pub reason: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AssistantErrorCode {
    InvalidArgument,
    Unauthorized,
    ToolNotAllowed,
    LiveTabRequired,
    StaleUiRevision,
    StaleSourceRevision,
    StaleLayerRevision,
    BudgetExceeded,
    ConfirmationRequired,
    ConfirmationRejected,
    ProviderUnavailable,
    ModelUnavailable,
    Cancelled,
    Internal,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AssistantErrorContext {
    pub tool_call_id: Option<ToolCallId>,
    pub expected_ui_revision: Option<u64>,
    pub current_ui_revision: Option<u64>,
    pub dataset_id: Option<DatasetId>,
    pub layer_id: Option<LayerId>,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AssistantError {
    pub code: AssistantErrorCode,
    pub message: String,
    pub retryable: bool,
    pub context: AssistantErrorContext,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum RunFinishReason {
    Completed,
    Cancelled,
    Failed,
    BudgetExceeded,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    tag = "kind",
    content = "payload",
    deny_unknown_fields
)]
pub enum AssistantEvent {
    RunQueued {
        queue_position: Option<u32>,
    },
    RunStarted {
        conversation_id: ConversationId,
        provider_id: ProviderId,
        model_id: ModelId,
        budget: RunBudget,
    },
    UserMessageAccepted {
        message_id: MessageId,
    },
    AssistantMessageStarted {
        message_id: MessageId,
    },
    AssistantTextDelta {
        message_id: MessageId,
        text: String,
    },
    AssistantMessageFinished {
        message_id: MessageId,
    },
    ToolCallStarted {
        call: AssistantToolCall,
        risk: AssistantRisk,
        access: AssistantAccess,
        execution_target: ExecutionTarget,
    },
    ToolCallFinished {
        result: AssistantToolResult,
    },
    ConfirmationRequired {
        request: ConfirmationRequest,
    },
    UsageUpdated {
        usage: RunUsage,
        remaining_budget: RunBudget,
    },
    Error {
        error: AssistantError,
    },
    RunFinished {
        reason: RunFinishReason,
        usage: RunUsage,
    },
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AssistantEventEnvelope {
    pub schema_version: SchemaVersion,
    pub session_id: AssistantSessionId,
    pub run_id: AssistantRunId,
    pub sequence: u64,
    pub occurred_at_ms: u64,
    pub event: AssistantEvent,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn revisions() -> RevisionExpectation {
        RevisionExpectation {
            ui_revision: Some(17),
            sources: vec![SourceRevisionRef {
                dataset_id: "cells".into(),
                source_revision: "sha256:abc".to_owned(),
            }],
            layers: Vec::new(),
        }
    }

    #[test]
    fn tool_call_has_one_strict_camel_case_contract() {
        let call = AssistantToolCall {
            schema_version: ASSISTANT_SCHEMA_VERSION,
            run_id: "run-1".into(),
            tool_call_id: "call-1".into(),
            request: ToolRequest::ViewSetFocus {
                focus_xyz: [1.0, 2.0, 3.0],
            },
            expected_revisions: revisions(),
        };

        let value = serde_json::to_value(&call).unwrap();
        assert_eq!(value["schemaVersion"], 1);
        assert_eq!(value["request"]["tool"], "rozt.view.set_focus");
        assert_eq!(
            value["request"]["arguments"]["focusXyz"],
            json!([1.0, 2.0, 3.0])
        );
        assert_eq!(value["expectedRevisions"]["uiRevision"], 17);
        assert!(value.get("schema_version").is_none());
        assert_eq!(
            serde_json::from_value::<AssistantToolCall>(value).unwrap(),
            call
        );
    }

    #[test]
    fn unknown_envelope_and_nested_fields_are_rejected() {
        let envelope = json!({
            "schemaVersion": 1,
            "sessionId": "session-1",
            "commandId": "command-1",
            "expectedUiRevision": 4,
            "command": {
                "kind": "setFocus",
                "arguments": { "focusXyz": [1.0, 2.0, 3.0] }
            },
            "unexpected": true
        });
        assert!(serde_json::from_value::<UiCommandEnvelope>(envelope).is_err());

        let nested = json!({
            "schemaVersion": 1,
            "sessionId": "session-1",
            "commandId": "command-1",
            "expectedUiRevision": 4,
            "command": {
                "kind": "setChannelDisplay",
                "arguments": {
                    "datasetId": "cells",
                    "imageInstanceId": null,
                    "channel": 0,
                    "visible": true,
                    "windowMin": null,
                    "windowMax": null,
                    "opacity": null,
                    "inverted": null,
                    "unknown": 2
                }
            }
        });
        assert!(serde_json::from_value::<UiCommandEnvelope>(nested).is_err());
    }

    #[test]
    fn schema_uses_expected_ui_revision_wire_name() {
        let schema = schemars::schema_for!(UiCommandEnvelope);
        let value = serde_json::to_value(schema).unwrap();
        let text = serde_json::to_string(&value).unwrap();
        assert!(text.contains("expectedUiRevision"));
        assert!(!text.contains("expected_ui_revision"));
    }

    #[test]
    fn event_round_trip_preserves_typed_error_context() {
        let event = AssistantEventEnvelope {
            schema_version: ASSISTANT_SCHEMA_VERSION,
            session_id: "session-1".into(),
            run_id: "run-1".into(),
            sequence: 9,
            occurred_at_ms: 1234,
            event: AssistantEvent::Error {
                error: AssistantError {
                    code: AssistantErrorCode::StaleUiRevision,
                    message: "view changed".to_owned(),
                    retryable: true,
                    context: AssistantErrorContext {
                        expected_ui_revision: Some(3),
                        current_ui_revision: Some(4),
                        ..Default::default()
                    },
                },
            },
        };
        let encoded = serde_json::to_string(&event).unwrap();
        assert!(encoded.contains("stale_ui_revision"));
        assert_eq!(
            serde_json::from_str::<AssistantEventEnvelope>(&encoded).unwrap(),
            event
        );
    }

    #[test]
    fn tool_request_names_are_stable() {
        assert_eq!(ToolRequest::ContextGet.name(), "rozt.context.get");
        assert_eq!(
            ToolRequest::DatasetDescribe {
                dataset_id: "cells".into()
            }
            .name(),
            "rozt.dataset.describe"
        );
    }

    #[test]
    fn schema_version_is_explicit_not_defaulted() {
        let missing = json!({
            "sessionId": "session-1",
            "commandId": "command-1",
            "expectedUiRevision": 1,
            "command": { "kind": "setTimepoint", "arguments": { "timepoint": 2 } }
        });
        assert!(serde_json::from_value::<UiCommandEnvelope>(missing).is_err());

        let unsupported = json!({
            "schemaVersion": 2,
            "sessionId": "session-1",
            "commandId": "command-1",
            "expectedUiRevision": 1,
            "command": { "kind": "setTimepoint", "arguments": { "timepoint": 2 } }
        });
        let error = serde_json::from_value::<UiCommandEnvelope>(unsupported).unwrap_err();
        assert!(error
            .to_string()
            .contains("unsupported assistant schema version 2"));

        let _: Value = serde_json::to_value(schemars::schema_for!(AssistantEventEnvelope)).unwrap();
    }
}
