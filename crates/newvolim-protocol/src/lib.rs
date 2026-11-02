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

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NoParameters {}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApiProblem {
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_revision: Option<u64>,
}

impl ApiProblem {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            details: None,
            current_revision: None,
        }
    }
}

/// Explicit versioned scalar codec for typed values carried by legacy GET query strings.
/// Body-based endpoints serialize `T` directly; this adapter prevents consumers from treating
/// nested JSON as an unvalidated string contract.
#[derive(Clone, Debug, PartialEq)]
pub struct QueryValueV1<T>(pub T);

impl<T: Serialize> QueryValueV1<T> {
    pub fn encode(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(&self.0).map(|json| format!("json-v1:{json}"))
    }
}

impl<T: Serialize> Serialize for QueryValueV1<T> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.encode()
            .map_err(serde::ser::Error::custom)?
            .serialize(serializer)
    }
}

impl<'de, T: serde::de::DeserializeOwned> Deserialize<'de> for QueryValueV1<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let encoded = String::deserialize(deserializer)?;
        let json = encoded
            .strip_prefix("json-v1:")
            .ok_or_else(|| serde::de::Error::custom("expected json-v1 query value"))?;
        serde_json::from_str(json)
            .map(Self)
            .map_err(serde::de::Error::custom)
    }
}

pub use common::annotation::*;
pub use common::auth::*;
pub use common::view::*;
pub use coordinates::placement::*;
pub use jobs::definition::*;
pub use jobs::launch::*;
pub use jobs::result::*;
pub use jobs::runtime::*;
pub use objects::collection::*;
pub use objects::features::*;
pub use render::movie::*;
pub use render::scientific::*;
pub use render::wire::*;
pub use sam::contracts::*;
pub use sources::catalog::*;
pub use sources::metadata::*;
pub use tracking::trace_graph::*;
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum LabelPaintConflictPolicy {
    #[default]
    Overwrite,
    PreserveExisting,
}

/// Why a client is requesting a volume frame. Interactive requests produce one bounded preview;
/// settled requests let the server own progressive convergence and push a final frame unless a
/// newer camera supersedes them.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum VolumeRenderIntent {
    Interactive,
    #[default]
    Settled,
    /// A matching interactive preview is already visible. Refine without transporting another
    /// preview, then push only the full-resolution final frame.
    Final,
}

/// A canonical spatial axis. Array indices throughout ROZT remain XYZ ordered.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Axis3 {
    X,
    Y,
    Z,
}

/// A three-vector whose storage order is explicitly X, Y, Z.
///
/// The transparent representation keeps existing JSON arrays wire-compatible while Rust code can
/// no longer pass a ZYX vector to an XYZ boundary accidentally.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct Xyz<T>(pub [T; 3]);

/// Immutable identity of source pixels. Every chunk request must carry this complete value;
/// omitting a revision or timepoint would make its meaning depend on mutable session state.
#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SourceIdentity {
    pub dataset_id: CanonicalDatasetId,
    pub publication: PinnedDatasetVersion,
    pub source_revision: String,
    pub layer_instance: String,
    pub timepoint: u32,
}

/// One layer and the exact immutable source publication the client planned to render.
/// Keeping the layer ID beside the source identity makes ordered multi-image scenes auditable
/// without relying on a mutable session's current layer ordering.
#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LayerSourceAuthority {
    pub layer_id: u64,
    pub source: SourceIdentity,
}

/// Immutable authority for dataset-local feature content such as a raw label pyramid.
#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LabelContentAuthority {
    pub dataset_id: CanonicalDatasetId,
    pub publication: PinnedDatasetVersion,
    pub source_revision: String,
    pub label: String,
    pub content_revision: String,
}

impl SourceIdentity {
    /// Unambiguous local cache/debug key. The HTTP wire remains the typed object above.
    pub fn cache_key(&self) -> String {
        format!(
            "{}\0{}\0{}\0{}\0{}",
            self.dataset_id.as_str(),
            self.publication.get(),
            self.source_revision,
            self.layer_instance,
            self.timepoint
        )
    }
}

/// A three-vector whose storage order is explicitly Z, Y, X, as used by array/storage APIs.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct Zyx<T>(pub [T; 3]);

impl<T> Xyz<T> {
    pub const fn new(x: T, y: T, z: T) -> Self {
        Self([x, y, z])
    }

    pub fn from_fn(mut value: impl FnMut(Axis3) -> T) -> Self {
        Self([value(Axis3::X), value(Axis3::Y), value(Axis3::Z)])
    }

    pub fn into_array(self) -> [T; 3] {
        self.0
    }
}

impl<T> Zyx<T> {
    pub const fn new(z: T, y: T, x: T) -> Self {
        Self([z, y, x])
    }

    pub fn into_array(self) -> [T; 3] {
        self.0
    }
}

impl<T> From<[T; 3]> for Xyz<T> {
    fn from(value: [T; 3]) -> Self {
        Self(value)
    }
}

impl<T> From<Xyz<T>> for [T; 3] {
    fn from(value: Xyz<T>) -> Self {
        value.0
    }
}

impl<T> From<[T; 3]> for Zyx<T> {
    fn from(value: [T; 3]) -> Self {
        Self(value)
    }
}

impl<T> From<Zyx<T>> for [T; 3] {
    fn from(value: Zyx<T>) -> Self {
        value.0
    }
}

impl<T> std::ops::Index<Axis3> for Xyz<T> {
    type Output = T;

    fn index(&self, axis: Axis3) -> &Self::Output {
        &self.0[axis.index()]
    }
}

impl<T> std::ops::IndexMut<Axis3> for Xyz<T> {
    fn index_mut(&mut self, axis: Axis3) -> &mut Self::Output {
        &mut self.0[axis.index()]
    }
}

impl<T> std::ops::Index<Axis3> for Zyx<T> {
    type Output = T;

    fn index(&self, axis: Axis3) -> &Self::Output {
        &self.0[2 - axis.index()]
    }
}

impl<T> std::ops::IndexMut<Axis3> for Zyx<T> {
    fn index_mut(&mut self, axis: Axis3) -> &mut Self::Output {
        &mut self.0[2 - axis.index()]
    }
}

impl<T> From<Xyz<T>> for Zyx<T> {
    fn from(value: Xyz<T>) -> Self {
        let [x, y, z] = value.0;
        Self([z, y, x])
    }
}

impl<T> From<Zyx<T>> for Xyz<T> {
    fn from(value: Zyx<T>) -> Self {
        let [z, y, x] = value.0;
        Self([x, y, z])
    }
}

/// An explicitly named coordinate system for a stored landmark.  The first landmark delivery
/// writes level-zero voxel-centre coordinates; the tagged space prevents a future physical or
/// workspace coordinate from being mistaken for the same numbers.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LandmarkCoordinateSystem {
    pub id: String,
    pub dataset_id: String,
    pub source_revision: String,
    pub axes: Vec<Axis3>,
    pub units: Vec<Option<String>>,
    pub space: LandmarkCoordinateSpace,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum LandmarkCoordinateSpace {
    LevelZeroVoxelCenter,
    Physical,
}

/// Exact landmark coordinates.  Dimensionality is part of the wire contract rather than being
/// inferred from a missing Z value.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "dimensions", rename_all = "camelCase", deny_unknown_fields)]
pub enum LandmarkPosition {
    D2 { coordinates: [f64; 2] },
    D3 { coordinates: [f64; 3] },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LandmarkData {
    /// Stable inside its dataset/layer.  Cross-image references also carry both container IDs.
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

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AnnotationLayerKind {
    #[default]
    Annotation,
    Landmark,
}

/// Create either an ordinary annotation layer or a typed landmark layer.  This request lives in
/// the shared protocol crate so the browser and server cannot independently choose different
/// serde field spellings for the landmark coordinate system.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnnotationLayerCreateRequest {
    pub name: String,
    #[serde(default)]
    pub kind: AnnotationLayerKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coordinate_system: Option<LandmarkCoordinateSystem>,
}

/// One exact isosurface pick.  Camera, extent and pixel form one immutable request so a reply
/// cannot be applied to a newer pointer/camera interaction accidentally.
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

/// One isosurface currently displayed by the client and eligible for a landmark hit.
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

impl Axis3 {
    pub const fn index(self) -> usize {
        match self {
            Self::X => 0,
            Self::Y => 1,
            Self::Z => 2,
        }
    }
}

/// One of the three axis-aligned slice planes.
///
/// This is shared by rendering, labels, annotations, profiles, and segmentation. Features that
/// support fewer planes declare that as a capability rather than defining another plane enum.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    Deserialize,
    Eq,
    Hash,
    JsonSchema,
    Ord,
    PartialEq,
    PartialOrd,
    Serialize,
)]
#[serde(rename_all = "camelCase")]
pub enum OrthogonalPlane {
    #[default]
    Xy,
    Xz,
    Yz,
}

impl OrthogonalPlane {
    /// Horizontal, vertical, and cut axes in XYZ order.
    pub const fn axes(self) -> (usize, usize, usize) {
        match self {
            Self::Xy => (0, 1, 2),
            Self::Xz => (0, 2, 1),
            Self::Yz => (1, 2, 0),
        }
    }

    pub const fn frame(self) -> PlaneFrame {
        match self {
            Self::Xy => PlaneFrame::new(self, Axis3::X, Axis3::Y, Axis3::Z),
            Self::Xz => PlaneFrame::new(self, Axis3::X, Axis3::Z, Axis3::Y),
            Self::Yz => PlaneFrame::new(self, Axis3::Y, Axis3::Z, Axis3::X),
        }
    }

    pub const fn index(self) -> usize {
        match self {
            Self::Xy => 0,
            Self::Xz => 1,
            Self::Yz => 2,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Xy => "XY",
            Self::Xz => "XZ",
            Self::Yz => "YZ",
        }
    }

    pub const fn route_token(self) -> &'static str {
        match self {
            Self::Xy => "xy",
            Self::Xz => "xz",
            Self::Yz => "yz",
        }
    }

    pub const fn from_route_token(value: &str) -> Option<Self> {
        match value.as_bytes() {
            b"xy" => Some(Self::Xy),
            b"xz" => Some(Self::Xz),
            b"yz" => Some(Self::Yz),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(transparent)]
pub struct RenderStreamId(pub u64);

impl RenderStreamId {
    /// The single volume pane owned by one server-qualified dataset workspace.
    pub const VOLUME: Self = Self(0);

    pub const fn is_default(value: &Self) -> bool {
        value.0 == 0
    }

    /// Stable identity for one pane within a workspace.
    pub const fn pane(pane: u8) -> Self {
        Self(pane as u64 + 1)
    }

    pub const fn workspace_pane(workspace_token: u64, pane: u8) -> Self {
        Self((workspace_token << 9) | pane as u64 + 1)
    }

    pub const fn workspace_volume(workspace_token: u64) -> Self {
        Self((workspace_token << 9) | 0x1ff)
    }

    pub const fn analysis_pane(pane: u8) -> Self {
        Self((1_u64 << 63) | pane as u64 + 1)
    }

    /// `workspace_volume` is also the typed retirement marker for the complete workspace stream
    /// namespace. Individual pane IDs never need to be enumerated by lifecycle code.
    pub const fn workspace_retirement_token(self) -> Option<u64> {
        if self.0 & (1_u64 << 63) == 0 && self.0 & 0x1ff == 0x1ff {
            Some(self.0 >> 9)
        } else {
            None
        }
    }

    pub const fn belongs_to_workspace(self, workspace_token: u64) -> bool {
        self.0 & (1_u64 << 63) == 0 && self.0 >> 9 == workspace_token
    }
}

/// Server-issued identity for one browser document. A view-session cookie is intentionally shared
/// by tabs, so it cannot by itself own scheduler streams.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct RenderClientId(std::num::NonZeroU64);

impl RenderClientId {
    pub const fn new(value: std::num::NonZeroU64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RenderStreamRetireQuery {
    pub render_client: RenderClientId,
    pub render_stream: RenderStreamId,
    /// Retire scheduler history no newer than this activation generation. Omission is reserved
    /// for final pane destruction where the stream ID will not be reused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub through_generation: Option<u64>,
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

/// Derived coordinate frame for an orthogonal plane. It is never serialized: the plane is the
/// single source of truth and this descriptor centralizes every axis permutation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PlaneFrame {
    pub plane: OrthogonalPlane,
    pub horizontal: Axis3,
    pub vertical: Axis3,
    pub cut: Axis3,
}

impl PlaneFrame {
    const fn new(plane: OrthogonalPlane, horizontal: Axis3, vertical: Axis3, cut: Axis3) -> Self {
        Self {
            plane,
            horizontal,
            vertical,
            cut,
        }
    }

    pub const fn axis_indices(self) -> (usize, usize, usize) {
        (
            self.horizontal.index(),
            self.vertical.index(),
            self.cut.index(),
        )
    }

    pub fn plane_to_xyz<T: Copy>(self, uv: [T; 2], cut: T) -> [T; 3] {
        self.plane_to_xyz_typed(uv, cut).into_array()
    }

    pub fn plane_to_xyz_typed<T: Copy>(self, uv: [T; 2], cut: T) -> Xyz<T> {
        let mut xyz = Xyz([cut; 3]);
        xyz[self.horizontal] = uv[0];
        xyz[self.vertical] = uv[1];
        xyz
    }

    pub fn xyz_to_plane<T: Copy>(self, xyz: [T; 3]) -> ([T; 2], T) {
        self.xyz_to_plane_typed(Xyz(xyz))
    }

    pub fn xyz_to_plane_typed<T: Copy>(self, xyz: Xyz<T>) -> ([T; 2], T) {
        ([xyz[self.horizontal], xyz[self.vertical]], xyz[self.cut])
    }

    pub fn plane_values<T: Copy>(self, xyz: [T; 3]) -> [T; 2] {
        [xyz[self.horizontal.index()], xyz[self.vertical.index()]]
    }
}

/// Compatibility name for stored SAM contracts. New code should use `OrthogonalPlane`.
pub type SamPlane = OrthogonalPlane;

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

/// A fixed value for each orthogonal plane. This prevents a pane index or an array ordering from
/// becoming a second, implicit plane contract.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PerPlane<T> {
    pub xy: T,
    pub xz: T,
    pub yz: T,
}

impl<T> PerPlane<T> {
    pub fn get(&self, plane: OrthogonalPlane) -> &T {
        match plane {
            OrthogonalPlane::Xy => &self.xy,
            OrthogonalPlane::Xz => &self.xz,
            OrthogonalPlane::Yz => &self.yz,
        }
    }

    pub fn get_mut(&mut self, plane: OrthogonalPlane) -> &mut T {
        match plane {
            OrthogonalPlane::Xy => &mut self.xy,
            OrthogonalPlane::Xz => &mut self.xz,
            OrthogonalPlane::Yz => &mut self.yz,
        }
    }

    pub fn from_fn(mut value: impl FnMut(OrthogonalPlane) -> T) -> Self {
        Self {
            xy: value(OrthogonalPlane::Xy),
            xz: value(OrthogonalPlane::Xz),
            yz: value(OrthogonalPlane::Yz),
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = (OrthogonalPlane, &T)> {
        [
            (OrthogonalPlane::Xy, &self.xy),
            (OrthogonalPlane::Xz, &self.xz),
            (OrthogonalPlane::Yz, &self.yz),
        ]
        .into_iter()
    }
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
pub struct SamRleMask {
    pub width: u32,
    pub height: u32,
    pub origin_xy: [f64; 2],
    pub extent_xy: [f64; 2],
    pub runs: Vec<u32>,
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

pub const DEFAULT_OBJECT_LIMIT: usize = 100_000;

const fn default_object_limit() -> usize {
    DEFAULT_OBJECT_LIMIT
}

const fn default_label_opacity() -> f32 {
    0.65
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
    /// Include every measurement column in every returned point. Plane overlays normally need
    /// only position/identity; gate highlighting opts in while its editor is open.
    #[serde(default)]
    pub include_values: bool,
    /// Timepoint: a timed table returns only that timepoint's objects.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t: Option<u32>,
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

/// A sparse, user-defined property attached to a track or a complete lineage. Keeping the
/// value typed avoids turning later filtering into string parsing while still permitting new
/// classifications without a schema migration.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    content = "value",
    rename_all = "camelCase",
    deny_unknown_fields
)]
pub enum LineagePropertyValue {
    Boolean(bool),
    Category(String),
    Number(f64),
    Text(String),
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
    /// Restrict this 3D overlay to one table identity. This is a typed identity filter rather
    /// than a synthetic numeric gate, so it also works when the identity column is textual on
    /// disk and was normalized by the object-table loader.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<GateDefinition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_by: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_range: Option<[f64; 2]>,
    /// Numeric column holding each object's voxel count: the 3D marker becomes a sphere of
    /// that physical volume (radius ∝ ∛count) instead of a constant-size disc.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_by: Option<usize>,
    /// On-screen marker radius in frame pixels (the minimum radius with `size_by`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radius_pixels: Option<f32>,
    /// Timepoint: a timed table contributes only that timepoint's markers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t: Option<u32>,
    /// Colour `color_by` as categories (an id hashed to a colour, exactly as label layers hash
    /// their ids) rather than on a continuous ramp over `color_range`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub categorical: bool,
    /// Draw the track trails of a tracking detections table in 3D around `t`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trails: Option<TrailOverlay>,
}

/// One identity within a batched selected-label volume.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SelectedLabel3dSelection {
    pub id: u64,
    /// Typed selection. When absent, `id` is in the layer's display domain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<serde_json::Value>")]
    pub entity: Option<label_map::EntityKey>,
    /// Explicit colour. `None` uses the label layer's categorical colour for this identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<[u8; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<serde_json::Value>")]
    pub identity_generation: Option<label_map::Generation>,
}

/// Selected integer labels rendered as one categorical 3D mask volume. All selections from one
/// label layer are deliberately batched: the server scans the label pyramid once and the renderer
/// traverses one volume per ray, independently of how many identities the batch contains.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SelectedLabel3dRequest {
    pub name: String,
    /// Render every nonzero identity in the layer. `selections` may additionally carry a
    /// highlighted subset as a second request for the same layer.
    #[serde(default)]
    pub all: bool,
    #[serde(deserialize_with = "crate::render::wire::deserialize_scene_selections")]
    pub selections: Vec<SelectedLabel3dSelection>,
    /// Identity domain whose label colour should be used when `color` is absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub color_domain: Option<label_map::DomainId>,
    /// Apply directional lighting from the label surface normal.
    #[serde(default)]
    pub shaded: bool,
    /// Alpha applied to this mask volume after categorical colours have been resolved.
    #[serde(default = "default_opacity")]
    pub opacity: f32,
    /// Keep only boundary voxels from the selected mask. The image volume remains visible.
    #[serde(default)]
    pub surface_only: bool,
    /// Do not classify a mask voxel as surface merely because it touches the volume extent.
    #[serde(default)]
    pub exclude_volume_boundary: bool,
    #[serde(default)]
    pub t: u32,
    /// Makes marker caches follow edits to the fragment -> segment map.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub segment_map_revision: Option<u64>,
}

/// Versioned query contract for the legacy binary 3D marker endpoint. Complex values use
/// [`QueryValueV1`] so a query decoder produces the domain types directly; callers and handlers
/// never exchange unvalidated JSON strings inside a URL.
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
    /// Client cache generation; the server intentionally does not interpret it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub v: Option<u64>,
}

fn default_opacity() -> f32 {
    1.0
}

/// Track trails drawn with an object overlay's 3D markers: each track in its categorical
/// colour, fading with distance from the shown timepoint.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrailOverlay {
    /// Timepoints behind and ahead of the overlay's `t`.
    pub back: u32,
    pub forward: u32,
    /// Move every trail point into the shown timepoint's stage position.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub drift: bool,
    /// Line width in frame pixels.
    pub width_pixels: f32,
    /// Most tracks drawn; above it a deterministic hash of the track ID picks a subset.
    pub max_tracks: u32,
    /// Only these tracks (over the whole window), instead of every track present at `t`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::render::wire::deserialize_optional_scene_selections"
    )]
    pub only: Option<Vec<u64>>,
    /// Every track in view at any time in the window, instead of those present at `t`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub any_time: bool,
}

/// Default number of 3D object markers drawn per frame across all overlays; above it, a
/// deterministic hash of each object's identity selects an unbiased subset.
pub const DEFAULT_3D_OBJECT_BUDGET: usize = 250_000;

#[cfg(test)]
mod tests;
