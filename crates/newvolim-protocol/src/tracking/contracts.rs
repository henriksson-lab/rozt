use crate::{
    labels::label_map,
    tracking::{
        landmarks::LandmarkData, lineage::LineagePropertyValue, trace_graph::TraceGraphData,
    },
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Typed semantic extension on a compatibility annotation geometry.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    content = "data",
    rename_all = "camelCase",
    deny_unknown_fields
)]
pub enum AnnotationSemantic {
    Landmark(LandmarkData),
    /// A connected or disconnected vessel/neuron trace, with explicit topology.
    Graph(TraceGraphData),
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrackingEditRequest {
    pub expected_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transaction_id: Option<String>,
    #[schemars(with = "serde_json::Value")]
    pub operation: label_map::TrackingEditOperation,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackingEditResponse {
    pub revision: u64,
    pub edit: label_map::TrackingEdit,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DaughterOutcome {
    Present,
    Absent,
    Uncertain,
    NotAssessable,
}

/// Derived from the outcomes of every daughter of a division. It is stored in responses, never
/// accepted as input, so the summary cannot disagree with the individual daughter calls.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DivisionOutcome {
    Both,
    One,
    Neither,
    Uncertain,
    Unreviewed,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DaughterOutcomeSuggestion {
    pub outcome: DaughterOutcome,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f32>,
}

impl Default for DivisionOutcome {
    fn default() -> Self {
        Self::Unreviewed
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DivisionAnnotation {
    pub parent_track_id: u64,
    #[serde(default)]
    pub daughters: std::collections::BTreeMap<u64, DaughterOutcome>,
    #[serde(default)]
    pub suggestions: std::collections::BTreeMap<u64, DaughterOutcomeSuggestion>,
    pub outcome: DivisionOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_outcome: Option<DivisionOutcome>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LineageAnnotationSnapshot {
    pub revision: u64,
    #[serde(default)]
    pub tracks:
        std::collections::BTreeMap<u64, std::collections::BTreeMap<String, LineagePropertyValue>>,
    #[serde(default)]
    pub divisions: std::collections::BTreeMap<u64, DivisionAnnotation>,
    #[serde(default)]
    pub lineages:
        std::collections::BTreeMap<u64, std::collections::BTreeMap<String, LineagePropertyValue>>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(
    tag = "scope",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum LineagePropertyTarget {
    Track { track_id: u64 },
    Lineage { lineage_id: u64 },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(
    tag = "operation",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum LineageAnnotationOperation {
    SetProperty {
        target: LineagePropertyTarget,
        key: String,
        value: LineagePropertyValue,
    },
    RemoveProperty {
        target: LineagePropertyTarget,
        key: String,
    },
    SetDaughterOutcome {
        parent_track_id: u64,
        daughter_track_id: u64,
        outcome: DaughterOutcome,
    },
    ClearDaughterOutcome {
        parent_track_id: u64,
        daughter_track_id: u64,
    },
    SetDaughterSuggestion {
        parent_track_id: u64,
        daughter_track_id: u64,
        suggestion: DaughterOutcomeSuggestion,
    },
    ClearDaughterSuggestion {
        parent_track_id: u64,
        daughter_track_id: u64,
    },
    ClearDivision {
        parent_track_id: u64,
    },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LineageAnnotationMutation {
    pub expected_revision: u64,
    pub change: LineageAnnotationOperation,
}
