//! Canonical JSON contracts for scientific overlays and analysis.
//!
//! These types used to be independently declared in the server and browser.  Keeping both
//! transport directions here makes a field rename a compile error instead of a latent runtime
//! mismatch.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::common::annotation::AnnotationLayerKind;
use crate::common::problem::QueryValueV1;
use crate::coordinates::placement::{ImageInstanceOverlays, RigidPlacement};
use crate::coordinates::plane::OrthogonalPlane;
use crate::jobs::launch::PinnedDatasetVersion;
use crate::objects::features::{
    LabelSummary, MeasurementSummary, ObjectSummary, SegmentationSummary,
};
use crate::objects::query::{ObjectOverlayRequest, SelectedLabel3dRequest};
use crate::render::movie::SceneSnapshot;
use crate::render::stream::{RenderClientId, RenderStreamId, VolumeRenderIntent};
use crate::sources::authority::{LayerSourceAuthority, SourceIdentity};
use crate::tracking::landmarks::LandmarkCoordinateSystem;
use crate::tracking::lineage::LineagePropertyValue;

fn identity_scene_to_source() -> [[f32; 4]; 3] {
    [[1., 0., 0., 0.], [0., 1., 0., 0.], [0., 0., 1., 0.]]
}

fn identity_voxel_to_world() -> [[f64; 4]; 3] {
    [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
    ]
}

/// Display-neutral browser volume plan. Keeping this wire type below residency avoids pulling
/// native GPU dependencies into clients which only need the HTTP schema.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScenePlan {
    pub width: u32,
    pub height: u32,
    pub camera: RayCamera,
    pub levels: Vec<u32>,
    pub level_counts: Vec<usize>,
    pub step: f32,
    pub opacity_reference: f32,
    pub layers: Vec<PlanLayer>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RayCamera {
    pub origin_zyx: [f32; 3],
    pub forward_zyx: [f32; 3],
    pub right_zyx: [f32; 3],
    pub up_zyx: [f32; 3],
    pub focal_scale: f32,
    pub translation_xyz: [f64; 3],
    pub minimum: [f32; 3],
    pub maximum: [f32; 3],
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanLayer {
    pub layer_id: u64,
    pub source: SourceIdentity,
    #[serde(default)]
    pub scalar_encoding: u32,
    pub level: u32,
    pub dimensions_xyz: [u32; 3],
    pub chunk_shape_xyz: [u32; 3],
    pub minimum: [f32; 3],
    pub maximum: [f32; 3],
    pub channels: Vec<PlanChannel>,
    #[serde(default = "identity_scene_to_source")]
    pub scene_to_source: [[f32; 4]; 3],
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanChannel {
    pub source_index: u32,
    pub ordinal: u32,
    pub tag: u32,
    pub owner_base: u64,
    pub transfer_min: f32,
    pub transfer_max: f32,
    pub transfer_entries: Vec<[u8; 4]>,
    #[serde(default)]
    pub render_mode: u32,
    #[serde(default)]
    pub isosurface_value: f32,
}

/// Display-neutral source metadata used by the raw 2-D compositor.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourcePlan {
    pub layers: Vec<SourcePlanLayer>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourcePlanLayer {
    pub layer_id: u64,
    pub source: SourceIdentity,
    pub scalar_encoding: u32,
    pub level: u32,
    pub dimensions_xyz: [u32; 3],
    pub chunk_shape_xyz: [u32; 3],
    #[serde(default = "identity_voxel_to_world")]
    pub voxel_to_world: [[f64; 4]; 3],
    pub channels: Vec<SourcePlanChannel>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourcePlanChannel {
    pub source_index: u32,
    pub ordinal: u32,
}

fn default_scene_zoom() -> f32 {
    1.0
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScenePlanParameters {
    /// Ordered immutable authorities for every visible image layer. The server rejects a plan
    /// rather than silently substituting a newer publication.
    pub authorities: Vec<LayerSourceAuthority>,
    #[serde(default)]
    pub recipe: Option<TileDisplayRecipe>,
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub timepoint: Option<u32>,
    #[serde(default)]
    pub orbit_x: i32,
    #[serde(default)]
    pub orbit_y: i32,
    #[serde(default = "default_scene_zoom")]
    pub zoom: f32,
    #[serde(default)]
    pub orientation: Option<[f32; 4]>,
    #[serde(default)]
    pub focus_xyz: Option<[f32; 3]>,
    #[serde(default)]
    pub levels: Option<Vec<u32>>,
    #[serde(default)]
    pub excluded_channels: Option<Vec<(u64, usize)>>,
    #[serde(default)]
    pub isosurfaces: Option<Vec<(u64, usize, f32)>>,
}

/// Typed body for both portable planning endpoints. `request_hash` is derived solely from the
/// canonical JSON representation of `parameters`; it is therefore a stable cache/ETag identity
/// shared by native server and WASM clients without putting a complete scene into a URL.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScenePlanRequest {
    pub request_hash: String,
    pub parameters: ScenePlanParameters,
}

impl ScenePlanRequest {
    pub fn new(parameters: ScenePlanParameters) -> Result<Self, String> {
        let request_hash = Self::hash_parameters(&parameters)?;
        Ok(Self {
            request_hash,
            parameters,
        })
    }

    pub fn validate_hash(&self) -> Result<(), String> {
        let expected = Self::hash_parameters(&self.parameters)?;
        if self.request_hash == expected {
            Ok(())
        } else {
            Err("scene plan request hash does not match its typed parameters".to_owned())
        }
    }

    fn hash_parameters(parameters: &ScenePlanParameters) -> Result<String, String> {
        use sha2::{Digest, Sha256};
        let encoded = serde_json::to_vec(parameters)
            .map_err(|error| format!("could not encode scene plan identity: {error}"))?;
        let digest = Sha256::digest(encoded);
        let mut hash = String::with_capacity(7 + digest.len() * 2);
        hash.push_str("sha256:");
        for byte in digest {
            use std::fmt::Write as _;
            write!(&mut hash, "{byte:02x}").expect("writing to a String cannot fail");
        }
        Ok(hash)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HealthResponse {
    pub status: String,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LayerTransformValue {
    pub scale: [f64; 3],
    pub translation: [f64; 3],
    #[serde(default, skip_serializing_if = "RigidPlacement::is_identity")]
    pub placement: RigidPlacement,
}

impl LayerTransformValue {
    pub const IDENTITY: Self = Self {
        scale: [1.0; 3],
        translation: [0.0; 3],
        placement: RigidPlacement::IDENTITY,
    };

    /// Map an authored voxel coordinate into the shared physical scene. Keeping this operation
    /// beside the wire value prevents UI consumers from reimplementing transform order or losing
    /// the rigid placement when converting to a runtime scene type.
    pub fn voxel_to_world(self, voxel: [f64; 3]) -> [f64; 3] {
        self.placement.transform_point(std::array::from_fn(|axis| {
            self.translation[axis] + voxel[axis] * self.scale[axis]
        }))
    }

    /// Exact inverse of [`Self::voxel_to_world`]. Dataset metadata validation guarantees positive
    /// finite scale values before a transform is exposed to the viewer.
    pub fn world_to_voxel(self, world: [f64; 3]) -> [f64; 3] {
        let source = self.placement.inverse_point(world);
        std::array::from_fn(|axis| (source[axis] - self.translation[axis]) / self.scale[axis])
    }

    /// Conservative world-space bounds for an axis-aligned voxel box, including rigid placement.
    pub fn voxel_bounds_to_world(self, low: [f64; 3], high: [f64; 3]) -> [[f64; 3]; 2] {
        let mut minimum = [f64::INFINITY; 3];
        let mut maximum = [f64::NEG_INFINITY; 3];
        for corner in 0..8 {
            let point = self.voxel_to_world(std::array::from_fn(|axis| {
                if corner & (1 << axis) == 0 {
                    low[axis]
                } else {
                    high[axis]
                }
            }));
            for axis in 0..3 {
                minimum[axis] = minimum[axis].min(point[axis]);
                maximum[axis] = maximum[axis].max(point[axis]);
            }
        }
        [minimum, maximum]
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StorageBudget {
    pub levels: u32,
    pub pyramid: bool,
    pub dtype: String,
    pub dtype_bytes: u64,
    pub channels: u32,
    pub level0_shape_zyx: [u64; 3],
    pub level0_chunk_zyx: [u64; 3],
    pub level0_chunk_bytes: u64,
    pub coarsest_shape_zyx: [u64; 3],
    pub coarsest_chunk_zyx: [u64; 3],
    pub coarsest_chunk_bytes: u64,
    pub coarsest_level_bytes: u64,
    pub finest_3d_level: Option<u32>,
    pub overview_3d: bool,
    pub fit_view_2d_decode_bytes: u64,
    pub suggested_chunk_zyx: [u64; 3],
    pub three_d_error: Option<String>,
    pub three_d_warning: Option<String>,
    pub two_d_error: Option<String>,
}

impl StorageBudget {
    pub fn summary(&self) -> String {
        let pyramid = if self.pyramid {
            format!("pyramid, {} levels", self.levels)
        } else {
            "no pyramid (1 level)".to_owned()
        };
        let [z, y, x] = self.level0_chunk_zyx;
        format!(
            "{pyramid} · chunk {z}×{y}×{x} (z×y×x) {}, {:.1} MB",
            self.dtype,
            self.level0_chunk_bytes as f64 / 1e6
        )
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChannelStateInput {
    pub enabled: bool,
    pub color_srgb: [u8; 3],
    pub window_start: f64,
    pub window_end: f64,
    pub opacity: f32,
    #[serde(default)]
    pub inverted: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChannelSummary {
    pub source_index: usize,
    #[serde(default)]
    pub label: Option<String>,
    pub enabled: bool,
    pub color_srgb: [u8; 3],
    pub window_start: f64,
    pub window_end: f64,
    pub opacity: f32,
    #[serde(default)]
    pub inverted: bool,
}

impl ChannelSummary {
    pub fn to_input(&self) -> ChannelStateInput {
        ChannelStateInput {
            enabled: self.enabled,
            color_srgb: self.color_srgb,
            window_start: self.window_start,
            window_end: self.window_end,
            opacity: self.opacity,
            inverted: self.inverted,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LayerChannelSummary {
    pub layer_id: u64,
    pub instance_id: String,
    pub dataset_id: String,
    pub publication: PinnedDatasetVersion,
    pub source_revision: String,
    pub source_path: String,
    pub name: String,
    pub visible: bool,
    pub transform: LayerTransformValue,
    pub source_transform: LayerTransformValue,
    pub channels: Vec<ChannelSummary>,
    #[serde(default)]
    pub storage: Option<StorageBudget>,
}

impl LayerChannelSummary {
    pub fn canonical_placement(&self) -> RigidPlacement {
        let delta = std::array::from_fn(|d| {
            self.transform.translation[d] - self.source_transform.translation[d]
        });
        RigidPlacement::new([0., 0., 0., 1.], delta)
            .expect("valid source origin")
            .then(self.transform.placement)
            .expect("valid source placement")
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetImageDescriptor {
    pub source_id: String,
    pub dataset_id: String,
    pub publication: PinnedDatasetVersion,
    pub source_revision: String,
    pub voxel_shape_xyz: [u32; 3],
    pub pyramid_shapes_xyz: Vec<[u32; 3]>,
    pub voxel_spacing_xyz: [f64; 3],
    pub spatial_units_xyz: [Option<String>; 3],
    pub timepoint_count: u32,
    pub layers: Vec<LayerChannelSummary>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LayerVisibility {
    pub visible: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChannelEdit {
    pub layer_id: u64,
    pub channel: usize,
    pub state: ChannelStateInput,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FrameSocketChannelRequest {
    pub dataset: String,
    #[serde(default)]
    pub request_id: u64,
    #[serde(flatten)]
    pub edit: ChannelEdit,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FrameSocketVisibilityRequest {
    pub dataset: String,
    #[serde(default)]
    pub request_id: u64,
    pub layer_id: u64,
    pub visible: bool,
}

/// Annotation-layer transport envelope. The geometry collection is generic to keep the protocol
/// crate below the scene crate in the dependency graph; storage may use `Arc<Vec<_>>`, while the
/// browser's canonical response uses `Vec<_>`.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnnotationLayerWire<Annotations> {
    pub id: u64,
    pub name: String,
    pub visible: bool,
    pub annotations: Annotations,
    pub dirty: bool,
    pub save_target: String,
    #[serde(default)]
    pub kind: AnnotationLayerKind,
    #[serde(default)]
    pub schema_version: u32,
    #[serde(default)]
    pub dataset_id: String,
    #[serde(default)]
    pub source_revision: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coordinate_system: Option<LandmarkCoordinateSystem>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(untagged)]
pub enum FrameSocketRequest {
    Channel(FrameSocketChannelRequest),
    Visibility(FrameSocketVisibilityRequest),
    Frame(FrameRequest),
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum FrameSocketControlReply {
    #[serde(rename_all = "camelCase")]
    Channels {
        request_id: u64,
        dataset: String,
        layers: Vec<LayerChannelSummary>,
    },
    #[serde(rename_all = "camelCase")]
    Error {
        #[serde(default)]
        request_id: Option<u64>,
        status: u16,
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<String>,
    },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TileDisplayRecipe {
    pub layers: Vec<TileLayerRecipe>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TileLayerRecipe {
    pub layer_id: u64,
    pub placement: Option<RigidPlacement>,
    pub source_revision: Option<String>,
    pub visible: bool,
    pub channels: Vec<TileChannelRecipe>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TileChannelRecipe {
    pub source_index: usize,
    pub state: ChannelStateInput,
}

impl TileDisplayRecipe {
    pub fn from_layers(
        layers: &[LayerChannelSummary],
        windows: &std::collections::HashMap<(u64, usize), [f64; 2]>,
    ) -> Self {
        Self {
            layers: layers
                .iter()
                .map(|layer| TileLayerRecipe {
                    layer_id: layer.layer_id,
                    placement: Some(layer.canonical_placement()),
                    source_revision: Some(layer.source_revision.clone()),
                    visible: layer.visible,
                    channels: layer
                        .channels
                        .iter()
                        .map(|channel| {
                            let mut state = channel.to_input();
                            if let Some(window) =
                                windows.get(&(layer.layer_id, channel.source_index))
                            {
                                [state.window_start, state.window_end] = *window;
                            }
                            TileChannelRecipe {
                                source_index: channel.source_index,
                                state,
                            }
                        })
                        .collect(),
                })
                .collect(),
        }
    }
}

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
    pub index: usize,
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

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TrackStat {
    Mean,
    Min,
    Max,
    First,
    Last,
    Delta,
    Length,
}

impl TrackStat {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mean => "mean",
            Self::Min => "min",
            Self::Max => "max",
            Self::First => "first",
            Self::Last => "last",
            Self::Delta => "delta",
            Self::Length => "length",
        }
    }
}

impl std::fmt::Display for TrackStat {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl std::str::FromStr for TrackStat {
    type Err = String;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "mean" => Ok(Self::Mean),
            "min" => Ok(Self::Min),
            "max" => Ok(Self::Max),
            "first" => Ok(Self::First),
            "last" => Ok(Self::Last),
            "delta" => Ok(Self::Delta),
            "length" => Ok(Self::Length),
            _ => Err(format!("unknown track statistic {value:?}")),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GateDefinition {
    #[serde(
        default,
        deserialize_with = "crate::render::wire::deserialize_gate_clauses"
    )]
    pub all: Vec<GateClause>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(untagged)]
pub enum GateClause {
    Range { range: RangeGate },
    Polygon { polygon: PolygonGate },
    Frame { frame: FrameGate },
    Track { track: TrackGate },
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TrackGate {
    #[serde(default)]
    pub column: String,
    pub stat: TrackStat,
    pub min: f64,
    pub max: f64,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FrameGate {
    pub t: u32,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RangeGate {
    pub column: String,
    pub min: f64,
    pub max: f64,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PolygonGate {
    pub x: String,
    pub y: String,
    #[serde(deserialize_with = "crate::render::wire::deserialize_gate_vertices")]
    pub vertices: Vec<[f64; 2]>,
}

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
    pub domain: crate::label_map::DomainId,
    pub generation: crate::label_map::Generation,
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
    pub domain: Option<crate::label_map::DomainId>,
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(untagged)]
pub enum SegmentSeedRef {
    Fragment(u64),
    Voxel([u32; 3]),
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SegmentMapEdit {
    pub revision: u64,
    pub op: crate::label_map::EditOp,
    pub segments: Vec<u64>,
    pub moved_fragments: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undoes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redoes: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SegmentMapStatus {
    pub present: bool,
    pub revision: u64,
    pub can_undo: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undo_revision: Option<u64>,
    pub can_redo: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redo_revision: Option<u64>,
    pub region_graph: bool,
    pub fragments: usize,
    pub storage: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_edit: Option<SegmentMapEdit>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SegmentMapEditResponse {
    pub edit: SegmentMapEdit,
    pub status: SegmentMapStatus,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SegmentMergeRequest {
    pub expected_revision: u64,
    pub a: u64,
    pub b: u64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SegmentUndoRequest {
    pub expected_revision: u64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SegmentSplitRequest {
    pub expected_revision: u64,
    #[serde(default)]
    pub segment: Option<u64>,
    pub seeds_a: Vec<SegmentSeedRef>,
    pub seeds_b: Vec<SegmentSeedRef>,
    #[serde(default)]
    pub t: u32,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SegmentSplitResponse {
    pub edit: SegmentMapEdit,
    pub status: SegmentMapStatus,
    pub segment_a: u64,
    pub segment_b: u64,
    pub fragments_a: usize,
    pub fragments_b: usize,
    pub cut_edges: usize,
    pub unseeded: usize,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SegmentDetachRequest {
    pub expected_revision: u64,
    #[serde(default)]
    pub fragment: Option<u64>,
    #[serde(default)]
    pub point: Option<[u32; 3]>,
    #[serde(default)]
    pub t: u32,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SegmentInfo {
    pub segment: u64,
    pub fragment_count: usize,
    pub fragments: Vec<u64>,
    pub truncated: bool,
    pub revision: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrackEdge {
    pub track: u64,
    pub kind: u8,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrackingSummary {
    pub detections: String,
    pub label: Option<String>,
    pub track_label: Option<String>,
    pub track_column: String,
    pub time_column: Option<String>,
    pub elapsed_column: Option<String>,
    pub linker: Option<String>,
    pub tracks: usize,
    pub branching_tracks: usize,
    pub has_drift: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DetectionPoint {
    pub row: usize,
    pub id: Option<u64>,
    pub t: u32,
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrackDetail {
    pub track_id: u64,
    pub t_start: u32,
    pub t_end: u32,
    pub start_reason: Option<u8>,
    pub end_reason: Option<u8>,
    pub parents: Vec<TrackEdge>,
    pub children: Vec<TrackEdge>,
    pub detections: Vec<DetectionPoint>,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LineageTrack {
    pub track_id: u64,
    pub generation: i32,
    pub t_start: u32,
    pub t_end: u32,
    pub detections: usize,
    pub parents: Vec<TrackEdge>,
    pub children: Vec<TrackEdge>,
    pub start_reason: Option<u8>,
    pub end_reason: Option<u8>,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LineageResponse {
    pub lineage_id: u64,
    pub root: u64,
    pub tracks: Vec<LineageTrack>,
    pub truncated: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LineageComponent {
    pub root: u64,
    #[serde(default)]
    pub root_name: Option<String>,
    pub tracks: usize,
    pub branch_events: usize,
    pub division_events: usize,
    pub bubbles: usize,
    pub t_start: u32,
    pub t_end: u32,
    pub annotated_divisions: usize,
    pub both: usize,
    pub one: usize,
    pub neither: usize,
    pub uncertain: usize,
    #[serde(default)]
    pub properties: BTreeMap<String, LineagePropertyValue>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResolvedTrackingObject {
    pub id: u64,
    pub row: usize,
    pub track_id: u64,
    pub t: u32,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrailSegment {
    pub track: u64,
    pub kind: Option<u8>,
    pub points: Vec<[f64; 4]>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrailEvent {
    pub track: u64,
    pub kind: u8,
    pub at: [f64; 4],
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrailsResponse {
    pub t: u32,
    pub total_tracks: usize,
    pub drift_applied: bool,
    pub segments: Vec<TrailSegment>,
    #[serde(default)]
    pub events: Vec<TrailEvent>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SeriesPoint {
    pub t: u32,
    pub elapsed: Option<f64>,
    pub value: Option<f64>,
    pub id: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrackSeries {
    pub track_id: u64,
    pub points: Vec<SeriesPoint>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BandBin {
    pub t: u32,
    pub count: usize,
    pub p10: f64,
    pub p50: f64,
    pub p90: f64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BandResponse {
    pub tracks: usize,
    pub bins: Vec<BandBin>,
    pub lines: Vec<TrackSeries>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrackingLineageQuery {
    pub up: Option<u32>,
    pub down: Option<u32>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrackingOverviewQuery {
    #[serde(default = "default_one_usize")]
    pub min_branches: usize,
    #[serde(default)]
    pub bubbles: bool,
    #[serde(default = "default_three_u32")]
    pub bubble_frames: u32,
    #[serde(default = "default_overview_limit")]
    pub limit: usize,
}

impl Default for TrackingOverviewQuery {
    fn default() -> Self {
        Self {
            min_branches: default_one_usize(),
            bubbles: false,
            bubble_frames: default_three_u32(),
            limit: default_overview_limit(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrackingTrailsQuery {
    pub t: u32,
    #[serde(default = "default_five_u32")]
    pub back: u32,
    #[serde(default)]
    pub forward: u32,
    pub x0: f64,
    pub x1: f64,
    pub y0: f64,
    pub y1: f64,
    pub z0: Option<f64>,
    pub z1: Option<f64>,
    #[serde(default)]
    pub drift: bool,
    #[serde(default = "default_trail_tracks")]
    pub max: usize,
    #[serde(default)]
    pub any_time: bool,
    pub tracks: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrackingSeriesQuery {
    pub tracks: String,
    pub column: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrackingSeriesBatchRequest {
    pub tracks: Vec<u64>,
    pub columns: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrackingBandQuery {
    pub column: String,
    pub t: u32,
    pub x0: f64,
    pub x1: f64,
    pub y0: f64,
    pub y1: f64,
    pub z0: Option<f64>,
    pub z1: Option<f64>,
    pub gate: Option<QueryValueV1<GateDefinition>>,
    #[serde(default = "default_band_lines")]
    pub lines: usize,
}

const fn default_one_usize() -> usize {
    1
}
const fn default_three_u32() -> u32 {
    3
}
const fn default_overview_limit() -> usize {
    200
}
const fn default_five_u32() -> u32 {
    5
}
const fn default_trail_tracks() -> usize {
    2_000
}
const fn default_band_lines() -> usize {
    50
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_gate_and_segment_contracts_are_strict_and_round_trip() {
        let frame = FrameRequest {
            render_client: RenderClientId::new(std::num::NonZeroU64::MIN),
            dataset: "cells / one".into(),
            render_stream: RenderStreamId::VOLUME,
            width: 320,
            height: 200,
            orbit_x: 4,
            orbit_y: -2,
            zoom: 1.5,
            focus_xyz: None,
            orientation: Some([0.0, 0.0, 0.0, 1.0]),
            request_id: 9,
            view_generation: 3,
            scene_revision: 7,
            view: RenderView::Volume,
            render_intent: VolumeRenderIntent::Interactive,
            depth: false,
            lossy_interactive: true,
            x: None,
            y: None,
            z: None,
            slice_axis: 2,
            slice_zooms: None,
            object_overlays: Vec::new(),
            selected_label_overlays: Vec::new(),
            movie_scene: None,
            instance_overlays: Vec::new(),
        };
        let value = serde_json::to_value(&frame).unwrap();
        assert_eq!(value["viewGeneration"], 3);
        assert_eq!(value["lossyInteractive"], true);
        assert_eq!(
            serde_json::from_value::<FrameRequest>(value).unwrap(),
            frame
        );

        let gate = GatePlotRequest {
            kind: GatePlotKind::Scatter,
            x: "area".into(),
            y: Some("mean".into()),
            color: None,
            x_range: None,
            bins: 64,
            gate: GateDefinition {
                all: vec![GateClause::Track {
                    track: TrackGate {
                        column: "area".into(),
                        stat: TrackStat::Delta,
                        min: -2.0,
                        max: 5.0,
                    },
                }],
            },
        };
        let value = serde_json::to_value(&gate).unwrap();
        assert_eq!(value["gate"]["all"][0]["track"]["stat"], "delta");
        assert_eq!(
            serde_json::from_value::<GatePlotRequest>(value).unwrap(),
            gate
        );
        assert!(
            serde_json::from_value::<GatePlotRequest>(serde_json::json!({
                "kind":"histogram", "x":"area", "bins":64, "gate":{"all":[]},
                "toggledOnly":true
            }))
            .is_err()
        );

        let split = SegmentSplitRequest {
            expected_revision: 4,
            segment: Some(8),
            seeds_a: vec![SegmentSeedRef::Fragment(10)],
            seeds_b: vec![SegmentSeedRef::Voxel([2, 3, 4])],
            t: 1,
        };
        assert_eq!(
            serde_json::from_value::<SegmentSplitRequest>(serde_json::to_value(&split).unwrap())
                .unwrap(),
            split
        );
    }

    #[test]
    fn tracking_queries_are_one_strict_contract_for_browser_and_server() {
        let query = TrackingTrailsQuery {
            t: 9,
            back: 5,
            forward: 2,
            x0: 1.0,
            x1: 2.0,
            y0: 3.0,
            y1: 4.0,
            z0: None,
            z1: Some(8.0),
            drift: true,
            max: 400,
            tracks: Some("11,12".into()),
            any_time: true,
        };
        let encoded = serde_urlencoded::to_string(&query).unwrap();
        assert_eq!(
            serde_urlencoded::from_str::<TrackingTrailsQuery>(&encoded).unwrap(),
            query
        );
        assert!(serde_urlencoded::from_str::<TrackingLineageQuery>("up=2&unknown=3").is_err());

        let defaults = serde_urlencoded::from_str::<TrackingOverviewQuery>("").unwrap();
        assert_eq!(defaults, TrackingOverviewQuery::default());
    }

    #[test]
    fn scene_plan_body_has_stable_content_identity_and_detects_mutation() {
        let parameters = ScenePlanParameters {
            authorities: Vec::new(),
            recipe: None,
            width: 640,
            height: 480,
            timepoint: Some(3),
            orbit_x: 0,
            orbit_y: 0,
            zoom: 1.25,
            orientation: Some([0.0, 0.0, 0.0, 1.0]),
            focus_xyz: Some([0.25, 0.5, 0.75]),
            levels: Some(vec![2, 1]),
            excluded_channels: Some(vec![(7, 2)]),
            isosurfaces: None,
        };
        let request = ScenePlanRequest::new(parameters.clone()).unwrap();
        assert!(request.request_hash.starts_with("sha256:"));
        assert_eq!(
            ScenePlanRequest::new(parameters).unwrap().request_hash,
            request.request_hash
        );
        request.validate_hash().unwrap();

        let mut changed = request;
        changed.parameters.width += 1;
        assert!(changed.validate_hash().is_err());
    }
}
