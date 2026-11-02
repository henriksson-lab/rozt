use crate::coordinates::plane::OrthogonalPlane;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamRleMask {
    pub width: u32,
    pub height: u32,
    pub origin_xy: [f64; 2],
    pub extent_xy: [f64; 2],
    pub runs: Vec<u32>,
}

/// What a segmentation model revision can produce. A revision may expose more than one task.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SegmentationTaskKind {
    InteractiveBinaryInstance,
    AutomaticInstance,
    SemanticSegmentation,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SegmentationPromptCapability {
    PositivePoints,
    NegativePoints,
    Boxes,
    DenseMask,
    PriorLogits,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SegmentationDimensionality {
    TwoD,
    NativeThreeD,
    OrderedSequence,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ModelTrainingScope {
    MaskDecoder,
    SemanticHead,
    InstanceDecoder,
    Adapter,
    FullModel,
}

/// Meaning of annotation classes embedded in a trained model bundle.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ModelClassRole {
    /// The model emits one output class per schema entry.
    ModelOutput,
    /// A class-agnostic model used the class only for sampling and reported metrics.
    SamplingMetadata,
    /// A separate classification head predicts the class after instance segmentation.
    ClassifierTarget,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnnotationClassDefinition {
    /// Stable within a schema lineage. Zero is reserved for background.
    pub class_id: u32,
    /// User supplied display name. This is stored with annotation and model revisions.
    pub name: String,
    pub color_rgba: [u8; 4],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_class_id: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ontology_term: Option<String>,
    #[serde(default)]
    pub disabled: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnnotationClassSchema {
    pub schema_id: String,
    pub revision_id: String,
    pub name: String,
    pub classes: Vec<AnnotationClassDefinition>,
}

impl AnnotationClassSchema {
    /// Validate identities and user-facing names before a schema reaches storage or a model job.
    pub fn validate(&self) -> Result<(), String> {
        if self.schema_id.trim().is_empty()
            || self.revision_id.trim().is_empty()
            || self.name.trim().is_empty()
        {
            return Err("annotation class schema identity and name are required".into());
        }
        let mut ids = std::collections::HashSet::new();
        let mut names = std::collections::HashSet::new();
        for class in &self.classes {
            let name = class.name.trim();
            if class.class_id == 0 || name.is_empty() {
                return Err("annotation classes need a nonzero ID and user-supplied name".into());
            }
            if !ids.insert(class.class_id) || !names.insert(name.to_lowercase()) {
                return Err("annotation class IDs and names must be unique".into());
            }
        }
        if self.classes.iter().any(|class| {
            class
                .parent_class_id
                .is_some_and(|parent| parent == class.class_id || !ids.contains(&parent))
        }) {
            return Err("annotation class parent refers to an unknown or identical class".into());
        }
        Ok(())
    }
}

/// Browser-safe catalog entry. Paths and executable arguments remain server-side.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SegmentationModelRevision {
    pub model_id: String,
    pub revision_id: String,
    pub display_name: String,
    pub family: String,
    pub runtime_id: String,
    pub tasks: Vec<SegmentationTaskKind>,
    pub prompts: Vec<SegmentationPromptCapability>,
    pub dimensionality: Vec<SegmentationDimensionality>,
    /// Orthogonal planes accepted for interactive crops and prompts.
    #[serde(default = "all_orthogonal_planes")]
    pub interactive_planes: Vec<OrthogonalPlane>,
    pub training_scopes: Vec<ModelTrainingScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_schema: Option<AnnotationClassSchema>,
    #[serde(default)]
    pub pretrained: bool,
    #[serde(default)]
    pub archived: bool,
    /// Mutable deployment names currently resolving to this immutable revision.
    #[serde(default)]
    pub deployment_aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evaluation: Option<ModelEvaluationSummary>,
}

fn all_orthogonal_planes() -> Vec<OrthogonalPlane> {
    vec![
        OrthogonalPlane::Xy,
        OrthogonalPlane::Xz,
        OrthogonalPlane::Yz,
    ]
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelEvaluationClass {
    pub class_id: u32,
    pub object_count: u64,
    pub mean_dice: f64,
    pub mean_iou: f64,
    pub boundary_f_score: f64,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelEvaluationSummary {
    pub snapshot_id: String,
    pub split: String,
    pub candidate: Vec<ModelEvaluationClass>,
    pub parent: Vec<ModelEvaluationClass>,
    pub median_latency_micros: u64,
    pub parent_median_latency_micros: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qualitative_preview: Option<ModelQualitativePreview>,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelQualitativePreview {
    pub sample_id: String,
    pub target_url: String,
    pub parent_url: String,
    pub candidate_url: String,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelArchiveRequest {
    pub archived: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelAliasRequest {
    pub alias: String,
    pub revision_id: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AnnotationDataSplit {
    Train,
    Validation,
    Test,
}

/// Select one already accepted, corrected object for an immutable training snapshot.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnnotationSnapshotSelection {
    pub work_area_id: String,
    pub result_name: String,
    pub label_id: u64,
    pub split: AnnotationDataSplit,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnnotationSnapshotCreate {
    pub name: String,
    pub label_schema: AnnotationClassSchema,
    pub selections: Vec<AnnotationSnapshotSelection>,
    pub split_seed: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection_query: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnnotationSnapshotSample {
    pub sample_id: String,
    pub work_area_id: String,
    pub result_name: String,
    pub result_revision_id: String,
    pub object_id: u64,
    pub class_id: u32,
    /// Exact user-facing type name from `AnnotationSnapshot::label_schema` at snapshot creation.
    /// Consumers must reject a mismatch instead of treating the numeric ID as sufficient.
    pub class_name: String,
    pub final_mask_sha256: String,
    /// Digest of the exact RGB crop produced by the frozen image recipe. Absent only in legacy
    /// snapshots; native training recomputes and verifies it before using the sample.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_rgb_sha256: Option<String>,
    /// Exact accepted mask used as the native training target. Its canonical digest must equal
    /// `final_mask_sha256`; this is the corrected mask, not the original model proposal. Absent
    /// only in legacy schema-v1 snapshots, which native training rejects.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_mask: Option<SamRleMask>,
    /// Prompts that produced the proposal before the saved user corrections were applied. Absent
    /// only in legacy schema-v1 snapshots.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompts: Option<SamPromptSet>,
    pub split: AnnotationDataSplit,
    pub bounds_xyz: [u64; 6],
    pub timepoint: u32,
    pub image_recipe: SamWorkAreaImageRecipe,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_revision_id: Option<String>,
    pub prompt_revision: u64,
    pub correction_revision: u64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnnotationSnapshot {
    pub schema_version: u32,
    pub snapshot_id: String,
    pub name: String,
    pub dataset: String,
    pub dataset_revision_id: String,
    /// Complete user-named annotation type schema frozen for training and copied to child models.
    pub label_schema: AnnotationClassSchema,
    pub samples: Vec<AnnotationSnapshotSample>,
    pub split_seed: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection_query: Option<String>,
    pub created_by: String,
    pub created_at_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnnotationSnapshotSummary {
    pub snapshot_id: String,
    pub name: String,
    pub dataset: String,
    pub schema_revision_id: String,
    pub sample_count: u64,
    pub annotation_type_names: Vec<String>,
    pub created_at_ms: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SamMaskMode {
    Add,
    Subtract,
    Erase,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SamMaskShape {
    #[default]
    Brush,
    Polygon,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamPointPrompt {
    pub xy: [f64; 2],
    pub positive: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamBoxPrompt {
    pub min_xy: [f64; 2],
    pub max_xy: [f64; 2],
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamMaskStroke {
    pub mode: SamMaskMode,
    #[serde(default)]
    pub shape: SamMaskShape,
    pub radius_level_zero: f64,
    pub points: Vec<[f64; 2]>,
}

pub const SAM_MASK_TILE_SIDE: u32 = 256;
pub const SAM_MASK_PATCH_CONTENT_TYPE: &str = "application/vnd.rozt.sam-mask-patch.v1";
const SAM_MASK_PATCH_MAGIC: &[u8; 4] = b"RSM1";
const MAX_SAM_MASK_PATCH_TILES: usize = 256;
pub const MAX_SAM_MASK_PATCH_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamMaskSessionCreate {
    pub z: u32,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamMaskSessionState {
    pub id: String,
    pub revision: u64,
    pub z: u32,
    pub tile_size: u32,
    pub tile_count: u32,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamMaskSessionRef {
    pub id: String,
    pub revision: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamMaskTileDescriptor {
    pub tile_x: u32,
    pub tile_y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamMaskPatchHeader {
    pub expected_revision: u64,
    pub z: u32,
    pub tile_size: u32,
    pub tiles: Vec<SamMaskTileDescriptor>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SamMaskTilePlanes {
    pub foreground: Vec<u8>,
    pub background: Vec<u8>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SamMaskPatch {
    pub header: SamMaskPatchHeader,
    pub planes: Vec<SamMaskTilePlanes>,
}

pub fn encode_sam_mask_patch(patch: &SamMaskPatch) -> Result<Vec<u8>, String> {
    validate_sam_mask_patch(patch)?;
    let header = serde_json::to_vec(&patch.header).map_err(|error| error.to_string())?;
    let header_len =
        u32::try_from(header.len()).map_err(|_| "SAM mask patch header is too large")?;
    let payload_len = patch
        .planes
        .iter()
        .try_fold(0usize, |total, planes| {
            total
                .checked_add(planes.foreground.len())?
                .checked_add(planes.background.len())
        })
        .ok_or("SAM mask patch length overflows")?;
    let capacity = 8usize
        .checked_add(header.len())
        .and_then(|size| size.checked_add(payload_len))
        .ok_or("SAM mask patch length overflows")?;
    if capacity > MAX_SAM_MASK_PATCH_BYTES {
        return Err("SAM mask patch exceeds the service limit".into());
    }
    let mut encoded = Vec::with_capacity(capacity);
    encoded.extend_from_slice(SAM_MASK_PATCH_MAGIC);
    encoded.extend_from_slice(&header_len.to_le_bytes());
    encoded.extend_from_slice(&header);
    for planes in &patch.planes {
        encoded.extend_from_slice(&planes.foreground);
        encoded.extend_from_slice(&planes.background);
    }
    Ok(encoded)
}

pub fn decode_sam_mask_patch(encoded: &[u8]) -> Result<SamMaskPatch, String> {
    if encoded.len() < 8 || &encoded[..4] != SAM_MASK_PATCH_MAGIC {
        return Err("SAM mask patch has the wrong magic".into());
    }
    if encoded.len() > MAX_SAM_MASK_PATCH_BYTES {
        return Err("SAM mask patch exceeds the service limit".into());
    }
    let header_len = u32::from_le_bytes(encoded[4..8].try_into().unwrap()) as usize;
    let payload_start = 8usize
        .checked_add(header_len)
        .filter(|offset| *offset <= encoded.len())
        .ok_or("SAM mask patch header is truncated")?;
    let header: SamMaskPatchHeader = serde_json::from_slice(&encoded[8..payload_start])
        .map_err(|error| format!("invalid SAM mask patch header: {error}"))?;
    let mut offset = payload_start;
    let mut planes = Vec::with_capacity(header.tiles.len());
    for tile in &header.tiles {
        let bytes = sam_mask_plane_bytes(tile)?;
        let end = offset
            .checked_add(bytes.saturating_mul(2))
            .filter(|end| *end <= encoded.len())
            .ok_or("SAM mask tile planes are truncated")?;
        planes.push(SamMaskTilePlanes {
            foreground: encoded[offset..offset + bytes].to_vec(),
            background: encoded[offset + bytes..end].to_vec(),
        });
        offset = end;
    }
    if offset != encoded.len() {
        return Err("SAM mask patch has trailing bytes".into());
    }
    let patch = SamMaskPatch { header, planes };
    validate_sam_mask_patch(&patch)?;
    Ok(patch)
}

fn validate_sam_mask_patch(patch: &SamMaskPatch) -> Result<(), String> {
    if patch.header.tile_size != SAM_MASK_TILE_SIDE {
        return Err(format!("SAM mask tile size must be {SAM_MASK_TILE_SIDE}"));
    }
    if patch.header.tiles.is_empty()
        || patch.header.tiles.len() > MAX_SAM_MASK_PATCH_TILES
        || patch.header.tiles.len() != patch.planes.len()
    {
        return Err("SAM mask patch has an invalid tile count".into());
    }
    let mut coordinates = std::collections::HashSet::new();
    for (tile, planes) in patch.header.tiles.iter().zip(&patch.planes) {
        if tile.width == 0
            || tile.height == 0
            || tile.width > SAM_MASK_TILE_SIDE
            || tile.height > SAM_MASK_TILE_SIDE
            || !coordinates.insert((tile.tile_x, tile.tile_y))
        {
            return Err("SAM mask patch has an invalid or duplicate tile".into());
        }
        let bytes = sam_mask_plane_bytes(tile)?;
        if planes.foreground.len() != bytes || planes.background.len() != bytes {
            return Err("SAM mask tile plane has the wrong length".into());
        }
        if planes
            .foreground
            .iter()
            .zip(&planes.background)
            .any(|(foreground, background)| foreground & background != 0)
        {
            return Err("SAM mask foreground and background overlap".into());
        }
        let used = (u64::from(tile.width) * u64::from(tile.height)) as usize;
        let padding = bytes.saturating_mul(8).saturating_sub(used);
        if padding > 0 {
            let valid = 0xff_u8 >> padding;
            if planes
                .foreground
                .last()
                .is_some_and(|byte| byte & !valid != 0)
                || planes
                    .background
                    .last()
                    .is_some_and(|byte| byte & !valid != 0)
            {
                return Err("SAM mask tile has nonzero padding bits".into());
            }
        }
    }
    Ok(())
}

fn sam_mask_plane_bytes(tile: &SamMaskTileDescriptor) -> Result<usize, String> {
    u64::from(tile.width)
        .checked_mul(u64::from(tile.height))
        .and_then(|bits| bits.checked_add(7))
        .map(|bits| bits / 8)
        .and_then(|bytes| usize::try_from(bytes).ok())
        .ok_or_else(|| "SAM mask tile dimensions overflow".into())
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamPromptSet {
    pub revision: u64,
    pub z: u32,
    pub points: Vec<SamPointPrompt>,
    pub boxes: Vec<SamBoxPrompt>,
    pub mask_strokes: Vec<SamMaskStroke>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mask_session: Option<SamMaskSessionRef>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamWorkAreaChannel {
    pub layer_id: u64,
    pub source_index: usize,
    pub enabled: bool,
    pub color_srgb: [u8; 3],
    pub window: [f64; 2],
    pub opacity: f32,
    #[serde(default)]
    pub inverted: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamWorkAreaImageRecipe {
    pub revision: u64,
    pub channels: Vec<SamWorkAreaChannel>,
}
