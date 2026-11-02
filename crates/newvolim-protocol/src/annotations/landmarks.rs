//! Typed landmark coordinates and isosurface picking contracts.

use crate::coordinates::axis::Axis3;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LandmarkCoordinateSystem {
    pub id: String,
    pub dataset_id: String,
    pub source_revision: String,
    pub axes: Vec<Axis3>,
    pub units: Vec<Option<String>>,
    pub space: LandmarkCoordinateSpace,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum LandmarkCoordinateSpace {
    LevelZeroVoxelCenter,
    Physical,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "dimensions", rename_all = "camelCase", deny_unknown_fields)]
pub enum LandmarkPosition {
    D2 { coordinates: [f64; 2] },
    D3 { coordinates: [f64; 3] },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LandmarkData {
    pub landmark_id: String,
    pub coordinate_system: LandmarkCoordinateSystem,
    pub position: LandmarkPosition,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landmark_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f64>,
    #[serde(default = "landmark_enabled")]
    pub enabled: bool,
}

const fn landmark_enabled() -> bool {
    true
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LandmarkSurfacePickRequest {
    pub request_id: String,
    pub width: u32,
    pub height: u32,
    pub pixel: [u32; 2],
    pub orientation: [f32; 4],
    pub zoom: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus_xyz: Option<[f32; 3]>,
    pub targets: Vec<LandmarkSurfaceTarget>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LandmarkSurfaceTarget {
    pub layer_id: u64,
    pub channel: usize,
    pub isosurface_value: f32,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LandmarkSurfacePickResponse {
    pub request_id: String,
    pub physical_xyz: [f64; 3],
    pub voxel_xyz: [f64; 3],
    pub layer_id: u64,
    pub channel: usize,
    pub isosurface_value: f32,
}
