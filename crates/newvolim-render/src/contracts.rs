use crate::annotations::packet::PortableAnnotationPrimitive;
use newvolim_scene::{ChannelState, LayerId, LayerKind, LayerTransform, PhysicalVec3, Scene};
use serde::Serialize;
use std::fmt;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PhysicalExtent {
    pub width: u32,
    pub height: u32,
}

impl PhysicalExtent {
    pub fn new(width: u32, height: u32) -> Result<Self, RenderContractError> {
        if width == 0 || height == 0 {
            return Err(RenderContractError::ZeroExtent { width, height });
        }
        Ok(Self { width, height })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ColorFormat {
    Rgba8Unorm,
    Rgba16Float,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ColorEncoding {
    /// Samples are linear-light values. A display blit or encoder must apply its OETF.
    Linear,
    /// Samples are display-encoded sRGB values.
    Srgb,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DepthAttachment {
    /// No geometry/volume occlusion information is requested.
    None,
    /// A `f32` world-space distance from the camera ray origin to the first volume sample that
    /// contributes opacity. `+∞` represents no hit. It is the value annotations use as `t_max`.
    RayDistanceF32,
}

/// One validated value from a [`DepthAttachment::RayDistanceF32`] surface.
///
/// A renderer may use positive infinity for a ray that did not contribute volume opacity, but
/// must never pass NaN, negative infinity, or a negative distance into picking/compositing.
/// Keeping that check at the attachment boundary prevents an invalid GPU readback from quietly
/// becoming an unbounded annotation pick.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RayDistance(f32);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RayDistanceError {
    Invalid(f32),
}

impl fmt::Display for RayDistanceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(value) => write!(
                formatter,
                "ray distance must be non-negative finite or +infinity, got {value}"
            ),
        }
    }
}

impl std::error::Error for RayDistanceError {}

impl RayDistance {
    pub fn new(value: f32) -> Result<Self, RayDistanceError> {
        if value >= 0.0 && (value.is_finite() || value == f32::INFINITY) {
            Ok(Self(value))
        } else {
            Err(RayDistanceError::Invalid(value))
        }
    }

    pub fn no_hit() -> Self {
        Self(f32::INFINITY)
    }

    pub fn value(self) -> f32 {
        self.0
    }

    pub fn is_no_hit(self) -> bool {
        self.0 == f32::INFINITY
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RenderTarget {
    pub extent: PhysicalExtent,
    pub color_format: ColorFormat,
    pub color_encoding: ColorEncoding,
    pub depth: DepthAttachment,
}

impl RenderTarget {
    pub fn new(
        extent: PhysicalExtent,
        color_format: ColorFormat,
        color_encoding: ColorEncoding,
        depth: DepthAttachment,
    ) -> Result<Self, RenderContractError> {
        if color_format == ColorFormat::Rgba16Float && color_encoding == ColorEncoding::Srgb {
            return Err(RenderContractError::EncodedFloatTarget);
        }
        Ok(Self {
            extent,
            color_format,
            color_encoding,
            depth,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct RenderGeneration(pub u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum FrameProgress {
    Preview,
    Refining { pass: u32 },
    Final,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RenderRequest {
    pub generation: RenderGeneration,
    pub target: RenderTarget,
}

/// Backend limits for the statically-bound image-layer resources in one render pass.
///
/// A caller must choose these from the actual backend pipeline limits.  Exceeding a limit is an
/// admission error, never an excuse to silently omit an image layer or a selected channel.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LayerRenderLimits {
    pub max_image_layers: usize,
    pub max_channels_per_layer: usize,
}

impl LayerRenderLimits {
    pub const fn new(max_image_layers: usize, max_channels_per_layer: usize) -> Self {
        Self {
            max_image_layers,
            max_channels_per_layer,
        }
    }
}

/// One enabled channel, retaining its source index rather than renumbering selected channels.
/// That index is the stable mapping an IO adapter uses to select its C page.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectedChannel {
    pub source_index: u32,
    pub state: ChannelState,
}

/// Renderer-ready intent for one visible image layer.  Entries remain in scene order, so a
/// compositor can apply the documented "later over earlier" rule without inferring it from IDs.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageLayerRenderRequest {
    pub layer_id: LayerId,
    pub transform: LayerTransform,
    pub channels: Vec<SelectedChannel>,
}

/// A bounded, backend-neutral rendering projection of a [`Scene`].
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LayerRenderPlan {
    pub image_layers: Vec<ImageLayerRenderRequest>,
}

/// One statically-bound page range assigned to an ordered image layer.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeLayerDescriptor {
    pub layer_id: LayerId,
    pub page_offset: u32,
    pub page_count: u32,
    pub transform: LayerTransform,
}

/// One page upload for the portable four-storage-buffer capability floor.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortablePageUpload {
    pub page: u32,
    pub words: Vec<u32>,
}

/// Validated, fixed-order storage pages shared by native admission and the wgpu recorder.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortablePageSubmission {
    pub pages: [Vec<u32>; 4],
}

impl PortablePageSubmission {
    pub const PAGE_COUNT: u32 = 4;
    pub const PAGE_BYTES: u64 = 4 * 1024 * 1024;

    pub fn from_uploads(
        uploads: impl IntoIterator<Item = PortablePageUpload>,
    ) -> Result<Self, LayerRenderError> {
        let mut pages: [Option<Vec<u32>>; Self::PAGE_COUNT as usize] =
            std::array::from_fn(|_| None);
        for upload in uploads {
            let slot = usize::try_from(upload.page)
                .ok()
                .filter(|page| *page < Self::PAGE_COUNT as usize)
                .ok_or(LayerRenderError::PortablePageOutOfRange { page: upload.page })?;
            let bytes = upload.words.len() as u64 * std::mem::size_of::<u32>() as u64;
            if bytes > Self::PAGE_BYTES {
                return Err(LayerRenderError::PortablePageTooLarge {
                    page: upload.page,
                    bytes,
                    capacity: Self::PAGE_BYTES,
                });
            }
            if pages[slot].replace(upload.words).is_some() {
                return Err(LayerRenderError::DuplicatePortablePage { page: upload.page });
            }
        }
        Ok(Self {
            pages: pages.map(|page| page.unwrap_or_default()),
        })
    }
}

/// The complete portable native frame input.  Page bytes never travel without the ordered layer
/// descriptors that identify their scene layer, static page range, and physical transform.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NativePortableFrameInput {
    pub descriptors: Vec<NativeLayerDescriptor>,
    pub page_submission: PortablePageSubmission,
}

impl NativePortableFrameInput {
    pub fn new(
        descriptors: Vec<NativeLayerDescriptor>,
        page_submission: PortablePageSubmission,
    ) -> Result<Self, LayerRenderError> {
        let mut next_page = 0_u32;
        for descriptor in &descriptors {
            let end = descriptor
                .page_offset
                .checked_add(descriptor.page_count)
                .ok_or(LayerRenderError::PortableDescriptorPageRange {
                    layer_id: descriptor.layer_id,
                    page_offset: descriptor.page_offset,
                    page_count: descriptor.page_count,
                })?;
            if descriptor.page_count == 0
                || descriptor.page_offset != next_page
                || end > PortablePageSubmission::PAGE_COUNT
            {
                return Err(LayerRenderError::PortableDescriptorPageRange {
                    layer_id: descriptor.layer_id,
                    page_offset: descriptor.page_offset,
                    page_count: descriptor.page_count,
                });
            }
            next_page = end;
        }
        Ok(Self {
            descriptors,
            page_submission,
        })
    }
}

/// Original scalar width retained after native admission expands samples to storage `u32` words.
/// The renderer needs this to normalize values correctly; it cannot infer it from the word
/// buffer alone.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PortableScalarType {
    Uint8,
    Uint16,
    Uint32,
    /// Each storage word contains the IEEE-754 bits of one finite/native `f32` sample. Wider
    /// floats and signed integers are converted to this representation during admission.
    Float32,
}

/// The one selected channel's declared display transfer. Values stay in native sample units;
/// conversion to storage `u32` must not silently normalize a window.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortableChannelTransfer {
    pub color_srgb: [u8; 3],
    pub window_start: f64,
    pub window_end: f64,
    pub opacity: f32,
    #[serde(default)]
    pub inverted: bool,
}

impl From<&SelectedChannel> for PortableChannelTransfer {
    fn from(channel: &SelectedChannel) -> Self {
        Self {
            color_srgb: channel.state.color_srgb,
            window_start: channel.state.window.start,
            window_end: channel.state.window.end,
            opacity: channel.state.opacity,
            inverted: channel.state.inverted,
        }
    }
}

/// One selected channel's statically allocated pages and declared display transfer. Each channel
/// uses the direct volume's shared XYZ dimensions, but its final partial page is never reused by
/// the next channel.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortableVolumeChannel {
    pub page_offset: u32,
    pub page_count: u32,
    pub transfer: PortableChannelTransfer,
}

/// A directly sampleable single-layer specialization of [`NativePortableFrameInput`]. A logical
/// volume may occupy one to four consecutive static pages in linear voxel order. Explicit
/// channel ranges preserve transfer ownership while retaining the fixed page-pool bound.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NativePortableVolumeInput {
    pub frame: NativePortableFrameInput,
    pub dimensions_xyz: [u32; 3],
    pub scalar_type: PortableScalarType,
    pub channels: Vec<PortableVolumeChannel>,
}

/// One explicitly admitted layer in a direct portable scene. Channel page offsets are absolute
/// offsets into the scene's one fixed page submission, while `voxel_origin_xyz` states where the
/// local page coordinates begin in that layer's source voxel space.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortableSceneLayerInput {
    pub layer_id: LayerId,
    pub transform: LayerTransform,
    pub voxel_origin_xyz: [u64; 3],
    pub dimensions_xyz: [u32; 3],
    pub scalar_type: PortableScalarType,
    pub channels: Vec<PortableVolumeChannel>,
}

impl PortableSceneLayerInput {
    /// Return the physical-world ray interval intersecting this admitted local page. The ray is
    /// converted through the layer transform without normalizing the local direction, so the
    /// returned parameter remains directly comparable across transformed layers.
    ///
    /// The page's box is **voxel-centred**: local voxel `i` occupies `[i - 0.5, i + 0.5)`, so the
    /// box runs from `-0.5` to `dimension - 0.5`. That is the NGFF and Palace convention —
    /// index `i` sits at `translation + i × scale` — and the one annotations are placed with, so
    /// an annotation at voxel `i` is drawn where voxel `i` is painted. Every renderer that
    /// samples a page rounds a local coordinate to the nearest voxel accordingly.
    pub fn world_ray_interval(&self, ray: PortableWorldRay) -> Option<(f64, f64)> {
        let local = ray.to_layer(self.transform, self.voxel_origin_xyz);
        let mut entry = f64::NEG_INFINITY;
        let mut exit = f64::INFINITY;
        for axis in 0..3 {
            let origin = local.origin_xyz[axis];
            let direction = local.direction_xyz[axis];
            let lower = -0.5;
            let upper = f64::from(self.dimensions_xyz[axis]) - 0.5;
            if direction.abs() < f64::EPSILON {
                if origin < lower || origin > upper {
                    return None;
                }
                continue;
            }
            let first = (lower - origin) / direction;
            let second = (upper - origin) / direction;
            entry = entry.max(first.min(second));
            exit = exit.min(first.max(second));
        }
        (exit > entry).then_some((entry.max(0.0), exit))
    }
}

/// A bounded ordered portable scene over the shared four-page pool. Unlike
/// [`NativePortableVolumeInput`], this retains all admitted layer transforms and page ownership
/// so a renderer can convert one world-space camera ray into every local layer independently.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NativePortableSceneInput {
    pub frame: NativePortableFrameInput,
    pub layers: Vec<PortableSceneLayerInput>,
}

impl NativePortableSceneInput {
    pub fn new(
        frame: NativePortableFrameInput,
        layers: Vec<PortableSceneLayerInput>,
    ) -> Result<Self, LayerRenderError> {
        if layers.is_empty() || layers.len() != frame.descriptors.len() {
            return Err(LayerRenderError::PortableDirectVolumeRequiresOnePage);
        }
        let page_words =
            usize::try_from(PortablePageSubmission::PAGE_BYTES / std::mem::size_of::<u32>() as u64)
                .expect("portable page word capacity fits usize");
        for (layer, descriptor) in layers.iter().zip(&frame.descriptors) {
            if layer.layer_id != descriptor.layer_id || layer.transform != descriptor.transform {
                return Err(LayerRenderError::PortableDirectVolumeRequiresOnePage);
            }
            if layer.dimensions_xyz.contains(&0) || layer.channels.is_empty() {
                return Err(LayerRenderError::PortableVolumeDimensions {
                    dimensions_xyz: layer.dimensions_xyz,
                });
            }
            let expected_words = layer
                .dimensions_xyz
                .iter()
                .try_fold(1_usize, |total, dimension| {
                    total.checked_mul(*dimension as usize)
                })
                .ok_or(LayerRenderError::PortableVolumeWordCount {
                    dimensions_xyz: layer.dimensions_xyz,
                    words: 0,
                })?;
            let pages_per_channel = expected_words.div_ceil(page_words);
            let mut next_page = descriptor.page_offset;
            for channel in &layer.channels {
                if !channel.transfer.window_start.is_finite()
                    || !channel.transfer.window_end.is_finite()
                    || channel.transfer.window_start > channel.transfer.window_end
                    || !channel.transfer.opacity.is_finite()
                    || !(0.0..=1.0).contains(&channel.transfer.opacity)
                {
                    return Err(LayerRenderError::PortableVolumeTransfer);
                }
                let end = channel
                    .page_offset
                    .checked_add(channel.page_count)
                    .ok_or(LayerRenderError::PortableDirectVolumeRequiresOnePage)?;
                if channel.page_offset != next_page
                    || channel.page_count as usize != pages_per_channel
                    || end > descriptor.page_offset + descriptor.page_count
                {
                    return Err(LayerRenderError::PortableDirectVolumeRequiresOnePage);
                }
                let pages =
                    &frame.page_submission.pages[channel.page_offset as usize..end as usize];
                let words = pages
                    .iter()
                    .try_fold(0_usize, |total, page| total.checked_add(page.len()));
                if pages[..pages_per_channel.saturating_sub(1)]
                    .iter()
                    .any(|page| page.len() != page_words)
                    || words != Some(expected_words)
                {
                    return Err(LayerRenderError::PortableVolumeWordCount {
                        dimensions_xyz: layer.dimensions_xyz,
                        words: words.unwrap_or(usize::MAX),
                    });
                }
                next_page = end;
            }
            if next_page != descriptor.page_offset + descriptor.page_count {
                return Err(LayerRenderError::PortableDirectVolumeRequiresOnePage);
            }
        }
        Ok(Self { frame, layers })
    }

    /// A conservative physical-world march step for all admitted layers. Sampling at half the
    /// smallest voxel spacing cannot skip a layer merely because another layer is coarser or
    /// anisotropic; the shader uses the same scalar for its common world-distance loop.
    pub fn world_ray_step(&self) -> f64 {
        self.layers
            .iter()
            .flat_map(|layer| layer.transform.scale)
            .fold(f64::INFINITY, f64::min)
            * 0.5
    }
}

impl NativePortableVolumeInput {
    pub fn new(
        frame: NativePortableFrameInput,
        dimensions_xyz: [u32; 3],
        scalar_type: PortableScalarType,
        transfer: PortableChannelTransfer,
    ) -> Result<Self, LayerRenderError> {
        let page_count = frame
            .descriptors
            .first()
            .filter(|_| frame.descriptors.len() == 1)
            .map(|descriptor| descriptor.page_count)
            .unwrap_or(0);
        Self::new_channels(
            frame,
            dimensions_xyz,
            scalar_type,
            vec![PortableVolumeChannel {
                page_offset: 0,
                page_count,
                transfer,
            }],
        )
    }

    /// Admit ordered channel page ranges for one direct image layer. The legacy [`Self::new`]
    /// constructor remains the single-channel spelling of this exact contract.
    pub fn new_channels(
        frame: NativePortableFrameInput,
        dimensions_xyz: [u32; 3],
        scalar_type: PortableScalarType,
        channels: Vec<PortableVolumeChannel>,
    ) -> Result<Self, LayerRenderError> {
        if dimensions_xyz.contains(&0) {
            return Err(LayerRenderError::PortableVolumeDimensions { dimensions_xyz });
        }
        let descriptor = frame
            .descriptors
            .first()
            .filter(|_| frame.descriptors.len() == 1)
            .ok_or(LayerRenderError::PortableDirectVolumeRequiresOnePage)?;
        if descriptor.page_offset != 0 {
            return Err(LayerRenderError::PortableDirectVolumeRequiresOnePage);
        }
        let expected_words = dimensions_xyz
            .iter()
            .try_fold(1_usize, |total, dimension| {
                total.checked_mul(*dimension as usize)
            })
            .ok_or(LayerRenderError::PortableVolumeWordCount {
                dimensions_xyz,
                words: 0,
            })?;
        let page_words =
            usize::try_from(PortablePageSubmission::PAGE_BYTES / std::mem::size_of::<u32>() as u64)
                .expect("portable page word capacity fits usize");
        let pages_per_channel = expected_words.div_ceil(page_words);
        let mut next_page = 0_u32;
        if channels.is_empty() {
            return Err(LayerRenderError::PortableDirectVolumeRequiresOnePage);
        }
        for channel in &channels {
            if !channel.transfer.window_start.is_finite()
                || !channel.transfer.window_end.is_finite()
                || channel.transfer.window_start > channel.transfer.window_end
                || !channel.transfer.opacity.is_finite()
                || !(0.0..=1.0).contains(&channel.transfer.opacity)
            {
                return Err(LayerRenderError::PortableVolumeTransfer);
            }
            let end = channel
                .page_offset
                .checked_add(channel.page_count)
                .ok_or(LayerRenderError::PortableDirectVolumeRequiresOnePage)?;
            if channel.page_offset != next_page
                || channel.page_count as usize != pages_per_channel
                || end > descriptor.page_count
            {
                return Err(LayerRenderError::PortableDirectVolumeRequiresOnePage);
            }
            let pages = &frame.page_submission.pages[channel.page_offset as usize..end as usize];
            let words = pages
                .iter()
                .try_fold(0_usize, |total, page| total.checked_add(page.len()));
            if pages[..pages_per_channel.saturating_sub(1)]
                .iter()
                .any(|page| page.len() != page_words)
                || words != Some(expected_words)
            {
                return Err(LayerRenderError::PortableVolumeWordCount {
                    dimensions_xyz,
                    words: words.unwrap_or(usize::MAX),
                });
            }
            next_page = end;
        }
        if next_page != descriptor.page_count
            || frame.page_submission.pages[next_page as usize..]
                .iter()
                .any(|page| !page.is_empty())
        {
            return Err(LayerRenderError::PortableVolumeWordCount {
                dimensions_xyz,
                words: frame.page_submission.pages[..next_page as usize]
                    .iter()
                    .map(Vec::len)
                    .sum(),
            });
        }
        Ok(Self {
            frame,
            dimensions_xyz,
            scalar_type,
            channels,
        })
    }
}

/// One camera-specific native recorder input. Annotation words are accepted only in the fixed
/// projected-primitive layout, so a recorder cannot accidentally pair arbitrary bytes with a
/// volume/depth pass from another camera or extent.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortableCameraControls {
    pub orbit_delta: [i32; 2],
    pub zoom: f32,
}

impl PortableCameraControls {
    pub const MAX_ORBIT_DELTA: i32 = 10_000;
    pub const MIN_ZOOM: f32 = 0.02;

    pub fn new(orbit_delta: [i32; 2], zoom: f32) -> Result<Self, LayerRenderError> {
        if !zoom.is_finite()
            || zoom < Self::MIN_ZOOM
            || orbit_delta
                .iter()
                .any(|delta| delta.unsigned_abs() > Self::MAX_ORBIT_DELTA as u32)
        {
            return Err(LayerRenderError::PortableDrawCamera { orbit_delta, zoom });
        }
        Ok(Self { orbit_delta, zoom })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NativePortableDrawInput {
    pub volume: NativePortableVolumeInput,
    pub extent_pixels: [u32; 2],
    pub camera: PortableCameraControls,
    pub annotation_words: Vec<u32>,
}

/// One normalized camera ray in the direct portable volume's XYZ voxel coordinates.
///
/// Palace's fitted camera is intentionally represented as rays rather than a backend-specific
/// matrix. This lets a portable recorder march exactly the camera used to project annotations,
/// including its perspective and trackball orientation. Palace fits that camera in physical
/// units, so the producer divides the ray by the level-zero spacing to reach these voxel
/// coordinates; the ray parameter along `direction_xyz` is therefore in voxel units.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortableCameraRay {
    pub origin_xyz: [f32; 3],
    pub direction_xyz: [f32; 3],
}

/// One normalized physical-world camera ray shared by every layer in a portable scene packet.
/// Keeping it in world units prevents a layer's anisotropic scale or chunk translation from
/// changing the camera authority used by another layer.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortableWorldRay {
    pub origin_world: PhysicalVec3,
    pub direction_world: PhysicalVec3,
}

/// One world ray expressed in an admitted layer page's local XYZ voxel coordinates. The local
/// direction deliberately is not normalized: retaining its inverse anisotropic scale makes the
/// ray parameter remain a physical-world distance through every layer.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortableLayerRay {
    pub origin_xyz: PhysicalVec3,
    pub direction_xyz: PhysicalVec3,
}

impl PortableWorldRay {
    pub fn new(
        origin_world: PhysicalVec3,
        direction_world: PhysicalVec3,
    ) -> Result<Self, LayerRenderError> {
        let length_squared: f64 = direction_world.iter().map(|value| value * value).sum();
        if !origin_world.iter().all(|value| value.is_finite())
            || !direction_world.iter().all(|value| value.is_finite())
            || !(0.999..=1.001).contains(&length_squared.sqrt())
        {
            return Err(LayerRenderError::PortableCameraRay);
        }
        Ok(Self {
            origin_world,
            direction_world,
        })
    }

    /// Convert this shared physical ray into one layer page. `voxel_origin_xyz` is the global
    /// source-voxel start of that page, so both chunk residency and the layer transform remain
    /// explicit rather than being folded into a backend-specific camera matrix.
    pub fn to_layer(
        self,
        transform: LayerTransform,
        voxel_origin_xyz: [u64; 3],
    ) -> PortableLayerRay {
        let global_voxel = transform.world_to_voxel(self.origin_world);
        PortableLayerRay {
            origin_xyz: std::array::from_fn(|axis| {
                global_voxel[axis] - voxel_origin_xyz[axis] as f64
            }),
            direction_xyz: transform.world_direction_to_voxel(self.direction_world),
        }
    }
}

/// A portable scene draw before its physical camera ray table is attached. Annotation records
/// retain the same fixed, projected representation as direct-volume draws.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NativePortableSceneDrawInput {
    pub scene: NativePortableSceneInput,
    pub extent_pixels: [u32; 2],
    pub annotation_words: Vec<u32>,
}

/// A camera-complete portable scene packet. Every ray is normalized in physical world units;
/// the renderer converts it to each scene layer through [`PortableWorldRay::to_layer`].
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NativePortableSceneCameraDrawInput {
    pub draw: NativePortableSceneDrawInput,
    pub rays: Vec<PortableWorldRay>,
}

impl NativePortableSceneDrawInput {
    pub fn new(
        scene: NativePortableSceneInput,
        extent_pixels: [u32; 2],
        annotation_words: Vec<u32>,
    ) -> Result<Self, LayerRenderError> {
        if extent_pixels.contains(&0) {
            return Err(LayerRenderError::PortableDrawExtent { extent_pixels });
        }
        if !annotation_words
            .len()
            .is_multiple_of(PortableAnnotationPrimitive::WORDS)
        {
            return Err(LayerRenderError::PortableAnnotationWords {
                words: annotation_words.len(),
            });
        }
        if annotation_words.len() / PortableAnnotationPrimitive::WORDS
            > NativePortableDrawInput::MAX_ANNOTATION_PRIMITIVES
        {
            return Err(LayerRenderError::TooManyPortableAnnotations {
                requested: annotation_words.len() / PortableAnnotationPrimitive::WORDS,
                capacity: NativePortableDrawInput::MAX_ANNOTATION_PRIMITIVES,
            });
        }
        Ok(Self {
            scene,
            extent_pixels,
            annotation_words,
        })
    }
}

impl NativePortableSceneCameraDrawInput {
    pub fn new(
        draw: NativePortableSceneDrawInput,
        rays: Vec<PortableWorldRay>,
    ) -> Result<Self, LayerRenderError> {
        let expected = usize::try_from(draw.extent_pixels[0])
            .ok()
            .and_then(|width| width.checked_mul(draw.extent_pixels[1] as usize))
            .ok_or(LayerRenderError::PortableCameraRayCount {
                expected: usize::MAX,
                actual: rays.len(),
            })?;
        if expected > NativePortableCameraDrawInput::MAX_RAYS || rays.len() != expected {
            return Err(LayerRenderError::PortableCameraRayCount {
                expected,
                actual: rays.len(),
            });
        }
        if rays
            .iter()
            .any(|ray| PortableWorldRay::new(ray.origin_world, ray.direction_world).is_err())
        {
            return Err(LayerRenderError::PortableCameraRay);
        }
        Ok(Self { draw, rays })
    }
}

/// A camera-complete direct portable draw packet. The ray table has one entry per physical pixel
/// in top-to-bottom raster order, so annotations and first-opacity distances retain one camera
/// authority across desktop, headless, and portable GPU renderers.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NativePortableCameraDrawInput {
    pub draw: NativePortableDrawInput,
    /// Global source-voxel origin of the bounded direct page. The ray table remains local to
    /// that page for the fixed GPU layout; adapters use this origin when reconstructing physical
    /// layer coordinates.
    pub voxel_origin_xyz: [u64; 3],
    pub rays: Vec<PortableCameraRay>,
}

impl NativePortableCameraDrawInput {
    /// Prevent a malformed or enormous desktop handoff from turning a bounded frame request into
    /// an unbounded ray upload. Four million rays occupy 96 MiB in the fixed six-f32 layout.
    pub const MAX_RAYS: usize = 4_194_304;

    pub fn new(
        draw: NativePortableDrawInput,
        rays: Vec<PortableCameraRay>,
    ) -> Result<Self, LayerRenderError> {
        Self::new_with_voxel_origin(draw, [0; 3], rays)
    }

    /// Construct a camera packet for a resident subvolume whose local ray coordinates begin at
    /// `voxel_origin_xyz` in the source layer. This keeps page-local GPU coordinates distinct
    /// from physical transform reconstruction.
    pub fn new_with_voxel_origin(
        draw: NativePortableDrawInput,
        voxel_origin_xyz: [u64; 3],
        rays: Vec<PortableCameraRay>,
    ) -> Result<Self, LayerRenderError> {
        let expected = usize::try_from(draw.extent_pixels[0])
            .ok()
            .and_then(|width| width.checked_mul(draw.extent_pixels[1] as usize))
            .ok_or(LayerRenderError::PortableCameraRayCount {
                expected: usize::MAX,
                actual: rays.len(),
            })?;
        if expected > Self::MAX_RAYS || rays.len() != expected {
            return Err(LayerRenderError::PortableCameraRayCount {
                expected,
                actual: rays.len(),
            });
        }
        if rays.iter().any(|ray| {
            !ray.origin_xyz.iter().all(|value| value.is_finite())
                || !ray.direction_xyz.iter().all(|value| value.is_finite())
                || {
                    let length_squared: f32 =
                        ray.direction_xyz.iter().map(|value| value * value).sum();
                    !(0.999..=1.001).contains(&length_squared.sqrt())
                }
        }) {
            return Err(LayerRenderError::PortableCameraRay);
        }
        Ok(Self {
            draw,
            voxel_origin_xyz,
            rays,
        })
    }
}

impl NativePortableDrawInput {
    pub const MAX_ANNOTATION_PRIMITIVES: usize = 4_096;

    pub fn new(
        volume: NativePortableVolumeInput,
        extent_pixels: [u32; 2],
        camera: PortableCameraControls,
        annotation_words: Vec<u32>,
    ) -> Result<Self, LayerRenderError> {
        if extent_pixels.contains(&0) {
            return Err(LayerRenderError::PortableDrawExtent { extent_pixels });
        }
        if !annotation_words
            .len()
            .is_multiple_of(PortableAnnotationPrimitive::WORDS)
        {
            return Err(LayerRenderError::PortableAnnotationWords {
                words: annotation_words.len(),
            });
        }
        if annotation_words.len() / PortableAnnotationPrimitive::WORDS
            > Self::MAX_ANNOTATION_PRIMITIVES
        {
            return Err(LayerRenderError::TooManyPortableAnnotations {
                requested: annotation_words.len() / PortableAnnotationPrimitive::WORDS,
                capacity: Self::MAX_ANNOTATION_PRIMITIVES,
            });
        }
        Ok(Self {
            volume,
            extent_pixels,
            camera,
            annotation_words,
        })
    }
}

/// Allocate the portable four-page pool in scene order. A layer consumes one page per selected
/// channel; callers get an error instead of an accidental truncation.
pub fn native_layer_descriptors(
    plan: &LayerRenderPlan,
) -> Result<Vec<NativeLayerDescriptor>, LayerRenderError> {
    let mut page_offset = 0_u32;
    plan.image_layers
        .iter()
        .map(|layer| {
            let page_count = u32::try_from(layer.channels.len()).map_err(|_| {
                LayerRenderError::ChannelIndexOverflow {
                    layer_id: layer.layer_id,
                    source_index: layer.channels.len(),
                }
            })?;
            let end = page_offset.checked_add(page_count).ok_or(
                LayerRenderError::TooManyImageLayers {
                    requested: usize::MAX,
                    capacity: 4,
                },
            )?;
            if end > 4 {
                return Err(LayerRenderError::TooManyImageLayers {
                    requested: end as usize,
                    capacity: 4,
                });
            }
            let descriptor = NativeLayerDescriptor {
                layer_id: layer.layer_id,
                page_offset,
                page_count,
                transform: layer.transform,
            };
            page_offset = end;
            Ok(descriptor)
        })
        .collect()
}

impl LayerRenderPlan {
    /// Select visible image layers and their enabled channels in scene order.
    ///
    /// Invisible layers, non-image layers, and image layers with no enabled channels do not
    /// consume GPU bindings.  Disabled channels are deliberately absent, while their original
    /// C index is retained by every selected channel.
    pub fn from_scene(scene: &Scene, limits: LayerRenderLimits) -> Result<Self, LayerRenderError> {
        if limits.max_image_layers == 0 {
            return Err(LayerRenderError::ZeroImageLayerCapacity);
        }
        if limits.max_channels_per_layer == 0 {
            return Err(LayerRenderError::ZeroChannelCapacity);
        }

        let mut image_layers = Vec::new();
        for layer in scene.layers() {
            if !layer.visible || layer.kind != LayerKind::Image {
                continue;
            }
            let channels: Vec<_> = layer
                .channels
                .iter()
                .enumerate()
                .filter(|(_, channel)| channel.enabled)
                .map(|(source_index, state)| {
                    Ok(SelectedChannel {
                        source_index: u32::try_from(source_index).map_err(|_| {
                            LayerRenderError::ChannelIndexOverflow {
                                layer_id: layer.id,
                                source_index,
                            }
                        })?,
                        state: state.clone(),
                    })
                })
                .collect::<Result<_, _>>()?;
            if channels.is_empty() {
                continue;
            }
            if channels.len() > limits.max_channels_per_layer {
                return Err(LayerRenderError::TooManyChannels {
                    layer_id: layer.id,
                    requested: channels.len(),
                    capacity: limits.max_channels_per_layer,
                });
            }
            if image_layers.len() == limits.max_image_layers {
                return Err(LayerRenderError::TooManyImageLayers {
                    requested: image_layers.len() + 1,
                    capacity: limits.max_image_layers,
                });
            }
            image_layers.push(ImageLayerRenderRequest {
                layer_id: layer.id,
                transform: layer.transform,
                channels,
            });
        }
        Ok(Self { image_layers })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum LayerRenderError {
    ZeroImageLayerCapacity,
    ZeroChannelCapacity,
    TooManyImageLayers {
        requested: usize,
        capacity: usize,
    },
    TooManyChannels {
        layer_id: LayerId,
        requested: usize,
        capacity: usize,
    },
    ChannelIndexOverflow {
        layer_id: LayerId,
        source_index: usize,
    },
    PortablePageOutOfRange {
        page: u32,
    },
    DuplicatePortablePage {
        page: u32,
    },
    PortablePageTooLarge {
        page: u32,
        bytes: u64,
        capacity: u64,
    },
    PortableDescriptorPageRange {
        layer_id: LayerId,
        page_offset: u32,
        page_count: u32,
    },
    PortableDirectVolumeRequiresOnePage,
    PortableVolumeDimensions {
        dimensions_xyz: [u32; 3],
    },
    PortableVolumeWordCount {
        dimensions_xyz: [u32; 3],
        words: usize,
    },
    PortableVolumeTransfer,
    PortableDrawExtent {
        extent_pixels: [u32; 2],
    },
    PortableDrawCamera {
        orbit_delta: [i32; 2],
        zoom: f32,
    },
    PortableCameraRayCount {
        expected: usize,
        actual: usize,
    },
    PortableCameraRay,
    PortableAnnotationWords {
        words: usize,
    },
    TooManyPortableAnnotations {
        requested: usize,
        capacity: usize,
    },
}

impl fmt::Display for LayerRenderError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroImageLayerCapacity => {
                write!(formatter, "image-layer capacity must be non-zero")
            }
            Self::ZeroChannelCapacity => {
                write!(formatter, "per-layer channel capacity must be non-zero")
            }
            Self::TooManyImageLayers {
                requested,
                capacity,
            } => write!(
                formatter,
                "render request has {requested} visible image layers, but backend capacity is {capacity}"
            ),
            Self::TooManyChannels {
                layer_id,
                requested,
                capacity,
            } => write!(
                formatter,
                "image layer {} has {requested} enabled channels, but backend capacity is {capacity}",
                layer_id.0
            ),
            Self::ChannelIndexOverflow {
                layer_id,
                source_index,
            } => write!(
                formatter,
                "channel index {source_index} for image layer {} cannot be represented by the GPU contract",
                layer_id.0
            ),
            Self::PortablePageOutOfRange { page } => {
                write!(formatter, "portable storage page {page} is outside 0..4")
            }
            Self::DuplicatePortablePage { page } => {
                write!(
                    formatter,
                    "portable storage page {page} was uploaded more than once"
                )
            }
            Self::PortablePageTooLarge {
                page,
                bytes,
                capacity,
            } => write!(
                formatter,
                "portable storage page {page} has {bytes} bytes, exceeding its {capacity}-byte binding limit"
            ),
            Self::PortableDescriptorPageRange {
                layer_id,
                page_offset,
                page_count,
            } => write!(
                formatter,
                "image layer {} has invalid portable page range {page_offset}+{page_count}",
                layer_id.0
            ),
            Self::PortableDirectVolumeRequiresOnePage => write!(
                formatter,
                "direct portable volume input requires exactly one descriptor beginning at page 0"
            ),
            Self::PortableVolumeDimensions { dimensions_xyz } => write!(
                formatter,
                "portable volume dimensions {dimensions_xyz:?} must be non-zero"
            ),
            Self::PortableVolumeWordCount {
                dimensions_xyz,
                words,
            } => write!(
                formatter,
                "portable volume dimensions {dimensions_xyz:?} require a matching word count, got {words}"
            ),
            Self::PortableVolumeTransfer => write!(
                formatter,
                "portable volume transfer has an invalid native-unit window or opacity"
            ),
            Self::PortableDrawExtent { extent_pixels } => write!(
                formatter,
                "portable draw extent {extent_pixels:?} must be non-zero"
            ),
            Self::PortableDrawCamera { orbit_delta, zoom } => write!(
                formatter,
                "portable draw camera has orbit {orbit_delta:?} or zoom {zoom} outside the Palace control bounds"
            ),
            Self::PortableCameraRayCount { expected, actual } => write!(
                formatter,
                "portable camera has {actual} rays; its physical extent requires {expected}"
            ),
            Self::PortableCameraRay => write!(
                formatter,
                "portable camera ray has non-finite components or a non-unit direction"
            ),
            Self::PortableAnnotationWords { words } => write!(
                formatter,
                "portable annotation stream has {words} words, not a multiple of {}",
                PortableAnnotationPrimitive::WORDS
            ),
            Self::TooManyPortableAnnotations {
                requested,
                capacity,
            } => write!(
                formatter,
                "portable draw has {requested} annotation primitives, exceeding capacity {capacity}"
            ),
        }
    }
}

impl std::error::Error for LayerRenderError {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RenderContractError {
    EncodedFloatTarget,
    ZeroExtent { width: u32, height: u32 },
}

impl fmt::Display for RenderContractError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EncodedFloatTarget => write!(
                formatter,
                "Rgba16Float targets must be linear; encode during a display or stream blit"
            ),
            Self::ZeroExtent { width, height } => {
                write!(
                    formatter,
                    "physical target extent must be non-zero, got {width}×{height}"
                )
            }
        }
    }
}

impl std::error::Error for RenderContractError {}
