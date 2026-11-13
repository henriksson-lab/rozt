use crate::{
    common::problem::QueryValueV1, coordinates::plane::OrthogonalPlane, labels::label_map,
    objects::gating::GateDefinition, sources::authority::LabelContentAuthority,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum LabelPaintConflictPolicy {
    #[default]
    Overwrite,
    PreserveExisting,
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

/// Camera-complete visible-isosurface stroke. Points/diameter use render-frame pixels.
/// A commit updates only the front surface of the reference image, in one revision.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LabelSurfacePaintRequest {
    pub expected_revision: u64,
    pub timepoint: u32,
    pub target: LabelSurfacePaintTarget,
    pub view: crate::LandmarkSurfacePickRequest,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipe: Option<crate::TileDisplayRecipe>,
    pub depth_scale: f32,
    pub diameter_pixels: f64,
    pub points: Vec<[f64; 2]>,
    #[serde(default)]
    pub conflict_policy: LabelPaintConflictPolicy,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", tag = "kind", deny_unknown_fields)]
pub enum LabelSurfacePaintTarget {
    PickAtStart,
    Background,
    Entity { entity: label_map::EntityKey },
    NewObject,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LabelLayerCreateRequest {
    pub name: String,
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
    pub column: Option<u32>,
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

const fn default_label_opacity() -> f32 {
    0.65
}
