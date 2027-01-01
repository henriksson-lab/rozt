//! Canonical JSON contracts for scientific overlays and analysis.
//!
//! These types used to be independently declared in the server and browser.  Keeping both
//! transport directions here makes a field rename a compile error instead of a latent runtime
//! mismatch.

use serde::{Deserialize, Serialize};

use crate::annotations::landmarks::LandmarkCoordinateSystem;
use crate::common::annotation_layer::AnnotationLayerKind;
use crate::coordinates::placement::RigidPlacement;
use crate::render::features::FrameRequest;
use crate::sources::version::PinnedDatasetVersion;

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
    pub source_index: u32,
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
    /// Optional non-rigid B-spline displacement in the layer's own physical frame, applied
    /// before `transform.placement` (see `docs/design/BSPLINE_TRANSFORM_LAYERS.md`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deformation: Option<crate::coordinates::bspline::LayerDeformation>,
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
    pub channel: u32,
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
    /// CAS token for authored property mutations. Any mutation that may replace annotation
    /// identities or property state advances it, invalidating stale editor patches.
    #[serde(default)]
    pub property_revision: u64,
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
    pub source_index: u32,
    pub state: ChannelStateInput,
}

impl TileDisplayRecipe {
    pub fn from_layers(
        layers: &[LayerChannelSummary],
        windows: &std::collections::HashMap<(u64, u32), [f64; 2]>,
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
