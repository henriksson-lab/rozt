use crate::session::LocalLayerRenderRequest;
use newvolim_protocol::FrameCodec;
use newvolim_render::{
    ColorEncoding, ColorFormat, DepthAttachment, FrameProgress, OverlayStyle, PhysicalExtent,
    RenderTarget,
};
use newvolim_scene::Annotation;
use palace_frame::FrameSize;
use serde::{Deserialize, Serialize};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeLayerAdmission {
    pub descriptors: Vec<newvolim_render::NativeLayerDescriptor>,
    pub requests: Vec<LocalLayerRenderRequest>,
}

/// Shared with the loopback server's frame budget. This bounds colour PNG allocation and the
/// optional four-bytes-per-pixel PFM sidecar before a webview command enters Palace.
pub const MAX_DESKTOP_FRAME_PIXELS: u64 = 16 * 1024 * 1024;
pub const DEMAND_SCENE_MAX_ITERATIONS: usize = 24;

pub fn desktop_frame_size(width: u32, height: u32, frame_count: u64) -> Result<FrameSize, String> {
    let pixels = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|pixels| pixels.checked_mul(frame_count))
        .ok_or_else(|| "desktop frame dimensions overflow the pixel budget".to_owned())?;
    if pixels > MAX_DESKTOP_FRAME_PIXELS {
        return Err(format!(
            "desktop request is {pixels} pixels; limit is {MAX_DESKTOP_FRAME_PIXELS}"
        ));
    }
    FrameSize::new(width, height).map_err(|error| error.to_string())
}

/// Renderer-owned encoded attachments. Transport adapters decide whether these bytes become a
/// binary WebSocket attachment, an IPC buffer, Base64 JSON, or something else. Keeping the bytes
/// owned and typed here avoids the 4/3 Base64 expansion and data-URL allocation on server paths.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BinaryFrameAttachments {
    pub codec: FrameCodec,
    pub width: u32,
    pub height: u32,
    /// Describes the colour PNG and, when supplied, the renderer-owned ray-distance sidecar.
    pub target: RenderTarget,
    pub progress: FrameProgress,
    pub color: Vec<u8>,
    pub ray_distance_pfm: Option<Vec<u8>>,
}

impl BinaryFrameAttachments {
    pub fn png(width: u32, height: u32, png: Vec<u8>) -> Self {
        let target = RenderTarget::new(
            PhysicalExtent::new(width, height)
                .expect("BinaryFrameAttachments dimensions are validated"),
            ColorFormat::Rgba8Unorm,
            ColorEncoding::Srgb,
            DepthAttachment::None,
        )
        .expect("an sRGB RGBA8 PNG is a valid render target");
        Self {
            codec: FrameCodec::Png,
            width,
            height,
            target,
            progress: FrameProgress::Final,
            color: png,
            ray_distance_pfm: None,
        }
    }

    pub fn palace_attachments(attachments: palace_png::FrameAttachments) -> Result<Self, String> {
        if let Some(portable) = attachments.portable_frame_attachments() {
            return Self::portable_frame_attachments(portable);
        }
        let (color, _) = attachments.into_parts();
        let width = color.width();
        let height = color.height();
        let png = palace_png::encode_rgba(&color);
        let target = RenderTarget::new(
            PhysicalExtent::new(width, height).map_err(|error| error.to_string())?,
            ColorFormat::Rgba8Unorm,
            ColorEncoding::Srgb,
            DepthAttachment::None,
        )
        .map_err(|error| error.to_string())?;
        Ok(Self {
            codec: FrameCodec::Png,
            width,
            height,
            target,
            progress: FrameProgress::Final,
            color: png,
            ray_distance_pfm: None,
        })
    }

    /// Encode one renderer-owned portable colour/depth result without routing it through a
    /// Vulkan-specific readback representation.
    pub fn portable_frame_attachments(
        attachments: palace_core::gpu::PortableFrameAttachments,
    ) -> Result<Self, String> {
        let width = attachments.width;
        let height = attachments.height;
        let (png, ray_distance_pfm) =
            palace_png::encode_portable_frame_attachments(&attachments).into_parts();
        let target = RenderTarget::new(
            PhysicalExtent::new(width, height).map_err(|error| error.to_string())?,
            ColorFormat::Rgba8Unorm,
            ColorEncoding::Srgb,
            DepthAttachment::RayDistanceF32,
        )
        .map_err(|error| error.to_string())?;
        Ok(Self {
            codec: FrameCodec::Png,
            width,
            height,
            target,
            progress: FrameProgress::Final,
            color: png,
            ray_distance_pfm: Some(
                ray_distance_pfm
                    .expect("portable frame encoding always preserves its paired depth attachment"),
            ),
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct BinaryOrthogonalAttachments {
    pub xy: BinaryFrameAttachments,
    pub xz: BinaryFrameAttachments,
    pub yz: BinaryFrameAttachments,
    /// Physical horizontal-to-vertical canvas ratios in XY, XZ, YZ order. Pixel buffers retain
    /// their requested size; the webview applies this only to presentation and hit geometry.
    pub aspect_ratios: [f64; 3],
    /// Present only for the bounded portable route. Crosshair overlays use this local voxel box
    /// instead of incorrectly treating a chunk-resident pane as the whole dataset.
    pub viewport_origin_xyz: Option<[u64; 3]>,
    pub viewport_dimensions_xyz: Option<[u32; 3]>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnnotationPlacement {
    pub annotation: Annotation,
    /// This is display-only placement data. The session persists only the physical coordinate
    /// in `annotation`; callers must not treat voxel indices as the annotation's authority.
    pub voxel_points: Option<Vec<[u64; 3]>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnnotationPickPayload {
    pub annotation_id: u64,
    /// Physical NGFF distance from the reconstructed camera origin to the selected annotation.
    pub distance: f64,
}

/// Bounded native pick request. Keeping camera, target extent, and physical pixel together
/// prevents a caller from accidentally combining depth from one frame with a ray from another.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnnotationPickRequest {
    pub width: u32,
    pub height: u32,
    pub x: u32,
    pub y: u32,
    pub orbit_x: i32,
    pub orbit_y: i32,
    pub zoom: f32,
}

#[cfg(test)]
mod binary_attachment_tests {
    use super::*;

    #[test]
    fn png_attachment_takes_ownership_without_copy_or_transport_expansion() {
        let bytes = vec![137, 80, 78, 71, 1, 2, 3, 4];
        let pointer = bytes.as_ptr();
        let capacity = bytes.capacity();
        let frame = BinaryFrameAttachments::png(2, 1, bytes);
        assert_eq!(frame.color.as_ptr(), pointer);
        assert_eq!(frame.color.capacity(), capacity);
        assert_eq!(frame.color.len(), 8);
    }

    #[test]
    fn portable_model_has_no_text_transport_owner() {
        let source = include_str!("model.rs");
        for forbidden in [
            ["base", "64::"].concat(),
            ["data:", "image"].concat(),
            ["ray_distance_pfm_", "base", "64"].concat(),
        ] {
            assert!(!source.contains(&forbidden), "transport leak: {forbidden}");
        }
    }
}

/// Bounded input for a native portable draw packet. Pixel extent and Palace controls are kept
/// together with the requested local chunk region so trusted annotation projection cannot be
/// mixed with a volume admission from another frame.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativePortableDrawRequest {
    pub origin_xyz: [u64; 3],
    pub extent_xyz: [u32; 3],
    pub width: u32,
    pub height: u32,
    pub orbit_x: i32,
    pub orbit_y: i32,
    pub zoom: f32,
    /// Camera target in the reference layer, normalized physical XYZ.
    #[serde(default)]
    pub focus_xyz: Option<[f32; 3]>,
    #[serde(default)]
    pub orientation: Option<[f32; 4]>,
}

/// A pick tied to the full camera-complete portable draw request. The native host rebuilds both
/// ray table and depth itself; webview pixel input is limited to one validated physical pixel.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativePortablePickRequest {
    pub draw: NativePortableDrawRequest,
    pub x: u32,
    pub y: u32,
}

/// Scene equivalent of [`NativePortablePickRequest`]. The host reconstructs the ordered scene,
/// its physical world rays, and its paired depth before considering one webview pixel.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativePortableScenePickRequest {
    pub draw: NativePortableDrawRequest,
    pub x: u32,
    pub y: u32,
}

/// Transformed portable scene slices deliberately use the same floor-nearest rule as the
/// portable resample contract. Linear filtering is a separate future policy because it changes
/// integer-label and transfer-function semantics at physical layer boundaries.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PortableSceneSliceSampling {
    FloorNearest,
}

pub const ANNOTATION_PICK_STYLE: OverlayStyle = OverlayStyle {
    point_radius: 0.5,
    line_radius: 0.25,
};

/// Typed landmarks are navigation handles, not data-scaled glyphs. Keep their projected radius
/// legible at fit-to-volume zoom while retaining their exact physical centre and depth.
pub const LANDMARK_MIN_SCREEN_RADIUS: f32 = 6.0;

/// Which renderer produced a route frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RouteRenderer {
    /// The demand-driven Palace scene pass over the whole level.
    Demand,
    /// Palace's static-page DVR over the packet's region.
    Palace,
    /// The native WGPU recorder over the packet's region.
    Native,
}

/// An ordered, explicit renderer policy for one portable scene request.  Execution functions are
/// deliberately single-backend: only this plan owner may advance to another candidate.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RouteBackendFailure {
    pub renderer: RouteRenderer,
    pub kind: super::error::PortableRenderFailureKind,
    pub message: String,
}

impl RouteBackendFailure {
    pub fn internal(renderer: RouteRenderer, message: impl Into<String>) -> Self {
        Self {
            renderer,
            kind: super::error::PortableRenderFailureKind::Internal,
            message: message.into(),
        }
    }

    pub fn from_failure(
        renderer: RouteRenderer,
        failure: super::error::PortableRenderFailure,
    ) -> Self {
        Self {
            renderer,
            kind: failure.kind(),
            message: failure.to_string(),
        }
    }
}

impl std::fmt::Display for RouteBackendFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{:?} renderer rejected the frame: {}",
            self.renderer, self.message
        )
    }
}

impl RouteRenderer {
    pub const fn physical_surfaces_are_integrated(self) -> bool {
        matches!(self, Self::Demand)
    }

    pub const fn backend(self) -> newvolim_render::planner::RenderBackend {
        match self {
            Self::Demand => newvolim_render::planner::RenderBackend::PortableDemandScene,
            Self::Palace => newvolim_render::planner::RenderBackend::PortableStaticScene,
            Self::Native => newvolim_render::planner::RenderBackend::PortableWgpuScene,
        }
    }
}

/// The one frame a route displays for a request: colour, **physical** first-opacity distances,
/// and the physical ray each pixel was marched along.
///
/// Both the render command and the pick command of a route obtain their frame here, so the
/// surface an annotation is tested against is the surface on screen by construction. Before
/// this, the direct route displayed the native recorder's frame whenever annotations were
/// present — the only time a pick matters — while its picker read Palace's page-DVR depth
/// first; and the scene picker read a region-bounded static packet while the scene display
/// rendered the demand-driven frame over the whole level.
pub struct RouteFrame {
    pub attachments: palace_core::gpu::PortableFrameAttachments,
    pub rays: Vec<newvolim_render::PickRay>,
    pub renderer: RouteRenderer,
}

/// Backend attachments plus a typed proof of the scientific overlay groups already consumed.
/// The final compositor extends this proof and verifies it against the admitted composition plan.
pub struct ExecutedRenderReceipt {
    pub attachments: palace_core::gpu::PortableFrameAttachments,
    pub rays: Vec<newvolim_render::PickRay>,
    pub renderer: RouteRenderer,
    pub backend_composition: newvolim_render::ExecutedComposition,
    pub execution: newvolim_render::planner::ExecutedRenderReceipt,
    /// Executor receipt: true only when physical masks/surfaces participated in this backend's
    /// ray march. Callers consume this receipt rather than reconstructing overlay policy.
    pub physical_surfaces_are_integrated: bool,
}

/// Orthogonal slices through the whole base image layer, from the portable session.
///
/// The finest pyramid level whose entire extent fits the four static pages is admitted and
/// sliced on the CPU at the crosshair (given in level-zero voxels, scaled to the level), through
/// the layer's channel transfers — the same slice function the desktop's orthogonal command uses.
/// Nothing here needs Vulkan, so it works on every store the session can open, compressed
/// included. Further layers are not sliced yet.
#[derive(Clone, Debug, PartialEq)]
pub struct PortableOrthogonalSlices {
    /// `(width, height, rgba)` for the XY, XZ and YZ planes, at the chosen level's resolution.
    pub planes: [(u32, u32, Vec<u8>); 3],
    pub level: u32,
    /// The base layer's level-zero extent and the crosshair actually used, in those voxels.
    pub voxel_shape_xyz: [u32; 3],
    pub crosshair_xyz: [u32; 3],
}

#[derive(Clone, Debug, PartialEq)]
pub struct PortableOrthogonalViewSlices {
    pub planes: [(u32, u32, Vec<u8>); 3],
    pub levels: [u32; 3],
    pub voxel_shape_xyz: [u32; 3],
    pub crosshair_xyz: [u32; 3],
    pub pyramid_shapes_xyz: Vec<[u32; 3]>,
}

/// A bounded XY crop composed directly from source chunks for model inference. Bounds use
/// level-zero voxel coordinates and the output is capped while retaining the crop aspect ratio.
#[derive(Clone, Debug, PartialEq)]
pub struct PortableXyCrop {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub level: u32,
    pub origin_xy: [f64; 2],
    pub extent_xy: [f64; 2],
    pub voxel_shape_xyz: [u32; 3],
    pub z: u32,
}
