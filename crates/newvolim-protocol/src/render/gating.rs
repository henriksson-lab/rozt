//! Canonical JSON contracts for scientific overlays and analysis.
//!
//! These types used to be independently declared in the server and browser.  Keeping both
//! transport directions here makes a field rename a compile error instead of a latent runtime
//! mismatch.

use serde::{Deserialize, Serialize};

use crate::labels::label_map;
use crate::objects::gating::GateDefinition;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum GateReviewOperation {
    Replace,
    Include,
    Exclude,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GateReviewMutation {
    pub expected_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<GateDefinition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_token: Option<String>,
    pub operation: GateReviewOperation,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GateEvaluateRequest {
    pub gate: GateDefinition,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GateEvaluateResponse {
    pub matching: usize,
    pub changed_if_replaced: usize,
    pub gate_token: String,
    pub review_revision: u64,
    pub expires_in_seconds: u64,
    pub population: TypedPopulation,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TypedPopulation {
    pub domain: label_map::DomainId,
    pub generation: label_map::Generation,
    pub count: usize,
    pub token: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ExportPopulation {
    All,
    Toggled,
    Gated,
    Deleted,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExportRequest {
    pub population: ExportPopulation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<GateDefinition>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum GatePlotKind {
    Histogram,
    Scatter,
}

fn default_gate_bins() -> usize {
    64
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GatePlotRequest {
    pub kind: GatePlotKind,
    pub x: String,
    #[serde(default)]
    pub y: Option<String>,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub x_range: Option<[f64; 2]>,
    #[serde(default = "default_gate_bins")]
    pub bins: usize,
    #[serde(default)]
    pub gate: GateDefinition,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HistogramBin {
    pub min: f64,
    pub max: f64,
    pub count: usize,
    pub gated: usize,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScatterPoint {
    pub id: u64,
    pub x: f64,
    pub y: f64,
    pub centroid: [f64; 3],
    pub toggled: bool,
    pub gated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_value: Option<f64>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GatePlotResponse {
    pub total: usize,
    pub matching: usize,
    pub missing: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mean: Option<f64>,
    pub x_range: [f64; 2],
    pub y_range: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_range: Option<[f64; 2]>,
    pub histogram: Vec<HistogramBin>,
    pub points: Vec<ScatterPoint>,
    pub density_size: Option<[usize; 2]>,
    pub density: Vec<u32>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReviewSummary {
    pub revision: u64,
    pub total: usize,
    pub toggled: usize,
    pub deleted: usize,
    pub reviewable: bool,
    pub recently_deleted: Vec<u64>,
    pub can_undo: bool,
    #[serde(default = "default_true")]
    pub total_known: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<label_map::DomainId>,
}

fn default_true() -> bool {
    true
}
