//! Shared response contracts for annotation persistence and ROI discovery.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnnotationSaveReport {
    pub target: String,
    pub format: String,
    pub flattened: usize,
    pub rows: usize,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoiSaveReport {
    pub target: String,
    pub flattened: usize,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoiTableSummary {
    pub name: String,
    pub backend: String,
    pub supported: bool,
}
