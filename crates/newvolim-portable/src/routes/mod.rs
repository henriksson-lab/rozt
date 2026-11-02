//! Portable-renderer routes shared by the desktop and the server: session-owned frames,
//! demand-driven scene rendering, picking and the payload contract.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Mutex,
};

use crate::render_budget::{orthogonal_decode_message, MAX_ORTHOGONAL_VIEW_DECODE_BYTES};
use crate::session::{
    portable_scalar_type, LocalLayerRenderRequest, LocalSession, SpatialChunkRegion,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use newvolim_protocol::{Axis3, OrthogonalPlane, PlaneFrame, Xyz};
use newvolim_render::{
    annotation_overlay, pick_annotation_overlays, project_annotation_overlays, AnnotationProjector,
    ColorEncoding, ColorFormat, DepthAttachment, FrameProgress, LayerRenderLimits, OverlayStyle,
    PhysicalExtent, ProjectedAnnotationVertex, RenderTarget,
};
use newvolim_scene::{Annotation, ChannelState, ChannelWindow};
use palace_frame::{
    camera_ray_for_local_zarr, project_point_for_local_zarr, CameraControls, FrameSize,
};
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

/// A single renderer-owned depth sidecar for native annotation selection. At the frame budget
/// this is bounded to 64 MiB, and the complete request tuple prevents reuse across cameras.
#[derive(Clone, Debug, Default)]
pub struct PickableDepthCache {
    pub entry: Option<PickableDepth>,
}

#[derive(Clone, Debug)]
pub struct PickableDepth {
    pub root: PathBuf,
    pub size: FrameSize,
    pub controls: CameraControls,
    pub depth: palace_png::RayDistanceFrame,
}

impl PickableDepthCache {
    pub fn depth_for(
        &self,
        root: &Path,
        size: FrameSize,
        controls: CameraControls,
    ) -> Option<palace_png::RayDistanceFrame> {
        self.entry.as_ref().and_then(|entry| {
            (entry.root == root && entry.size == size && entry.controls == controls)
                .then(|| entry.depth.clone())
        })
    }

    pub fn replace(
        &mut self,
        root: PathBuf,
        size: FrameSize,
        controls: CameraControls,
        depth: Option<&palace_png::RayDistanceFrame>,
    ) {
        self.entry = depth.cloned().map(|depth| PickableDepth {
            root,
            size,
            controls,
            depth,
        });
    }
}

pub fn cache_pickable_depth(
    cache: &Mutex<PickableDepthCache>,
    root: PathBuf,
    size: FrameSize,
    controls: CameraControls,
    attachments: &palace_png::FrameAttachments,
) -> Result<(), String> {
    cache
        .lock()
        .map_err(|_| "desktop depth cache lock was poisoned".to_owned())?
        .replace(root, size, controls, attachments.ray_distance());
    Ok(())
}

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

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FramePayload {
    pub mime_type: &'static str,
    pub width: u32,
    pub height: u32,
    /// Describes the colour PNG and, when supplied, the renderer-owned ray-distance sidecar.
    pub target: RenderTarget,
    pub progress: FrameProgress,
    pub data_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ray_distance_pfm_base64: Option<String>,
}

impl FramePayload {
    pub fn png(width: u32, height: u32, png: Vec<u8>) -> Self {
        let target = RenderTarget::new(
            PhysicalExtent::new(width, height).expect("FramePayload dimensions are validated"),
            ColorFormat::Rgba8Unorm,
            ColorEncoding::Srgb,
            DepthAttachment::None,
        )
        .expect("an sRGB RGBA8 PNG is a valid render target");
        Self {
            mime_type: "image/png",
            width,
            height,
            target,
            progress: FrameProgress::Final,
            data_url: format!("data:image/png;base64,{}", STANDARD.encode(png)),
            ray_distance_pfm_base64: None,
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
            mime_type: "image/png",
            width,
            height,
            target,
            progress: FrameProgress::Final,
            data_url: format!("data:image/png;base64,{}", STANDARD.encode(png)),
            ray_distance_pfm_base64: None,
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
            mime_type: "image/png",
            width,
            height,
            target,
            progress: FrameProgress::Final,
            data_url: format!("data:image/png;base64,{}", STANDARD.encode(png)),
            ray_distance_pfm_base64: Some(
                STANDARD.encode(ray_distance_pfm.expect(
                    "portable frame encoding always preserves its paired depth attachment",
                )),
            ),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OrthogonalPayload {
    pub xy: FramePayload,
    pub xz: FramePayload,
    pub yz: FramePayload,
    /// Physical horizontal-to-vertical canvas ratios in XY, XZ, YZ order. Pixel buffers retain
    /// their requested size; the webview applies this only to presentation and hit geometry.
    pub aspect_ratios: [f64; 3],
    /// Present only for the bounded portable route. Crosshair overlays use this local voxel box
    /// instead of incorrectly treating a chunk-resident pane as the whole dataset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub viewport_origin_xyz: Option<[u64; 3]>,
    #[serde(skip_serializing_if = "Option::is_none")]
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

/// Adapter from persisted physical NGFF annotations to the fitted Palace camera. Palace retains
/// raw `[z, y, x]` array ordering, while the session owns the physical `[x, y, z]` transform.
pub struct DesktopAnnotationProjector<'a> {
    pub session: &'a LocalSession,
    pub root: &'a Path,
    pub size: FrameSize,
    pub controls: CameraControls,
}

impl DesktopAnnotationProjector<'_> {
    pub fn projection(&self, position: [f64; 3]) -> Option<ProjectedAnnotationVertex> {
        let [x, y, z] = self.session.physical_point_voxel_xyz_f64(position).ok()?;
        let spacing = self
            .session
            .portable_level_spacings()
            .ok()?
            .into_iter()
            .next()?;
        let projection = project_point_for_local_zarr(
            self.root,
            self.size,
            self.controls,
            [
                z as f32 * spacing[2],
                y as f32 * spacing[1],
                x as f32 * spacing[0],
            ],
        )
        .ok()??;
        Some(ProjectedAnnotationVertex {
            pixel: projection.pixel,
            ray_distance: projection.ray_distance,
        })
    }
}

impl AnnotationProjector for DesktopAnnotationProjector<'_> {
    fn project(&self, position: [f64; 3]) -> Option<ProjectedAnnotationVertex> {
        self.projection(position)
    }

    fn project_radius(&self, center: [f64; 3], radius: f32) -> Option<f32> {
        let center_projection = self.projection(center)?;
        [
            [radius as f64, 0.0, 0.0],
            [0.0, radius as f64, 0.0],
            [0.0, 0.0, radius as f64],
        ]
        .into_iter()
        .filter_map(|offset| {
            self.projection(std::array::from_fn(|axis| center[axis] + offset[axis]))
        })
        .map(|projection| {
            let dx = projection.pixel[0] - center_projection.pixel[0];
            let dy = projection.pixel[1] - center_projection.pixel[1];
            dx.hypot(dy)
        })
        .reduce(f32::max)
        .filter(|radius| radius.is_finite() && *radius > 0.0)
    }
}

struct FittedAnnotationProjector {
    calibration: newvolim_scene::LayerTransform,
    shape: [u64; 3],
    basis: palace_frame::CameraRayBasis,
    spacing_zyx: [f32; 3],
    size: FrameSize,
}

impl FittedAnnotationProjector {
    fn projection(&self, position: [f64; 3]) -> Option<ProjectedAnnotationVertex> {
        // Calibration is camera-independent. Resolve it once per projection pass rather than
        // rebuilding/inverting the NGFF affine and allocating axis vectors for each of the
        // seven projection queries per graph segment.
        let xyz = self.calibration.world_to_voxel(position);
        if xyz
            .iter()
            .zip(self.shape)
            .any(|(v, n)| !v.is_finite() || *v < 0.0 || *v > n as f64)
        {
            return None;
        }
        let [x, y, z] = xyz;
        let projection = palace_frame::project_point_with_basis(
            self.basis,
            self.size,
            [
                z as f32 * self.spacing_zyx[0],
                y as f32 * self.spacing_zyx[1],
                x as f32 * self.spacing_zyx[2],
            ],
        )?;
        Some(ProjectedAnnotationVertex {
            pixel: projection.pixel,
            ray_distance: projection.ray_distance,
        })
    }
}

impl AnnotationProjector for FittedAnnotationProjector {
    fn project(&self, position: [f64; 3]) -> Option<ProjectedAnnotationVertex> {
        self.projection(position)
    }

    fn project_radius(&self, center: [f64; 3], radius: f32) -> Option<f32> {
        let center_projection = self.projection(center)?;
        [
            [radius as f64, 0.0, 0.0],
            [0.0, radius as f64, 0.0],
            [0.0, 0.0, radius as f64],
        ]
        .into_iter()
        .filter_map(|offset| {
            self.projection(std::array::from_fn(|axis| center[axis] + offset[axis]))
        })
        .map(|projection| {
            (projection.pixel[0] - center_projection.pixel[0])
                .hypot(projection.pixel[1] - center_projection.pixel[1])
        })
        .reduce(f32::max)
        .filter(|radius| radius.is_finite() && *radius > 0.0)
    }
}

mod render;

pub use render::overlays::annotation_placements;
pub use render::overlays::depth_aware_annotation_pick;
#[cfg(test)]
use render::overlays::embedded_graph_ribbons;
pub use render::overlays::empty_scene_frame;
use render::overlays::fitted_session_basis;
use render::overlays::hidden_scene_plan;
pub use render::overlays::palace_annotation_primitives;
use render::overlays::palace_annotation_primitives_for_route;
pub use render::overlays::pick_local_dataset_annotation;
pub use render::overlays::project_session_annotation_records;
pub use render::overlays::project_session_annotation_words;
pub use render::overlays::session_marker_camera;

/// A channel's transfer state as the webview sends it. The scene's own `ChannelState`
/// serializes snake_case; this is the camelCase wire form, converted here so the page and the
/// session never disagree on a field name.
pub use newvolim_protocol::ChannelStateInput;

pub trait ChannelStateInputExt {
    fn into_state(self) -> Result<ChannelState, String>;
}

impl ChannelStateInputExt for ChannelStateInput {
    fn into_state(self) -> Result<ChannelState, String> {
        let isosurface_value = ((self.window_start + self.window_end) * 0.5) as f32;
        Ok(ChannelState {
            enabled: self.enabled,
            color_srgb: self.color_srgb,
            window: ChannelWindow::new(self.window_start, self.window_end)
                .map_err(|error| format!("channel window: {error:?}"))?,
            opacity: self.opacity,
            inverted: self.inverted,
            volume_mode: newvolim_scene::ChannelVolumeMode::Volume,
            isosurface_value,
        })
    }
}

pub use render::projection::layer_world_box;
pub use render::projection::native_portable_camera_draw_for_session;
pub use render::projection::native_portable_draw_for_session;
pub use render::projection::native_portable_scene_camera_draw_for_session;
pub use render::projection::palace_dvr_packet_from_native_camera;
use render::projection::palace_scalar_encoding;
pub use render::projection::palace_scene_slice_rgba;
pub use render::projection::palace_scene_slice_rgba_with_sampling;
pub use render::projection::palace_slice_aspect_ratios;
pub use render::projection::palace_slice_layout_and_channel_pages;
pub use render::projection::palace_slice_layout_and_pages;
pub use render::projection::palace_slice_payload;
pub use render::projection::palace_slice_words_from_admitted_volume;
pub use render::projection::palace_slice_words_from_admitted_volume_with_local_wgpu;
pub use render::projection::palace_slice_words_from_channel_with_local_wgpu;
pub use render::projection::palace_transfer_from_native_camera;
pub use render::projection::palace_transfer_from_native_volume;
pub use render::projection::portable_linear_premultiplied_to_srgb8;
pub(crate) use render::projection::portable_scalar_value;
pub use render::projection::render_palace_portable_camera_draw;
use render::projection::scene_to_source_rows;
use render::projection::source_layer_world_box;

/// Which renderer produced a route's frame. Kept so a test can assert that a pick was tested
/// against the frame the display actually used, not merely against *a* frame.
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
    pub message: String,
}

pub use render::payload::composite_palace_scene_annotations;
pub use render::payload::composite_scene_overlays;
#[cfg(test)]
use render::payload::direct_route_frame;
pub use render::payload::direct_route_frame_with_receipt;
pub use render::payload::direct_route_physical_rays;
pub use render::payload::execute_portable_render_plan;
pub use render::payload::execute_scene_route_frame_for_display_with_markers;
#[cfg(test)]
use render::payload::overlay_camera_controls;
pub use render::payload::palace_annotation_composite_on_adapter;
pub use render::payload::palace_dvr_scene_from_native_camera;
pub use render::payload::pick_in_route_frame;
pub use render::payload::planned_scene_route_frame;
pub use render::payload::render_native_portable_scene_camera_draw_for_session;
pub use render::payload::scene_overlays_need_depth;
pub use render::payload::scene_render_plan;
#[cfg(test)]
pub use render::payload::scene_route_frame;
#[cfg(test)]
pub use render::payload::scene_route_frame_for_display;
#[cfg(test)]
pub use render::payload::scene_route_frame_for_display_with_markers;
#[cfg(test)]
pub use render::payload::scene_route_frame_for_display_with_markers_report;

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

/// Render the scene through renderer-driven demand: the scene pass reports the chunks it misses,
/// the host plans, reads and uploads exactly those, and the frame is complete when no layer
/// reports a miss. Every visible image layer of the scene takes part, each reading its own
/// dataset at its own camera-chosen pyramid level, composited in scene order; the four static
/// page bindings are shared by all of their enabled channels.
pub fn render_demand_driven_scene_camera_draw(
    session: &LocalSession,
    request: NativePortableDrawRequest,
) -> Result<palace_core::gpu::PortableFrameAttachments, String> {
    demand_driven_scene_camera_draw_with_rays(session, request).map(|(frame, _)| frame)
}

/// The demand route's frame together with the physical world rays it marched, one per pixel.
/// A pick against this frame must use these rays: the frame's first-opacity distances are
/// measured from their origins.
pub fn demand_driven_scene_camera_draw_with_rays(
    session: &LocalSession,
    request: NativePortableDrawRequest,
) -> Result<
    (
        palace_core::gpu::PortableFrameAttachments,
        Vec<palace_core::gpu::PortableRayInterval>,
    ),
    String,
> {
    let size = desktop_frame_size(request.width, request.height, 1)?;
    let controls = CameraControls {
        focus_xyz: request.focus_xyz,
        orientation: request.orientation,
        orbit_delta: [request.orbit_x, request.orbit_y],
        zoom: request.zoom,
    }
    .validate()
    .map_err(|error| error.to_string())?;
    // Choose each layer's level from the camera before touching any chunk. Level selection is a
    // per-frame decision and must not mutate the session: the source array and its physical
    // transform are pure functions of the dataset metadata and the level index.
    let mut levels = demand_scene_levels_fitting(session, size, controls)?;
    // The camera's level can need more chunks than the four static pages hold — a large pane
    // over a large volume. Rather than hand the frame to Vulkan, step every layer that still
    // has a coarser level one level up and try again; the frame is then as fine as the pages
    // allow. Only the page bound is retried; any other failure is reported as it is.
    loop {
        match demand_driven_scene_camera_draw_with_rays_at_levels(session, request, &levels) {
            Ok(frame) => return Ok(frame),
            Err(error) if error.starts_with(DEMAND_EXCEEDS_PAGE_BOUND) => {
                let counts = demand_scene_level_counts(session)?;
                match coarsen_levels(&levels, &counts) {
                    Some(coarser) => levels = coarser,
                    None => return Err(format!("{error} at the coarsest levels {levels:?}")),
                }
            }
            Err(error) => return Err(error),
        }
    }
}

/// The camera's levels, stepped coarser up front while a layer's whole level cannot fit the
/// four pages and the camera sees the whole box (zoom ≥ 1): those attempts would be refused
/// after a bootstrap dispatch each, so a frame paid for two or three of them before rendering.
/// Zoomed in, the camera's level stands — the working set may be a fraction of the level, and
/// the loop's own refusal-and-coarsen handles the rest.
pub fn demand_scene_levels_fitting(
    session: &LocalSession,
    size: FrameSize,
    controls: CameraControls,
) -> Result<Vec<u32>, String> {
    let mut levels = demand_scene_levels(session, size, controls)?;
    if controls.zoom < 1.0 {
        return Ok(levels);
    }
    let budget_words = u64::from(newvolim_render::PortablePageSubmission::PAGE_COUNT)
        * newvolim_render::PortablePageSubmission::PAGE_BYTES
        / 4;
    let counts = demand_scene_level_counts(session)?;
    loop {
        let words = demand_scene_whole_level_words(session, &levels)?;
        if words <= budget_words {
            return Ok(levels);
        }
        match coarsen_levels(&levels, &counts) {
            Some(coarser) => levels = coarser,
            None => return Ok(levels),
        }
    }
}

fn demand_scene_whole_level_words(session: &LocalSession, levels: &[u32]) -> Result<u64, String> {
    let requests = session
        .local_layer_render_requests_at_levels(LayerRenderLimits::new(4, 4), levels)
        .map_err(|error| error.to_string())?;
    Ok(requests
        .iter()
        .map(|request| {
            let source = &request.source;
            let voxels: u64 = (0..3).map(|axis| source.spatial_shape(axis)).product();
            voxels.saturating_mul(request.layer.channels.len().max(1) as u64)
        })
        .sum())
}

fn demand_scene_whole_level_may_fit(
    session: &LocalSession,
    levels: &[u32],
) -> Result<bool, String> {
    let budget_words = u64::from(newvolim_render::PortablePageSubmission::PAGE_COUNT)
        * newvolim_render::PortablePageSubmission::PAGE_BYTES
        / 4;
    Ok(demand_scene_whole_level_words(session, levels)? <= budget_words)
}

/// The message prefix the demand route uses when a level's working set exceeds the four static
/// pages; [`demand_driven_scene_camera_draw_with_rays`] retries coarser levels on exactly this.
pub const DEMAND_EXCEEDS_PAGE_BOUND: &str = "demand-driven scene exceeds the portable page bound";

/// Every visible image layer's pyramid level count, in plan order (the order of
/// [`demand_scene_levels`]).
pub fn demand_scene_level_counts(session: &LocalSession) -> Result<Vec<usize>, String> {
    session
        .local_layer_render_requests(LayerRenderLimits::new(4, 4))
        .map_err(|error| error.to_string())?
        .iter()
        .map(|request| {
            session
                .portable_layer_level_spacings(request.layer.layer_id)
                .map(|spacings| spacings.len())
                .map_err(|error| error.to_string())
        })
        .collect()
}

/// One step coarser for every layer that has a coarser level; `None` when no layer does, so a
/// caller cannot loop forever. Layers already at their coarsest level stay there.
pub fn coarsen_levels(levels: &[u32], level_counts: &[usize]) -> Option<Vec<u32>> {
    let mut changed = false;
    let coarser = levels
        .iter()
        .zip(level_counts)
        .map(|(&level, &count)| {
            if (level as usize + 1) < count {
                changed = true;
                level + 1
            } else {
                level
            }
        })
        .collect();
    changed.then_some(coarser)
}

/// The demand route with every layer at one explicit pyramid level. The desktop always lets the
/// camera choose (see [`render_demand_driven_scene_camera_draw`]); a comparison against another
/// renderer needs the level pinned so that a level difference is not mistaken for a renderer
/// difference.
pub fn render_demand_driven_scene_camera_draw_at_level(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    level: u32,
) -> Result<palace_core::gpu::PortableFrameAttachments, String> {
    let layers = session
        .layer_render_plan(LayerRenderLimits::new(4, 4))
        .map_err(|error| error.to_string())?
        .image_layers
        .len();
    demand_driven_scene_camera_draw_with_rays_at_levels(session, request, &vec![level; layers])
        .map(|(frame, _)| frame)
}

/// One image layer's geometry as the demand route needs it: its grid at the chosen level, the
/// level's transform, and its voxel-centred physical box.
struct DemandLayer {
    layer_id: newvolim_scene::LayerId,
    level: u32,
    channels: Vec<newvolim_render::SelectedChannel>,
    dimensions: [u32; 3],
    grid: palace_core::gpu::PortableChunkGrid,
    scalar_type: newvolim_render::PortableScalarType,
    transform: newvolim_scene::LayerTransform,
    minimum: [f32; 3],
    maximum: [f32; 3],
}

/// A scene prepared for the demand route: every visible image layer's geometry, one residency
/// loop per (layer, channel) keyed by a scene-wide ordinal, the transfers, the rays and the
/// scene-wide step and opacity reference. [`assemble_demand_scene`] turns whatever the loops
/// have planned into one shader input; the demand route iterates that with the shader's
/// feedback, and [`full_level_scene_inputs`] plans every chunk up front instead.
pub struct PreparedDemandScene {
    size: FrameSize,
    limits: LayerRenderLimits,
    layers: Vec<DemandLayer>,
    loops: Vec<(usize, u32, u32, palace_core::gpu::PortableResidencyLoop)>,
    transfers: Vec<palace_core::gpu::PortableTransferFunction>,
    owners: Vec<u64>,
    rays: Vec<palace_core::gpu::PortableRayInterval>,
    step: f32,
    opacity_reference: f32,
    surface_events: Vec<Option<palace_core::gpu::PortableSurfaceEvent>>,
    cache_seeded: bool,
}

fn fixed_reference_geometry(
    session: &LocalSession,
) -> Result<(newvolim_scene::LayerTransform, [u32; 3]), String> {
    let dimensions = session
        .summary()
        .voxel_shape_xyz
        .ok_or("reference dataset has no spatial shape")?;
    let dimensions = dimensions
        .map(u32::try_from)
        .into_iter()
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| "reference dimensions exceed renderer range")?;
    let transform = session
        .portable_level_transform(0)
        .map_err(|e| e.to_string())?;
    Ok((transform, [dimensions[0], dimensions[1], dimensions[2]]))
}

pub fn prepare_demand_scene(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    levels: &[u32],
) -> Result<PreparedDemandScene, String> {
    prepare_demand_scene_inner(session, request, levels, true, LayerRenderLimits::new(4, 4))
}

fn prepare_demand_scene_inner(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    levels: &[u32],
    include_rays: bool,
    limits: LayerRenderLimits,
) -> Result<PreparedDemandScene, String> {
    let size = desktop_frame_size(request.width, request.height, 1)?;
    let controls = CameraControls {
        focus_xyz: request.focus_xyz,
        orientation: request.orientation,
        orbit_delta: [request.orbit_x, request.orbit_y],
        zoom: request.zoom,
    }
    .validate()
    .map_err(|error| error.to_string())?;
    session
        .dataset_root()
        .ok_or_else(|| "open a local OME-Zarr dataset before rendering".to_owned())?;
    // The plan's requests, one per visible image layer in scene order, each at its own level.
    let requests = session
        .local_layer_render_requests_at_levels(limits, levels)
        .map_err(|error| error.to_string())?;
    if requests.is_empty() {
        return Err("demand-driven scene rendering needs at least one image layer".into());
    }
    let mut layers = Vec::with_capacity(requests.len());
    let mut total_channels = 0_usize;
    for (request, &level) in requests.iter().zip(levels) {
        let channels = request.layer.channels.clone();
        if channels.is_empty() {
            return Err("demand-driven scene rendering admits layers with enabled channels".into());
        }
        total_channels += channels.len();
        let source = &request.source;
        let dimensions: [u32; 3] = std::array::from_fn(|axis| source.spatial_shape(axis) as u32);
        let chunk_shape: [u32; 3] =
            std::array::from_fn(|axis| source.spatial_chunk_shape(axis) as u32);
        let grid = palace_core::gpu::PortableChunkGrid::new(dimensions, chunk_shape)
            .ok_or("source chunk grid is not admitted")?;
        // The layer occupies the same physical box at every level, so its AABB and the camera
        // rays are independent of which level is resident — but the *transform* must be the
        // chosen level's own, or a coarser array would be rendered at the finest level's extent.
        let transform = session
            .portable_layer_level_transform(request.layer.layer_id, level)
            .map_err(|error| error.to_string())?;
        let (minimum, maximum) = layer_world_box(transform, [0; 3], dimensions);
        layers.push(DemandLayer {
            layer_id: request.layer.layer_id,
            level,
            channels,
            dimensions,
            grid,
            scalar_type: portable_scalar_type(&source.dtype).map_err(|error| error.to_string())?,
            transform,
            minimum,
            maximum,
        });
    }
    if total_channels > palace_core::gpu::PortableResidencyTag::MAX_CHANNELS as usize {
        return Err(format!(
            "demand-driven scene rendering admits at most {} enabled channels across its layers",
            palace_core::gpu::PortableResidencyTag::MAX_CHANNELS
        ));
    }
    // The scene box is the union of the layer boxes; the camera is fitted to the first layer,
    // whose geometry is the scene's reference, and every ray is clipped to the union so a layer
    // outside the reference's box is still marched.
    let scene_minimum: [f32; 3] = std::array::from_fn(|axis| {
        layers
            .iter()
            .map(|layer| layer.minimum[axis])
            .fold(f32::INFINITY, f32::min)
    });
    let scene_maximum: [f32; 3] = std::array::from_fn(|axis| {
        layers
            .iter()
            .map(|layer| layer.maximum[axis])
            .fold(f32::NEG_INFINITY, f32::max)
    });
    let (reference_transform, reference_dimensions) = fixed_reference_geometry(session)?;
    let rays = if include_rays {
        portable_demand_world_rays(
            reference_dimensions,
            size,
            controls,
            reference_transform,
            scene_minimum,
            scene_maximum,
        )?
    } else {
        Vec::new()
    };
    let surface_events = if include_rays {
        let root = session
            .dataset_root()
            .ok_or_else(|| "open a local OME-Zarr dataset before rendering".to_owned())?;
        let physical_surfaces = palace_annotation_primitives(session, &root, size, controls)?
            .into_iter()
            .filter(|primitive| {
                primitive.kind() == palace_core::gpu::ProjectedPrimitiveKind::Triangle
                    && primitive.annotation_id() > (1_u32 << 31)
            })
            .collect::<Vec<_>>();
        if physical_surfaces.is_empty() {
            // An empty event table is the scene contract's compact "no surfaces" form. Building
            // and then cloning one `None` per pixel cost several MiB on every ordinary frame.
            Vec::new()
        } else {
            palace_core::gpu::projected_triangle_surface_events(
                size.width,
                size.height,
                &physical_surfaces,
            )
            .ok_or("physical surface projection exceeds the frame extent")?
        }
    } else {
        Vec::new()
    };
    let nominal_step = layers
        .iter()
        .map(|layer| demand_scene_step_size(layer.transform))
        .fold(f32::INFINITY, f32::min);
    // Half a voxel is the preferred sampling rate, but the portable shader deliberately bounds
    // every ray to MAX_DVR_SAMPLES_PER_RAY.  A long oblique ray through an anisotropic volume can
    // exceed that bound at a fine pyramid level even though the camera, pages and volume are all
    // otherwise valid.  Fit only those frames to the bound rather than rejecting the whole
    // packet.  This is based on the actual clipped camera rays, so ordinary views retain the
    // nominal half-voxel step and empty pixels do not make sampling coarser.
    let step = demand_scene_step_fitting_rays(nominal_step, &rays);
    let opacity_reference = scene_opacity_reference(
        session,
        std::array::from_fn(|axis| (scene_maximum[axis] - scene_minimum[axis]).abs()),
    )?;

    // One residency loop per (layer, channel), numbered by a scene-wide ordinal: every
    // demand-resident channel resolves through one page table and one request table, so the
    // ordinal is what keeps two layers' chunks — or two channels' — from colliding on a key,
    // and owner ranges are spaced by it so no two pages can alias.
    let mut loops = Vec::new();
    let mut transfers = Vec::new();
    let mut owners = Vec::new();
    let mut ordinal = 0_u32;
    let mut cache_seeded = false;
    for (layer_index, layer) in layers.iter().enumerate() {
        for channel in &layer.channels {
            let tag = palace_core::gpu::PortableResidencyTag::compose(ordinal, layer.level)
                .ok_or_else(|| "source level is outside the portable residency key".to_owned())?;
            let owner_base = 1 + u64::from(ordinal) * DEMAND_SCENE_OWNERS_PER_CHANNEL;
            let mut residency = palace_core::gpu::PortableResidencyLoop::new(
                tag,
                layer.grid,
                owner_base,
                4_096,
                16,
                DEMAND_SCENE_MAX_ITERATIONS,
            )
            .ok_or_else(|| "demand-driven residency loop could not be started".to_owned())?;
            if let Some(plan) = session
                .most_recent_packed_plan(layer.layer_id, layer.level, channel.source_index)
                .map_err(|error| error.to_string())?
            {
                if residency.seed_plan(&plan).is_some() {
                    cache_seeded = true;
                }
            }
            loops.push((layer_index, channel.source_index, tag, residency));
            transfers.push(palace_transfer_from_channel_state(&channel.state)?);
            owners.push(owner_base);
            ordinal += 1;
        }
    }
    Ok(PreparedDemandScene {
        size,
        limits,
        layers,
        loops,
        transfers,
        owners,
        rays,
        step,
        opacity_reference,
        surface_events,
        cache_seeded,
    })
}

/// One shader input from whatever the loops have planned: read and bind each channel's planned
/// pages, build the shared residency map, and assemble the ordered layers. The four static page
/// bindings are shared by every channel of every layer, so each channel's pages sit at its own
/// offset and the total is checked before anything is rendered.
pub fn assemble_demand_scene(
    session: &LocalSession,
    scene: &PreparedDemandScene,
) -> Result<
    (
        palace_core::gpu::PortableDvrSceneFrameInput,
        palace_core::gpu::PortablePageTable,
    ),
    String,
> {
    let mut table = palace_core::gpu::PortablePageTable::new(4_096, 16)
        .ok_or("demand-driven residency map could not be built")?;
    let mut bound_pages = 0_usize;
    let mut scene_layers = Vec::with_capacity(scene.layers.len());
    let mut loop_index = 0_usize;
    for layer in &scene.layers {
        let mut scene_channels = Vec::with_capacity(layer.channels.len());
        for selected in &layer.channels {
            let (_, source_index, tag, residency) = &scene.loops[loop_index];
            table
                .insert_plan(residency.plan())
                .ok_or("two demand-resident channels collided in one residency map")?;
            let pages = demand_scene_layer_pages(
                session,
                scene.limits,
                layer.layer_id,
                layer.level,
                residency,
                *source_index,
                scene.owners[loop_index],
            )?;
            // The page plan already gives exact chunk spans. Record decoded per-chunk bounds in
            // the same hash slots as residency so isosurfaces can conservatively reject chunks
            // that cannot cross their threshold. This is derived from the words actually bound
            // for this frame, so cache reuse cannot leave stale acceleration metadata behind.
            let ranges = session
                .packed_plan_scalar_ranges(
                    layer.layer_id,
                    layer.level,
                    *source_index,
                    residency.plan(),
                    &pages,
                    layer.scalar_type,
                )
                .map_err(|error| error.to_string())?;
            let chunk_range_skipping = selected.state.volume_mode
                == newvolim_scene::ChannelVolumeMode::Isosurface
                // On small working sets the additional range lookup costs more than the saved
                // scalar fetches even when most chunks are empty. DDA skipping is admitted only
                // for a genuinely large sparse set, where crossing chunk interiors dominates.
                && ranges.len() >= 64
                && ranges
                    .iter()
                    .flatten()
                    .filter(|range| {
                        range[1] < selected.state.isosurface_value
                            || range[0] >= selected.state.isosurface_value
                    })
                    .count()
                    * 20
                    >= ranges.len() * 19;
            for (chunk, range) in residency.plan().chunks().iter().zip(ranges) {
                if let Some([minimum, maximum]) = range {
                    let key = palace_core::gpu::PortableFeedbackKey::new(chunk.chunk_index, *tag)
                        .ok_or("planned chunk has an invalid residency key")?;
                    table
                        .set_scalar_range(key, minimum, maximum)
                        .ok_or("planned chunk range has no residency entry")?;
                }
            }
            bound_pages += pages.len();
            if bound_pages > palace_core::gpu::PortableDvrPageFrameInput::MAX_PAGES {
                return Err(format!(
                    "demand-driven scene needs {bound_pages} static pages, beyond the portable bound"
                ));
            }
            let volume = palace_core::gpu::PortableDvrVolumeLevel::new_demand_resident(
                layer.dimensions,
                source_layer_world_box(layer.transform, [0; 3], layer.dimensions).0,
                source_layer_world_box(layer.transform, [0; 3], layer.dimensions).1,
                pages,
            )
            .ok_or("demand-driven scene volume is invalid")?;
            let mode = match selected.state.volume_mode {
                newvolim_scene::ChannelVolumeMode::Volume => {
                    palace_core::gpu::PortableDvrChannelMode::Volume
                }
                newvolim_scene::ChannelVolumeMode::Isosurface => {
                    palace_core::gpu::PortableDvrChannelMode::Isosurface
                }
            };
            scene_channels.push(
                palace_core::gpu::PortableDvrSceneChannel::with_residency(
                    volume,
                    scene.transfers[loop_index].clone(),
                    palace_core::gpu::PortableDvrSceneResidency::new(
                        layer.grid.chunk_shape_xyz(),
                        *tag,
                    )
                    .ok_or("residency tag is outside the portable key")?,
                )
                .with_scalar_encoding(palace_scalar_encoding(layer.scalar_type))
                .with_render_mode(mode, selected.state.isosurface_value)
                .with_chunk_range_skipping(chunk_range_skipping)
                .with_scene_to_source(scene_to_source_rows(layer.transform)?)
                .ok_or("demand scene channel has invalid rigid placement")?,
            );
            loop_index += 1;
        }
        scene_layers.push(
            palace_core::gpu::PortableDvrSceneLayer::new(scene_channels)
                .ok_or("demand-driven scene layer is invalid")?,
        );
    }
    let input = palace_core::gpu::PortableDvrSceneFrameInput::new(
        scene.size.width,
        scene.size.height,
        scene_layers,
        scene.rays.clone(),
        scene.step,
        scene.opacity_reference,
    )
    .and_then(|input| {
        if scene.surface_events.is_empty() {
            Some(input)
        } else {
            input.with_surface_events(scene.surface_events.clone())
        }
    })
    .ok_or("demand-driven scene packet is not admitted")?;
    Ok((input, table))
}

pub fn demand_driven_scene_camera_draw_with_rays_at_levels(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    levels: &[u32],
) -> Result<
    (
        palace_core::gpu::PortableFrameAttachments,
        Vec<palace_core::gpu::PortableRayInterval>,
    ),
    String,
> {
    // A camera at or beyond the fitted distance sees the whole level. The level chooser has
    // already coarsened it to the page budget, so plan every chunk directly and dispatch once.
    // The ordinary feedback loop remains for close views, where only a fraction may fit.
    if request.zoom >= 1.0 || demand_scene_whole_level_may_fit(session, levels)? {
        match full_level_scene_inputs(session, request, levels) {
            Ok((input, table, rays)) => {
                let (frame, _, requests) =
                    palace_annotated_scene_on_adapter(session, request, &input, Some(&table))?;
                if requests.iter().any(|word| *word != u32::MAX) {
                    return Err("full-level scene render reported a missing chunk".into());
                }
                return Ok((frame, rays));
            }
            Err(error) if error.starts_with(DEMAND_EXCEEDS_PAGE_BOUND) => {}
            Err(error) => return Err(error),
        }
    }
    demand_scene_feedback_at_levels(session, request, levels)
}

fn demand_scene_feedback_at_levels(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    levels: &[u32],
) -> Result<
    (
        palace_core::gpu::PortableFrameAttachments,
        Vec<palace_core::gpu::PortableRayInterval>,
    ),
    String,
> {
    let mut scene = prepare_demand_scene(session, request, levels)?;
    // Probe a subset of the exact full-size rays before paying for a full feedback pass. If
    // these rays alone need more than four pages, the full pass cannot fit either. A probe
    // that fits changes nothing: the ordinary full-size feedback still decides the frame.
    if sparse_feedback_exceeds_page_bound(session, &scene)? {
        return Err(format!(
            "{DEMAND_EXCEEDS_PAGE_BOUND}: sampled rays alone exceed four pages"
        ));
    }
    let mut pass = 0_usize;
    while pass <= DEMAND_SCENE_MAX_ITERATIONS {
        pass += 1;
        let (input, table) = assemble_demand_scene(session, &scene)?;
        let requests = palace_demand_scene_feedback_on_adapter(session, &input, &table)
            .ok_or("demand-driven scene render needs an eligible WGPU adapter")?;

        // Route each recorded key back to the (layer, channel) whose ordinal it carries.
        let mut per_loop = vec![Vec::new(); scene.loops.len()];
        for packed in requests.into_iter().filter(|word| *word != u32::MAX) {
            let key =
                palace_core::gpu::PortableFeedbackKey::new(packed & 0x00ff_ffff, packed >> 24)
                    .ok_or("scene shader recorded an invalid chunk key")?;
            let ordinal = palace_core::gpu::PortableResidencyTag::channel(key.level()) as usize;
            per_loop
                .get_mut(ordinal)
                .ok_or("scene shader recorded a key for an unadmitted channel")?
                .push(key);
        }
        // The frame is finished only when *every* channel of every layer reported no misses.
        let mut complete = true;
        let mut retry_without_seed = false;
        for ((_, _, _, residency), keys) in scene.loops.iter_mut().zip(per_loop) {
            match residency
                .absorb(keys)
                .ok_or("scene shader demanded a chunk outside its own channel")?
            {
                palace_core::gpu::PortableResidencyStep::Complete => {}
                palace_core::gpu::PortableResidencyStep::Planned => complete = false,
                // A working set beyond the portable bound is a deterministic Vulkan fallback, and
                // an exhausted or desynchronized loop must not be presented as a finished frame.
                palace_core::gpu::PortableResidencyStep::ExceedsPortableBound {
                    required_pages,
                } => {
                    if scene.cache_seeded {
                        retry_without_seed = true;
                        break;
                    }
                    return Err(format!(
                        "{DEMAND_EXCEEDS_PAGE_BOUND}: {required_pages} pages needed"
                    ));
                }
                other => return Err(format!("demand-driven scene stopped: {other:?}")),
            }
        }
        if retry_without_seed {
            // Cached residency is only a latency hint. If its union with the new camera's demand
            // does not fit, rediscover from an empty plan; cache history must never force a
            // coarser level or change frame correctness.
            for (_, _, _, residency) in &mut scene.loops {
                residency.reset();
            }
            scene.cache_seeded = false;
            pass = 0;
            continue;
        }
        if complete {
            // Feedback passes intentionally never map their frame-sized output. Once residency
            // is complete, execute exactly one presentation pass and read its colour/depth.
            let (frame, _, final_requests) =
                palace_annotated_scene_on_adapter(session, request, &input, Some(&table))?;
            if final_requests.iter().any(|word| *word != u32::MAX) {
                return Err("complete residency changed before presentation".into());
            }
            return Ok((frame, scene.rays));
        }
    }
    Err("demand-driven scene exceeded its iteration budget".into())
}

fn sparse_feedback_exceeds_page_bound(
    session: &LocalSession,
    scene: &PreparedDemandScene,
) -> Result<bool, String> {
    const STRIDE: u32 = 8;
    let (input, table) = assemble_demand_scene(session, scene)?;
    let width = scene.size.width.div_ceil(STRIDE);
    let height = scene.size.height.div_ceil(STRIDE);
    let original_rays = input.rays();
    let rays = (0..height)
        .flat_map(|y| {
            (0..width)
                .map(move |x| original_rays[(y * STRIDE * scene.size.width + x * STRIDE) as usize])
        })
        .collect();
    let sampled = palace_core::gpu::PortableDvrSceneFrameInput::new(
        width,
        height,
        input.layers().to_vec(),
        rays,
        input.step_size(),
        input.opacity_reference(),
    )
    .ok_or("sparse feedback scene is not admitted")?;
    let requests = palace_demand_scene_feedback_on_adapter(session, &sampled, &table)
        .ok_or("sparse feedback needs an eligible WGPU adapter")?;
    let keys: Vec<_> = requests
        .into_iter()
        .filter(|word| *word != u32::MAX)
        .map(|packed| {
            palace_core::gpu::PortableFeedbackKey::new(packed & 0x00ff_ffff, packed >> 24)
                .ok_or("sparse feedback returned an invalid chunk key")
        })
        .collect::<Result<_, _>>()?;
    let mut pages = 0_usize;
    for (layer_index, _, tag, _) in &scene.loops {
        let channel_keys = keys.iter().copied().filter(|key| key.level() == *tag);
        let outcome = palace_core::gpu::PortableChunkPlan::from_demand(
            *tag,
            scene.layers[*layer_index].grid,
            channel_keys,
            1,
        )
        .ok_or("sparse feedback returned a chunk outside its level")?;
        pages += match outcome {
            palace_core::gpu::PortableChunkPlanOutcome::Planned(plan) => plan.page_owners().len(),
            palace_core::gpu::PortableChunkPlanOutcome::ExceedsPortableBound { required_pages } => {
                required_pages
            }
        };
        if pages > palace_core::gpu::PortableDvrPageFrameInput::MAX_PAGES {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The scene with **every** chunk of every layer's level planned up front, no feedback needed:
/// the shader input a host without this recorder — the browser — can render in one dispatch. A
/// level whose chunks exceed the four-page budget is refused (`ExceedsPortableBound`) rather
/// than partially resident; the caller chooses a coarser level.
pub fn full_level_scene_inputs(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    levels: &[u32],
) -> Result<
    (
        palace_core::gpu::PortableDvrSceneFrameInput,
        palace_core::gpu::PortablePageTable,
        Vec<palace_core::gpu::PortableRayInterval>,
    ),
    String,
> {
    let mut scene = prepare_demand_scene(session, request, levels)?;
    for (layer_index, _, tag, residency) in scene.loops.iter_mut() {
        // `prepare_demand_scene` may seed an exact recent working set so camera-local demand can
        // converge in one validation pass. Full-level planning is different: the complete set is
        // authoritative, not feedback. Rebuild that plan from empty so feeding the already-seeded
        // keys cannot be mistaken for a shader requesting resident chunks (Desynchronized).
        // Page assembly below still finds and reuses the cached pages by the resulting exact plan.
        residency.reset();
        let grid = scene.layers[*layer_index].grid;
        let counts = grid.counts_xyz();
        let keys = (0..counts[0] * counts[1] * counts[2])
            .map(|index| {
                palace_core::gpu::PortableFeedbackKey::new(index, *tag)
                    .ok_or_else(|| "a level's chunk index exceeds the portable key".to_owned())
            })
            .collect::<Result<Vec<_>, _>>()?;
        match residency
            .absorb(keys)
            .ok_or("full-level planning demanded a chunk outside its own channel")?
        {
            palace_core::gpu::PortableResidencyStep::Planned
            | palace_core::gpu::PortableResidencyStep::Complete => {}
            palace_core::gpu::PortableResidencyStep::ExceedsPortableBound { required_pages } => {
                return Err(format!(
                    "{DEMAND_EXCEEDS_PAGE_BOUND}: {required_pages} pages needed"
                ));
            }
            other => return Err(format!("full-level planning stopped: {other:?}")),
        }
    }
    let (input, table) = assemble_demand_scene(session, &scene)?;
    Ok((input, table, scene.rays))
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

pub use render::slices::portable_orthogonal_slice_pngs;
pub use render::slices::portable_orthogonal_slice_pngs_for_view;
pub use render::slices::portable_orthogonal_slices;
pub use render::slices::portable_orthogonal_slices_for_view;
pub use render::slices::portable_plane_crop_rgba;
pub use render::slices::portable_plane_line_profile;
pub use render::slices::portable_pyramid_shapes_xyz;
pub use render::slices::portable_xy_crop_rgba;
pub use render::slices::portable_xy_line_profile;
pub use render::slices::rgba_over_black_rgb;

#[derive(Clone, Debug, PartialEq)]
pub struct PortableOrthogonalViewSlices {
    pub planes: [(u32, u32, Vec<u8>); 3],
    pub levels: [u32; 3],
    pub voxel_shape_xyz: [u32; 3],
    pub crosshair_xyz: [u32; 3],
    pub pyramid_shapes_xyz: Vec<[u32; 3]>,
}

/// One point along a temporary XY intensity profile. Coordinates and distance are expressed in
/// level-zero voxel units so the plot keeps the same scale regardless of the sampled pyramid.
pub use newvolim_protocol::{LineProfile, ProfileChannel, ProfileSample};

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

/// Render one screen-sized orthogonal viewport. Pyramid selection is based on physical output
/// pixels, while only chunks intersecting the visible rectangle and cut plane are decoded.
#[cfg(test)]
use render::plan::{check_orthogonal_view_decode, plan_orthogonal_view_plane};
use render::plan::{
    plan_orthogonal_views_within_budget, portable_orthogonal_view_plane,
    render_orthogonal_view_plane,
};

pub use render::demand::demand_scene_layer_level;
pub use render::demand::demand_scene_level;
pub use render::demand::demand_scene_levels;
pub use render::demand::demand_scene_plan;
pub use render::demand::demand_scene_plan_only;
pub use render::demand::full_level_scene_inputs_fitting;
pub use render::demand::layer_chunk_native;
pub use render::demand::layer_chunk_native_plane;
pub use render::demand::layer_chunk_words;
pub use render::demand::source_chunk_plan_only;

/// Owner identifiers reserved per channel, so two channels' planned pages can never alias.
pub const DEMAND_SCENE_OWNERS_PER_CHANNEL: u64 = 1_000_000;

/// The scene's opacity reference: the geometric default scaled by the session's depth scale,
/// so both the demand route and the direct route see through the volume as far as the user
/// asked. Every frame route takes its reference from here.
pub fn scene_opacity_reference(
    session: &LocalSession,
    extent_physical: [f32; 3],
) -> Result<f32, String> {
    Ok(portable_opacity_reference(extent_physical)? * session.depth_scale())
}

pub fn portable_opacity_reference(extent_physical: [f32; 3]) -> Result<f32, String> {
    let diagonal = extent_physical
        .iter()
        .map(|value| value * value)
        .sum::<f32>()
        .sqrt();
    (diagonal.is_finite() && diagonal > 0.0)
        .then_some(diagonal / 256.0)
        .ok_or_else(|| "layer has no measurable physical diagonal".to_owned())
}

pub const DEMAND_SCENE_MAX_ITERATIONS: usize = 24;

/// Read and assemble whatever one layer's channel loop has planned so far, from that layer's
/// own dataset at its own level. Before anything is planned there is nothing to bind, so one
/// placeholder word stands in — no residency lookup can reach it.
pub fn demand_scene_layer_pages(
    session: &LocalSession,
    limits: LayerRenderLimits,
    layer_id: newvolim_scene::LayerId,
    level: u32,
    residency: &palace_core::gpu::PortableResidencyLoop,
    channel: u32,
    owner_base: u64,
) -> Result<Vec<palace_core::gpu::PortableTensorPage>, String> {
    if residency.plan().chunks().is_empty() {
        // The placeholder still needs this channel's own owner: page owners must not alias across
        // the whole scene, so a shared placeholder owner makes a multi-channel bootstrap frame
        // unadmittable.
        return Ok(vec![palace_core::gpu::PortableTensorPage::new(
            owner_base,
            vec![0],
        )
        .ok_or("placeholder page is not admitted")?]);
    }
    if let Some(pages) = session
        .packed_pages_for_plan(layer_id, level, channel, residency.plan())
        .map_err(|error| error.to_string())?
    {
        return Ok(pages);
    }
    // Chunk words from the session cache (disk only for chunks no frame has read), placed by
    // the shared page assembler the browser uses too.
    let indices: Vec<u32> = residency
        .plan()
        .chunks()
        .iter()
        .map(|chunk| chunk.chunk_index)
        .collect();
    let words = session
        .layer_chunk_words_cached(limits, layer_id, level, channel, &indices)
        .map_err(|error| error.to_string())?;
    let by_index: std::collections::HashMap<u32, &[u32]> = indices
        .iter()
        .copied()
        .zip(words.iter().map(|words| words.as_slice()))
        .collect();
    let words = newvolim_residency::assemble_pages(residency.plan(), |index| {
        by_index.get(&index).copied()
    })?;
    let pages: Vec<_> = words
        .into_iter()
        .zip(residency.plan().page_owners())
        .map(|(words, owner)| {
            palace_core::gpu::PortableTensorPage::new(*owner, words)
                .ok_or_else(|| "planned page exceeds the portable page bound".to_owned())
        })
        .collect::<Result<_, _>>()?;
    session
        .remember_packed_pages(layer_id, level, channel, residency.plan(), &pages)
        .map_err(|error| error.to_string())?;
    Ok(pages)
}

/// Physical step size: half the finest voxel spacing, matching the existing scene adapter.
pub fn demand_scene_step_size(transform: newvolim_scene::LayerTransform) -> f32 {
    transform
        .scale
        .iter()
        .map(|value| value.abs() as f32 * 0.5)
        .filter(|value| value.is_finite() && *value > 0.0)
        .fold(f32::INFINITY, f32::min)
}

fn demand_scene_step_fitting_rays(
    nominal_step: f32,
    rays: &[palace_core::gpu::PortableRayInterval],
) -> f32 {
    let longest = rays
        .iter()
        .map(|ray| (ray.far() - ray.near()).max(0.0))
        .fold(0.0_f32, f32::max);
    let bounded =
        longest / palace_core::gpu::PortableTransferFunction::MAX_DVR_SAMPLES_PER_RAY as f32;
    // Leave a few ulps of headroom: `ceil(span / step)` is the admission check and division can
    // otherwise round just above the integer limit on a boundary case.
    nominal_step.max(bounded * (1.0 + 4.0 * f32::EPSILON))
}

fn portable_world_camera(
    session: &LocalSession,
    request: NativePortableDrawRequest,
) -> Result<palace_core::gpu::world_annotation::WorldAnnotationCamera, String> {
    let controls = CameraControls {
        focus_xyz: request.focus_xyz,
        orientation: request.orientation,
        orbit_delta: [request.orbit_x, request.orbit_y],
        zoom: request.zoom,
    }
    .validate()
    .map_err(|e| e.to_string())?;
    let (basis, spacing) = fitted_session_basis(session, controls)?;
    let calibration = session
        .portable_level_transform(0)
        .map_err(|e| e.to_string())?;
    let origin = calibration.world_to_voxel([0.; 3]);
    let radius_axes_zyx = std::array::from_fn(|k| {
        let mut axis = [0.; 3];
        axis[k] = 1.;
        let point = calibration.world_to_voxel(axis);
        std::array::from_fn(|j| (point[2 - j] - origin[2 - j]) as f32 * spacing[2 - j])
    });
    let camera = palace_core::gpu::world_annotation::WorldAnnotationCamera {
        origin_zyx: basis.origin,
        forward_zyx: basis.forward,
        right_zyx: basis.right,
        up_zyx: basis.up,
        focal_scale: basis.focal_scale,
        radius_axes_zyx,
    };
    camera.validate()?;
    Ok(camera)
}

fn palace_annotated_scene_on_adapter(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    scene: &palace_core::gpu::PortableDvrSceneFrameInput,
    table: Option<&palace_core::gpu::PortablePageTable>,
) -> Result<
    (
        palace_core::gpu::PortableFrameAttachments,
        Vec<u32>,
        Vec<u32>,
    ),
    String,
> {
    #[cfg(not(feature = "gpu-runtime"))]
    {
        let _ = (session, request, scene, table);
        return Err("GPU runtime capability is not compiled".into());
    }
    #[cfg(feature = "gpu-runtime")]
    let recorder = session
        .portable_recorder()
        .ok_or("scene presentation needs an eligible WGPU adapter")?;
    #[cfg(feature = "gpu-runtime")]
    let vectors = session
        .portable_world_annotations()
        .filter(|_| session.portable_annotation_fusion_enabled())
        .map(|p| Ok::<_, String>((p, portable_world_camera(session, request)?, table.is_some())))
        .transpose()?;
    #[cfg(feature = "gpu-runtime")]
    if vectors.is_some() || session.prepared_scene_overlay().is_some() {
        recorder.record_dvr_scene_with_overlays(
            scene,
            table,
            4096,
            16,
            vectors,
            session.prepared_scene_overlay(),
        )
    } else {
        recorder.record_dvr_scene_frame_with_residency(scene, table, 4096, 16)
    }
}

pub fn palace_demand_scene_on_adapter(
    session: &LocalSession,
    scene: &palace_core::gpu::PortableDvrSceneFrameInput,
    page_table: &palace_core::gpu::PortablePageTable,
) -> Option<(
    palace_core::gpu::PortableFrameAttachments,
    Vec<u32>,
    Vec<u32>,
)> {
    #[cfg(feature = "gpu-runtime")]
    {
        return session
            .portable_recorder()?
            .record_dvr_scene_frame_with_residency(scene, Some(page_table), 4_096, 16)
            .ok();
    }
    #[cfg(not(feature = "gpu-runtime"))]
    {
        let _ = (session, scene, page_table);
        None
    }
}

pub fn palace_demand_scene_feedback_on_adapter(
    session: &LocalSession,
    scene: &palace_core::gpu::PortableDvrSceneFrameInput,
    page_table: &palace_core::gpu::PortablePageTable,
) -> Option<Vec<u32>> {
    #[cfg(feature = "gpu-runtime")]
    {
        return session
            .portable_recorder()?
            .record_dvr_scene_feedback_with_residency(scene, Some(page_table), 4_096, 16)
            .ok();
    }
    #[cfg(not(feature = "gpu-runtime"))]
    {
        let _ = (session, scene, page_table);
        None
    }
}

/// Physical world rays for a level-independent layer box, at voxel origin zero.
///
/// Rays are clipped to the layer's physical AABB, and a ray that misses it becomes a degenerate
/// `near == far` interval — the same rule the region-based adapter uses. Without clipping, an
/// unbounded `far` would exceed the admitted sample count for every pixel and the whole packet
/// would be refused.
pub fn portable_demand_world_rays(
    dimensions_xyz: [u32; 3],
    size: FrameSize,
    controls: CameraControls,
    transform: newvolim_scene::LayerTransform,
    minimum: [f32; 3],
    maximum: [f32; 3],
) -> Result<Vec<palace_core::gpu::PortableRayInterval>, String> {
    // Derive the camera from the admitted layer's own geometry rather than by re-opening the
    // dataset. Palace's file-opening camera helper is three-dimensional, so a source with a
    // channel axis cannot be opened through it at all; the camera only needs ZYX dimensions and
    // spacing, and `camera_ray_for_geometry` is proven to fit the identical camera.
    //
    // The physical box is level-invariant, so an admitted coarser level's dimensions paired with
    // that level's spacing fit the same camera as level zero.
    let dimensions_zyx = [dimensions_xyz[2], dimensions_xyz[1], dimensions_xyz[0]];
    let spacing_zyx = [
        transform.scale[2].abs() as f32,
        transform.scale[1].abs() as f32,
        transform.scale[0].abs() as f32,
    ];
    let count = (size.width as usize)
        .checked_mul(size.height as usize)
        .ok_or_else(|| "demand-driven ray count overflows usize".to_owned())?;
    // Fit once and expand directly into clipped world rays. Independent scanline groups can
    // run on native worker threads; each group keeps pixel order, preserving the exact ray
    // words used by the browser plan and the single-pixel path.
    let basis = palace_frame::camera_ray_basis_for_geometry(dimensions_zyx, spacing_zyx, controls)
        .map_err(|error| error.to_string())?;
    #[cfg(not(target_arch = "wasm32"))]
    if count >= 65_536 {
        let workers = std::thread::available_parallelism()
            .map(|count| count.get().min(8))
            .unwrap_or(1);
        if workers > 1 {
            let rows_per_worker = (size.height as usize).div_ceil(workers);
            return std::thread::scope(|scope| {
                let mut handles = Vec::new();
                for start in (0..size.height).step_by(rows_per_worker) {
                    let end = start
                        .saturating_add(rows_per_worker as u32)
                        .min(size.height);
                    handles.push(scope.spawn(move || {
                        demand_world_ray_rows(basis, size, transform, minimum, maximum, start, end)
                    }));
                }
                let mut rays = Vec::with_capacity(count);
                for handle in handles {
                    rays.extend(
                        handle
                            .join()
                            .map_err(|_| "demand ray worker panicked".to_owned())??,
                    );
                }
                Ok(rays)
            });
        }
    }
    demand_world_ray_rows(basis, size, transform, minimum, maximum, 0, size.height)
}

fn demand_world_ray_rows(
    basis: palace_frame::CameraRayBasis,
    size: FrameSize,
    transform: newvolim_scene::LayerTransform,
    minimum: [f32; 3],
    maximum: [f32; 3],
    start: u32,
    end: u32,
) -> Result<Vec<palace_core::gpu::PortableRayInterval>, String> {
    use palace_core::{data::Vector, dim::D3};
    let forward: Vector<D3, f32> = basis.forward.into();
    let right: Vector<D3, f32> = basis.right.into();
    let up: Vector<D3, f32> = basis.up.into();
    let aspect = size.width as f32 / size.height as f32;
    let mut rays = Vec::with_capacity((end - start) as usize * size.width as usize);
    for y in start..end {
        let vertical = 1.0 - (2.0 * (y as f32 + 0.5) / size.height as f32);
        for x in 0..size.width {
            let horizontal = (2.0 * (x as f32 + 0.5) / size.width as f32) - 1.0;
            let direction = (forward
                + right.scale(horizontal * aspect * basis.focal_scale)
                + up.scale(vertical * basis.focal_scale))
            .normalized();
            let ray = palace_frame::CameraRay {
                origin: basis.origin,
                direction: [direction[0], direction[1], direction[2]],
            };
            let ray = demand_world_ray_from_camera(ray, transform)?;
            rays.push(demand_clipped_ray(ray, minimum, maximum)?);
        }
    }
    Ok(rays)
}

/// One physical world ray for a pixel, **unclipped**.
///
/// Shared by the frame's ray table and by level selection so the two cannot disagree about the
/// camera. Palace returns its ray in ZYX voxel coordinates, so the axis swap and the
/// voxel-to-world mapping both belong here rather than being repeated at each call site — getting
/// either wrong silently compares a ray in one space against a box in another.
///
/// Clipping is the caller's step, and deliberately so. Two neighbouring rays clipped to the same
/// box generally have *different* near distances, and `portable_pixel_footprint` measures both
/// rays at one shared distance; handing it independently clipped rays makes the measurement
/// unrepresentable for whichever ray enters later.
pub fn demand_world_ray(
    dimensions_zyx: [u32; 3],
    spacing_zyx: [f32; 3],
    transform: newvolim_scene::LayerTransform,
    size: FrameSize,
    controls: CameraControls,
    pixel: [u32; 2],
) -> Result<palace_core::gpu::PortableRayInterval, String> {
    let ray =
        palace_frame::camera_ray_for_geometry(dimensions_zyx, spacing_zyx, size, controls, pixel)
            .map_err(|error| error.to_string())?;
    demand_world_ray_from_camera(ray, transform)
}

/// The ZYX-voxel to XYZ-physical conversion, shared by the single-ray and whole-frame paths.
/// A fitted Palace camera ray as a physical world ray of the admitted layer.
///
/// Palace fits its camera in **physical** units: `CameraState::for_volume` places the eye 1.5
/// diagonals from the centre of `spacing × dimensions`, and the ray's direction is a unit vector
/// in that frame. The frame has voxel `i` centred at `i × spacing` and no translation, which is
/// exactly NGFF's `translation + i × scale` minus its translation — so the world ray is the
/// Palace ray plus the layer translation, and the scale must **not** be applied again. It was,
/// until the first real Palace depth surface exposed it: on the anisotropic fixture the eye was
/// scaled 0.26× into a corner of the box and every ray hit.
pub fn demand_world_ray_from_camera(
    ray: palace_frame::CameraRay,
    transform: newvolim_scene::LayerTransform,
) -> Result<palace_core::gpu::PortableRayInterval, String> {
    let origin_xyz = [ray.origin[2], ray.origin[1], ray.origin[0]];
    let direction = [ray.direction[2], ray.direction[1], ray.direction[0]];
    let origin = std::array::from_fn(|axis| {
        (f64::from(origin_xyz[axis]) + transform.translation[axis]) as f32
    });
    palace_core::gpu::PortableRayInterval::new(origin, direction, 0.0, f32::MAX)
        .ok_or_else(|| "demand-driven scene ray is invalid".to_owned())
}

/// Restrict a ray to the layer's box, or make it a degenerate transparent interval if it misses.
pub fn demand_clipped_ray(
    ray: palace_core::gpu::PortableRayInterval,
    minimum: [f32; 3],
    maximum: [f32; 3],
) -> Result<palace_core::gpu::PortableRayInterval, String> {
    ray.clipped_to_aabb(minimum, maximum)
        .or_else(|| {
            palace_core::gpu::PortableRayInterval::new(ray.origin(), ray.direction(), 0.0, 0.0)
        })
        .ok_or_else(|| {
            "demand-driven scene ray is not representable as a transparent interval".to_owned()
        })
}

/// The same window/colour/opacity LUT policy the existing scene adapter declares.
pub fn palace_transfer_from_channel_state(
    state: &newvolim_scene::ChannelState,
) -> Result<palace_core::gpu::PortableTransferFunction, String> {
    let lo = state.window.start as f32;
    let hi = state.window.end as f32;
    if !lo.is_finite() || !hi.is_finite() || hi <= lo {
        return Err("demand-driven scene transfer window is invalid".into());
    }
    let lut = (0..256)
        .map(|index| {
            let intensity = index as f32 / 255.0;
            let intensity = if state.inverted {
                1.0 - intensity
            } else {
                intensity
            };
            [
                state.color_srgb[0],
                state.color_srgb[1],
                state.color_srgb[2],
                (intensity * state.opacity * 255.0) as u8,
            ]
        })
        .collect();
    palace_core::gpu::PortableTransferFunction::new(lo, hi, lut)
        .ok_or_else(|| "demand-driven scene transfer is invalid".to_owned())
}

/// Run the ordered Palace scene path on the local fixed-binding recorder when available.  The
/// core oracle remains the exact fallback for hosts without an eligible WGPU adapter, but it is
/// only evaluated when the recorder is unavailable or fails: the fixed-binding shader has
/// local-adapter parity with it, so rendering every frame twice would be pure cost.
pub fn render_palace_portable_scene_camera_draw(
    session: &LocalSession,
    scene: &palace_core::gpu::PortableDvrSceneFrameInput,
) -> Result<palace_core::gpu::PortableFrameAttachments, String> {
    let recorded = palace_portable_scene_camera_draw_on_adapter(session, scene);
    if let Some(frame) = recorded {
        return Ok(frame);
    }
    scene.render_cpu().ok_or_else(|| {
        "portable Palace scene DVR CPU oracle rejected its admitted packet".to_owned()
    })
}

/// Acquire a local adapter and record one ordered scene frame, returning `None` for every
/// host-capability or recording failure so the caller can fall back to the core oracle.
pub fn palace_portable_scene_camera_draw_on_adapter(
    session: &LocalSession,
    scene: &palace_core::gpu::PortableDvrSceneFrameInput,
) -> Option<palace_core::gpu::PortableFrameAttachments> {
    #[cfg(feature = "gpu-runtime")]
    {
        return session
            .portable_recorder()?
            .record_dvr_scene_frame(scene)
            .ok();
    }
    #[cfg(not(feature = "gpu-runtime"))]
    {
        let _ = (session, scene);
        None
    }
}

pub fn pick_native_portable_annotation_for_session(
    request: NativePortablePickRequest,
    session: &LocalSession,
) -> Result<Option<AnnotationPickPayload>, String> {
    let (draw, root, voxel_origin_xyz) = native_portable_draw_for_session(request.draw, session)?;
    if request.x >= draw.extent_pixels[0] || request.y >= draw.extent_pixels[1] {
        return Err("portable annotation-pick pixel is outside the admitted extent".into());
    }
    let size = FrameSize::new(draw.extent_pixels[0], draw.extent_pixels[1])
        .map_err(|error| error.to_string())?;
    let controls = CameraControls {
        focus_xyz: request.draw.focus_xyz,
        orientation: request.draw.orientation,
        orbit_delta: draw.camera.orbit_delta,
        zoom: draw.camera.zoom,
    };
    let spacing = level_zero_spacing_xyz(session)?;
    let rays = portable_camera_rays_xyz(&root, size, controls, voxel_origin_xyz, spacing)?;
    let packet = newvolim_render::NativePortableCameraDrawInput::new_with_voxel_origin(
        draw,
        voxel_origin_xyz,
        rays,
    )
    .map_err(|error| error.to_string())?;
    let index = usize::try_from(request.y)
        .ok()
        .and_then(|row| row.checked_mul(packet.draw.extent_pixels[0] as usize))
        .and_then(|row| row.checked_add(request.x as usize))
        .ok_or_else(|| "portable annotation-pick pixel offset overflows usize".to_owned())?;
    // The same frame the render command displays for this packet — same renderer choice, same
    // physical distances, same rays — so selection is occluded by exactly what is on screen.
    let physical_rays = direct_route_physical_rays(session, &packet)?;
    let (frame, _receipt) = direct_route_frame_with_receipt(session, &packet, &physical_rays)?;
    pick_in_route_frame(&frame, index, session.annotations())
}

pub fn pick_native_portable_scene_annotation_for_session(
    request: NativePortableScenePickRequest,
    session: &LocalSession,
) -> Result<Option<AnnotationPickPayload>, String> {
    let size = desktop_frame_size(request.draw.width, request.draw.height, 1)?;
    if request.x >= size.width || request.y >= size.height {
        return Err("portable scene annotation-pick pixel is outside the admitted extent".into());
    }
    let index = usize::try_from(request.y)
        .ok()
        .and_then(|row| row.checked_mul(size.width as usize))
        .and_then(|row| row.checked_add(request.x as usize))
        .ok_or_else(|| "portable scene annotation-pick pixel offset overflows usize".to_owned())?;
    // The frame the scene render command displays for this request, in its own order of
    // preference — the demand-driven frame over the whole level when it is available, which a
    // region-bounded static packet is not the same surface as.
    let markers = newvolim_residency::points::MarkerSet::default();
    let (plan, mut receipt) =
        planned_scene_route_frame(session, request.draw, &markers, true, false)?;
    let composition = plan.composition_for(&receipt.backend_composition);
    newvolim_render::planner::finish_composition(&composition, &mut receipt.backend_composition)
        .map_err(|error| format!("composition receipt failed: {error:?}"))?;
    let frame = RouteFrame {
        attachments: receipt.attachments,
        rays: receipt.rays,
        renderer: receipt.renderer,
    };
    pick_in_route_frame(&frame, index, session.annotations())
}

/// Read the occluding physical distance for one scene pixel from the renderer that owns depth.
///
/// Palace's ordered-scene attachment is preferred, and it is deliberately volume-only: an
/// annotation must not occlude itself, so the surface an annotation is tested against is the
/// admitted volume's first-opacity distance, never a depth buffer that already has projected
/// annotations composited into it. The native scene renderer remains the fallback for packets
/// Palace cannot admit, or for a host without an eligible adapter.
#[cfg(test)]
pub fn portable_scene_pick_depth(
    session: &LocalSession,
    packet: &newvolim_render::NativePortableSceneCameraDrawInput,
    index: usize,
) -> Result<f64, String> {
    if let Ok(scene) = palace_dvr_scene_from_native_camera(packet) {
        if let Some(frame) = palace_portable_scene_camera_draw_on_adapter(session, &scene) {
            return frame
                .first_opacity_distance
                .get(index)
                .copied()
                .map(f64::from)
                .ok_or_else(|| {
                    "Palace scene renderer omitted the requested depth pixel".to_owned()
                });
        }
    }
    let frame = newvolim_wgpu_frame::render_portable_scene_camera_draw(packet, 0)?;
    frame
        .ray_distances
        .get(index)
        .copied()
        .map(f64::from)
        .ok_or_else(|| "portable scene recorder omitted the requested depth pixel".to_owned())
}

/// Level-zero voxel spacing in XYZ order, the divisor that takes a fitted Palace camera ray into
/// the direct portable volume's voxel coordinates.
pub fn level_zero_spacing_xyz(session: &LocalSession) -> Result<[f32; 3], String> {
    let transform = session
        .portable_level_transform(0)
        .map_err(|error| error.to_string())?;
    Ok(transform.scale.map(|value| value.abs() as f32))
}

/// Palace's fitted camera is physical (see [`demand_world_ray_from_camera`]); the direct portable
/// volume marches in level-zero voxel coordinates, so the ray is divided by `spacing_xyz` here.
/// Passing the physical ray through unchanged put the camera `spacing` times too close on every
/// dataset whose spacing is not one voxel.
pub fn portable_camera_rays_xyz(
    root: &Path,
    size: FrameSize,
    controls: CameraControls,
    volume_origin_xyz: [u64; 3],
    spacing_xyz: [f32; 3],
) -> Result<Vec<newvolim_render::PortableCameraRay>, String> {
    if spacing_xyz
        .iter()
        .any(|value| !value.is_finite() || *value <= 0.0)
    {
        return Err("portable camera requires a positive finite level-zero spacing".into());
    }
    let count = usize::try_from(size.width)
        .ok()
        .and_then(|width| width.checked_mul(size.height as usize))
        .ok_or_else(|| "portable camera ray count overflows usize".to_owned())?;
    if count > newvolim_render::NativePortableCameraDrawInput::MAX_RAYS {
        return Err(format!(
            "portable camera requires {count} rays, exceeding the {}-ray bound",
            newvolim_render::NativePortableCameraDrawInput::MAX_RAYS
        ));
    }
    // Open the dataset once for the whole frame. `camera_ray_for_local_zarr` opens it per call,
    // which is right for a single pick and pathological for a ray table: measured in release, a
    // 256x192 frame spent 16.2 s here before this change and 5.2 ms after.
    let rays = palace_frame::camera_rays_for_local_zarr(root, size, controls)
        .map_err(|error| error.to_string())?;
    Ok(rays
        .into_iter()
        .map(|ray| {
            // Palace rays are ZYX and physical. The portable page is the requested XYZ
            // subvolume in voxel units, so reorder, divide by the spacing, and translate only
            // origins into that local space; a direction rescaled per axis is renormalized.
            let raw = [
                ray.direction[2] / spacing_xyz[0],
                ray.direction[1] / spacing_xyz[1],
                ray.direction[0] / spacing_xyz[2],
            ];
            let length = raw.iter().map(|value| value * value).sum::<f32>().sqrt();
            newvolim_render::PortableCameraRay {
                origin_xyz: [
                    ray.origin[2] / spacing_xyz[0] - volume_origin_xyz[0] as f32,
                    ray.origin[1] / spacing_xyz[1] - volume_origin_xyz[1] as f32,
                    ray.origin[0] / spacing_xyz[2] - volume_origin_xyz[2] as f32,
                ],
                direction_xyz: raw.map(|value| value / length),
            }
        })
        .collect())
}

/// Convert the Palace-derived local voxel rays for the admitted reference layer into normalized
/// physical world rays. The scene renderer then independently inverts every other layer's
/// transform, so camera authority is never copied from an arbitrary layer ordinal.
pub fn portable_scene_world_rays(
    session: &LocalSession,
    root: &Path,
    size: FrameSize,
    controls: CameraControls,
) -> Result<Vec<newvolim_render::PortableWorldRay>, String> {
    let (reference_transform, _) = fixed_reference_geometry(session)?;
    let local = portable_camera_rays_xyz(
        root,
        size,
        controls,
        [0; 3],
        reference_transform.scale.map(|value| value.abs() as f32),
    )?;
    local
        .into_iter()
        .map(|ray| {
            let global_origin = std::array::from_fn(|axis| f64::from(ray.origin_xyz[axis]));
            let world_origin = reference_transform.voxel_to_world(global_origin);
            let raw_direction =
                reference_transform.voxel_direction_to_world(ray.direction_xyz.map(f64::from));
            let length = raw_direction
                .iter()
                .map(|component| component * component)
                .sum::<f64>()
                .sqrt();
            let direction = raw_direction.map(|component| component / length);
            newvolim_render::PortableWorldRay::new(world_origin, direction)
                .map_err(|error| error.to_string())
        })
        .collect()
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod embedded_graph_tests {
    use super::*;
    use newvolim_render::{
        PortableAnnotationPrimitive, PortableAnnotationPrimitiveKind as Kind,
        ProjectedAnnotationVertex as Vertex,
    };
    #[test]
    fn graph_ribbons_enter_the_surface_lane_at_real_depth() {
        let point = |x, y, d| Vertex {
            pixel: [x, y],
            ray_distance: d,
        };
        let record = PortableAnnotationPrimitive {
            kind: Kind::Segment,
            annotation_id: 12,
            color_srgb: [51, 230, 255],
            radius: 1.0,
            vertices: [
                point(10., 20., 30.),
                point(50., 20., 70.),
                point(0., 0., 0.),
            ],
        };
        let triangles = embedded_graph_ribbons(&[record]);
        assert_eq!(triangles.len(), 2);
        for triangle in &triangles {
            assert_eq!(triangle.kind, Kind::Triangle);
            assert_eq!(triangle.annotation_id, 12 | (1 << 31));
            assert_eq!(triangle.color_srgb, record.color_srgb);
            for v in triangle.vertices {
                assert_eq!(v.ray_distance, if v.pixel[0] == 10. { 30. } else { 70. });
            }
        }
        let primitives = triangles
            .iter()
            .map(|r| {
                palace_core::gpu::ProjectedAnnotationPrimitive::triangle(
                    u64::from(r.annotation_id),
                    r.color_srgb,
                    r.vertices.map(|v| [v.pixel[0], v.pixel[1], v.ray_distance]),
                )
                .unwrap()
            })
            .collect::<Vec<_>>();
        let events =
            palace_core::gpu::projected_triangle_surface_events(64, 64, &primitives).unwrap();
        let crossing = events[20 * 64 + 20].expect("graph must enter the volume ray at its depth");
        assert!((40.0..42.0).contains(&crossing.distance));
        assert_eq!(crossing.color_srgb, record.color_srgb);
    }
    #[test]
    fn isolated_graph_node_has_a_nonzero_area_at_its_real_depth() {
        let v = Vertex {
            pixel: [10., 20.],
            ray_distance: 30.,
        };
        let record = PortableAnnotationPrimitive {
            kind: Kind::Point,
            annotation_id: 1,
            color_srgb: [0, 255, 255],
            radius: 1.5,
            vertices: [v; 3],
        };
        let triangles = embedded_graph_ribbons(&[record]);
        assert_eq!(triangles.len(), 2);
        for triangle in triangles {
            for v in triangle.vertices {
                assert_eq!(v.ray_distance, 30.);
            }
        }
    }
}
