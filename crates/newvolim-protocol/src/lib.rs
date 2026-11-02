//! Shared wire contracts used by both the ROZT server and browser.
//!
//! Query types live here so Rust checks both ends of a request. All public query contracts reject
//! unknown fields: a spelling mismatch must become a visible HTTP 400 rather than silently
//! disabling a filter.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

mod common;
mod coordinates;
mod jobs;
mod labels;
mod objects;
mod render;
mod sam;
mod sources;
mod tracking;

#[cfg(feature = "label-map-types")]
pub mod label_map {
    pub use ngff_label_map_impl::{
        DomainId, EditOp, EntityKey, Generation, IdScope, IdentityDomain, IdentityGraph,
        IdentityGraphMetadata, RelationDescriptor, RelationGeneration, RelationKind, ScopedId,
        TrackingEdit, TrackingEditOperation, UnmappedBehavior,
    };
}
#[cfg(not(feature = "label-map-types"))]
pub mod label_map {
    pub use crate::labels::map_wire::{
        DomainId, EditOp, EntityKey, Generation, IdScope, IdentityDomain, IdentityGraphMetadata,
        RelationDescriptor, RelationGeneration, RelationKind, ScopedId, TrackingEdit,
        TrackingEditOperation, UnmappedBehavior,
    };
}

pub use common::annotation::*;
pub use common::auth::*;
pub use common::problem::{ApiProblem, NoParameters, QueryValueV1};
pub use common::view::*;
pub use coordinates::axis::{Axis3, Xyz, Zyx};
pub use coordinates::placement::*;
pub use coordinates::plane::{OrthogonalPlane, PerPlane, PlaneFrame, SamPlane};
pub use jobs::definition::*;
pub use jobs::launch::*;
pub use jobs::result::*;
pub use jobs::runtime::*;
pub use objects::collection::*;
pub use objects::features::*;
pub use objects::query::{
    ObjectMarkersQuery, ObjectOverlayRequest, ObjectsQuery, SelectedLabel3dRequest,
    SelectedLabel3dSelection, TrailOverlay, DEFAULT_3D_OBJECT_BUDGET, DEFAULT_OBJECT_LIMIT,
};
pub use render::movie::*;
pub use render::scientific::*;
pub use render::stream::{
    RenderClientId, RenderStreamId, RenderStreamRetireQuery, VolumeRenderIntent,
};
pub use render::wire::*;
pub use sam::contracts::*;
pub use sources::authority::{LabelContentAuthority, LayerSourceAuthority, SourceIdentity};
pub use sources::catalog::*;
pub use sources::metadata::*;
pub use tracking::landmarks::{
    LandmarkCoordinateSpace, LandmarkCoordinateSystem, LandmarkData, LandmarkPosition,
    LandmarkSurfacePickRequest, LandmarkSurfacePickResponse, LandmarkSurfaceTarget,
};
pub use tracking::lineage::LineagePropertyValue;
pub use tracking::trace_graph::*;
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum LabelPaintConflictPolicy {
    #[default]
    Overwrite,
    PreserveExisting,
}

/// Typed semantic extension on a compatibility annotation geometry.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    content = "data",
    rename_all = "camelCase",
    deny_unknown_fields
)]
pub enum AnnotationSemantic {
    Landmark(LandmarkData),
    /// A connected or disconnected vessel/neuron trace, with explicit topology.
    Graph(TraceGraphData),
}

/// One immutable source-plane request shared by browser and server. Unknown fields are rejected:
/// cache identity fields may never be lost through a permissive JSON spelling mismatch.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SourcePlaneChunksRequest {
    /// Monotonic generation within this browser view's plane stream. The server may stop a
    /// waiting older batch before decode when a newer generation has already arrived.
    pub batch_generation: u64,
    pub render_client: RenderClientId,
    /// Pane/controller whose generations may supersede one another.
    pub render_stream: RenderStreamId,
    pub layer_id: u64,
    pub source: SourceIdentity,
    pub level: u32,
    pub source_index: u32,
    pub plane: OrthogonalPlane,
    pub cut: u32,
    pub chunks: Vec<Xyz<u32>>,
}

/// Immutable full-source chunk request used by the browser residency renderer.  This lives next
/// to the plane request so the server and WASM client cannot independently change its JSON field
/// spelling or optional identity semantics.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SceneChunksRequest {
    /// Monotonic generation within this browser view's volume stream.
    pub batch_generation: u64,
    pub render_client: RenderClientId,
    /// Volume controller whose generations may supersede one another.
    pub render_stream: RenderStreamId,
    pub layer_id: u64,
    pub source: SourceIdentity,
    pub level: u32,
    pub source_index: u32,
    pub chunks: Vec<Xyz<u32>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum SourceChunkScalar {
    U8 = 1,
    U16 = 2,
    U32 = 3,
    F32 = 4,
}

impl SourceChunkScalar {
    pub const fn bytes(self) -> usize {
        match self {
            Self::U8 => 1,
            Self::U16 => 2,
            Self::U32 | Self::F32 => 4,
        }
    }
}

impl TryFrom<u8> for SourceChunkScalar {
    type Error = String;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::U8),
            2 => Ok(Self::U16),
            3 => Ok(Self::U32),
            4 => Ok(Self::F32),
            _ => Err(format!("source chunk reply has unknown scalar tag {value}")),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum SourceChunkValues {
    U8(Vec<u8>),
    U16(Vec<u16>),
    U32(Vec<u32>),
    F32(Vec<f32>),
}

impl SourceChunkValues {
    pub fn len(&self) -> usize {
        match self {
            Self::U8(values) => values.len(),
            Self::U16(values) => values.len(),
            Self::U32(values) => values.len(),
            Self::F32(values) => values.len(),
        }
    }

    pub fn byte_len(&self) -> usize {
        match self {
            Self::U8(values) => values.len(),
            Self::U16(values) => values.len() * 2,
            Self::U32(values) => values.len() * 4,
            Self::F32(values) => values.len() * 4,
        }
    }
}

pub fn encode_source_chunks_binary(
    scalar: SourceChunkScalar,
    chunks: &[Vec<u8>],
) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"RZC1");
    bytes.extend_from_slice(&[scalar as u8, 0, 0, 0]);
    bytes.extend_from_slice(
        &u32::try_from(chunks.len())
            .map_err(|_| "too many source chunks for the wire")?
            .to_le_bytes(),
    );
    for chunk in chunks {
        if !chunk.len().is_multiple_of(scalar.bytes()) {
            return Err(format!(
                "source chunk has {} incomplete bytes for {scalar:?}",
                chunk.len()
            ));
        }
        let elements = u32::try_from(chunk.len() / scalar.bytes())
            .map_err(|_| "source chunk is too large for the wire")?;
        bytes.extend_from_slice(&elements.to_le_bytes());
        bytes.extend_from_slice(chunk);
    }
    Ok(bytes)
}

pub fn decode_source_chunks_binary(
    bytes: &[u8],
    expected: usize,
) -> Result<Vec<SourceChunkValues>, String> {
    if bytes.len() < 12 || &bytes[..4] != b"RZC1" {
        return Err("source chunk reply has no RZC1 header".into());
    }
    if bytes[5..8] != [0, 0, 0] {
        return Err("source chunk reply uses unsupported header flags".into());
    }
    let scalar = SourceChunkScalar::try_from(bytes[4])?;
    let count = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
    if count != expected {
        return Err(format!(
            "source chunk reply has {count} chunks, expected {expected}"
        ));
    }
    let mut at = 12;
    let mut chunks = Vec::with_capacity(count);
    for _ in 0..count {
        let count_bytes = bytes
            .get(at..at + 4)
            .ok_or("source chunk reply ended before an element count")?;
        let elements = u32::from_le_bytes(count_bytes.try_into().unwrap()) as usize;
        at += 4;
        let byte_count = elements
            .checked_mul(scalar.bytes())
            .ok_or("source chunk element count overflows")?;
        let body = bytes
            .get(at..at + byte_count)
            .ok_or("source chunk reply ended inside a chunk")?;
        let values = match scalar {
            SourceChunkScalar::U8 => SourceChunkValues::U8(body.to_vec()),
            SourceChunkScalar::U16 => SourceChunkValues::U16(
                body.chunks_exact(2)
                    .map(|value| u16::from_le_bytes([value[0], value[1]]))
                    .collect(),
            ),
            SourceChunkScalar::U32 => SourceChunkValues::U32(
                body.chunks_exact(4)
                    .map(|value| u32::from_le_bytes(value.try_into().unwrap()))
                    .collect(),
            ),
            SourceChunkScalar::F32 => SourceChunkValues::F32(
                body.chunks_exact(4)
                    .map(|value| f32::from_le_bytes(value.try_into().unwrap()))
                    .collect(),
            ),
        };
        chunks.push(values);
        at += byte_count;
    }
    if at != bytes.len() {
        return Err("source chunk reply has trailing bytes".into());
    }
    Ok(chunks)
}

/// How the immutable target of a label paint transaction is chosen. A client resolves
/// `PickAtStart` before showing a preview; the server resolves it again from the exact stored ID.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", tag = "kind", deny_unknown_fields)]
pub enum LabelPaintTarget {
    PickAtStart,
    Background,
    Entity { entity: label_map::EntityKey },
}

/// One brush drag. Coordinates and diameter are level-zero voxels in `plane`.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LabelPaintRequest {
    pub expected_revision: u64,
    pub plane: OrthogonalPlane,
    pub cut: u32,
    pub timepoint: u32,
    pub sample_xyz: [u32; 3],
    pub target: LabelPaintTarget,
    pub diameter_level_zero: f64,
    pub points: Vec<[f64; 2]>,
    #[serde(default)]
    pub conflict_policy: LabelPaintConflictPolicy,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LabelPaintResponse {
    pub revision: u64,
    /// Zero means the frozen background/erase target.
    pub target_id: u64,
    pub changed: u64,
    pub dirty_min_xyz: [u32; 3],
    /// Exclusive maximum.
    pub dirty_max_xyz: [u32; 3],
    pub dirty_tiles: Vec<[u32; 2]>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamWorkAreaCreate {
    pub name: String,
    pub timepoint: u32,
    #[serde(default)]
    pub plane: OrthogonalPlane,
    /// Index on the plane's cut axis. Named `z` for backward compatibility with stored XY areas.
    pub z: u32,
    /// Half-open level-zero pixel bounds `[x0, y0, x1, y1]`.
    pub bounds: [u32; 4],
    pub image_recipe: SamWorkAreaImageRecipe,
    /// Immutable inference revision pinned when this area is created.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_revision_id: Option<String>,
    /// Snapshot of the user-named annotation types available in this area.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_schema: Option<AnnotationClassSchema>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_class_id: Option<u32>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamWorkAreaUpdate {
    pub expected_revision: u64,
    pub name: String,
    pub image_recipe: SamWorkAreaImageRecipe,
    pub prompts: SamPromptSet,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_revision_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_schema: Option<AnnotationClassSchema>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_class_id: Option<u32>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamWorkAreaPreviewState {
    pub prompt_revision: u64,
    pub image_recipe_revision: u64,
    pub predictor: String,
    pub selected_candidate: u32,
    /// Model quality estimate for the selected proposal. Older work areas omit this value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_score: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_revision_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamWorkAreaPublishedResult {
    pub result_name: String,
    pub label_id: u64,
    pub foreground_voxels: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_revision_id: Option<String>,
    /// The complete class definition is retained even if a later schema revision renames it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotation_class: Option<AnnotationClassDefinition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_schema_revision_id: Option<String>,
    #[serde(default)]
    pub prompt_revision: u64,
    #[serde(default)]
    pub correction_revision: u64,
    #[serde(default)]
    pub added_pixels: u64,
    #[serde(default)]
    pub removed_pixels: u64,
    /// Model quality estimate before manual correction, used for deterministic review queues.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_score: Option<f32>,
    /// Digest of the canonical final binary mask, including its coordinate transform.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub final_mask_sha256: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamWorkArea {
    pub id: String,
    pub revision: u64,
    pub name: String,
    pub timepoint: u32,
    #[serde(default)]
    pub plane: OrthogonalPlane,
    pub z: u32,
    /// Half-open level-zero pixel bounds `[x0, y0, x1, y1]`.
    pub bounds: [u32; 4],
    pub image_recipe: SamWorkAreaImageRecipe,
    pub prompts: SamPromptSet,
    pub mask: SamMaskSessionState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_revision_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_schema: Option<AnnotationClassSchema>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_class_id: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<SamWorkAreaPreviewState>,
    #[serde(default)]
    pub published_results: Vec<SamWorkAreaPublishedResult>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamPreviewRequest {
    pub prompts: SamPromptSet,
    #[serde(default)]
    pub plane: OrthogonalPlane,
    pub image_recipe_revision: u64,
    /// Immutable catalog revision. Omitted only for the deterministic development predictor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_revision_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_area_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamMaskCandidate {
    pub candidate: u32,
    pub score: f32,
    /// Row-major binary mask encoded as alternating background/foreground run lengths, starting
    /// with background. Coordinates are mapped by `origin_xy + pixel * extent_xy / size`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mask: Option<SamRleMask>,
    /// Closed level-zero XY boundary. The production predictor may use a compact binary mask
    /// transport; this boundary keeps the deterministic development predictor inspectable.
    pub boundary: Vec<[f64; 2]>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamPreviewResponse {
    pub prompt_revision: u64,
    pub image_recipe_revision: u64,
    pub candidates: Vec<SamMaskCandidate>,
    pub selected_candidate: u32,
    pub predictor: String,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SamPropagationDirection {
    Forward,
    Reverse,
    #[default]
    Both,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SamPropagationState {
    Queued,
    Encoding,
    Propagating,
    Ready,
    Publishing,
    Published,
    Cancelling,
    Cancelled,
    Failed,
}

impl SamPropagationState {
    pub const fn terminal(self) -> bool {
        matches!(
            self,
            Self::Ready | Self::Published | Self::Cancelled | Self::Failed
        )
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamPropagationRequest {
    pub prompts: SamPromptSet,
    pub image_recipe_revision: u64,
    pub z_start: u32,
    pub z_end: u32,
    #[serde(default)]
    pub direction: SamPropagationDirection,
    #[serde(default = "default_sam_object_id")]
    pub object_id: u32,
}

const fn default_sam_object_id() -> u32 {
    1
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamPropagationCorrection {
    pub expected_revision: u64,
    pub prompts: SamPromptSet,
    #[serde(default)]
    pub direction: SamPropagationDirection,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamPropagationCommitRequest {
    pub expected_revision: u64,
    pub result_name: String,
    #[serde(default = "default_sam_label_id")]
    pub label_id: u64,
}

const fn default_sam_label_id() -> u64 {
    1
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamPropagationStatus {
    pub id: String,
    pub dataset: String,
    pub revision: u64,
    pub prompt_revision: u64,
    pub seed_z: u32,
    pub z_start: u32,
    pub z_end: u32,
    pub direction: SamPropagationDirection,
    pub state: SamPropagationState,
    pub completed: u32,
    pub total: u32,
    pub available_z: Vec<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Versioned binary SAM preview envelope: typed JSON metadata followed by bit-packed masks.
/// Keeping this codec in the shared protocol crate prevents the server and browser from growing
/// independent byte layouts.
pub const SAM_PREVIEW_BINARY_CONTENT_TYPE: &str = "application/vnd.rozt.sam-preview.v1";
const SAM_PREVIEW_BINARY_MAGIC: &[u8; 8] = b"RZTSAM01";
const MAX_SAM_PREVIEW_CANDIDATES: usize = 16;
const MAX_SAM_PREVIEW_PIXELS: usize = 4096 * 4096;
const MAX_SAM_PREVIEW_JSON_BYTES: usize = 1024 * 1024;

pub fn encode_sam_preview_binary(response: &SamPreviewResponse) -> Result<Vec<u8>, String> {
    if response.candidates.len() > MAX_SAM_PREVIEW_CANDIDATES {
        return Err("SAM preview has too many candidates".into());
    }
    let mut metadata = response.clone();
    let masks = metadata
        .candidates
        .iter_mut()
        .filter_map(|candidate| {
            candidate
                .mask
                .take()
                .map(|mask| (candidate.candidate, mask))
        })
        .collect::<Vec<_>>();
    let json = serde_json::to_vec(&metadata).map_err(|error| error.to_string())?;
    if json.len() > MAX_SAM_PREVIEW_JSON_BYTES {
        return Err("SAM preview metadata is too large".into());
    }
    let mut output = Vec::with_capacity(json.len() + 16);
    output.extend_from_slice(SAM_PREVIEW_BINARY_MAGIC);
    output.extend_from_slice(&(json.len() as u32).to_le_bytes());
    output.extend_from_slice(&(masks.len() as u32).to_le_bytes());
    output.extend_from_slice(&json);
    for (candidate, mask) in masks {
        let pixels = sam_mask_pixels(&mask)?;
        let packed_len = pixels.div_ceil(8);
        output.extend_from_slice(&candidate.to_le_bytes());
        output.extend_from_slice(&mask.width.to_le_bytes());
        output.extend_from_slice(&mask.height.to_le_bytes());
        for value in mask.origin_xy.into_iter().chain(mask.extent_xy) {
            output.extend_from_slice(&value.to_le_bytes());
        }
        output.extend_from_slice(&(packed_len as u32).to_le_bytes());
        let payload_start = output.len();
        output.resize(payload_start + packed_len, 0);
        let mut index = 0usize;
        let mut foreground = false;
        for length in mask.runs {
            let end = index + length as usize;
            if foreground {
                for pixel in index..end {
                    output[payload_start + pixel / 8] |= 1 << (pixel % 8);
                }
            }
            foreground = !foreground;
            index = end;
        }
    }
    Ok(output)
}

pub fn decode_sam_preview_binary(bytes: &[u8]) -> Result<SamPreviewResponse, String> {
    let mut cursor = 0usize;
    let magic = take_bytes(bytes, &mut cursor, SAM_PREVIEW_BINARY_MAGIC.len())?;
    if magic != SAM_PREVIEW_BINARY_MAGIC {
        return Err("SAM preview has an unknown binary format".into());
    }
    let json_len = take_u32(bytes, &mut cursor)? as usize;
    let mask_count = take_u32(bytes, &mut cursor)? as usize;
    if json_len > MAX_SAM_PREVIEW_JSON_BYTES || mask_count > MAX_SAM_PREVIEW_CANDIDATES {
        return Err("SAM preview exceeds protocol limits".into());
    }
    let json = take_bytes(bytes, &mut cursor, json_len)?;
    let mut response: SamPreviewResponse =
        serde_json::from_slice(json).map_err(|error| format!("invalid SAM metadata: {error}"))?;
    if response.candidates.len() > MAX_SAM_PREVIEW_CANDIDATES {
        return Err("SAM preview has too many candidates".into());
    }
    for _ in 0..mask_count {
        let candidate_id = take_u32(bytes, &mut cursor)?;
        let width = take_u32(bytes, &mut cursor)?;
        let height = take_u32(bytes, &mut cursor)?;
        let origin_xy = [take_f64(bytes, &mut cursor)?, take_f64(bytes, &mut cursor)?];
        let extent_xy = [take_f64(bytes, &mut cursor)?, take_f64(bytes, &mut cursor)?];
        let pixels = (width as usize)
            .checked_mul(height as usize)
            .filter(|pixels| *pixels <= MAX_SAM_PREVIEW_PIXELS)
            .ok_or_else(|| "SAM mask dimensions exceed protocol limits".to_owned())?;
        let packed_len = take_u32(bytes, &mut cursor)? as usize;
        if packed_len != pixels.div_ceil(8) {
            return Err("SAM mask payload has the wrong length".into());
        }
        let packed = take_bytes(bytes, &mut cursor, packed_len)?;
        if pixels % 8 != 0 && packed.last().is_some_and(|last| *last >> (pixels % 8) != 0) {
            return Err("SAM mask has set padding bits".into());
        }
        let candidate = response
            .candidates
            .iter_mut()
            .find(|candidate| candidate.candidate == candidate_id)
            .ok_or_else(|| "SAM mask refers to an unknown candidate".to_owned())?;
        if candidate.mask.is_some() {
            return Err("SAM preview repeats a candidate mask".into());
        }
        let mut runs = Vec::new();
        let mut foreground = false;
        let mut length = 0u32;
        for pixel in 0..pixels {
            let next = packed[pixel / 8] & (1 << (pixel % 8)) != 0;
            if next == foreground {
                length += 1;
            } else {
                runs.push(length);
                length = 1;
                foreground = next;
            }
        }
        runs.push(length);
        candidate.mask = Some(SamRleMask {
            width,
            height,
            origin_xy,
            extent_xy,
            runs,
        });
    }
    if cursor != bytes.len() {
        return Err("SAM preview has trailing binary data".into());
    }
    Ok(response)
}

fn sam_mask_pixels(mask: &SamRleMask) -> Result<usize, String> {
    let pixels = (mask.width as usize)
        .checked_mul(mask.height as usize)
        .filter(|pixels| *pixels <= MAX_SAM_PREVIEW_PIXELS)
        .ok_or_else(|| "SAM mask dimensions exceed protocol limits".to_owned())?;
    let encoded = mask
        .runs
        .iter()
        .try_fold(0usize, |total, length| total.checked_add(*length as usize));
    if encoded != Some(pixels) {
        return Err("SAM run lengths do not match mask dimensions".into());
    }
    Ok(pixels)
}

fn take_bytes<'a>(bytes: &'a [u8], cursor: &mut usize, length: usize) -> Result<&'a [u8], String> {
    let end = cursor
        .checked_add(length)
        .filter(|end| *end <= bytes.len())
        .ok_or_else(|| "SAM preview is truncated".to_owned())?;
    let value = &bytes[*cursor..end];
    *cursor = end;
    Ok(value)
}

fn take_u32(bytes: &[u8], cursor: &mut usize) -> Result<u32, String> {
    Ok(u32::from_le_bytes(
        take_bytes(bytes, cursor, 4)?.try_into().unwrap(),
    ))
}

fn take_f64(bytes: &[u8], cursor: &mut usize) -> Result<f64, String> {
    Ok(f64::from_le_bytes(
        take_bytes(bytes, cursor, 8)?.try_into().unwrap(),
    ))
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SamAcceptMode {
    #[default]
    NewResult,
    Add,
    Replace,
    Subtract,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamAcceptRequest {
    pub preview: SamPreviewRequest,
    pub candidate: u32,
    pub result_name: String,
    /// Ordered direct edits composed over the selected model proposal. These do not change the
    /// model prompt and are applied authoritatively before publication.
    #[serde(default)]
    pub corrections: Vec<SamMaskStroke>,
    /// User-named semantic type assigned to the accepted instance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotation_class: Option<AnnotationClassDefinition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_schema_revision_id: Option<String>,
    #[serde(default)]
    pub mode: SamAcceptMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_id: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamAcceptResponse {
    pub result_name: String,
    pub label_id: u64,
    pub foreground_voxels: u64,
}

const fn default_label_opacity() -> f32 {
    0.65
}

/// Domain-aware durable review mutation shared by browser and server. Numeric `ids` are the
/// compatibility adapter; new callers send `entities`.
#[derive(Clone, Copy, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ReviewOperation {
    Include,
    Exclude,
    Delete,
    Restore,
    Undo,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReviewMutation {
    pub expected_revision: u64,
    #[serde(default)]
    pub ids: Vec<u64>,
    #[serde(default)]
    #[schemars(with = "Vec<serde_json::Value>")]
    pub entities: Vec<label_map::EntityKey>,
    pub operation: ReviewOperation,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrackingEditRequest {
    pub expected_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transaction_id: Option<String>,
    #[schemars(with = "serde_json::Value")]
    pub operation: label_map::TrackingEditOperation,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackingEditResponse {
    pub revision: u64,
    pub edit: label_map::TrackingEdit,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DaughterOutcome {
    Present,
    Absent,
    Uncertain,
    NotAssessable,
}

/// Derived from the outcomes of every daughter of a division. It is stored in responses, never
/// accepted as input, so the summary cannot disagree with the individual daughter calls.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DivisionOutcome {
    Both,
    One,
    Neither,
    Uncertain,
    Unreviewed,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DaughterOutcomeSuggestion {
    pub outcome: DaughterOutcome,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f32>,
}

impl Default for DivisionOutcome {
    fn default() -> Self {
        Self::Unreviewed
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DivisionAnnotation {
    pub parent_track_id: u64,
    #[serde(default)]
    pub daughters: std::collections::BTreeMap<u64, DaughterOutcome>,
    #[serde(default)]
    pub suggestions: std::collections::BTreeMap<u64, DaughterOutcomeSuggestion>,
    pub outcome: DivisionOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_outcome: Option<DivisionOutcome>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LineageAnnotationSnapshot {
    pub revision: u64,
    #[serde(default)]
    pub tracks:
        std::collections::BTreeMap<u64, std::collections::BTreeMap<String, LineagePropertyValue>>,
    #[serde(default)]
    pub divisions: std::collections::BTreeMap<u64, DivisionAnnotation>,
    #[serde(default)]
    pub lineages:
        std::collections::BTreeMap<u64, std::collections::BTreeMap<String, LineagePropertyValue>>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(
    tag = "scope",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum LineagePropertyTarget {
    Track { track_id: u64 },
    Lineage { lineage_id: u64 },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(
    tag = "operation",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum LineageAnnotationOperation {
    SetProperty {
        target: LineagePropertyTarget,
        key: String,
        value: LineagePropertyValue,
    },
    RemoveProperty {
        target: LineagePropertyTarget,
        key: String,
    },
    SetDaughterOutcome {
        parent_track_id: u64,
        daughter_track_id: u64,
        outcome: DaughterOutcome,
    },
    ClearDaughterOutcome {
        parent_track_id: u64,
        daughter_track_id: u64,
    },
    SetDaughterSuggestion {
        parent_track_id: u64,
        daughter_track_id: u64,
        suggestion: DaughterOutcomeSuggestion,
    },
    ClearDaughterSuggestion {
        parent_track_id: u64,
        daughter_track_id: u64,
    },
    ClearDivision {
        parent_track_id: u64,
    },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LineageAnnotationMutation {
    pub expected_revision: u64,
    pub change: LineageAnnotationOperation,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LabelTileQuery {
    /// Explicit browser cache generation. The renderer does not otherwise consume it.
    #[serde(default)]
    pub v: u64,
    /// Immutable source identity carried by raw-ID tile URLs. The tile reader does not consume
    /// it; keeping it in the typed query prevents a replaced dataset from sharing an HTTP/cache
    /// key with older bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_revision: Option<String>,
    /// Feature/edit generation for the same cache-key purpose.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_revision: Option<u64>,
    /// Exact label publication expected by raw-ID tile consumers. Legacy styled preview routes do
    /// not require it; the raw scientific-content route does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_authority: Option<QueryValueV1<LabelContentAuthority>>,
    #[serde(default)]
    pub outline: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected: Option<u64>,
    /// Typed entity selection carried through the explicit legacy-query codec.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_entity: Option<QueryValueV1<label_map::EntityKey>>,
    #[serde(default = "default_label_opacity")]
    pub opacity: f32,
    #[serde(default)]
    pub z: u32,
    /// Timepoint of a label with a `t` axis; ignored by one without.
    #[serde(default)]
    pub t: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub objects: Option<String>,
    #[serde(default)]
    pub toggled_only: bool,
    /// Explicit cache identity for the durable review state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_revision: Option<u64>,
    /// Explicit cache identity for the label's fragment -> segment map.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub segment_map_revision: Option<u64>,
    /// Identity domain used to color the displayed label IDs, for example tracks or lineages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_domain: Option<label_map::DomainId>,
    /// Typed generation for the complete stored-to-color path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_generation: Option<QueryValueV1<label_map::Generation>>,
    /// Also draw the boundaries between fragments of one segment (a label with a segment map),
    /// lighter than segment boundaries.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fragments: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<QueryValueV1<GateDefinition>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub highlight_gate: Option<QueryValueV1<GateDefinition>>,
}

#[cfg(test)]
mod tests;
