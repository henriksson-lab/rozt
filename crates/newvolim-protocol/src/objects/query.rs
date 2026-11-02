//! Object-table query and 3D overlay contracts.

use crate::common::problem::QueryValueV1;
use crate::labels::label_map;
use crate::objects::gating::GateDefinition;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const DEFAULT_OBJECT_LIMIT: usize = 100_000;

const fn default_object_limit() -> usize {
    DEFAULT_OBJECT_LIMIT
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ObjectsQuery {
    pub x0: f64,
    pub x1: f64,
    pub y0: f64,
    pub y1: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub z0: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub z1: Option<f64>,
    #[serde(default = "default_object_limit")]
    pub max: usize,
    #[serde(default)]
    pub toggled_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<QueryValueV1<GateDefinition>>,
    #[serde(default)]
    pub include_values: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t: Option<u32>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ObjectOverlayRequest {
    pub name: String,
    pub color: [u8; 3],
    #[serde(default = "default_opacity")]
    pub opacity: f32,
    pub bounds: [f64; 6],
    #[serde(default)]
    pub toggled_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<GateDefinition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_by: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_range: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_by: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radius_pixels: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t: Option<u32>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub categorical: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trails: Option<TrailOverlay>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SelectedLabel3dSelection {
    pub id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<serde_json::Value>")]
    pub entity: Option<label_map::EntityKey>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<[u8; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<serde_json::Value>")]
    pub identity_generation: Option<label_map::Generation>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SelectedLabel3dRequest {
    pub name: String,
    #[serde(default)]
    pub all: bool,
    #[serde(deserialize_with = "crate::render::wire::deserialize_scene_selections")]
    pub selections: Vec<SelectedLabel3dSelection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub color_domain: Option<label_map::DomainId>,
    #[serde(default)]
    pub shaded: bool,
    #[serde(default = "default_opacity")]
    pub opacity: f32,
    #[serde(default)]
    pub surface_only: bool,
    #[serde(default)]
    pub exclude_volume_boundary: bool,
    #[serde(default)]
    pub t: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub segment_map_revision: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ObjectMarkersQuery {
    #[serde(rename = "render", default, skip_serializing_if = "Option::is_none")]
    pub render: Option<String>,
    pub overlays: QueryValueV1<Vec<ObjectOverlayRequest>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<QueryValueV1<Vec<SelectedLabel3dRequest>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub v: Option<u64>,
}

fn default_opacity() -> f32 {
    1.0
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrailOverlay {
    pub back: u32,
    pub forward: u32,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub drift: bool,
    pub width_pixels: f32,
    pub max_tracks: u32,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::render::wire::deserialize_optional_scene_selections"
    )]
    pub only: Option<Vec<u64>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub any_time: bool,
}

pub const DEFAULT_3D_OBJECT_BUDGET: usize = 250_000;
