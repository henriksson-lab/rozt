//! Versioned binary contracts for high-frequency render traffic.
//!
//! The envelope and headers are encoded field-by-field. They therefore do not depend on Rust
//! layout, target alignment, Serde field names, or native/WASM pointer width.

use std::marker::PhantomData;

use serde::de::{SeqAccess, Visitor};

use crate::coordinates::placement::ImageInstanceOverlays;
use crate::objects::gating::{GateClause, GateDefinition};
use crate::objects::query::{ObjectOverlayRequest, SelectedLabel3dRequest};
use crate::render::movie::SceneSnapshot;
use crate::render::stream::VolumeRenderIntent;
use crate::sources::authority::LayerSourceAuthority;
#[cfg(test)]
use crate::sources::authority::SourceIdentity;
#[cfg(test)]
use crate::sources::version::{DatasetVersion, PinnedDatasetVersion};

const MAGIC: [u8; 4] = *b"ROZT";
/// Version 5 replaces one render-camera reserved byte with explicit interactive WebP quality.
/// Bumping the envelope prevents a v4 peer from silently interpreting new semantics.
pub const RENDER_WIRE_VERSION: u16 = 5;
const KIND_VOLUME_FRAME: u8 = 1;
const KIND_SET_VOLUME_SCENE: u8 = 2;
const KIND_RENDER_VOLUME: u8 = 3;
const KIND_LABEL_TILE: u8 = 4;
const KIND_RETIRE_VOLUME_SCENE: u8 = 5;
const ENVELOPE_BYTES: usize = 16;
pub const VOLUME_HEADER_BYTES: usize = 196;
const SET_SCENE_HEADER_BYTES: usize = 8;
const RENDER_VOLUME_HEADER_BYTES: usize = 72;
const LABEL_TILE_HEADER_BYTES: usize = 24;
pub const MAX_RENDER_WIRE_PAYLOAD: usize = 128 * 1024 * 1024;
/// Shared hard limit for a decoded volume-frame backing store. Both producers and consumers use
/// this value so an envelope cannot be accepted by the browser after the server would reject the
/// same extent.
pub const MAX_VOLUME_FRAME_PIXELS: u64 = 16 * 1024 * 1024;
pub const VOLUME_SCENE_VERSION: u16 = 1;
pub const MAX_VOLUME_SCENE_SOURCES: usize = crate::MAX_IMAGE_INSTANCES;
pub const MAX_VOLUME_SCENE_OVERLAYS: usize = 256;
pub const MAX_VOLUME_SCENE_INSTANCES: usize = crate::MAX_IMAGE_INSTANCES;
pub const MAX_VOLUME_SCENE_SELECTIONS: usize = 100_000;
pub const MAX_VOLUME_SCENE_GATE_CLAUSES: usize = 64;
pub const MAX_VOLUME_SCENE_GATE_VERTICES: usize = 4_096;
const MAX_GATE_EXCLUDED_CATEGORIES: usize = 32_768;

pub(crate) fn deserialize_scene_sources<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    deserialize_bounded_vec::<D, T, MAX_VOLUME_SCENE_SOURCES>(deserializer, "scene sources")
}

pub(crate) fn deserialize_scene_overlays<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    deserialize_bounded_vec::<D, T, MAX_VOLUME_SCENE_OVERLAYS>(deserializer, "scene overlays")
}

/// Channel states of a saved scene: every channel of every layer (an image instance may carry
/// several), so the bound scales with `MAX_IMAGE_INSTANCES`.
pub const MAX_SCENE_CHANNEL_STATES: usize = 16 * crate::MAX_IMAGE_INSTANCES;
/// Layer states of a saved scene: every image instance plus label and other layers.
pub const MAX_SCENE_LAYER_STATES: usize = 4 * crate::MAX_IMAGE_INSTANCES;

pub(crate) fn deserialize_scene_channels<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    deserialize_bounded_vec::<D, T, MAX_SCENE_CHANNEL_STATES>(deserializer, "scene channels")
}

pub(crate) fn deserialize_scene_layers<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    deserialize_bounded_vec::<D, T, MAX_SCENE_LAYER_STATES>(deserializer, "scene layers")
}

pub(crate) fn deserialize_scene_instances<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    deserialize_bounded_vec::<D, T, MAX_VOLUME_SCENE_INSTANCES>(deserializer, "scene instances")
}

pub(crate) fn deserialize_scene_selections<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    deserialize_bounded_vec::<D, T, MAX_VOLUME_SCENE_SELECTIONS>(deserializer, "scene selections")
}

pub(crate) fn deserialize_optional_scene_selections<'de, D, T>(
    deserializer: D,
) -> Result<Option<Vec<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    struct OptionalBoundedVisitor<T>(PhantomData<T>);

    impl<'de, T> Visitor<'de> for OptionalBoundedVisitor<T>
    where
        T: serde::Deserialize<'de>,
    {
        type Value = Option<Vec<T>>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(formatter, "an optional bounded scene selection")
        }

        fn visit_none<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_some<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            deserialize_scene_selections(deserializer).map(Some)
        }
    }

    deserializer.deserialize_option(OptionalBoundedVisitor(PhantomData))
}

pub(crate) fn deserialize_gate_clauses<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    deserialize_bounded_vec::<D, T, MAX_VOLUME_SCENE_GATE_CLAUSES>(deserializer, "gate clauses")
}

pub(crate) fn deserialize_gate_vertices<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    deserialize_bounded_vec::<D, T, MAX_VOLUME_SCENE_GATE_VERTICES>(deserializer, "gate vertices")
}

fn deserialize_bounded_vec<'de, D, T, const LIMIT: usize>(
    deserializer: D,
    name: &'static str,
) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    struct BoundedVisitor<T, const LIMIT: usize> {
        name: &'static str,
        item: PhantomData<T>,
    }

    impl<'de, T, const LIMIT: usize> Visitor<'de> for BoundedVisitor<T, LIMIT>
    where
        T: serde::Deserialize<'de>,
    {
        type Value = Vec<T>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(formatter, "at most {LIMIT} {}", self.name)
        }

        fn visit_seq<A>(self, mut sequence: A) -> Result<Self::Value, A::Error>
        where
            A: SeqAccess<'de>,
        {
            let mut values = Vec::with_capacity(sequence.size_hint().unwrap_or(0).min(LIMIT));
            while let Some(value) = sequence.next_element()? {
                if values.len() == LIMIT {
                    return Err(serde::de::Error::custom(format!(
                        "{} exceeds limit {LIMIT}",
                        self.name
                    )));
                }
                values.push(value);
            }
            Ok(values)
        }
    }

    deserializer.deserialize_seq(BoundedVisitor::<T, LIMIT> {
        name,
        item: PhantomData,
    })
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum FrameCodec {
    Png = 1,
    LosslessWebp = 2,
    /// Lossy WebP is permitted only for supersedable interactive frames. Settled scientific
    /// views continue to use the lossless codec.
    LossyWebp = 3,
}

impl FrameCodec {
    pub const fn mime_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::LosslessWebp | Self::LossyWebp => "image/webp",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum FrameProgress {
    Preview = 1,
    Refining = 2,
    Final = 3,
}

impl FrameProgress {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Preview => "preview",
            Self::Refining => "refining",
            Self::Final => "final",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum FrameRenderer {
    PalaceVulkan = 1,
    Portable = 2,
    VulkanFallback = 3,
}

impl FrameRenderer {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PalaceVulkan => "palace-vulkan",
            Self::Portable => "portable",
            Self::VulkanFallback => "vulkan-fallback",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FrameTimings {
    pub render_ms: f32,
    pub session_ms: f32,
    /// Clone/bind the captured scene and prepare object/label display geometry.
    pub scene_prepare_ms: f32,
    /// Expand/project vector annotations and prepare their GPU packet.
    pub annotation_projection_ms: f32,
    pub queue_ms: f32,
    pub gpu_ms: f32,
    pub resolve_ms: f32,
    pub source_ms: f32,
    pub frame_graph_ms: f32,
    pub overlay_prepare_ms: f32,
    /// Lagged by one graph-bearing frame to avoid introducing a timestamp-query wait.
    pub annotation_project_bin_gpu_ms: f32,
    pub annotation_raster_gpu_ms: f32,
    pub annotation_resolve_gpu_ms: f32,
    pub route_ms: f32,
    pub overlay_ms: f32,
    pub encode_ms: f32,
    pub refinement_ms: f32,
    pub refinement_gpu_ms: f32,
    pub refinement_queue_ms: f32,
    pub package_ms: f32,
    pub portable_pack_ms: f32,
    pub portable_prepare_ms: f32,
    pub portable_submit_wait_ms: f32,
    pub portable_decode_ms: f32,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FrameCacheTelemetry {
    pub chunk_hits: u64,
    pub chunk_misses: u64,
    pub page_hits: u64,
    pub page_misses: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BinaryVolumeFrame {
    pub request_id: u64,
    pub view_generation: u64,
    pub scene_revision: u64,
    pub width: u32,
    pub height: u32,
    pub codec: FrameCodec,
    pub progress: FrameProgress,
    pub renderer: FrameRenderer,
    pub timings: FrameTimings,
    pub cache: FrameCacheTelemetry,
    pub portable_passes: u32,
    pub refinement_passes: u16,
    pub objects_shown: Option<u64>,
    pub objects_total: Option<u64>,
    pub color: Vec<u8>,
    pub depth: Option<Vec<u8>>,
}

impl BinaryVolumeFrame {
    pub fn encode(&self) -> Result<Vec<u8>, String> {
        if self.width == 0 || self.height == 0 {
            return Err("binary frame dimensions must be nonzero".into());
        }
        let pixels = u64::from(self.width)
            .checked_mul(u64::from(self.height))
            .ok_or("binary frame pixel count overflow")?;
        if pixels > MAX_VOLUME_FRAME_PIXELS {
            return Err(format!(
                "binary frame is {pixels} pixels; limit is {MAX_VOLUME_FRAME_PIXELS}"
            ));
        }
        validate_codec_dimensions(self.codec, &self.color, self.width, self.height)?;
        let depth_len = self.depth.as_ref().map_or(0, Vec::len);
        let payload_len = self
            .color
            .len()
            .checked_add(depth_len)
            .ok_or("binary frame payload length overflow")?;
        if payload_len > MAX_RENDER_WIRE_PAYLOAD {
            return Err(format!(
                "binary frame payload is {payload_len} bytes; limit is {MAX_RENDER_WIRE_PAYLOAD}"
            ));
        }
        let color_len = u32::try_from(self.color.len())
            .map_err(|_| "binary color frame exceeds u32 length".to_owned())?;
        let depth_len = u32::try_from(depth_len)
            .map_err(|_| "binary depth frame exceeds u32 length".to_owned())?;
        let payload_len = u32::try_from(payload_len)
            .map_err(|_| "binary frame payload exceeds u32 length".to_owned())?;
        let mut bytes =
            Vec::with_capacity(ENVELOPE_BYTES + VOLUME_HEADER_BYTES + payload_len as usize);
        bytes.extend_from_slice(&MAGIC);
        put_u16(&mut bytes, RENDER_WIRE_VERSION);
        bytes.push(KIND_VOLUME_FRAME);
        bytes.push(u8::from(self.depth.is_some()));
        put_u32(&mut bytes, VOLUME_HEADER_BYTES as u32);
        put_u32(&mut bytes, payload_len);

        put_u64(&mut bytes, self.request_id);
        put_u64(&mut bytes, self.view_generation);
        put_u64(&mut bytes, self.scene_revision);
        put_u32(&mut bytes, self.width);
        put_u32(&mut bytes, self.height);
        bytes.push(self.codec as u8);
        bytes.push(self.progress as u8);
        bytes.push(self.renderer as u8);
        bytes.push(0);
        put_u32(&mut bytes, color_len);
        put_u32(&mut bytes, depth_len);
        for value in timing_values(self.timings) {
            put_f32(&mut bytes, value);
        }
        put_u64(&mut bytes, self.cache.chunk_hits);
        put_u64(&mut bytes, self.cache.chunk_misses);
        put_u64(&mut bytes, self.cache.page_hits);
        put_u64(&mut bytes, self.cache.page_misses);
        put_u32(&mut bytes, self.portable_passes);
        put_u16(&mut bytes, self.refinement_passes);
        put_u16(&mut bytes, 0);
        put_u64(&mut bytes, self.objects_shown.unwrap_or(u64::MAX));
        put_u64(&mut bytes, self.objects_total.unwrap_or(u64::MAX));
        debug_assert_eq!(bytes.len(), ENVELOPE_BYTES + VOLUME_HEADER_BYTES);
        bytes.extend_from_slice(&self.color);
        if let Some(depth) = &self.depth {
            bytes.extend_from_slice(depth);
        }
        Ok(bytes)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < ENVELOPE_BYTES {
            return Err("binary render message is shorter than its envelope".into());
        }
        if bytes[..4] != MAGIC {
            return Err("binary render message has invalid magic".into());
        }
        let mut envelope = Cursor::new(&bytes[4..ENVELOPE_BYTES]);
        let version = envelope.u16()?;
        if version != RENDER_WIRE_VERSION {
            return Err(format!(
                "unsupported binary render protocol version {version}; expected {RENDER_WIRE_VERSION}"
            ));
        }
        let kind = envelope.u8()?;
        if kind != KIND_VOLUME_FRAME {
            return Err(format!("unsupported binary render message kind {kind}"));
        }
        let flags = envelope.u8()?;
        if flags & !1 != 0 {
            return Err(format!(
                "binary volume frame has unknown flag bits {flags:#04x}"
            ));
        }
        let header_len = envelope.u32()? as usize;
        let payload_len = envelope.u32()? as usize;
        if header_len != VOLUME_HEADER_BYTES {
            return Err(format!(
                "binary volume header is {header_len} bytes; expected {VOLUME_HEADER_BYTES}"
            ));
        }
        if payload_len > MAX_RENDER_WIRE_PAYLOAD {
            return Err(format!(
                "binary render payload is {payload_len} bytes; limit is {MAX_RENDER_WIRE_PAYLOAD}"
            ));
        }
        let expected = ENVELOPE_BYTES
            .checked_add(header_len)
            .and_then(|value| value.checked_add(payload_len))
            .ok_or("binary render message length overflow")?;
        if bytes.len() != expected {
            return Err(format!(
                "binary render message has {} bytes; envelope declares {expected}",
                bytes.len()
            ));
        }
        let mut header = Cursor::new(&bytes[ENVELOPE_BYTES..ENVELOPE_BYTES + header_len]);
        let request_id = header.u64()?;
        let view_generation = header.u64()?;
        let scene_revision = header.u64()?;
        let width = header.u32()?;
        let height = header.u32()?;
        if width == 0 || height == 0 {
            return Err("binary frame dimensions must be nonzero".into());
        }
        let pixels = u64::from(width)
            .checked_mul(u64::from(height))
            .ok_or("binary frame pixel count overflow")?;
        if pixels > MAX_VOLUME_FRAME_PIXELS {
            return Err(format!(
                "binary frame is {pixels} pixels; limit is {MAX_VOLUME_FRAME_PIXELS}"
            ));
        }
        let codec = match header.u8()? {
            1 => FrameCodec::Png,
            2 => FrameCodec::LosslessWebp,
            3 => FrameCodec::LossyWebp,
            value => return Err(format!("unsupported binary frame codec {value}")),
        };
        let progress = match header.u8()? {
            1 => FrameProgress::Preview,
            2 => FrameProgress::Refining,
            3 => FrameProgress::Final,
            value => return Err(format!("unsupported binary frame progress {value}")),
        };
        let renderer = match header.u8()? {
            1 => FrameRenderer::PalaceVulkan,
            2 => FrameRenderer::Portable,
            3 => FrameRenderer::VulkanFallback,
            value => return Err(format!("unsupported binary frame renderer {value}")),
        };
        if header.u8()? != 0 {
            return Err("binary volume frame has nonzero reserved header byte".into());
        }
        let color_len = header.u32()? as usize;
        let depth_len = header.u32()? as usize;
        if color_len.checked_add(depth_len) != Some(payload_len) {
            return Err("binary frame attachment lengths do not match payload length".into());
        }
        if (flags & 1 != 0) != (depth_len != 0) {
            return Err("binary frame depth flag disagrees with attachment length".into());
        }
        let timings = FrameTimings {
            render_ms: header.f32()?,
            session_ms: header.f32()?,
            scene_prepare_ms: header.f32()?,
            annotation_projection_ms: header.f32()?,
            queue_ms: header.f32()?,
            gpu_ms: header.f32()?,
            resolve_ms: header.f32()?,
            source_ms: header.f32()?,
            frame_graph_ms: header.f32()?,
            overlay_prepare_ms: header.f32()?,
            annotation_project_bin_gpu_ms: header.f32()?,
            annotation_raster_gpu_ms: header.f32()?,
            annotation_resolve_gpu_ms: header.f32()?,
            route_ms: header.f32()?,
            overlay_ms: header.f32()?,
            encode_ms: header.f32()?,
            refinement_ms: header.f32()?,
            refinement_gpu_ms: header.f32()?,
            refinement_queue_ms: header.f32()?,
            package_ms: header.f32()?,
            portable_pack_ms: header.f32()?,
            portable_prepare_ms: header.f32()?,
            portable_submit_wait_ms: header.f32()?,
            portable_decode_ms: header.f32()?,
        };
        let cache = FrameCacheTelemetry {
            chunk_hits: header.u64()?,
            chunk_misses: header.u64()?,
            page_hits: header.u64()?,
            page_misses: header.u64()?,
        };
        let portable_passes = header.u32()?;
        let refinement_passes = header.u16()?;
        if header.u16()? != 0 {
            return Err("binary volume frame has nonzero reserved trailer bytes".into());
        }
        let objects_shown = optional_u64(header.u64()?);
        let objects_total = optional_u64(header.u64()?);
        if !header.remaining().is_empty() {
            return Err("binary volume header decoder did not consume the complete header".into());
        }
        let payload = &bytes[ENVELOPE_BYTES + header_len..];
        let color = payload[..color_len].to_vec();
        validate_codec_dimensions(codec, &color, width, height)?;
        Ok(Self {
            request_id,
            view_generation,
            scene_revision,
            width,
            height,
            codec,
            progress,
            renderer,
            timings,
            cache,
            portable_passes,
            refinement_passes,
            objects_shown,
            objects_total,
            color,
            depth: (depth_len != 0).then(|| payload[color_len..].to_vec()),
        })
    }
}

fn validate_codec_dimensions(
    codec: FrameCodec,
    bytes: &[u8],
    expected_width: u32,
    expected_height: u32,
) -> Result<(), String> {
    let actual = match codec {
        FrameCodec::Png => png_dimensions(bytes)?,
        FrameCodec::LosslessWebp | FrameCodec::LossyWebp => webp_dimensions(bytes)?,
    };
    if actual != (expected_width, expected_height) {
        return Err(format!(
            "encoded frame is {}×{} but its envelope declares {expected_width}×{expected_height}",
            actual.0, actual.1
        ));
    }
    Ok(())
}

fn png_dimensions(bytes: &[u8]) -> Result<(u32, u32), String> {
    if bytes.len() < 24
        || bytes[..8] != [137, 80, 78, 71, 13, 10, 26, 10]
        || bytes[8..12] != 13_u32.to_be_bytes()
        || bytes[12..16] != *b"IHDR"
    {
        return Err("binary frame does not contain a PNG IHDR".into());
    }
    let width = u32::from_be_bytes(bytes[16..20].try_into().expect("checked PNG width"));
    let height = u32::from_be_bytes(bytes[20..24].try_into().expect("checked PNG height"));
    Ok((width, height))
}

fn webp_dimensions(bytes: &[u8]) -> Result<(u32, u32), String> {
    if bytes.len() < 20 || bytes[..4] != *b"RIFF" || bytes[8..12] != *b"WEBP" {
        return Err("binary frame does not contain a WebP RIFF envelope".into());
    }
    let declared = usize::try_from(u32::from_le_bytes(
        bytes[4..8].try_into().expect("checked WebP length"),
    ))
    .map_err(|_| "WebP length does not fit this platform")?
    .checked_add(8)
    .ok_or("WebP length overflow")?;
    if declared != bytes.len() {
        return Err("WebP RIFF length disagrees with attachment length".into());
    }
    let mut offset = 12_usize;
    while offset.checked_add(8).is_some_and(|end| end <= bytes.len()) {
        let kind = &bytes[offset..offset + 4];
        let length = usize::try_from(u32::from_le_bytes(
            bytes[offset + 4..offset + 8]
                .try_into()
                .expect("checked WebP chunk length"),
        ))
        .map_err(|_| "WebP chunk length does not fit this platform")?;
        let data_start = offset + 8;
        let data_end = data_start
            .checked_add(length)
            .ok_or("WebP chunk length overflow")?;
        if data_end > bytes.len() {
            return Err("WebP chunk exceeds its RIFF envelope".into());
        }
        let data = &bytes[data_start..data_end];
        if kind == b"VP8X" && data.len() >= 10 {
            let width = 1 + u32::from_le_bytes([data[4], data[5], data[6], 0]);
            let height = 1 + u32::from_le_bytes([data[7], data[8], data[9], 0]);
            return Ok((width, height));
        }
        if kind == b"VP8L" && data.len() >= 5 && data[0] == 0x2f {
            let packed = u32::from_le_bytes(data[1..5].try_into().expect("checked VP8L size"));
            return Ok((1 + (packed & 0x3fff), 1 + ((packed >> 14) & 0x3fff)));
        }
        if kind == b"VP8 " && data.len() >= 10 && data[3..6] == [0x9d, 0x01, 0x2a] {
            let width = u16::from_le_bytes([data[6], data[7]]) & 0x3fff;
            let height = u16::from_le_bytes([data[8], data[9]]) & 0x3fff;
            return Ok((u32::from(width), u32::from(height)));
        }
        offset = data_end
            .checked_add(length & 1)
            .ok_or("WebP chunk padding overflow")?;
    }
    Err("WebP frame has no supported dimension chunk".into())
}

/// Stable scene state installed once and referenced by high-frequency camera messages.
#[derive(Clone, Debug, serde::Deserialize, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VolumeScene {
    pub wire_version: u16,
    /// Ordered complete authority for every visible image layer in this installed scene.
    #[serde(deserialize_with = "deserialize_scene_sources")]
    pub sources: Vec<LayerSourceAuthority>,
    #[serde(default, deserialize_with = "deserialize_scene_overlays")]
    pub object_overlays: Vec<ObjectOverlayRequest>,
    #[serde(default, deserialize_with = "deserialize_scene_overlays")]
    pub selected_label_overlays: Vec<SelectedLabel3dRequest>,
    #[serde(default)]
    pub movie_scene: Option<SceneSnapshot>,
    #[serde(default, deserialize_with = "deserialize_scene_instances")]
    pub instance_overlays: Vec<ImageInstanceOverlays>,
    /// Revision of the view session's on-top vector overlay (`PUT .../display/top-overlay`); part of
    /// the scene identity so a changed overlay installs a new scene (and captures the new session).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub top_overlay_revision: u64,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

/// Most segments one on-top overlay may hold.
pub const MAX_TOP_OVERLAY_SEGMENTS: usize = 120_000;

/// World-space vector segments a view draws on top of its 3D frames: projected with each frame's
/// own camera together with the annotations and composited after the volume, never hidden by it
/// (e.g. the links of a fitting). Held per view session.
#[derive(Clone, Debug, Default, serde::Deserialize, PartialEq, serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TopOverlay {
    /// Chosen by the client; echoed back and carried by the volume scene.
    pub revision: u64,
    pub segments: Vec<TopOverlaySegment>,
    /// Frame width (pixels) the segment widths refer to, normally the 3D view's CSS width. Frames
    /// of another width (interactive previews, device-pixel frames) scale the widths, so lines
    /// keep their on-screen thickness. 0: widths are frame pixels.
    #[serde(default)]
    pub reference_width: u32,
}

#[derive(Clone, Copy, Debug, serde::Deserialize, PartialEq, serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TopOverlaySegment {
    /// Scene world coordinates (the frame image layer placements act in).
    pub a: [f64; 3],
    pub b: [f64; 3],
    /// sRGB colour and opacity.
    pub rgba: [u8; 4],
    /// Line width in pixels of a frame `reference_width` wide.
    pub width: f32,
    /// Radius of the dots drawn at both ends, in the same pixels (0: none).
    #[serde(default)]
    pub end_radius: f32,
}

impl TopOverlay {
    pub fn validate(&self) -> Result<(), String> {
        bounded("top overlay segments", self.segments.len(), MAX_TOP_OVERLAY_SEGMENTS)?;
        for segment in &self.segments {
            if segment.a.iter().chain(&segment.b).any(|v| !v.is_finite())
                || !segment.width.is_finite()
                || !(0.0..=64.0).contains(&segment.width)
                || !segment.end_radius.is_finite()
                || !(0.0..=64.0).contains(&segment.end_radius)
            {
                return Err("top overlay segments need finite points and widths of at most 64 pixels".into());
            }
        }
        Ok(())
    }
}

impl VolumeScene {
    /// Bound every attacker-controlled collection that can fan out into scene preparation. The
    /// WebSocket byte ceiling protects allocation before decode; these semantic ceilings protect
    /// small but pathologically nested MessagePack values after decode.
    pub fn validate_bounds(&self) -> Result<(), String> {
        bounded(
            "volume scene sources",
            self.sources.len(),
            MAX_VOLUME_SCENE_SOURCES,
        )?;
        bounded(
            "volume scene object overlays",
            self.object_overlays.len(),
            MAX_VOLUME_SCENE_OVERLAYS,
        )?;
        bounded(
            "volume scene label overlays",
            self.selected_label_overlays.len(),
            MAX_VOLUME_SCENE_OVERLAYS,
        )?;
        bounded(
            "volume scene image instances",
            self.instance_overlays.len(),
            MAX_VOLUME_SCENE_INSTANCES,
        )?;
        validate_object_overlays(&self.object_overlays)?;
        validate_label_overlays(&self.selected_label_overlays)?;
        for instance in &self.instance_overlays {
            bounded(
                "image instance object overlays",
                instance.objects.len(),
                MAX_VOLUME_SCENE_OVERLAYS,
            )?;
            bounded(
                "image instance label overlays",
                instance.labels.len(),
                MAX_VOLUME_SCENE_OVERLAYS,
            )?;
            validate_object_overlays(&instance.objects)?;
            validate_label_overlays(&instance.labels)?;
        }
        if let Some(movie) = &self.movie_scene {
            bounded(
                "movie channels",
                movie.channels.len(),
                MAX_VOLUME_SCENE_OVERLAYS,
            )?;
            bounded(
                "movie layers",
                movie.layers.len(),
                MAX_VOLUME_SCENE_OVERLAYS,
            )?;
            bounded(
                "movie label styles",
                movie.label_styles.len(),
                MAX_VOLUME_SCENE_OVERLAYS,
            )?;
            bounded(
                "movie object overlays",
                movie.object_overlays.len(),
                MAX_VOLUME_SCENE_OVERLAYS,
            )?;
            for label in &movie.label_styles {
                bounded(
                    "movie selected label ids",
                    label.selected_ids.len(),
                    MAX_VOLUME_SCENE_SELECTIONS,
                )?;
            }
            validate_object_overlays(&movie.object_overlays)?;
        }
        Ok(())
    }
}

fn bounded(name: &str, actual: usize, limit: usize) -> Result<(), String> {
    if actual <= limit {
        Ok(())
    } else {
        Err(format!("{name} has {actual} entries; limit is {limit}"))
    }
}

fn validate_label_overlays(overlays: &[SelectedLabel3dRequest]) -> Result<(), String> {
    for overlay in overlays {
        bounded(
            "selected label identities",
            overlay.selections.len(),
            MAX_VOLUME_SCENE_SELECTIONS,
        )?;
    }
    Ok(())
}

fn validate_object_overlays(overlays: &[ObjectOverlayRequest]) -> Result<(), String> {
    for overlay in overlays {
        if let Some(gate) = &overlay.gate {
            validate_gate(gate)?;
        }
        if let Some(trails) = &overlay.trails {
            if let Some(only) = &trails.only {
                bounded(
                    "selected trail ids",
                    only.len(),
                    MAX_VOLUME_SCENE_SELECTIONS,
                )?;
            }
        }
    }
    Ok(())
}

pub(crate) fn deserialize_gate_categories<'de, D>(deserializer: D) -> Result<Vec<u64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    deserialize_bounded_vec::<D, u64, MAX_GATE_EXCLUDED_CATEGORIES>(
        deserializer,
        "excluded gate categories",
    )
}

pub(crate) fn deserialize_included_categories<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where D: serde::Deserializer<'de> {
    deserialize_bounded_vec::<D, String, MAX_GATE_EXCLUDED_CATEGORIES>(deserializer, "included gate categories")
}

fn validate_gate(gate: &GateDefinition) -> Result<(), String> {
    bounded(
        "gate clauses",
        gate.all.len(),
        MAX_VOLUME_SCENE_GATE_CLAUSES,
    )?;
    for clause in &gate.all {
        if let GateClause::Polygon { polygon } = clause {
            bounded(
                "gate polygon vertices",
                polygon.vertices.len(),
                MAX_VOLUME_SCENE_GATE_VERTICES,
            )?;
        }
        if let GateClause::Categories { categories } = clause {
            bounded(
                "excluded gate categories",
                categories.excluded.len().max(categories.included.len()),
                MAX_GATE_EXCLUDED_CATEGORIES,
            )?;
        }
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq)]
pub struct BinarySetVolumeScene {
    pub scene_revision: u64,
    pub scene: VolumeScene,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BinaryRetireVolumeScene {
    pub scene_revision: u64,
}

impl BinaryRetireVolumeScene {
    pub fn encode(self) -> Result<Vec<u8>, String> {
        if self.scene_revision == 0 {
            return Err("volume scene revision zero is reserved".into());
        }
        encode_message(
            KIND_RETIRE_VOLUME_SCENE,
            0,
            &self.scene_revision.to_le_bytes(),
            &[],
        )
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        let (flags, header, payload) = decode_message(bytes, KIND_RETIRE_VOLUME_SCENE)?;
        if flags != 0 || header.len() != 8 || !payload.is_empty() {
            return Err("invalid retire-volume-scene envelope".into());
        }
        let scene_revision = u64::from_le_bytes(header.try_into().expect("header length checked"));
        if scene_revision == 0 {
            return Err("volume scene revision zero is reserved".into());
        }
        Ok(Self { scene_revision })
    }
}

impl BinarySetVolumeScene {
    pub fn encode(&self) -> Result<Vec<u8>, String> {
        if self.scene_revision == 0 {
            return Err("volume scene revision zero is reserved".into());
        }
        if self.scene.wire_version != VOLUME_SCENE_VERSION {
            return Err(format!(
                "unsupported volume scene version {}; expected {VOLUME_SCENE_VERSION}",
                self.scene.wire_version
            ));
        }
        self.scene.validate_bounds()?;
        // Named MessagePack is intentional. Scene DTOs are shared with the low-frequency JSON
        // APIs and use `skip_serializing_if` for optional fields; a positional codec would shift
        // subsequent values whenever one is omitted. Named maps retain a compact binary payload
        // while preserving defaults and schema evolution across native and WASM builds.
        let payload = rmp_serde::to_vec_named(&self.scene)
            .map_err(|error| format!("could not encode volume scene: {error}"))?;
        encode_message(
            KIND_SET_VOLUME_SCENE,
            0,
            &self.scene_revision.to_le_bytes(),
            &payload,
        )
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        let (flags, header, payload) = decode_message(bytes, KIND_SET_VOLUME_SCENE)?;
        if flags != 0 || header.len() != SET_SCENE_HEADER_BYTES {
            return Err("invalid set-volume-scene envelope".into());
        }
        let scene_revision = u64::from_le_bytes(header.try_into().expect("header length checked"));
        if scene_revision == 0 {
            return Err("volume scene revision zero is reserved".into());
        }
        let scene: VolumeScene = rmp_serde::from_slice(payload)
            .map_err(|error| format!("could not decode volume scene: {error}"))?;
        if scene.wire_version != VOLUME_SCENE_VERSION {
            return Err(format!(
                "unsupported volume scene version {}; expected {VOLUME_SCENE_VERSION}",
                scene.wire_version
            ));
        }
        scene.validate_bounds()?;
        Ok(Self {
            scene_revision,
            scene,
        })
    }
}

/// Fixed-size camera request. Ordinary orbit, pan and zoom send only this message.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BinaryRenderVolume {
    pub request_id: u64,
    pub view_generation: u64,
    pub scene_revision: u64,
    pub width: u32,
    pub height: u32,
    pub zoom: f32,
    pub focus_xyz: Option<[f32; 3]>,
    pub orientation: [f32; 4],
    pub render_intent: VolumeRenderIntent,
    pub depth: bool,
    /// Request a lossy WebP only for an interactive, supersedable frame. Servers ignore this for
    /// settled/final requests.
    pub lossy_interactive: bool,
    /// WebP quality for an interactive lossy frame. Zero selects the server default and is kept
    /// when the adaptive controller has not selected a quality.
    pub interactive_quality: u8,
}

/// Every binary command accepted by the frame WebSocket. Keeping dispatch here makes the route
/// contract authoritative over the complete binary client vocabulary.
#[derive(Clone, Debug, PartialEq)]
pub enum FrameSocketBinaryCommand {
    SetVolumeScene(BinarySetVolumeScene),
    RenderVolume(BinaryRenderVolume),
    RetireVolumeScene(BinaryRetireVolumeScene),
}

impl FrameSocketBinaryCommand {
    pub fn encode(&self) -> Result<Vec<u8>, String> {
        match self {
            Self::SetVolumeScene(message) => message.encode(),
            Self::RenderVolume(message) => message.encode(),
            Self::RetireVolumeScene(message) => message.encode(),
        }
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        match bytes.get(6).copied() {
            Some(KIND_SET_VOLUME_SCENE) => {
                BinarySetVolumeScene::decode(bytes).map(Self::SetVolumeScene)
            }
            Some(KIND_RENDER_VOLUME) => BinaryRenderVolume::decode(bytes).map(Self::RenderVolume),
            Some(KIND_RETIRE_VOLUME_SCENE) => {
                BinaryRetireVolumeScene::decode(bytes).map(Self::RetireVolumeScene)
            }
            _ => Err("unknown binary frame message".into()),
        }
    }
}

impl BinaryRenderVolume {
    pub fn encode(&self) -> Result<Vec<u8>, String> {
        if self.scene_revision == 0 || self.width == 0 || self.height == 0 {
            return Err("binary volume request has invalid revision or dimensions".into());
        }
        if self.interactive_quality != 0 && !(35..=90).contains(&self.interactive_quality) {
            return Err(format!(
                "binary volume request has invalid interactive quality {}",
                self.interactive_quality
            ));
        }
        if self.interactive_quality != 0 && !self.lossy_interactive {
            return Err("interactive quality requires lossy interactive rendering".into());
        }
        if self.render_intent != VolumeRenderIntent::Interactive
            && (self.lossy_interactive || self.interactive_quality != 0)
        {
            return Err("settled/final volume requests cannot select an interactive codec".into());
        }
        if !self.zoom.is_finite()
            || self.zoom <= 0.0
            || self.orientation.iter().any(|value| !value.is_finite())
            || self
                .focus_xyz
                .is_some_and(|focus| focus.iter().any(|value| !value.is_finite()))
        {
            return Err("binary volume request has non-finite camera values".into());
        }
        let mut header = Vec::with_capacity(RENDER_VOLUME_HEADER_BYTES);
        put_u64(&mut header, self.request_id);
        put_u64(&mut header, self.view_generation);
        put_u64(&mut header, self.scene_revision);
        put_u32(&mut header, self.width);
        put_u32(&mut header, self.height);
        put_f32(&mut header, self.zoom);
        for value in self.focus_xyz.unwrap_or([0.0; 3]) {
            put_f32(&mut header, value);
        }
        for value in self.orientation {
            put_f32(&mut header, value);
        }
        header.push(match self.render_intent {
            VolumeRenderIntent::Interactive => 0,
            VolumeRenderIntent::Settled => 1,
            VolumeRenderIntent::Final => 2,
        });
        header.push(u8::from(self.depth));
        header.push(u8::from(self.lossy_interactive));
        header.push(self.interactive_quality);
        header.extend_from_slice(&[0; 4]);
        debug_assert_eq!(header.len(), RENDER_VOLUME_HEADER_BYTES);
        encode_message(
            KIND_RENDER_VOLUME,
            u8::from(self.focus_xyz.is_some()),
            &header,
            &[],
        )
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        let (flags, header, payload) = decode_message(bytes, KIND_RENDER_VOLUME)?;
        if header.len() != RENDER_VOLUME_HEADER_BYTES || !payload.is_empty() || flags & !1 != 0 {
            return Err("invalid render-volume envelope".into());
        }
        let mut cursor = Cursor::new(header);
        let request_id = cursor.u64()?;
        let view_generation = cursor.u64()?;
        let scene_revision = cursor.u64()?;
        let width = cursor.u32()?;
        let height = cursor.u32()?;
        let zoom = cursor.f32()?;
        let focus = [cursor.f32()?, cursor.f32()?, cursor.f32()?];
        let orientation = [cursor.f32()?, cursor.f32()?, cursor.f32()?, cursor.f32()?];
        let render_intent = match cursor.u8()? {
            0 => VolumeRenderIntent::Interactive,
            1 => VolumeRenderIntent::Settled,
            2 => VolumeRenderIntent::Final,
            value => return Err(format!("invalid volume render intent {value}")),
        };
        let strict_bool = |value, name| match value {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(format!(
                "binary volume request has invalid {name} flag {value}"
            )),
        };
        let depth = strict_bool(cursor.u8()?, "depth")?;
        let lossy_interactive = strict_bool(cursor.u8()?, "lossy-interactive")?;
        let interactive_quality = cursor.u8()?;
        if interactive_quality != 0 && !(35..=90).contains(&interactive_quality) {
            return Err(format!(
                "binary volume request has invalid interactive quality {interactive_quality}"
            ));
        }
        if cursor.take::<4>()? != [0; 4] {
            return Err("binary volume request has nonzero reserved bytes".into());
        }
        let value = Self {
            request_id,
            view_generation,
            scene_revision,
            width,
            height,
            zoom,
            focus_xyz: (flags & 1 != 0).then_some(focus),
            orientation,
            render_intent,
            depth,
            lossy_interactive,
            interactive_quality,
        };
        value.encode()?;
        Ok(value)
    }
}

fn encode_message(kind: u8, flags: u8, header: &[u8], payload: &[u8]) -> Result<Vec<u8>, String> {
    if payload.len() > MAX_RENDER_WIRE_PAYLOAD {
        return Err(format!(
            "binary render payload is too large: {} bytes",
            payload.len()
        ));
    }
    let header_len = u32::try_from(header.len()).map_err(|_| "binary header is too large")?;
    let payload_len = u32::try_from(payload.len()).map_err(|_| "binary payload is too large")?;
    let mut bytes = Vec::with_capacity(ENVELOPE_BYTES + header.len() + payload.len());
    bytes.extend_from_slice(&MAGIC);
    put_u16(&mut bytes, RENDER_WIRE_VERSION);
    bytes.push(kind);
    bytes.push(flags);
    put_u32(&mut bytes, header_len);
    put_u32(&mut bytes, payload_len);
    bytes.extend_from_slice(header);
    bytes.extend_from_slice(payload);
    Ok(bytes)
}

fn decode_message(bytes: &[u8], expected_kind: u8) -> Result<(u8, &[u8], &[u8]), String> {
    if bytes.len() < ENVELOPE_BYTES || bytes[..4] != MAGIC {
        return Err("binary render message has an invalid envelope".into());
    }
    let mut envelope = Cursor::new(&bytes[4..ENVELOPE_BYTES]);
    let version = envelope.u16()?;
    if version != RENDER_WIRE_VERSION {
        return Err(format!("unsupported render protocol version {version}"));
    }
    let kind = envelope.u8()?;
    if kind != expected_kind {
        return Err(format!("unexpected binary render message kind {kind}"));
    }
    let flags = envelope.u8()?;
    let header_len = envelope.u32()? as usize;
    let payload_len = envelope.u32()? as usize;
    if payload_len > MAX_RENDER_WIRE_PAYLOAD {
        return Err("binary render payload exceeds its limit".into());
    }
    let payload_at = ENVELOPE_BYTES
        .checked_add(header_len)
        .ok_or("binary message length overflow")?;
    let end = payload_at
        .checked_add(payload_len)
        .ok_or("binary message length overflow")?;
    if end != bytes.len() {
        return Err("binary render message length disagrees with its envelope".into());
    }
    Ok((
        flags,
        &bytes[ENVELOPE_BYTES..payload_at],
        &bytes[payload_at..],
    ))
}

/// A raw 64-bit identity tile with an optional halo around the interior draw rectangle. The two
/// u32 halves upload losslessly to an RG32UI/RGBA32UI WebGL texture.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BinaryLabelTile {
    pub texture_width: u32,
    pub texture_height: u32,
    pub interior_x: u32,
    pub interior_y: u32,
    pub interior_width: u32,
    pub interior_height: u32,
    pub ids: Vec<u64>,
}

impl BinaryLabelTile {
    const MAX_PIXELS: usize = 1024 * 1024;
    const ENCODING_RAW_U64: u8 = 0;
    const ENCODING_ROW_RLE: u8 = 1;
    const ENCODING_PALETTE: u8 = 2;

    fn validate_dimensions(
        texture_width: u32,
        texture_height: u32,
        interior_x: u32,
        interior_y: u32,
        interior_width: u32,
        interior_height: u32,
        ids: usize,
    ) -> Result<usize, String> {
        let pixels = (texture_width as usize)
            .checked_mul(texture_height as usize)
            .ok_or("label tile pixel count overflow")?;
        if pixels > Self::MAX_PIXELS {
            return Err(format!(
                "label tile has {pixels} pixels; limit is {}",
                Self::MAX_PIXELS
            ));
        }
        if pixels != ids
            || interior_x
                .checked_add(interior_width)
                .is_none_or(|v| v > texture_width)
            || interior_y
                .checked_add(interior_height)
                .is_none_or(|v| v > texture_height)
            || interior_width == 0
            || interior_height == 0
        {
            return Err("label tile dimensions are inconsistent".into());
        }
        Ok(pixels)
    }

    pub fn encode(&self) -> Result<Vec<u8>, String> {
        let pixels = Self::validate_dimensions(
            self.texture_width,
            self.texture_height,
            self.interior_x,
            self.interior_y,
            self.interior_width,
            self.interior_height,
            self.ids.len(),
        )?;
        let mut header = Vec::with_capacity(LABEL_TILE_HEADER_BYTES);
        for value in [
            self.texture_width,
            self.texture_height,
            self.interior_x,
            self.interior_y,
            self.interior_width,
            self.interior_height,
        ] {
            put_u32(&mut header, value);
        }
        let raw_len = pixels
            .checked_mul(8)
            .ok_or("label tile byte count overflow")?;
        if raw_len > MAX_RENDER_WIRE_PAYLOAD {
            return Err("label tile exceeds the binary payload limit".into());
        }
        let mut raw = Vec::with_capacity(raw_len);
        for id in &self.ids {
            put_u64(&mut raw, *id);
        }
        let rle = Self::encode_row_rle(&self.ids, self.texture_width as usize);
        let palette = Self::encode_palette(&self.ids)?;
        let (encoding, payload) = [(Self::ENCODING_RAW_U64, raw), (Self::ENCODING_ROW_RLE, rle)]
            .into_iter()
            .chain(palette.map(|value| (Self::ENCODING_PALETTE, value)))
            .min_by_key(|(_, bytes)| bytes.len())
            .expect("raw label encoding is always available");
        encode_message(KIND_LABEL_TILE, encoding, &header, &payload)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        let (encoding, header, payload) = decode_message(bytes, KIND_LABEL_TILE)?;
        if header.len() != LABEL_TILE_HEADER_BYTES {
            return Err("invalid binary label tile envelope".into());
        }
        let mut header = Cursor::new(header);
        let texture_width = header.u32()?;
        let texture_height = header.u32()?;
        let interior_x = header.u32()?;
        let interior_y = header.u32()?;
        let interior_width = header.u32()?;
        let interior_height = header.u32()?;
        let pixels = (texture_width as usize)
            .checked_mul(texture_height as usize)
            .ok_or("label tile pixel count overflow")?;
        let ids = match encoding {
            Self::ENCODING_RAW_U64 => Self::decode_raw(payload)?,
            Self::ENCODING_ROW_RLE => {
                Self::decode_row_rle(payload, pixels, texture_width as usize)?
            }
            Self::ENCODING_PALETTE => Self::decode_palette(payload, pixels)?,
            value => return Err(format!("unknown binary label tile encoding {value}")),
        };
        Self::validate_dimensions(
            texture_width,
            texture_height,
            interior_x,
            interior_y,
            interior_width,
            interior_height,
            ids.len(),
        )?;
        Ok(Self {
            texture_width,
            texture_height,
            interior_x,
            interior_y,
            interior_width,
            interior_height,
            ids,
        })
    }

    fn decode_raw(payload: &[u8]) -> Result<Vec<u64>, String> {
        if !payload.len().is_multiple_of(8) {
            return Err("raw label tile payload is not u64 aligned".into());
        }
        Ok(payload
            .chunks_exact(8)
            .map(|bytes| u64::from_le_bytes(bytes.try_into().expect("chunk length is eight")))
            .collect())
    }

    /// Runs never cross a texture row. Keeping that invariant makes corruption local and makes
    /// the codec especially effective for the long horizontal spans common in dense masks.
    fn encode_row_rle(ids: &[u64], row_width: usize) -> Vec<u8> {
        let mut payload = Vec::new();
        for row in ids.chunks(row_width) {
            for run in row.chunk_by(|left, right| left == right) {
                put_u32(&mut payload, run.len() as u32);
                put_u64(&mut payload, run[0]);
            }
        }
        payload
    }

    fn decode_row_rle(payload: &[u8], pixels: usize, row_width: usize) -> Result<Vec<u64>, String> {
        if !payload.len().is_multiple_of(12) {
            return Err("label RLE payload has a partial run".into());
        }
        let mut ids = Vec::with_capacity(pixels);
        let mut column = 0usize;
        for run in payload.chunks_exact(12) {
            let count = u32::from_le_bytes(run[..4].try_into().unwrap()) as usize;
            let id = u64::from_le_bytes(run[4..].try_into().unwrap());
            if count == 0
                || column.checked_add(count).is_none_or(|end| end > row_width)
                || ids.len().checked_add(count).is_none_or(|end| end > pixels)
            {
                return Err("label RLE run exceeds the tile".into());
            }
            ids.resize(ids.len() + count, id);
            column += count;
            if column == row_width {
                column = 0;
            }
        }
        if ids.len() != pixels || column != 0 {
            return Err("label RLE runs do not fill the tile".into());
        }
        Ok(ids)
    }

    fn encode_palette(ids: &[u64]) -> Result<Option<Vec<u8>>, String> {
        use std::collections::BTreeMap;
        let mut palette = Vec::<u64>::new();
        let mut by_id = BTreeMap::<u64, u32>::new();
        let mut indices = Vec::with_capacity(ids.len());
        for id in ids {
            let index = if let Some(index) = by_id.get(id) {
                *index
            } else {
                let index = u32::try_from(palette.len())
                    .map_err(|_| "label palette has too many entries")?;
                palette.push(*id);
                by_id.insert(*id, index);
                index
            };
            indices.push(index);
        }
        // A palette larger than 16 bits is never competitive with raw u64 and would make decode
        // allocation attacker-controlled for no useful compression benefit.
        if palette.len() > u16::MAX as usize {
            return Ok(None);
        }
        let bits = if palette.len() <= 1 {
            0
        } else {
            (usize::BITS - (palette.len() - 1).leading_zeros()) as u8
        };
        let packed_len = ids
            .len()
            .checked_mul(bits as usize)
            .and_then(|bits| bits.checked_add(7))
            .map(|bits| bits / 8)
            .ok_or("label palette index byte count overflow")?;
        let mut payload = Vec::with_capacity(8 + palette.len() * 8 + packed_len);
        put_u32(&mut payload, palette.len() as u32);
        payload.extend_from_slice(&[bits, 0, 0, 0]);
        for id in palette {
            put_u64(&mut payload, id);
        }
        payload.resize(payload.len() + packed_len, 0);
        let packed_at = payload.len() - packed_len;
        for (pixel, index) in indices.into_iter().enumerate() {
            for bit in 0..bits as usize {
                if index & (1 << bit) != 0 {
                    let offset = pixel * bits as usize + bit;
                    payload[packed_at + offset / 8] |= 1 << (offset % 8);
                }
            }
        }
        Ok(Some(payload))
    }

    fn decode_palette(payload: &[u8], pixels: usize) -> Result<Vec<u64>, String> {
        if payload.len() < 8 || payload[5..8] != [0, 0, 0] {
            return Err("invalid label palette header".into());
        }
        let count = u32::from_le_bytes(payload[..4].try_into().unwrap()) as usize;
        let bits = payload[4] as usize;
        if count == 0 || count > u16::MAX as usize || bits > 16 {
            return Err("invalid label palette dimensions".into());
        }
        let required_bits = if count <= 1 {
            0
        } else {
            (usize::BITS - (count - 1).leading_zeros()) as usize
        };
        if bits != required_bits {
            return Err("label palette index width is non-canonical".into());
        }
        let palette_bytes = count.checked_mul(8).ok_or("label palette byte overflow")?;
        let packed_bytes = pixels
            .checked_mul(bits)
            .and_then(|value| value.checked_add(7))
            .map(|value| value / 8)
            .ok_or("label palette index overflow")?;
        if payload.len() != 8 + palette_bytes + packed_bytes {
            return Err("label palette payload length is inconsistent".into());
        }
        let palette = payload[8..8 + palette_bytes]
            .chunks_exact(8)
            .map(|bytes| u64::from_le_bytes(bytes.try_into().unwrap()))
            .collect::<Vec<_>>();
        let packed = &payload[8 + palette_bytes..];
        let mut ids = Vec::with_capacity(pixels);
        for pixel in 0..pixels {
            let mut index = 0usize;
            for bit in 0..bits {
                let offset = pixel * bits + bit;
                if packed[offset / 8] & (1 << (offset % 8)) != 0 {
                    index |= 1 << bit;
                }
            }
            ids.push(
                *palette
                    .get(index)
                    .ok_or("label palette index is out of range")?,
            );
        }
        Ok(ids)
    }
}

fn timing_values(value: FrameTimings) -> [f32; 24] {
    [
        value.render_ms,
        value.session_ms,
        value.scene_prepare_ms,
        value.annotation_projection_ms,
        value.queue_ms,
        value.gpu_ms,
        value.resolve_ms,
        value.source_ms,
        value.frame_graph_ms,
        value.overlay_prepare_ms,
        value.annotation_project_bin_gpu_ms,
        value.annotation_raster_gpu_ms,
        value.annotation_resolve_gpu_ms,
        value.route_ms,
        value.overlay_ms,
        value.encode_ms,
        value.refinement_ms,
        value.refinement_gpu_ms,
        value.refinement_queue_ms,
        value.package_ms,
        value.portable_pack_ms,
        value.portable_prepare_ms,
        value.portable_submit_wait_ms,
        value.portable_decode_ms,
    ]
}

fn optional_u64(value: u64) -> Option<u64> {
    (value != u64::MAX).then_some(value)
}

fn put_u16(output: &mut Vec<u8>, value: u16) {
    output.extend_from_slice(&value.to_le_bytes());
}
fn put_u32(output: &mut Vec<u8>, value: u32) {
    output.extend_from_slice(&value.to_le_bytes());
}
fn put_u64(output: &mut Vec<u8>, value: u64) {
    output.extend_from_slice(&value.to_le_bytes());
}
fn put_f32(output: &mut Vec<u8>, value: f32) {
    output.extend_from_slice(&value.to_le_bytes());
}

struct Cursor<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }
    fn remaining(&self) -> &'a [u8] {
        &self.bytes[self.offset..]
    }
    fn take<const N: usize>(&mut self) -> Result<[u8; N], String> {
        let end = self
            .offset
            .checked_add(N)
            .ok_or("binary render cursor overflow")?;
        let value = self
            .bytes
            .get(self.offset..end)
            .ok_or("binary render message is truncated")?;
        self.offset = end;
        Ok(value.try_into().expect("slice length was checked"))
    }
    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take::<1>()?[0])
    }
    fn u16(&mut self) -> Result<u16, String> {
        Ok(u16::from_le_bytes(self.take()?))
    }
    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.take()?))
    }
    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(self.take()?))
    }
    fn f32(&mut self) -> Result<f32, String> {
        Ok(f32::from_le_bytes(self.take()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn webp_header(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = Vec::from(&b"RIFF"[..]);
        bytes.extend_from_slice(&22_u32.to_le_bytes());
        bytes.extend_from_slice(b"WEBPVP8X");
        bytes.extend_from_slice(&10_u32.to_le_bytes());
        bytes.extend_from_slice(&[0; 4]);
        bytes.extend_from_slice(&(width - 1).to_le_bytes()[..3]);
        bytes.extend_from_slice(&(height - 1).to_le_bytes()[..3]);
        bytes
    }

    fn sample() -> BinaryVolumeFrame {
        BinaryVolumeFrame {
            request_id: 42,
            view_generation: 9,
            scene_revision: 3,
            width: 320,
            height: 200,
            codec: FrameCodec::LosslessWebp,
            progress: FrameProgress::Preview,
            renderer: FrameRenderer::PalaceVulkan,
            timings: FrameTimings {
                render_ms: 12.5,
                encode_ms: 1.25,
                ..Default::default()
            },
            cache: FrameCacheTelemetry {
                chunk_hits: 7,
                chunk_misses: 2,
                page_hits: 9,
                page_misses: 1,
            },
            portable_passes: 3,
            refinement_passes: 2,
            objects_shown: Some(11),
            objects_total: Some(15),
            color: webp_header(320, 200),
            depth: Some(vec![5, 6]),
        }
    }

    #[test]
    fn binary_volume_frame_has_stable_prefix_and_round_trips() {
        let frame = sample();
        let encoded = frame.encode().unwrap();
        assert_eq!(&encoded[..8], b"ROZT\x05\x00\x01\x01");
        assert_eq!(
            encoded.len(),
            ENVELOPE_BYTES + VOLUME_HEADER_BYTES + frame.color.len() + 2
        );
        assert_eq!(BinaryVolumeFrame::decode(&encoded).unwrap(), frame);

        let mut lossy = frame.clone();
        lossy.codec = FrameCodec::LossyWebp;
        assert_eq!(
            BinaryVolumeFrame::decode(&lossy.encode().unwrap()).unwrap(),
            lossy
        );
    }

    #[test]
    fn binary_volume_frame_rejects_truncation_and_attachment_mismatch() {
        let encoded = sample().encode().unwrap();
        assert!(BinaryVolumeFrame::decode(&encoded[..encoded.len() - 1]).is_err());
        let mut invalid = encoded;
        invalid[ENVELOPE_BYTES + 36..ENVELOPE_BYTES + 40].copy_from_slice(&99_u32.to_le_bytes());
        assert!(BinaryVolumeFrame::decode(&invalid).is_err());
    }

    #[test]
    fn binary_volume_frame_rejects_untrusted_allocation_and_reserved_bits() {
        let encoded = sample().encode().unwrap();

        let mut unknown_flags = encoded.clone();
        unknown_flags[7] |= 0x80;
        assert!(BinaryVolumeFrame::decode(&unknown_flags)
            .unwrap_err()
            .contains("unknown flag"));

        let mut oversized = encoded.clone();
        oversized[ENVELOPE_BYTES + 24..ENVELOPE_BYTES + 28]
            .copy_from_slice(&(MAX_VOLUME_FRAME_PIXELS as u32 + 1).to_le_bytes());
        oversized[ENVELOPE_BYTES + 28..ENVELOPE_BYTES + 32].copy_from_slice(&1_u32.to_le_bytes());
        assert!(BinaryVolumeFrame::decode(&oversized)
            .unwrap_err()
            .contains("pixel"));

        let mut reserved_header = encoded.clone();
        reserved_header[ENVELOPE_BYTES + 35] = 1;
        assert!(BinaryVolumeFrame::decode(&reserved_header)
            .unwrap_err()
            .contains("reserved header"));

        let mut reserved_trailer = encoded;
        reserved_trailer[ENVELOPE_BYTES + 178] = 1;
        assert!(BinaryVolumeFrame::decode(&reserved_trailer)
            .unwrap_err()
            .contains("reserved trailer"));

        let mut producer_oversized = sample();
        producer_oversized.width = MAX_VOLUME_FRAME_PIXELS as u32 + 1;
        producer_oversized.height = 1;
        producer_oversized.color = webp_header(producer_oversized.width, 1);
        assert!(producer_oversized.encode().unwrap_err().contains("pixel"));

        let mut codec_mismatch = sample();
        codec_mismatch.width += 1;
        assert!(codec_mismatch
            .encode()
            .unwrap_err()
            .contains("envelope declares"));

        let mut png = Vec::from(&[137, 80, 78, 71, 13, 10, 26, 10][..]);
        png.extend_from_slice(&13_u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&4_u32.to_be_bytes());
        png.extend_from_slice(&3_u32.to_be_bytes());
        assert_eq!(png_dimensions(&png).unwrap(), (4, 3));
    }

    #[test]
    fn fixed_render_volume_round_trips_and_rejects_bad_lengths() {
        let request = BinaryRenderVolume {
            request_id: 7,
            view_generation: 8,
            scene_revision: 9,
            width: 640,
            height: 480,
            zoom: 2.5,
            focus_xyz: Some([0.1, 0.2, 0.3]),
            orientation: [0.0, 0.0, 0.0, 1.0],
            render_intent: VolumeRenderIntent::Interactive,
            depth: false,
            lossy_interactive: true,
            interactive_quality: 65,
        };
        let encoded = request.encode().unwrap();
        assert_eq!(&encoded[..8], b"ROZT\x05\x00\x03\x01");
        assert_eq!(BinaryRenderVolume::decode(&encoded).unwrap(), request);
        let mut legacy_zero_quality = encoded.clone();
        legacy_zero_quality[ENVELOPE_BYTES + 67] = 0;
        assert_eq!(
            BinaryRenderVolume::decode(&legacy_zero_quality)
                .unwrap()
                .interactive_quality,
            0
        );
        assert!(BinaryRenderVolume::decode(&encoded[..encoded.len() - 1]).is_err());

        let mut invalid_bool = encoded.clone();
        invalid_bool[ENVELOPE_BYTES + 65] = 2;
        assert!(BinaryRenderVolume::decode(&invalid_bool)
            .unwrap_err()
            .contains("depth flag"));
        let mut invalid_quality = encoded.clone();
        invalid_quality[ENVELOPE_BYTES + 67] = 1;
        assert!(BinaryRenderVolume::decode(&invalid_quality)
            .unwrap_err()
            .contains("interactive quality"));
        let mut invalid_reserved = encoded;
        invalid_reserved[ENVELOPE_BYTES + 68] = 1;
        assert!(BinaryRenderVolume::decode(&invalid_reserved)
            .unwrap_err()
            .contains("reserved"));
    }

    #[test]
    fn named_scene_payload_round_trips_omitted_optional_overlay_fields() {
        let scene = VolumeScene {
            wire_version: VOLUME_SCENE_VERSION,
            sources: vec![LayerSourceAuthority {
                layer_id: 0,
                source: SourceIdentity {
                    dataset_id: crate::CanonicalDatasetId::new("ds_fixture".into()).unwrap(),
                    publication: PinnedDatasetVersion::try_from(DatasetVersion(7)).unwrap(),
                    source_revision: "fixture-revision".into(),
                    layer_instance: "primary".into(),
                    timepoint: 0,
                },
            }],
            object_overlays: vec![ObjectOverlayRequest {
                name: "cells".into(),
                color: [12, 34, 56],
                opacity: 0.7,
                bounds: [0.0, 10.0, 0.0, 20.0, 0.0, 30.0],
                toggled_only: false,
                selected_id: None,
                gate: None,
                color_by: None,
                color_range: None,
                size_by: None,
                radius_pixels: Some(4.0),
                t: None,
                categorical: false,
                trails: None,
            }],
            selected_label_overlays: Vec::new(),
            movie_scene: None,
            instance_overlays: Vec::new(),
            top_overlay_revision: 0,
        };
        let message = BinarySetVolumeScene {
            scene_revision: 17,
            scene,
        };
        let encoded = message.encode().unwrap();
        assert_eq!(&encoded[..8], b"ROZT\x05\x00\x02\x00");
        assert_eq!(BinarySetVolumeScene::decode(&encoded).unwrap(), message);

        let mut extended = serde_json::to_value(&message.scene).unwrap();
        extended
            .as_object_mut()
            .unwrap()
            .insert("unexpectedField".into(), serde_json::json!(true));
        let payload = rmp_serde::to_vec_named(&extended).unwrap();
        let unknown = encode_message(
            KIND_SET_VOLUME_SCENE,
            0,
            &message.scene_revision.to_le_bytes(),
            &payload,
        )
        .unwrap();
        assert!(BinarySetVolumeScene::decode(&unknown).is_err());

        let retire = BinaryRetireVolumeScene { scene_revision: 17 };
        assert_eq!(
            BinaryRetireVolumeScene::decode(&retire.encode().unwrap()).unwrap(),
            retire
        );

        let source = message.scene.sources[0].clone();
        let mut oversized = message.clone();
        oversized.scene.sources = vec![source; MAX_VOLUME_SCENE_SOURCES + 1];
        assert!(oversized
            .encode()
            .unwrap_err()
            .contains("volume scene sources"));
        let payload = rmp_serde::to_vec_named(&oversized.scene).unwrap();
        let oversized_wire = encode_message(
            KIND_SET_VOLUME_SCENE,
            0,
            &oversized.scene_revision.to_le_bytes(),
            &payload,
        )
        .unwrap();
        assert!(BinarySetVolumeScene::decode(&oversized_wire)
            .unwrap_err()
            .contains("scene sources exceeds limit"));
    }

    #[test]
    fn label_tile_is_lossless_for_u64_ids_and_validates_geometry() {
        let tile = BinaryLabelTile {
            texture_width: 3,
            texture_height: 2,
            interior_x: 1,
            interior_y: 0,
            interior_width: 2,
            interior_height: 2,
            ids: vec![0, 1, u32::MAX as u64 + 7, u64::MAX, 9, 10],
        };
        let encoded = tile.encode().unwrap();
        assert_eq!(&encoded[..4], b"ROZT");
        assert_eq!(
            u16::from_le_bytes(encoded[4..6].try_into().unwrap()),
            RENDER_WIRE_VERSION
        );
        assert_eq!(encoded[6], KIND_LABEL_TILE);
        assert_eq!(encoded[7], BinaryLabelTile::ENCODING_RAW_U64);
        assert_eq!(BinaryLabelTile::decode(&encoded).unwrap(), tile);
        let mut truncated = encoded;
        truncated.pop();
        assert!(BinaryLabelTile::decode(&truncated).is_err());

        let oversized = BinaryLabelTile {
            texture_width: 1025,
            texture_height: 1024,
            interior_x: 0,
            interior_y: 0,
            interior_width: 1025,
            interior_height: 1024,
            ids: Vec::new(),
        };
        assert!(oversized.encode().unwrap_err().contains("limit"));
    }

    #[test]
    fn label_tile_chooses_smallest_adaptive_encoding() {
        let contiguous = BinaryLabelTile {
            texture_width: 64,
            texture_height: 32,
            interior_x: 0,
            interior_y: 0,
            interior_width: 64,
            interior_height: 32,
            ids: (0..32)
                .flat_map(|row| std::iter::repeat_n(row as u64 + 1, 64))
                .collect(),
        };
        let encoded = contiguous.encode().unwrap();
        assert_eq!(encoded[7], BinaryLabelTile::ENCODING_ROW_RLE);
        assert!(
            encoded.len() < 512,
            "row RLE should beat the 16 KiB raw tile"
        );
        assert_eq!(BinaryLabelTile::decode(&encoded).unwrap(), contiguous);

        let palette = BinaryLabelTile {
            texture_width: 64,
            texture_height: 64,
            interior_x: 0,
            interior_y: 0,
            interior_width: 64,
            interior_height: 64,
            ids: (0..64 * 64).map(|pixel| (pixel % 3) as u64).collect(),
        };
        let encoded = palette.encode().unwrap();
        assert_eq!(encoded[7], BinaryLabelTile::ENCODING_PALETTE);
        assert!(
            encoded.len() < 1_100,
            "two-bit palette should beat 32 KiB raw"
        );
        assert_eq!(BinaryLabelTile::decode(&encoded).unwrap(), palette);
    }

    #[test]
    fn label_tile_rejects_noncanonical_or_corrupt_adaptive_payloads() {
        let tile = BinaryLabelTile {
            texture_width: 8,
            texture_height: 8,
            interior_x: 0,
            interior_y: 0,
            interior_width: 8,
            interior_height: 8,
            ids: vec![7; 64],
        };
        let mut encoded = tile.encode().unwrap();
        assert_eq!(encoded[7], BinaryLabelTile::ENCODING_PALETTE);
        // A single-entry palette is canonical only with a zero-bit index stream.
        let payload = ENVELOPE_BYTES + LABEL_TILE_HEADER_BYTES;
        encoded[payload + 4] = 1;
        assert!(BinaryLabelTile::decode(&encoded)
            .unwrap_err()
            .contains("non-canonical"));

        let mut unknown = tile.encode().unwrap();
        unknown[7] = 99;
        assert!(BinaryLabelTile::decode(&unknown)
            .unwrap_err()
            .contains("unknown binary label tile encoding"));
    }

    #[test]
    fn envelope_rejects_unknown_versions_before_payload_decode() {
        let mut encoded = sample().encode().unwrap();
        encoded[4..6].copy_from_slice(&99_u16.to_le_bytes());
        assert!(BinaryVolumeFrame::decode(&encoded)
            .unwrap_err()
            .contains("unsupported binary render protocol version"));
    }

    #[test]
    fn top_overlay_validates_and_scene_revision_is_optional_on_the_wire() {
        let segment = TopOverlaySegment { a: [0.0; 3], b: [1.0, 2.0, 3.0], rgba: [1, 2, 3, 255], width: 2.0, end_radius: 0.0 };
        let mut overlay = TopOverlay { revision: 1, segments: vec![segment], reference_width: 800 };
        overlay.validate().unwrap();
        overlay.segments[0].b[1] = f64::NAN;
        assert!(overlay.validate().is_err());
        overlay.segments[0].b[1] = 2.0;
        overlay.segments[0].width = 100.0;
        assert!(overlay.validate().is_err());
        let back: TopOverlay = serde_json::from_value(serde_json::json!({
            "revision": 2, "segments": [{"a": [0, 0, 0], "b": [1, 1, 1], "rgba": [9, 9, 9, 255], "width": 3}]
        }))
        .unwrap();
        assert_eq!(back.reference_width, 0);
        assert_eq!(back.segments[0].end_radius, 0.0);
    }
}
