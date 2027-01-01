//! Canonical JSON contracts for scientific overlays and analysis.
//!
//! These types used to be independently declared in the server and browser.  Keeping both
//! transport directions here makes a field rename a compile error instead of a latent runtime
//! mismatch.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::coordinates::placement::ImageInstanceOverlays;
use crate::coordinates::plane::OrthogonalPlane;
use crate::objects::features::{
    LabelSummary, MeasurementSummary, ObjectSummary, SegmentationSummary,
};
use crate::objects::query::{ObjectOverlayRequest, SelectedLabel3dRequest};
use crate::render::movie::SceneSnapshot;
use crate::render::stream::{RenderClientId, RenderStreamId, VolumeRenderIntent};
use crate::render::tracking::{TrackSeries, TrackingSummary};

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FeatureManifest {
    pub labels: Vec<LabelSummary>,
    pub objects: Vec<ObjectSummary>,
    pub tables: Vec<MeasurementSummary>,
    pub segmentations: Vec<SegmentationSummary>,
    #[serde(default)]
    pub tracking: Vec<TrackingSummary>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GroupImage {
    pub dataset_id: String,
    pub name: String,
    pub channels: Vec<String>,
    #[serde(default)]
    pub same_field: bool,
    #[serde(default)]
    pub default_enabled: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProfileSample {
    pub distance: f32,
    pub x: f32,
    pub y: f32,
    pub xyz: [f32; 3],
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProfileChannel {
    pub index: u32,
    pub values: Vec<f32>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LineProfile {
    pub level: u32,
    pub plane: OrthogonalPlane,
    pub cut: u32,
    pub z: u32,
    pub pixel_length: f64,
    pub physical_length: Option<f64>,
    pub physical_unit: Option<String>,
    pub samples: Vec<ProfileSample>,
    pub channels: Vec<ProfileChannel>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FeatureSeries {
    pub column: String,
    pub lines: Vec<TrackSeries>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum TimeSelectionPolicy {
    #[default]
    Nearest,
    HoldPrevious,
    ExactOrHide,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SceneSettings {
    pub depth_scale: f32,
    #[serde(default)]
    pub timepoint: u32,
    #[serde(default)]
    pub timepoint_count: u32,
    #[serde(default)]
    pub time_selection_policy: TimeSelectionPolicy,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RenderView {
    #[default]
    Volume,
    Orthogonal,
}

fn default_zoom() -> f32 {
    1.0
}
fn default_slice_axis() -> u32 {
    2
}
fn is_zero(value: &u64) -> bool {
    *value == 0
}
fn is_false(value: &bool) -> bool {
    !*value
}

/// One frame-socket request. Optional transport refinements default safely so recorded requests
/// from older clients remain readable without maintaining a second server-only DTO.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FrameRequest {
    pub dataset: String,
    /// Server-issued browser-document authority. Unlike the view cookie this is not shared by
    /// separate tabs, so HTTP render streams cannot supersede one another accidentally.
    pub render_client: RenderClientId,
    /// Stable pane authority within the server-issued view session. HTTP requests use this as
    /// part of scheduler ownership; WebSocket sessions already provide an isolated transport
    /// authority but carry the field for one shared request contract.
    #[serde(default, skip_serializing_if = "RenderStreamId::is_default")]
    pub render_stream: RenderStreamId,
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub orbit_x: i32,
    #[serde(default)]
    pub orbit_y: i32,
    #[serde(default = "default_zoom")]
    pub zoom: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus_xyz: Option<[f32; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orientation: Option<[f32; 4]>,
    #[serde(default)]
    pub request_id: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub view_generation: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub scene_revision: u64,
    #[serde(default)]
    pub view: RenderView,
    #[serde(default)]
    pub render_intent: VolumeRenderIntent,
    #[serde(default, skip_serializing_if = "is_false")]
    pub depth: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub lossy_interactive: bool,
    /// Requested WebP quality for supersedable interactive frames. Zero preserves the historical
    /// server default; settled and final requests must leave it zero.
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub interactive_quality: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub z: Option<u32>,
    #[serde(default = "default_slice_axis")]
    pub slice_axis: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slice_zooms: Option<[f64; 3]>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub object_overlays: Vec<ObjectOverlayRequest>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub selected_label_overlays: Vec<SelectedLabel3dRequest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub movie_scene: Option<SceneSnapshot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub instance_overlays: Vec<ImageInstanceOverlays>,
}

const fn is_zero_u8(value: &u8) -> bool {
    *value == 0
}
