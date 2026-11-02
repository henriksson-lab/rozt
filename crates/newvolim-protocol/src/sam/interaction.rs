use crate::{
    coordinates::plane::OrthogonalPlane,
    sam::contracts::{
        AnnotationClassDefinition, AnnotationClassSchema, SamMaskSessionState, SamMaskStroke,
        SamPromptSet, SamRleMask, SamWorkAreaImageRecipe,
    },
};
use serde::{Deserialize, Serialize};

const fn default_sam_object_id() -> u32 {
    1
}

const fn default_sam_label_id() -> u64 {
    1
}

const SAM_PREVIEW_BINARY_MAGIC: &[u8; 8] = b"RZTSAM01";
const MAX_SAM_PREVIEW_CANDIDATES: usize = 16;
const MAX_SAM_PREVIEW_PIXELS: usize = 4096 * 4096;
const MAX_SAM_PREVIEW_JSON_BYTES: usize = 1024 * 1024;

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
