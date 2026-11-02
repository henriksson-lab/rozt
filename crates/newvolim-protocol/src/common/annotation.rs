//! Shared response contracts for annotation persistence and ROI discovery.

use super::problem::QueryValueV1;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnnotationSaveTarget {
    pub target: String,
}

/// Camera parameters used when projecting annotations into a browser scene.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnnotationSceneQuery {
    #[serde(default)]
    pub annotation_visibility: Option<QueryValueV1<Vec<crate::MovieLayerState>>>,
    #[serde(default)]
    pub recipe: Option<QueryValueV1<crate::TileDisplayRecipe>>,
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub orbit_x: i32,
    #[serde(default)]
    pub orbit_y: i32,
    #[serde(default = "default_zoom")]
    pub zoom: f32,
    #[serde(default)]
    pub orientation: Option<QueryValueV1<[f32; 4]>>,
    #[serde(default)]
    pub focus_xyz: Option<QueryValueV1<[f32; 3]>>,
}

const fn default_zoom() -> f32 {
    1.0
}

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
