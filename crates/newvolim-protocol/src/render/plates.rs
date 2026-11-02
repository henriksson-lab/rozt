//! Canonical JSON contracts for scientific overlays and analysis.
//!
//! These types used to be independently declared in the server and browser.  Keeping both
//! transport directions here makes a field rename a compile error instead of a latent runtime
//! mismatch.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PlateDetail {
    pub id: String,
    pub name: String,
    pub path: Vec<String>,
    pub rows: Vec<String>,
    pub columns: Vec<String>,
    pub wells: Vec<PlateWell>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PlateWell {
    pub row: String,
    pub column: String,
    pub fields: Vec<PlateField>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PlateField {
    pub path: String,
    pub dataset: Option<String>,
    pub tracking: Vec<PlateTrackingResult>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PlateTrackingResult {
    pub dataset: String,
    pub objects: String,
    pub tracks: Option<u64>,
    pub detections: Option<u64>,
}
