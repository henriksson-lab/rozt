//! Canonical JSON contracts for scientific overlays and analysis.
//!
//! These types used to be independently declared in the server and browser.  Keeping both
//! transport directions here makes a field rename a compile error instead of a latent runtime
//! mismatch.

use crate::render::dataset::TileDisplayRecipe;
use crate::sources::authority::{LayerSourceAuthority, SourceIdentity};
use serde::{Deserialize, Serialize};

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
    pub level_counts: Vec<u32>,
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
    /// Which chunks of this level exist on disk. Absent chunks hold the array's fill value, which
    /// is zero whenever this is present, so they are neither requested nor drawn. `None` when
    /// unknown (sharded or non-zero fill), in which case every chunk is requested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occupancy: Option<SourceChunkOccupancy>,
    /// The index on this source array's own T axis that the plan's timepoint selects (0 for a
    /// source without T). `source.timepoint` is the scene's timepoint, which maps to a different
    /// array index for a layer on another timeline. Content-addressed chunk URLs name this
    /// index; `None` from older servers, whose clients keep the session-scoped route.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub array_timepoint: Option<u32>,
}

/// Chunk occupancy of one source level: per channel a bitset over the XYZ chunk grid
/// (`x + nx * (y + ny * z)`, 32 chunks per word) and the inclusive chunk bounds of what exists.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceChunkOccupancy {
    pub counts_xyz: [u32; 3],
    pub channels: Vec<ChannelChunkOccupancy>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelChunkOccupancy {
    pub source_index: u32,
    pub present: Vec<u32>,
    /// `[minimum, maximum]` chunk coordinates (inclusive) of the present chunks; `None` when the
    /// channel has no chunk on disk at all.
    pub bounds: Option<[[u32; 3]; 2]>,
}

impl SourceChunkOccupancy {
    /// Whether a chunk may hold non-fill data. Unknown channels and coordinates count as present.
    pub fn may_hold_data(&self, source_index: u32, chunk_xyz: [u32; 3]) -> bool {
        let Some(channel) = self
            .channels
            .iter()
            .find(|channel| channel.source_index == source_index)
        else {
            return true;
        };
        let [nx, ny, nz] = self.counts_xyz;
        let [x, y, z] = chunk_xyz;
        if x >= nx || y >= ny || z >= nz {
            return true;
        }
        let index = x as usize + nx as usize * (y as usize + ny as usize * z as usize);
        channel
            .present
            .get(index / 32)
            .is_none_or(|word| word & (1 << (index % 32)) != 0)
    }

    /// Whether any chunk of the channel intersects the inclusive chunk box `[minimum, maximum]`.
    pub fn may_intersect(&self, source_index: u32, minimum: [u32; 3], maximum: [u32; 3]) -> bool {
        let Some(channel) = self
            .channels
            .iter()
            .find(|channel| channel.source_index == source_index)
        else {
            return true;
        };
        channel.bounds.is_some_and(|[low, high]| {
            (0..3).all(|axis| low[axis] <= maximum[axis] && minimum[axis] <= high[axis])
        })
    }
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
    pub excluded_channels: Option<Vec<(u64, u32)>>,
    #[serde(default)]
    pub isosurfaces: Option<Vec<(u64, u32, f32)>>,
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
