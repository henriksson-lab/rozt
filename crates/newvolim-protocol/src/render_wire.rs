//! Versioned binary contracts for high-frequency render traffic.
//!
//! The envelope and headers are encoded field-by-field. They therefore do not depend on Rust
//! layout, target alignment, Serde field names, or native/WASM pointer width.

const MAGIC: [u8; 4] = *b"ROZT";
pub const RENDER_WIRE_VERSION: u16 = 4;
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
pub const VOLUME_SCENE_VERSION: u16 = 1;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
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
        let _reserved = header.u8()?;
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
        let _reserved = header.u16()?;
        let objects_shown = optional_u64(header.u64()?);
        let objects_total = optional_u64(header.u64()?);
        if !header.remaining().is_empty() {
            return Err("binary volume header decoder did not consume the complete header".into());
        }
        let payload = &bytes[ENVELOPE_BYTES + header_len..];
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
            color: payload[..color_len].to_vec(),
            depth: (depth_len != 0).then(|| payload[color_len..].to_vec()),
        })
    }
}

/// Stable scene state installed once and referenced by high-frequency camera messages.
#[derive(Clone, Debug, serde::Deserialize, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VolumeScene {
    pub wire_version: u16,
    pub dataset_id: crate::CanonicalDatasetId,
    pub publication: crate::PinnedDatasetVersion,
    pub source_revision: String,
    #[serde(default)]
    pub object_overlays: Vec<crate::ObjectOverlayRequest>,
    #[serde(default)]
    pub selected_label_overlays: Vec<crate::SelectedLabel3dRequest>,
    #[serde(default)]
    pub movie_scene: Option<crate::SceneSnapshot>,
    #[serde(default)]
    pub instance_overlays: Vec<crate::ImageInstanceOverlays>,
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
    pub render_intent: crate::VolumeRenderIntent,
    pub depth: bool,
    /// Request a lossy WebP only for an interactive, supersedable frame. Servers ignore this for
    /// settled/final requests.
    pub lossy_interactive: bool,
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
            crate::VolumeRenderIntent::Interactive => 0,
            crate::VolumeRenderIntent::Settled => 1,
            crate::VolumeRenderIntent::Final => 2,
        });
        header.push(u8::from(self.depth));
        header.push(u8::from(self.lossy_interactive));
        header.extend_from_slice(&[0; 5]);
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
            0 => crate::VolumeRenderIntent::Interactive,
            1 => crate::VolumeRenderIntent::Settled,
            2 => crate::VolumeRenderIntent::Final,
            value => return Err(format!("invalid volume render intent {value}")),
        };
        let depth = cursor.u8()? != 0;
        let lossy_interactive = cursor.u8()? != 0;
        cursor.take::<5>()?;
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
    pub fn encode(&self) -> Result<Vec<u8>, String> {
        let pixels = (self.texture_width as usize)
            .checked_mul(self.texture_height as usize)
            .ok_or("label tile pixel count overflow")?;
        if pixels != self.ids.len()
            || self.interior_x + self.interior_width > self.texture_width
            || self.interior_y + self.interior_height > self.texture_height
            || self.interior_width == 0
            || self.interior_height == 0
        {
            return Err("label tile dimensions are inconsistent".into());
        }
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
        let payload_len = pixels
            .checked_mul(8)
            .ok_or("label tile byte count overflow")?;
        if payload_len > MAX_RENDER_WIRE_PAYLOAD {
            return Err("label tile exceeds the binary payload limit".into());
        }
        let mut payload = Vec::with_capacity(payload_len);
        for id in &self.ids {
            put_u64(&mut payload, *id);
        }
        encode_message(KIND_LABEL_TILE, 0, &header, &payload)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        let (flags, header, payload) = decode_message(bytes, KIND_LABEL_TILE)?;
        if flags != 0 || header.len() != LABEL_TILE_HEADER_BYTES || payload.len() % 8 != 0 {
            return Err("invalid binary label tile envelope".into());
        }
        let mut header = Cursor::new(header);
        let value = Self {
            texture_width: header.u32()?,
            texture_height: header.u32()?,
            interior_x: header.u32()?,
            interior_y: header.u32()?,
            interior_width: header.u32()?,
            interior_height: header.u32()?,
            ids: payload
                .chunks_exact(8)
                .map(|bytes| u64::from_le_bytes(bytes.try_into().expect("chunk length is eight")))
                .collect(),
        };
        // Centralize dimension and payload validation in encode.
        value.encode()?;
        Ok(value)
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
            color: vec![1, 2, 3, 4],
            depth: Some(vec![5, 6]),
        }
    }

    #[test]
    fn binary_volume_frame_has_stable_prefix_and_round_trips() {
        let frame = sample();
        let encoded = frame.encode().unwrap();
        assert_eq!(&encoded[..8], b"ROZT\x04\x00\x01\x01");
        assert_eq!(encoded.len(), ENVELOPE_BYTES + VOLUME_HEADER_BYTES + 6);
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
            render_intent: crate::VolumeRenderIntent::Interactive,
            depth: false,
            lossy_interactive: true,
        };
        let encoded = request.encode().unwrap();
        assert_eq!(&encoded[..8], b"ROZT\x04\x00\x03\x01");
        assert_eq!(BinaryRenderVolume::decode(&encoded).unwrap(), request);
        assert!(BinaryRenderVolume::decode(&encoded[..encoded.len() - 1]).is_err());
    }

    #[test]
    fn named_scene_payload_round_trips_omitted_optional_overlay_fields() {
        let scene = VolumeScene {
            wire_version: VOLUME_SCENE_VERSION,
            dataset_id: crate::CanonicalDatasetId::new("ds_fixture".into()).unwrap(),
            publication: crate::PinnedDatasetVersion::try_from(crate::DatasetVersion(7)).unwrap(),
            source_revision: "fixture-revision".into(),
            object_overlays: vec![crate::ObjectOverlayRequest {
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
        };
        let message = BinarySetVolumeScene {
            scene_revision: 17,
            scene,
        };
        let encoded = message.encode().unwrap();
        assert_eq!(&encoded[..8], b"ROZT\x04\x00\x02\x00");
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
        assert_eq!(&encoded[..8], b"ROZT\x04\x00\x04\x00");
        assert_eq!(BinaryLabelTile::decode(&encoded).unwrap(), tile);
        let mut truncated = encoded;
        truncated.pop();
        assert!(BinaryLabelTile::decode(&truncated).is_err());
    }

    #[test]
    fn envelope_rejects_unknown_versions_before_payload_decode() {
        let mut encoded = sample().encode().unwrap();
        encoded[4..6].copy_from_slice(&99_u16.to_le_bytes());
        assert!(BinaryVolumeFrame::decode(&encoded)
            .unwrap_err()
            .contains("unsupported binary render protocol version"));
    }
}
