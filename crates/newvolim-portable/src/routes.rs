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

mod annotation_projection;
pub use annotation_projection::annotation_placements;
pub use annotation_projection::depth_aware_annotation_pick;
#[cfg(test)]
use annotation_projection::embedded_graph_ribbons;
pub use annotation_projection::empty_scene_frame;
use annotation_projection::fitted_session_basis;
use annotation_projection::hidden_scene_plan;
pub use annotation_projection::palace_annotation_primitives;
use annotation_projection::palace_annotation_primitives_for_route;
pub use annotation_projection::pick_local_dataset_annotation;
pub use annotation_projection::project_session_annotation_records;
pub use annotation_projection::project_session_annotation_words;
pub use annotation_projection::session_marker_camera;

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

pub fn native_portable_scene_camera_draw_for_session(
    request: NativePortableDrawRequest,
    session: &LocalSession,
) -> Result<newvolim_render::NativePortableSceneCameraDrawInput, String> {
    let size = desktop_frame_size(request.width, request.height, 1)?;
    let controls = CameraControls {
        focus_xyz: request.focus_xyz,
        orientation: request.orientation,
        orbit_delta: [request.orbit_x, request.orbit_y],
        zoom: request.zoom,
    }
    .validate()
    .map_err(|error| error.to_string())?;
    let root = session.dataset_root().ok_or_else(|| {
        "open a local OME-Zarr dataset before preparing a portable scene".to_owned()
    })?;
    let limits = LayerRenderLimits::new(4, 4);
    let (descriptors, _) = session
        .native_layer_admission(limits)
        .map_err(|error| error.to_string())?;
    let plans = session
        .local_layer_chunk_plan(
            limits,
            SpatialChunkRegion::new(request.origin_xyz, request.extent_xyz),
            4_096,
        )
        .map_err(|error| error.to_string())?;
    let loaded = session
        .read_local_layer_chunks(&plans, 16 * 1024 * 1024, 64 * 1024 * 1024)
        .map_err(|error| error.to_string())?;
    let scene = session
        .native_portable_scene_page_admission(descriptors, &plans, &loaded)
        .map_err(|error| error.to_string())?;
    let annotations = project_session_annotation_words(&session, &root, size, controls)?;
    let draw = newvolim_render::NativePortableSceneDrawInput::new(
        scene.clone(),
        [size.width, size.height],
        annotations,
    )
    .map_err(|error| error.to_string())?;
    let rays = portable_scene_world_rays(session, &root, size, controls)?;
    newvolim_render::NativePortableSceneCameraDrawInput::new(draw, rays)
        .map_err(|error| error.to_string())
}

/// Build one camera-specific native recorder packet while the session lock protects the exact
/// dataset/layer/annotation snapshot used for admission.
pub fn native_portable_draw_for_session(
    request: NativePortableDrawRequest,
    session: &LocalSession,
) -> Result<(newvolim_render::NativePortableDrawInput, PathBuf, [u64; 3]), String> {
    let size = desktop_frame_size(request.width, request.height, 1)?;
    let controls = CameraControls {
        focus_xyz: request.focus_xyz,
        orientation: request.orientation,
        orbit_delta: [request.orbit_x, request.orbit_y],
        zoom: request.zoom,
    }
    .validate()
    .map_err(|error| error.to_string())?;
    let root = session.dataset_root().ok_or_else(|| {
        "open a local OME-Zarr dataset before preparing a portable draw".to_owned()
    })?;
    let limits = LayerRenderLimits::new(4, 4);
    let (descriptors, _) = session
        .native_layer_admission(limits)
        .map_err(|error| error.to_string())?;
    let plans = session
        .local_layer_chunk_plan(
            limits,
            SpatialChunkRegion::new(request.origin_xyz, request.extent_xyz),
            4_096,
        )
        .map_err(|error| error.to_string())?;
    let first_plan = plans
        .first()
        .ok_or_else(|| "portable draw has no selected local layer plan".to_owned())?;
    let first_chunk = first_plan
        .chunks
        .first()
        .ok_or_else(|| "portable draw layer plan has no selected chunk".to_owned())?;
    let voxel_origin_xyz: [Result<u64, String>; 3] = std::array::from_fn(|axis| {
        first_chunk.spatial_chunk_xyz[axis]
            .checked_mul(first_plan.request.source.spatial_chunk_shape(axis))
            .ok_or_else(|| "portable chunk voxel origin overflows u64".to_owned())
    });
    let [origin_x, origin_y, origin_z] = voxel_origin_xyz;
    let voxel_origin_xyz = [origin_x?, origin_y?, origin_z?];
    let loaded = session
        .read_local_layer_chunks(&plans, 16 * 1024 * 1024, 64 * 1024 * 1024)
        .map_err(|error| error.to_string())?;
    let volume = session
        .native_portable_page_admission(descriptors, &plans, &loaded)
        .map_err(|error| error.to_string())?;
    let annotation_words = project_session_annotation_words(session, &root, size, controls)?;
    let draw = newvolim_render::NativePortableDrawInput::new(
        volume,
        [size.width, size.height],
        newvolim_render::PortableCameraControls::new(controls.orbit_delta, controls.zoom)
            .map_err(|error| error.to_string())?,
        annotation_words,
    )
    .map_err(|error| error.to_string())?;
    Ok((draw, root, voxel_origin_xyz))
}

pub fn native_portable_camera_draw_for_session(
    request: NativePortableDrawRequest,
    session: &LocalSession,
) -> Result<newvolim_render::NativePortableCameraDrawInput, String> {
    let (draw, root, voxel_origin_xyz) = native_portable_draw_for_session(request, session)?;
    let size = FrameSize::new(draw.extent_pixels[0], draw.extent_pixels[1])
        .map_err(|error| error.to_string())?;
    let controls = CameraControls {
        focus_xyz: request.focus_xyz,
        orientation: request.orientation,
        orbit_delta: draw.camera.orbit_delta,
        zoom: draw.camera.zoom,
    };
    let spacing = level_zero_spacing_xyz(session)?;
    let rays = portable_camera_rays_xyz(&root, size, controls, voxel_origin_xyz, spacing)?;
    newvolim_render::NativePortableCameraDrawInput::new_with_voxel_origin(
        draw,
        voxel_origin_xyz,
        rays,
    )
    .map_err(|error| error.to_string())
}

/// Adapt the already admitted direct-volume page submission and fitted local-XYZ camera rays to
/// Palace's bounded page-DVR contract. Local fitted rays and the admitted page extent are
/// converted through the layer's anisotropic physical transform before they reach the core.
/// Multi-channel scene packets retain their existing renderer/Vulkan fallback.
pub fn palace_dvr_packet_from_native_camera(
    input: &newvolim_render::NativePortableCameraDrawInput,
) -> Result<
    (
        palace_core::gpu::PortableDvrVolumeLevel,
        Vec<palace_core::gpu::PortableRayInterval>,
    ),
    String,
> {
    let volume = &input.draw.volume;
    let transform = volume
        .frame
        .descriptors
        .first()
        .ok_or_else(|| "portable Palace DVR has no layer descriptor".to_owned())?
        .transform;
    let [channel] = volume.channels.as_slice() else {
        return Err("portable Palace DVR currently requires one admitted channel".into());
    };
    let first = usize::try_from(channel.page_offset)
        .map_err(|_| "portable Palace DVR page offset overflows usize")?;
    let end = first
        .checked_add(channel.page_count as usize)
        .ok_or_else(|| "portable Palace DVR page range overflows usize".to_owned())?;
    let source_pages = volume
        .frame
        .page_submission
        .pages
        .get(first..end)
        .ok_or_else(|| "portable Palace DVR page range is outside the submission".to_owned())?;
    let pages = source_pages
        .iter()
        .enumerate()
        .map(|(index, words)| {
            palace_core::gpu::PortableTensorPage::new(
                u64::try_from(index + 1).expect("four portable pages fit owner tags"),
                words.clone(),
            )
            .ok_or_else(|| "portable Palace DVR page is not admitted".to_owned())
        })
        .collect::<Result<Vec<_>, _>>()?;
    let (minimum, maximum) =
        layer_world_box(transform, input.voxel_origin_xyz, volume.dimensions_xyz);
    let level = palace_core::gpu::PortableDvrVolumeLevel::new(
        volume.dimensions_xyz,
        minimum,
        maximum,
        pages,
    )
    .ok_or_else(|| "portable Palace DVR volume level is invalid".to_owned())?;
    let rays = input
        .rays
        .iter()
        .map(|ray| {
            // The packet's rays are in page-local voxel coordinates; voxel-centred, so the
            // world position is the transform of the global voxel coordinate itself.
            let origin = std::array::from_fn(|axis| {
                (transform.translation[axis]
                    + transform.scale[axis]
                        * (input.voxel_origin_xyz[axis] as f64 + f64::from(ray.origin_xyz[axis])))
                    as f32
            });
            let raw_direction =
                std::array::from_fn(|axis| ray.direction_xyz[axis] * transform.scale[axis] as f32);
            let length = raw_direction
                .iter()
                .map(|value| value * value)
                .sum::<f32>()
                .sqrt();
            let direction = raw_direction.map(|value| value / length);
            let far_squared: f32 = (0..3)
                .map(|axis| {
                    origin[axis]
                        .abs()
                        .max((origin[axis] - maximum[axis]).abs())
                        .powi(2)
                })
                .sum();
            palace_core::gpu::PortableRayInterval::new(
                origin,
                direction,
                0.0,
                far_squared.sqrt() + 1.0,
            )
            .ok_or_else(|| "fitted portable camera ray is invalid for Palace DVR".to_owned())
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok((level, rays))
}

/// Convert the admitted direct channel display policy to Palace's explicit DVR LUT.  The table
/// retains the declared scalar window while making below-window samples transparent and scaling
/// opacity linearly through the window.
pub fn palace_transfer_from_native_camera(
    input: &newvolim_render::NativePortableCameraDrawInput,
) -> Result<palace_core::gpu::PortableTransferFunction, String> {
    let [channel] = input.draw.volume.channels.as_slice() else {
        return Err("portable Palace DVR currently requires one admitted channel".into());
    };
    let min = channel.transfer.window_start as f32;
    let max = channel.transfer.window_end as f32;
    if !min.is_finite() || !max.is_finite() || max <= min {
        return Err("portable Palace DVR requires a finite non-empty transfer window".into());
    }
    let entries = (0..256)
        .map(|index| {
            let intensity = index as f32 / 255.0;
            let intensity = if channel.transfer.inverted {
                1.0 - intensity
            } else {
                intensity
            };
            let alpha = (intensity * channel.transfer.opacity * 255.0) as u8;
            [
                channel.transfer.color_srgb[0],
                channel.transfer.color_srgb[1],
                channel.transfer.color_srgb[2],
                alpha,
            ]
        })
        .collect();
    palace_core::gpu::PortableTransferFunction::new(min, max, entries)
        .ok_or_else(|| "portable Palace DVR transfer is invalid".to_owned())
}

/// Execute the direct portable camera packet through Palace's bounded page-DVR contract. The
/// pages remain owner-tagged until the recorder dispatch; a host without an eligible WGPU
/// adapter uses the exact core CPU oracle rather than changing camera, transfer, or depth
/// semantics. Palace does not yet own the projected-annotation overlay pass, so the caller keeps
/// the existing scene-capable native recorder for packets which carry annotation words.
pub fn render_palace_portable_camera_draw(
    session: &LocalSession,
    input: &newvolim_render::NativePortableCameraDrawInput,
) -> Result<palace_core::gpu::PortableFrameAttachments, String> {
    let (level, rays) = palace_dvr_packet_from_native_camera(input)?;
    let transform = input
        .draw
        .volume
        .frame
        .descriptors
        .first()
        .ok_or_else(|| "portable Palace DVR has no layer descriptor".to_owned())?
        .transform;
    // Half the smallest physical voxel spacing is conservative for an anisotropic admitted
    // level and matches the bounded scene recorder's no-skip sampling rule.
    let step_size = transform
        .scale
        .into_iter()
        .map(|value| value.abs() as f32 * 0.5)
        .reduce(f32::min)
        .filter(|value| value.is_finite() && *value > 0.0)
        .ok_or_else(|| "portable Palace DVR layer spacing is invalid".to_owned())?;
    let page_input = level
        .raymarch_input(
            input.draw.extent_pixels[0],
            input.draw.extent_pixels[1],
            rays,
            step_size,
        )
        .ok_or_else(|| "portable Palace DVR raymarch input is not admitted".to_owned())?;
    let transfer = palace_transfer_from_native_camera(input)?;
    let opacity_reference = scene_opacity_reference(
        session,
        std::array::from_fn(|axis| (level.maximum()[axis] - level.minimum()[axis]).abs()),
    )?;
    // The oracle is the fallback, not a preamble: this path has local-adapter parity, so rendering
    // every frame twice would be pure cost.
    if let Some((device, queue)) = session.portable_device() {
        if let Ok(frame) = palace_wgpu::WgpuOperatorRecorder::new(device, queue)
            .record_dvr_page_frame(&transfer, &page_input, opacity_reference)
        {
            return Ok(frame);
        }
    }
    page_input
        .render_cpu(&transfer, opacity_reference)
        .ok_or_else(|| "portable Palace DVR CPU oracle rejected its admitted packet".to_owned())
}

pub fn palace_slice_words_from_admitted_volume(
    volume: &newvolim_render::NativePortableVolumeInput,
    axis: u32,
    index: u32,
) -> Result<Vec<u32>, String> {
    let (layout, pages) = palace_slice_layout_and_pages(volume, axis, index)?;
    layout
        .slice_page_words(&pages)
        .ok_or_else(|| "portable Palace slice extraction failed".to_owned())
}

pub fn palace_slice_layout_and_pages(
    volume: &newvolim_render::NativePortableVolumeInput,
    axis: u32,
    index: u32,
) -> Result<
    (
        palace_core::gpu::PortableOrthogonalSliceLayout,
        Vec<palace_core::gpu::PortableTensorPage>,
    ),
    String,
> {
    palace_slice_layout_and_channel_pages(volume, 0, axis, index)
}

pub fn palace_slice_layout_and_channel_pages(
    volume: &newvolim_render::NativePortableVolumeInput,
    channel_index: usize,
    axis: u32,
    index: u32,
) -> Result<
    (
        palace_core::gpu::PortableOrthogonalSliceLayout,
        Vec<palace_core::gpu::PortableTensorPage>,
    ),
    String,
> {
    let pages = palace_channel_pages(volume, channel_index)?;
    let layout = palace_core::gpu::PortableOrthogonalSliceLayout::new(
        volume.dimensions_xyz,
        axis,
        index,
        match axis {
            0 => [volume.dimensions_xyz[1], volume.dimensions_xyz[2]],
            1 => [volume.dimensions_xyz[0], volume.dimensions_xyz[2]],
            2 => [volume.dimensions_xyz[0], volume.dimensions_xyz[1]],
            _ => return Err("portable Palace slice axis is outside XYZ".into()),
        },
    )
    .ok_or_else(|| "portable Palace slice layout is not admitted".to_owned())?;
    Ok((layout, pages))
}

/// Return one channel's admitted pages without imposing the single-page output bound of the
/// GPU orthogonal-slice operator. The CPU scene compositor can write a larger image while its
/// source volume remains bounded by the four portable input pages.
fn palace_channel_pages(
    volume: &newvolim_render::NativePortableVolumeInput,
    channel_index: usize,
) -> Result<Vec<palace_core::gpu::PortableTensorPage>, String> {
    let channel = volume
        .channels
        .get(channel_index)
        .ok_or_else(|| "portable Palace slice channel is outside the admission".to_owned())?;
    if channel.page_count == 0 || channel.page_count > 4 {
        return Err("portable Palace slice page range is not admitted".into());
    }
    let first = channel.page_offset as usize;
    let end = first
        .checked_add(channel.page_count as usize)
        .ok_or_else(|| "portable Palace slice page range overflows usize".to_owned())?;
    let pages = volume
        .frame
        .page_submission
        .pages
        .get(first..end)
        .ok_or_else(|| "portable Palace slice page range is outside the admission".to_owned())?
        .iter()
        .enumerate()
        .map(|(index, words)| {
            palace_core::gpu::PortableTensorPage::new(index as u64 + 1, words.clone())
        })
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| "portable Palace slice page is not admitted".to_owned())?;
    Ok(pages)
}

/// Prefer the fixed-binding WGPU recorder for an already admitted pane. Device discovery and
/// recording are intentionally best-effort here: the CPU oracle is the portable fallback for a
/// headless host or an adapter that declines this small dispatch.
pub fn palace_slice_words_from_admitted_volume_with_local_wgpu(
    session: &LocalSession,
    volume: &newvolim_render::NativePortableVolumeInput,
    axis: u32,
    index: u32,
) -> Result<Vec<u32>, String> {
    palace_slice_words_from_channel_with_local_wgpu(session, volume, 0, axis, index)
}

pub fn palace_slice_words_from_channel_with_local_wgpu(
    session: &LocalSession,
    volume: &newvolim_render::NativePortableVolumeInput,
    channel_index: usize,
    axis: u32,
    index: u32,
) -> Result<Vec<u32>, String> {
    let (layout, pages) =
        palace_slice_layout_and_channel_pages(volume, channel_index, axis, index)?;
    if let Some((device, queue)) = session.portable_device() {
        if let Ok(words) = palace_wgpu::WgpuOperatorRecorder::new(device, queue)
            .record_orthogonal_slice_pages(&layout, &pages)
        {
            return Ok(words);
        }
    }
    layout
        .slice_page_words(&pages)
        .ok_or_else(|| "portable Palace slice extraction failed".to_owned())
}

pub fn palace_slice_payload(
    session: &LocalSession,
    volume: &newvolim_render::NativePortableVolumeInput,
    axis: u32,
    index: u32,
) -> Result<FramePayload, String> {
    let [width, height] = match axis {
        0 => [volume.dimensions_xyz[1], volume.dimensions_xyz[2]],
        1 => [volume.dimensions_xyz[0], volume.dimensions_xyz[2]],
        2 => [volume.dimensions_xyz[0], volume.dimensions_xyz[1]],
        _ => return Err("portable Palace slice axis is outside XYZ".into()),
    };
    let rgba = if volume.channels.len() == 1 {
        let words =
            palace_slice_words_from_admitted_volume_with_local_wgpu(session, volume, axis, index)?;
        let transfer = palace_transfer_from_native_volume(volume)?;
        words
            .into_iter()
            .flat_map(|word| transfer.classify(portable_scalar_value(volume.scalar_type, word)))
            .collect::<Vec<_>>()
    } else {
        let channel_words = (0..volume.channels.len())
            .map(|channel| {
                palace_slice_words_from_channel_with_local_wgpu(
                    session, volume, channel, axis, index,
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        let transfers = volume
            .channels
            .iter()
            .map(|channel| channel.transfer)
            .collect::<Vec<_>>();
        (0..channel_words[0].len())
            .flat_map(|pixel| {
                let samples = channel_words
                    .iter()
                    .map(|words| f64::from(portable_scalar_value(volume.scalar_type, words[pixel])))
                    .collect::<Vec<_>>();
                let linear =
                    newvolim_render::composite_portable_scene_samples(&[(&transfers, &samples)])
                        .expect("matching channel slices");
                portable_linear_premultiplied_to_srgb8(linear)
            })
            .collect::<Vec<_>>()
    };
    let frame =
        palace_png::RgbaFrame::new(width, height, rgba).map_err(|error| error.to_string())?;
    Ok(FramePayload::png(
        width,
        height,
        palace_png::encode_rgba(&frame),
    ))
}

pub fn portable_linear_premultiplied_to_srgb8(linear: [f32; 4]) -> [u8; 4] {
    let alpha = linear[3].clamp(0.0, 1.0);
    let encode = |component: f32| {
        let straight = if alpha == 0.0 { 0.0 } else { component / alpha }.clamp(0.0, 1.0);
        let srgb = if straight <= 0.003_130_8 {
            straight * 12.92
        } else {
            1.055 * straight.powf(1.0 / 2.4) - 0.055
        };
        (srgb * 255.0).round() as u8
    };
    [
        encode(linear[0]),
        encode(linear[1]),
        encode(linear[2]),
        (alpha * 255.0).round() as u8,
    ]
}

pub(crate) fn portable_scalar_value(
    scalar_type: newvolim_render::PortableScalarType,
    word: u32,
) -> f32 {
    match scalar_type {
        newvolim_render::PortableScalarType::Uint8
        | newvolim_render::PortableScalarType::Uint16
        | newvolim_render::PortableScalarType::Uint32 => word as f32,
        newvolim_render::PortableScalarType::Float32 => f32::from_bits(word),
    }
}

fn palace_scalar_encoding(
    scalar_type: newvolim_render::PortableScalarType,
) -> palace_core::gpu::PortableScalarEncoding {
    match scalar_type {
        newvolim_render::PortableScalarType::Uint8
        | newvolim_render::PortableScalarType::Uint16
        | newvolim_render::PortableScalarType::Uint32 => {
            palace_core::gpu::PortableScalarEncoding::Unsigned
        }
        newvolim_render::PortableScalarType::Float32 => {
            palace_core::gpu::PortableScalarEncoding::Float32
        }
    }
}

/// Compose one portable scene plane in the first layer's physical voxel-center plane. Every
/// other axis-aligned layer is nearest-sampled at that same physical point; out-of-bounds points
/// are transparent, never extrapolated.
pub fn palace_scene_slice_rgba(
    scene: &newvolim_render::NativePortableSceneInput,
    axis: u32,
    index: u32,
) -> Result<(u32, u32, Vec<u8>), String> {
    palace_scene_slice_rgba_with_sampling(
        scene,
        axis,
        index,
        PortableSceneSliceSampling::FloorNearest,
    )
}

pub fn palace_scene_slice_rgba_with_sampling(
    scene: &newvolim_render::NativePortableSceneInput,
    axis: u32,
    index: u32,
    sampling: PortableSceneSliceSampling,
) -> Result<(u32, u32, Vec<u8>), String> {
    let first = scene
        .layers
        .first()
        .ok_or_else(|| "portable Palace scene slice has no layers".to_owned())?;
    let [width, height] = match axis {
        0 => [first.dimensions_xyz[1], first.dimensions_xyz[2]],
        1 => [first.dimensions_xyz[0], first.dimensions_xyz[2]],
        2 => [first.dimensions_xyz[0], first.dimensions_xyz[1]],
        _ => return Err("portable Palace scene slice axis is outside XYZ".into()),
    };
    let layers = scene
        .layers
        .iter()
        .map(|layer| {
            let volume = newvolim_render::NativePortableVolumeInput {
                frame: scene.frame.clone(),
                dimensions_xyz: layer.dimensions_xyz,
                scalar_type: layer.scalar_type,
                channels: layer.channels.clone(),
            };
            let pages = (0..layer.channels.len())
                .map(|channel| palace_channel_pages(&volume, channel))
                .collect::<Result<Vec<_>, _>>()?;
            Ok((
                layer
                    .channels
                    .iter()
                    .map(|channel| channel.transfer)
                    .collect::<Vec<_>>(),
                pages,
            ))
        })
        .collect::<Result<Vec<_>, String>>()?;
    let pixels = usize::try_from(width)
        .ok()
        .and_then(|width| width.checked_mul(height as usize))
        .ok_or_else(|| "portable Palace scene slice dimensions overflow".to_owned())?;
    let rgba = (0..pixels)
        .flat_map(|pixel| {
            let horizontal = pixel % width as usize;
            let vertical = pixel / width as usize;
            // The plane's first axis runs across and its second down, matching the declared
            // `width`/`height`: YZ is y across and z down, XZ is x across and z down, XY is x
            // across and y down. (Until 2026-09-20 the YZ and XZ planes ran z across with the
            // other axis down while declaring the opposite extents, so they came out transposed
            // and truncated; `portable_orthogonal_slice_pixels_map_to_voxels_as_documented`
            // measures the mapping on a store with one value per voxel.)
            let reference_coordinate = match axis {
                0 => [index as usize, horizontal, vertical],
                1 => [horizontal, index as usize, vertical],
                2 => [horizontal, vertical, index as usize],
                _ => unreachable!("validated slice axis"),
            };
            let physical: [f64; 3] = std::array::from_fn(|component| {
                first.transform.translation[component]
                    + (first.voxel_origin_xyz[component] as f64
                        + reference_coordinate[component] as f64
                        + 0.5)
                        * first.transform.scale[component]
            });
            let samples = scene
                .layers
                .iter()
                .zip(&layers)
                .map(|(layer, (_, pages))| {
                    let coordinate: [i64; 3] = std::array::from_fn(|component| match sampling {
                        PortableSceneSliceSampling::FloorNearest => {
                            ((physical[component] - layer.transform.translation[component])
                                / layer.transform.scale[component])
                                .floor() as i64
                                - layer.voxel_origin_xyz[component] as i64
                        }
                    });
                    pages
                        .iter()
                        .map(|pages| {
                            let [x, y, z] = coordinate;
                            if x < 0
                                || y < 0
                                || z < 0
                                || x as u32 >= layer.dimensions_xyz[0]
                                || y as u32 >= layer.dimensions_xyz[1]
                                || z as u32 >= layer.dimensions_xyz[2]
                            {
                                return f64::NAN;
                            }
                            let source = (z as usize * layer.dimensions_xyz[1] as usize
                                + y as usize)
                                * layer.dimensions_xyz[0] as usize
                                + x as usize;
                            let mut remaining = source;
                            for page in pages {
                                if remaining < page.words().len() {
                                    return f64::from(portable_scalar_value(
                                        layer.scalar_type,
                                        page.words()[remaining],
                                    ));
                                }
                                remaining -= page.words().len();
                            }
                            f64::NAN
                        })
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>();
            let inputs = layers
                .iter()
                .zip(&samples)
                .map(|((transfers, _), samples)| (transfers.as_slice(), samples.as_slice()))
                .collect::<Vec<_>>();
            portable_linear_premultiplied_to_srgb8(
                newvolim_render::composite_portable_scene_samples(&inputs)
                    .expect("matching scene channel samples"),
            )
        })
        .collect();
    Ok((width, height, rgba))
}

pub fn palace_transfer_from_native_volume(
    volume: &newvolim_render::NativePortableVolumeInput,
) -> Result<palace_core::gpu::PortableTransferFunction, String> {
    let [channel] = volume.channels.as_slice() else {
        return Err("portable Palace slice currently requires one admitted channel".into());
    };
    let min = channel.transfer.window_start as f32;
    let max = channel.transfer.window_end as f32;
    if !min.is_finite() || !max.is_finite() || max <= min {
        return Err("portable Palace slice requires a finite non-empty transfer window".into());
    }
    let entries = (0..256)
        .map(|index| {
            let intensity = index as f32 / 255.0;
            let intensity = if channel.transfer.inverted {
                1.0 - intensity
            } else {
                intensity
            };
            let alpha = (intensity * channel.transfer.opacity * 255.0) as u8;
            [
                channel.transfer.color_srgb[0],
                channel.transfer.color_srgb[1],
                channel.transfer.color_srgb[2],
                alpha,
            ]
        })
        .collect();
    palace_core::gpu::PortableTransferFunction::new(min, max, entries)
        .ok_or_else(|| "portable Palace slice transfer is invalid".to_owned())
}

pub fn palace_slice_aspect_ratios(volume: &newvolim_render::NativePortableVolumeInput) -> [f64; 3] {
    let Some(descriptor) = volume.frame.descriptors.first() else {
        return [1.0; 3];
    };
    let scale = descriptor.transform.scale.map(f64::abs);
    let extent: [f64; 3] =
        std::array::from_fn(|axis| scale[axis] * volume.dimensions_xyz[axis] as f64);
    let ratio = |horizontal: usize, vertical: usize| {
        (extent[horizontal].is_finite()
            && extent[vertical].is_finite()
            && extent[horizontal] > 0.0
            && extent[vertical] > 0.0)
            .then_some(extent[horizontal] / extent[vertical])
            .filter(|value| value.is_finite() && *value > 0.0)
            .unwrap_or(1.0)
    };
    [ratio(0, 1), ratio(0, 2), ratio(1, 2)]
}

/// The physical box of `dimensions` voxels of a layer level starting at local voxel origin
/// `origin`, in the **voxel-centred** convention: voxel `i` sits at `translation + i × scale` —
/// NGFF's and Palace's rule, and the one annotations are placed with — and occupies half a
/// voxel either side, so the box runs from `origin - 0.5` to `origin + dimensions - 0.5` voxels.
/// A renderer sampling `floor((p - minimum) / (maximum - minimum) × dimensions)` over this box
/// therefore reads the nearest voxel, and an annotation at voxel `i` is drawn where voxel `i`
/// is painted. The desktop used a corner-based box before, which put the two half a voxel apart.
pub fn layer_world_box(
    transform: newvolim_scene::LayerTransform,
    origin: [u64; 3],
    dimensions: [u32; 3],
) -> ([f32; 3], [f32; 3]) {
    let low = origin.map(|v| v as f64 - 0.5);
    let high = std::array::from_fn(|d| origin[d] as f64 + f64::from(dimensions[d]) - 0.5);
    let [lo, hi] = transform.voxel_bounds_to_world(low, high);
    (lo.map(|v| v as f32), hi.map(|v| v as f32))
}

/// A channel's scalar pages remain in their authored physical box. Scene bounds
/// use layer_world_box; sampling uses this unplaced box plus an inverse rigid map.
fn source_layer_world_box(
    mut transform: newvolim_scene::LayerTransform,
    origin: [u64; 3],
    dimensions: [u32; 3],
) -> ([f32; 3], [f32; 3]) {
    transform.placement = newvolim_scene::RigidPlacement::IDENTITY;
    layer_world_box(transform, origin, dimensions)
}

fn scene_to_source_rows(
    transform: newvolim_scene::LayerTransform,
) -> Result<[[f32; 4]; 3], String> {
    let inverse = transform.placement.inverse()?;
    let matrix = inverse.rotation_matrix();
    let rows = std::array::from_fn(|i| {
        std::array::from_fn(|j| {
            if j < 3 {
                matrix[i][j] as f32
            } else {
                inverse.translation_xyz[i] as f32
            }
        })
    });
    if rows.iter().flatten().any(|v| !v.is_finite()) {
        return Err("image placement exceeds renderer coordinate range".into());
    }
    Ok(rows)
}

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
pub struct SceneRoutePlan {
    candidates: Vec<RouteRenderer>,
}

impl SceneRoutePlan {
    pub fn candidates(&self) -> &[RouteRenderer] {
        &self.candidates
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RouteBackendFailure {
    pub renderer: RouteRenderer,
    pub message: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DirectRoutePlan {
    candidates: Vec<RouteRenderer>,
}

impl DirectRoutePlan {
    pub fn candidates(&self) -> &[RouteRenderer] {
        &self.candidates
    }
}

mod scene_route;
pub use scene_route::composite_palace_scene_annotations;
pub use scene_route::composite_scene_overlays;
pub use scene_route::direct_route_frame;
pub use scene_route::direct_route_physical_rays;
pub use scene_route::execute_scene_route_frame_for_display_with_markers;
#[cfg(test)]
use scene_route::overlay_camera_controls;
pub use scene_route::palace_annotation_composite_on_adapter;
pub use scene_route::palace_dvr_scene_from_native_camera;
pub use scene_route::pick_in_route_frame;
pub use scene_route::plan_direct_route;
pub use scene_route::plan_scene_route;
pub use scene_route::render_native_portable_scene_camera_draw_for_session;
pub use scene_route::scene_overlays_need_depth;
pub use scene_route::scene_route_frame;
pub use scene_route::scene_route_frame_for_display;
pub use scene_route::scene_route_frame_for_display_with_markers;
pub use scene_route::scene_route_frame_for_display_with_markers_report;

impl std::fmt::Display for RouteBackendFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{:?} renderer rejected the frame: {}",
            self.renderer, self.message
        )
    }
}

/// Ownership of overlays after a route has produced its image attachment. Keep this decision
/// beside the renderer identity: callers must not independently guess which annotations were
/// already drawn or which physical surfaces were integrated into the ray march.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RouteOverlayPlan {
    pub composite_annotations: bool,
    pub physical_surfaces_are_integrated: bool,
}

impl RouteRenderer {
    pub const fn overlay_plan(self) -> RouteOverlayPlan {
        match self {
            Self::Demand => RouteOverlayPlan {
                composite_annotations: true,
                physical_surfaces_are_integrated: true,
            },
            Self::Palace => RouteOverlayPlan {
                composite_annotations: true,
                physical_surfaces_are_integrated: false,
            },
            Self::Native => RouteOverlayPlan {
                composite_annotations: false,
                physical_surfaces_are_integrated: false,
            },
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
pub struct PortableExecutedFrame {
    pub attachments: palace_core::gpu::PortableFrameAttachments,
    pub renderer: RouteRenderer,
    pub backend_composition: newvolim_render::ExecutedComposition,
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
                ))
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

pub fn portable_orthogonal_slices(
    session: &LocalSession,
    crosshair_xyz: Option<[u32; 3]>,
) -> Result<PortableOrthogonalSlices, String> {
    portable_orthogonal_slices_for_view(session, crosshair_xyz, None)
}

/// Select a pyramid level for the displayed 2D pane. `view` is the physical pane extent, its
/// zoom, and the cut axis (2=XY, 1=XZ, 0=YZ). The coarsest admitted level that still supplies at
/// least one source pixel per screen pixel is used; when no admitted level reaches that density,
/// the finest admitted level is used.
pub fn portable_orthogonal_slices_for_view(
    session: &LocalSession,
    crosshair_xyz: Option<[u32; 3]>,
    view: Option<([u32; 2], f32, u32)>,
) -> Result<PortableOrthogonalSlices, String> {
    let limits = LayerRenderLimits::new(4, 4);
    let budget_words = u64::from(newvolim_render::PortablePageSubmission::PAGE_COUNT)
        * newvolim_render::PortablePageSubmission::PAGE_BYTES
        / 4;
    let spatial_shape = |request: &LocalLayerRenderRequest| -> Result<[u64; 3], String> {
        let source = &request.source;
        Ok(std::array::from_fn(|axis| source.spatial_shape(axis)))
    };
    let base = session
        .local_layer_render_requests(limits)
        .map_err(|error| error.to_string())?
        .into_iter()
        .next()
        .ok_or_else(|| "no image layer to slice".to_owned())?;
    let shape0 = spatial_shape(&base)?;
    let voxel_shape_xyz: [u32; 3] =
        std::array::from_fn(|axis| u32::try_from(shape0[axis]).unwrap_or(u32::MAX));
    let channel_count = base.layer.channels.len().max(1) as u64;
    let meets_view = |shape: [u64; 3]| {
        let Some(([pane_width, pane_height], zoom, axis)) = view else {
            return false;
        };
        let plane = |shape: [u64; 3]| match axis {
            0 => [shape[1], shape[2]],
            1 => [shape[0], shape[2]],
            _ => [shape[0], shape[1]],
        };
        let base = plane(shape0);
        let candidate = plane(shape);
        let fit = (pane_width as f64 / base[0].max(1) as f64)
            .min(pane_height as f64 / base[1].max(1) as f64);
        let zoom = f64::from(zoom.max(0.01));
        candidate[0] as f64 >= base[0] as f64 * fit * zoom
            && candidate[1] as f64 >= base[1] as f64 * fit * zoom
    };
    // Without a view target retain the original command/API behavior: choose the finest level
    // that fits both the source pages and the GPU slice page. Interactive 2D views are composed
    // on the CPU and may produce a larger image, still from at most four bounded source pages.
    let mut chosen = None;
    for level in 0.. {
        let Ok(requests) = session.local_layer_render_requests_at_level(limits, level) else {
            break;
        };
        let Some(request) = requests.into_iter().next() else {
            break;
        };
        let shape = spatial_shape(&request)?;
        let words = shape.iter().product::<u64>().saturating_mul(channel_count);
        let largest_plane_words = [
            shape[0].saturating_mul(shape[1]),
            shape[0].saturating_mul(shape[2]),
            shape[1].saturating_mul(shape[2]),
        ]
        .into_iter()
        .max()
        .unwrap_or(0);
        if words > budget_words {
            continue;
        }
        if view.is_none() {
            if largest_plane_words <= palace_core::gpu::PortableTensorPage::MAX_WORDS as u64 {
                chosen = Some((level, request, shape));
                break;
            }
        } else if chosen.is_none() || meets_view(shape) {
            chosen = Some((level, request, shape));
        }
    }
    let (level, request, shape) = chosen.ok_or_else(|| {
        "no pyramid level of the base layer fits the portable page budget".to_owned()
    })?;
    let chunk_shape: [u64; 3] =
        std::array::from_fn(|axis| request.source.spatial_chunk_shape(axis).max(1));
    let counts: [u64; 3] = std::array::from_fn(|axis| shape[axis].div_ceil(chunk_shape[axis]));
    let mut chunks = Vec::with_capacity((counts[0] * counts[1] * counts[2]) as usize);
    for z in 0..counts[2] {
        for y in 0..counts[1] {
            for x in 0..counts[0] {
                chunks.push([x, y, z]);
            }
        }
    }
    let layer_id = request.layer.layer_id;
    let plans = session
        .local_layer_chunk_plan_for_chunks_at_level(
            limits,
            level,
            &chunks,
            chunks.len().max(1) * 64,
        )
        .map_err(|error| error.to_string())?
        .into_iter()
        .filter(|plan| plan.request.layer.layer_id == layer_id)
        .collect::<Vec<_>>();
    let loaded = session
        .read_local_layer_chunks(&plans, 64 * 1024 * 1024, 256 * 1024 * 1024)
        .map_err(|error| error.to_string())?;
    let (descriptors, _) = session
        .native_layer_admission(limits)
        .map_err(|error| error.to_string())?;
    let descriptors = descriptors
        .into_iter()
        .filter(|descriptor| descriptor.layer_id == layer_id)
        .collect::<Vec<_>>();
    let scene = session
        .native_portable_scene_page_admission(descriptors, &plans, &loaded)
        .map_err(|error| error.to_string())?;
    let first = scene
        .layers
        .first()
        .ok_or_else(|| "portable orthogonal scene has no layers".to_owned())?;
    let requested = crosshair_xyz.unwrap_or(std::array::from_fn(|axis| voxel_shape_xyz[axis] / 2));
    let crosshair_xyz: [u32; 3] =
        std::array::from_fn(|axis| requested[axis].min(voxel_shape_xyz[axis].saturating_sub(1)));
    // Level-zero voxel to this level's voxel: the same fraction along the axis.
    let local: [u32; 3] = std::array::from_fn(|axis| {
        let at = u64::from(crosshair_xyz[axis]) * shape[axis] / shape0[axis].max(1);
        u32::try_from(at)
            .unwrap_or(u32::MAX)
            .min(first.dimensions_xyz[axis].saturating_sub(1))
    });
    let xy = palace_scene_slice_rgba(&scene, 2, local[2])?;
    let xz = palace_scene_slice_rgba(&scene, 1, local[1])?;
    let yz = palace_scene_slice_rgba(&scene, 0, local[0])?;
    Ok(PortableOrthogonalSlices {
        planes: [xy, xz, yz],
        level,
        voxel_shape_xyz,
        crosshair_xyz,
    })
}

/// [`portable_orthogonal_slices`] encoded as three PNGs, in XY, XZ, YZ order.
pub fn portable_orthogonal_slice_pngs(
    session: &LocalSession,
    crosshair_xyz: Option<[u32; 3]>,
) -> Result<([Vec<u8>; 3], PortableOrthogonalSlices), String> {
    let slices = portable_orthogonal_slices(session, crosshair_xyz)?;
    let encode = |plane: &(u32, u32, Vec<u8>)| -> Result<Vec<u8>, String> {
        let frame = palace_png::RgbaFrame::new(plane.0, plane.1, plane.2.clone())
            .map_err(|error| error.to_string())?;
        Ok(palace_png::encode_rgba(&frame))
    };
    let pngs = [
        encode(&slices.planes[0])?,
        encode(&slices.planes[1])?,
        encode(&slices.planes[2])?,
    ];
    Ok((pngs, slices))
}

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

/// Sample raw channel values along an XY line while reading only the chunks crossed by it.
/// The endpoints and Z coordinate use level-zero voxel coordinates; `level` selects the pyramid
/// that supplies the samples, normally the level currently displayed by the browser.
pub fn portable_plane_line_profile(
    session: &LocalSession,
    plane: OrthogonalPlane,
    level: u32,
    from: [f64; 2],
    to: [f64; 2],
    cut: f64,
    channels: &[usize],
    maximum_samples: usize,
) -> Result<LineProfile, String> {
    if from
        .iter()
        .chain(&to)
        .chain(std::iter::once(&cut))
        .any(|value| !value.is_finite())
    {
        return Err("profile coordinates must be finite".into());
    }
    if channels.is_empty() {
        return Err("profile needs at least one channel".into());
    }
    if maximum_samples < 2 {
        return Err("profile sample limit must be at least two".into());
    }
    let limits = LayerRenderLimits::new(4, 4);
    let request = session
        .local_layer_render_requests_at_level(limits, level)
        .map_err(|error| error.to_string())?
        .into_iter()
        .next()
        .ok_or_else(|| "no image layer to sample".to_owned())?;
    let scalar_type =
        portable_scalar_type(&request.source.dtype).map_err(|error| error.to_string())?;
    let shape: [u64; 3] = std::array::from_fn(|axis| request.source.spatial_shape(axis).max(1));
    let shape0: [u64; 3] = session
        .local_layer_render_requests_at_level(limits, 0)
        .map_err(|error| error.to_string())?
        .into_iter()
        .next()
        .map(|request| std::array::from_fn(|axis| request.source.spatial_shape(axis).max(1)))
        .ok_or_else(|| "no level-zero image layer to sample".to_owned())?;
    let frame = plane.frame();
    let (h_axis, v_axis, cut_axis) = frame.axis_indices();
    let source_point = |point: [f64; 2]| {
        [
            (point[0] * shape[h_axis] as f64 / shape0[h_axis] as f64)
                .clamp(0.0, shape[h_axis].saturating_sub(1) as f64),
            (point[1] * shape[v_axis] as f64 / shape0[v_axis] as f64)
                .clamp(0.0, shape[v_axis].saturating_sub(1) as f64),
        ]
    };
    let source_from = source_point(from);
    let source_to = source_point(to);
    let source_length = (source_to[0] - source_from[0]).hypot(source_to[1] - source_from[1]);
    let count = ((source_length.ceil() as usize).saturating_add(1)).clamp(2, maximum_samples);
    let source_cut = (cut * shape[cut_axis] as f64 / shape0[cut_axis] as f64)
        .floor()
        .clamp(0.0, shape[cut_axis].saturating_sub(1) as f64) as u64;
    let coordinates = (0..count)
        .map(|sample| {
            let t = sample as f64 / (count - 1) as f64;
            frame.plane_to_xyz(
                [
                    (source_from[0] + (source_to[0] - source_from[0]) * t).round() as u64,
                    (source_from[1] + (source_to[1] - source_from[1]) * t).round() as u64,
                ],
                source_cut,
            )
        })
        .collect::<Vec<_>>();
    let chunk_shape: [u64; 3] =
        std::array::from_fn(|axis| request.source.spatial_chunk_shape(axis).max(1));
    let chunk_counts: [u64; 3] =
        std::array::from_fn(|axis| shape[axis].div_ceil(chunk_shape[axis]));
    let chunk_index = |coordinate: [u64; 3]| {
        let chunk: [u64; 3] = std::array::from_fn(|axis| coordinate[axis] / chunk_shape[axis]);
        u32::try_from(chunk[0] + chunk_counts[0] * (chunk[1] + chunk_counts[1] * chunk[2]))
            .map_err(|_| "profile chunk index exceeds u32".to_owned())
    };
    let mut indices = coordinates
        .iter()
        .copied()
        .map(chunk_index)
        .collect::<Result<Vec<_>, _>>()?;
    indices.sort_unstable();
    indices.dedup();
    let line_length = (to[0] - from[0]).hypot(to[1] - from[1]);
    let from_xyz = frame.plane_to_xyz(from, cut);
    let to_xyz = frame.plane_to_xyz(to, cut);
    let physical_length = session
        .voxel_point_physical_f64(from_xyz)
        .and_then(|start| {
            session.voxel_point_physical_f64(to_xyz).map(|end| {
                end.iter()
                    .zip(start)
                    .map(|(end, start)| (end - start).powi(2))
                    .sum::<f64>()
                    .sqrt()
            })
        })
        .ok()
        .filter(|length| length.is_finite());
    let physical_unit = session
        .portable_layer_plane_unit(request.layer.layer_id, h_axis, v_axis)
        .ok()
        .flatten();
    let samples = (0..count)
        .map(|sample| {
            let t = sample as f64 / (count - 1) as f64;
            let uv = [
                (from[0] + (to[0] - from[0]) * t) as f32,
                (from[1] + (to[1] - from[1]) * t) as f32,
            ];
            ProfileSample {
                distance: (line_length * t) as f32,
                x: uv[0],
                y: uv[1],
                xyz: frame.plane_to_xyz(uv, cut as f32),
            }
        })
        .collect::<Vec<_>>();
    let channels = channels
        .iter()
        .map(|&channel| {
            if !request
                .layer
                .channels
                .iter()
                .any(|item| item.source_index as usize == channel)
            {
                return Err(format!("profile channel {channel} is outside the image"));
            }
            let source_channel = u32::try_from(channel)
                .map_err(|_| format!("profile channel {channel} exceeds u32"))?;
            let words = session
                .layer_chunk_words_cached(
                    limits,
                    request.layer.layer_id,
                    level,
                    source_channel,
                    &indices,
                )
                .map_err(|error| error.to_string())?;
            let values = coordinates
                .iter()
                .copied()
                .map(|coordinate| {
                    let chunk: [u64; 3] =
                        std::array::from_fn(|axis| coordinate[axis] / chunk_shape[axis]);
                    let index = chunk_index(coordinate)?;
                    let position = indices
                        .binary_search(&index)
                        .expect("profile planned every sampled chunk");
                    let local: [u64; 3] = std::array::from_fn(|axis| {
                        coordinate[axis] - chunk[axis] * chunk_shape[axis]
                    });
                    let logical: [u64; 3] = std::array::from_fn(|axis| {
                        (shape[axis] - chunk[axis] * chunk_shape[axis]).min(chunk_shape[axis])
                    });
                    let offset =
                        (local[0] + logical[0] * (local[1] + logical[1] * local[2])) as usize;
                    Ok(portable_scalar_value(scalar_type, words[position][offset]))
                })
                .collect::<Result<Vec<_>, String>>()?;
            Ok(ProfileChannel {
                index: channel,
                values,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(LineProfile {
        level,
        plane,
        cut: cut.clamp(0.0, shape0[cut_axis].saturating_sub(1) as f64) as u32,
        z: from_xyz[2].clamp(0.0, shape0[2].saturating_sub(1) as f64) as u32,
        pixel_length: line_length,
        physical_length,
        physical_unit,
        samples,
        channels,
    })
}

/// Compatibility wrapper for callers that have not migrated from the XY-only API.
pub fn portable_xy_line_profile(
    session: &LocalSession,
    level: u32,
    from: [f64; 2],
    to: [f64; 2],
    z: f64,
    channels: &[usize],
    maximum_samples: usize,
) -> Result<LineProfile, String> {
    portable_plane_line_profile(
        session,
        OrthogonalPlane::Xy,
        level,
        from,
        to,
        z,
        channels,
        maximum_samples,
    )
}

pub fn portable_pyramid_shapes_xyz(session: &LocalSession) -> Result<Vec<[u32; 3]>, String> {
    let primary = session
        .layer_channels()
        .into_iter()
        .find(|l| l.instance_id == "primary")
        .ok_or("image stack has no primary reference")?;
    let (levels, _) = session
        .layer_storage(newvolim_scene::LayerId(primary.layer_id))
        .map_err(|e| e.to_string())?;
    levels
        .into_iter()
        .map(|l| {
            l.shape_xyz
                .map(u32::try_from)
                .into_iter()
                .collect::<Result<Vec<_>, _>>()
                .map(|s| [s[0], s[1], s[2]])
                .map_err(|_| "reference pyramid shape exceeds u32".into())
        })
        .collect()
}

/// One native-resolution, source-aligned tile for an orthogonal browser cache. `cut` is expressed
/// in level-zero voxels so a pyramid change does not move the selected slice.
pub fn portable_plane_tile_png(
    session: &LocalSession,
    plane: OrthogonalPlane,
    level: u32,
    cut: u32,
    tile_u: u32,
    tile_v: u32,
    tile_edge: u32,
    window_overrides: &[(usize, [f64; 2])],
) -> Result<(Vec<u8>, [u32; 2]), String> {
    if crate::comparison_slice::needs_common_frame(session) {
        return crate::comparison_slice::tile(
            session,
            plane,
            level,
            cut,
            tile_u,
            tile_v,
            tile_edge,
            window_overrides,
        );
    }
    let limits = LayerRenderLimits::new(4, 4);
    let request = session
        .local_layer_render_requests_at_level(limits, level)
        .map_err(|error| error.to_string())?
        .into_iter()
        .next()
        .ok_or_else(|| "no image layer to tile".to_owned())?;
    let scalar_type =
        portable_scalar_type(&request.source.dtype).map_err(|error| error.to_string())?;
    let shape: [u64; 3] = std::array::from_fn(|axis| request.source.spatial_shape(axis));
    let shape0: [u64; 3] = session
        .local_layer_render_requests_at_level(limits, 0)
        .map_err(|error| error.to_string())?
        .into_iter()
        .find(|base| base.layer.layer_id == request.layer.layer_id)
        .map(|base| std::array::from_fn(|axis| base.source.spatial_shape(axis)))
        .ok_or_else(|| "image layer has no level-zero source".to_owned())?;
    let frame = plane.frame();
    let (h_axis, v_axis, cut_axis) = frame.axis_indices();
    let origin = [
        u64::from(tile_u) * u64::from(tile_edge),
        u64::from(tile_v) * u64::from(tile_edge),
    ];
    if origin[0] >= shape[h_axis] || origin[1] >= shape[v_axis] {
        return Err(format!(
            "{} tile is outside the pyramid level",
            plane.label()
        ));
    }
    let extent = [
        u32::try_from((shape[h_axis] - origin[0]).min(u64::from(tile_edge))).unwrap(),
        u32::try_from((shape[v_axis] - origin[1]).min(u64::from(tile_edge))).unwrap(),
    ];
    let chunk_shape: [u64; 3] =
        std::array::from_fn(|axis| request.source.spatial_chunk_shape(axis).max(1));
    let counts: [u64; 3] = std::array::from_fn(|axis| shape[axis].div_ceil(chunk_shape[axis]));
    let chunk_min = [
        origin[0] / chunk_shape[h_axis],
        origin[1] / chunk_shape[v_axis],
    ];
    let chunk_max = [
        (origin[0] + u64::from(extent[0]) - 1) / chunk_shape[h_axis],
        (origin[1] + u64::from(extent[1]) - 1) / chunk_shape[v_axis],
    ];
    let source_cut = (u64::from(cut) * shape[cut_axis] / shape0[cut_axis].max(1))
        .min(shape[cut_axis].saturating_sub(1));
    let cut_chunk = source_cut / chunk_shape[cut_axis];
    let mut indices = Vec::new();
    for v in chunk_min[1]..=chunk_max[1] {
        for u in chunk_min[0]..=chunk_max[0] {
            let chunk = frame.plane_to_xyz([u, v], cut_chunk);
            indices.push(
                u32::try_from(chunk[0] + counts[0] * (chunk[1] + counts[1] * chunk[2]))
                    .map_err(|_| "orthogonal tile chunk index exceeds u32")?,
            );
        }
    }
    indices.sort_unstable();
    indices.dedup();
    let words = request
        .layer
        .channels
        .iter()
        .map(|channel| {
            session
                .layer_chunk_words_cached(
                    limits,
                    request.layer.layer_id,
                    level,
                    channel.source_index,
                    &indices,
                )
                .map_err(|error| error.to_string())
        })
        .collect::<Result<Vec<_>, _>>()?;
    let transfers = request
        .layer
        .channels
        .iter()
        .map(|channel| {
            let mut transfer = newvolim_render::PortableChannelTransfer::from(channel);
            if let Some((_, [start, end])) = window_overrides
                .iter()
                .find(|(source_index, _)| *source_index == channel.source_index as usize)
            {
                if !start.is_finite() || !end.is_finite() || start >= end {
                    return Err(format!(
                        "invalid 2D window {start}..{end} for channel {}",
                        channel.source_index
                    ));
                }
                transfer.window_start = *start;
                transfer.window_end = *end;
            }
            Ok(transfer)
        })
        .collect::<Result<Vec<_>, String>>()?;
    let pixel_count = usize::try_from(u64::from(extent[0]) * u64::from(extent[1])).unwrap();
    let mut rgba = Vec::with_capacity(pixel_count * 4);
    // Reuse one sample array for the complete tile. Allocating a Vec for every pixel made a
    // 512×512 two-channel tile perform more than 262,000 heap allocations after its chunks were
    // already cached, which dominated interactive plane changes.
    let mut samples = vec![0.0; words.len()];
    for pixel in 0..pixel_count {
        let coordinate = frame.plane_to_xyz(
            [
                origin[0] + pixel as u64 % u64::from(extent[0]),
                origin[1] + pixel as u64 / u64::from(extent[0]),
            ],
            source_cut,
        );
        let chunk: [u64; 3] = std::array::from_fn(|axis| coordinate[axis] / chunk_shape[axis]);
        let index = (chunk[0] + counts[0] * (chunk[1] + counts[1] * chunk[2])) as u32;
        let position = indices
            .binary_search(&index)
            .expect("tile planned its pixel chunk");
        let local: [u64; 3] =
            std::array::from_fn(|axis| coordinate[axis] - chunk[axis] * chunk_shape[axis]);
        let logical: [u64; 3] = std::array::from_fn(|axis| {
            (shape[axis] - chunk[axis] * chunk_shape[axis]).min(chunk_shape[axis])
        });
        let offset = (local[0] + logical[0] * (local[1] + logical[1] * local[2])) as usize;
        for (sample, channel) in samples.iter_mut().zip(&words) {
            *sample = f64::from(portable_scalar_value(
                scalar_type,
                channel[position][offset],
            ));
        }
        let linear = newvolim_render::composite_portable_scene_samples(&[(&transfers, &samples)])
            .expect("orthogonal tile channel samples match transfers");
        rgba.extend_from_slice(&portable_linear_premultiplied_to_srgb8(linear));
    }
    let frame = palace_png::RgbaFrame::new(extent[0], extent[1], rgba)
        .map_err(|error| error.to_string())?;
    Ok((palace_png::encode_rgba(&frame), extent))
}

/// Compatibility wrapper for the former two-dimensional XY tile route.
pub fn portable_xy_tile_png(
    session: &LocalSession,
    level: u32,
    tile_x: u32,
    tile_y: u32,
    tile_edge: u32,
    window_overrides: &[(usize, [f64; 2])],
) -> Result<(Vec<u8>, [u32; 2]), String> {
    portable_plane_tile_png(
        session,
        OrthogonalPlane::Xy,
        level,
        0,
        tile_x,
        tile_y,
        tile_edge,
        window_overrides,
    )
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

/// Composite straight-alpha sRGB pixels over black for models that accept opaque RGB input.
/// Slice rendering stores channel intensity partly in alpha (for example, a white grayscale
/// channel is `[255, 255, 255, intensity]`), so simply dropping alpha destroys the image.
pub fn rgba_over_black_rgb(rgba: &[u8]) -> Vec<u8> {
    rgba.chunks_exact(4)
        .flat_map(|pixel| {
            let alpha = u16::from(pixel[3]);
            [
                ((u16::from(pixel[0]) * alpha + 127) / 255) as u8,
                ((u16::from(pixel[1]) * alpha + 127) / 255) as u8,
                ((u16::from(pixel[2]) * alpha + 127) / 255) as u8,
            ]
        })
        .collect()
}

pub fn portable_xy_crop_rgba(
    session: &LocalSession,
    z: u32,
    bounds: [f64; 4],
    maximum_side: u32,
) -> Result<PortableXyCrop, String> {
    portable_plane_crop_rgba(session, 2, z, bounds, maximum_side)
}

/// A bounded crop of any orthogonal plane. `cut_axis` is an XYZ axis; bounds use the plane's
/// horizontal and vertical level-zero axes (XY, XZ, or YZ respectively).
pub fn portable_plane_crop_rgba(
    session: &LocalSession,
    cut_axis: usize,
    cut_index: u32,
    bounds: [f64; 4],
    maximum_side: u32,
) -> Result<PortableXyCrop, String> {
    let (h_axis, v_axis, plane_index) = match cut_axis {
        2 => (0, 1, 0),
        1 => (0, 2, 1),
        0 => (1, 2, 2),
        _ => return Err("orthogonal crop cut axis is outside XYZ".into()),
    };
    let limits = LayerRenderLimits::new(4, 4);
    let base = session
        .local_layer_render_requests(limits)
        .map_err(|error| error.to_string())?
        .into_iter()
        .next()
        .ok_or_else(|| "no image layer to crop".to_owned())?;
    let shape0: [u64; 3] = std::array::from_fn(|axis| base.source.spatial_shape(axis));
    let voxel_shape_xyz = shape0.map(|extent| u32::try_from(extent).unwrap_or(u32::MAX));
    let x0 = bounds[0].min(bounds[2]).clamp(0.0, shape0[h_axis] as f64);
    let y0 = bounds[1].min(bounds[3]).clamp(0.0, shape0[v_axis] as f64);
    let x1 = bounds[0].max(bounds[2]).clamp(0.0, shape0[h_axis] as f64);
    let y1 = bounds[1].max(bounds[3]).clamp(0.0, shape0[v_axis] as f64);
    let extent_xy = [(x1 - x0).max(1.0), (y1 - y0).max(1.0)];
    let output_scale = (maximum_side.max(1) as f64 / extent_xy[0].max(extent_xy[1])).min(1.0);
    let pane_size = [
        (extent_xy[0] * output_scale).round().max(1.0) as u32,
        (extent_xy[1] * output_scale).round().max(1.0) as u32,
    ];
    let fit = (pane_size[0] as f64 / shape0[h_axis].max(1) as f64)
        .min(pane_size[1] as f64 / shape0[v_axis].max(1) as f64);
    let zoom = (pane_size[0] as f64 / extent_xy[0] / fit).max(0.01);
    let mut focus = [0.0; 3];
    focus[h_axis] = (x0 + x1) * 0.5;
    focus[v_axis] = (y0 + y1) * 0.5;
    focus[cut_axis] = cut_index as f64;
    let mut crosshair = std::array::from_fn(|axis| focus[axis].round() as u32);
    crosshair[cut_axis] = cut_index.min(voxel_shape_xyz[cut_axis].saturating_sub(1));
    let ((width, height, rgba), level) = portable_orthogonal_view_plane(
        session,
        &base,
        shape0,
        crosshair,
        focus,
        pane_size,
        zoom,
        plane_index,
    )?;
    Ok(PortableXyCrop {
        width,
        height,
        rgba,
        level,
        origin_xy: [x0, y0],
        extent_xy,
        voxel_shape_xyz,
        z: crosshair[cut_axis],
    })
}

/// Render one screen-sized orthogonal viewport. Pyramid selection is based on physical output
/// pixels, while only chunks intersecting the visible rectangle and cut plane are decoded.
fn portable_orthogonal_view_plane(
    session: &LocalSession,
    base: &LocalLayerRenderRequest,
    shape0: [u64; 3],
    crosshair_xyz: [u32; 3],
    focus_xyz: [f64; 3],
    pane_size: [u32; 2],
    zoom: f64,
    plane_index: usize,
) -> Result<((u32, u32, Vec<u8>), u32), String> {
    let plan = plan_orthogonal_views_within_budget(
        session,
        base,
        shape0,
        crosshair_xyz,
        focus_xyz,
        pane_size,
        &[(plane_index, zoom)],
    )?
    .remove(0);
    render_orthogonal_view_plane(session, &plan)
}

/// Plan each `(plane, zoom)` at its screen-resolution level; then, while the planes together
/// would decode more than the per-view budget, step the most expensive plane that still has a
/// coarser level one level coarser. A view a little below screen resolution beats a refused
/// one — this is what lets a store whose fine levels have huge shards but whose coarse levels
/// do not (a pyramid added in place) show its fitted views. Only a view still over budget at
/// the coarsest levels is refused, with the budget's message.
fn plan_orthogonal_views_within_budget(
    session: &LocalSession,
    base: &LocalLayerRenderRequest,
    shape0: [u64; 3],
    crosshair_xyz: [u32; 3],
    focus_xyz: [f64; 3],
    pane_size: [u32; 2],
    planes: &[(usize, f64)],
) -> Result<Vec<OrthogonalPlanePlan>, String> {
    let plan = |(plane_index, zoom): (usize, f64), coarsen: u32| {
        plan_orthogonal_view_plane_coarsened(
            session,
            base,
            shape0,
            crosshair_xyz,
            focus_xyz,
            pane_size,
            zoom,
            plane_index,
            coarsen,
        )
    };
    let mut coarsen = vec![0_u32; planes.len()];
    let mut plans = planes
        .iter()
        .map(|&plane| plan(plane, 0))
        .collect::<Result<Vec<_>, _>>()?;
    loop {
        let refusal = match check_orthogonal_view_decode(session, &plans) {
            Ok(()) => return Ok(plans),
            Err(refusal) => refusal,
        };
        let Some(index) = (0..plans.len())
            .filter(|&index| plans[index].level < plans[index].coarsest_level)
            .max_by_key(|&index| plans[index].decode_voxels())
        else {
            return Err(refusal);
        };
        coarsen[index] += 1;
        plans[index] = plan(planes[index], coarsen[index])?;
    }
}

/// One orthogonal viewport's level and the chunks it crosses: everything decided before any
/// chunk is decoded, so a view's total decode can be judged first.
struct OrthogonalPlanePlan {
    level: u32,
    request: LocalLayerRenderRequest,
    shape0: [u64; 3],
    shape: [u64; 3],
    chunk_shape: [u64; 3],
    chunk_counts: [u64; 3],
    chunk_indices: Vec<u32>,
    axes: (usize, usize, usize),
    cut: u64,
    scale: f64,
    focus_xyz: [f64; 3],
    pane_size: [u32; 2],
    /// The layer's coarsest level, so a caller knows whether it can coarsen further.
    coarsest_level: u32,
}

impl OrthogonalPlanePlan {
    /// Voxels this plane decodes per channel: its chunks, each clipped to the level.
    fn decode_voxels(&self) -> u64 {
        let chunk: u64 = (0..3)
            .map(|axis| self.chunk_shape[axis].min(self.shape[axis]).max(1))
            .product();
        chunk.saturating_mul(self.chunk_indices.len() as u64)
    }
}

/// Exact screen-selected plan retained for coordinate and budget regression tests.
#[cfg(test)]
fn plan_orthogonal_view_plane(
    session: &LocalSession,
    base: &LocalLayerRenderRequest,
    shape0: [u64; 3],
    crosshair_xyz: [u32; 3],
    focus_xyz: [f64; 3],
    pane_size: [u32; 2],
    zoom: f64,
    plane_index: usize,
) -> Result<OrthogonalPlanePlan, String> {
    plan_orthogonal_view_plane_coarsened(
        session,
        base,
        shape0,
        crosshair_xyz,
        focus_xyz,
        pane_size,
        zoom,
        plane_index,
        0,
    )
}

/// Plans one orthogonal plane at `coarsen` levels coarser than the screen asks for (clamped to
/// the coarsest level).
#[allow(clippy::too_many_arguments)]
fn plan_orthogonal_view_plane_coarsened(
    session: &LocalSession,
    base: &LocalLayerRenderRequest,
    shape0: [u64; 3],
    crosshair_xyz: [u32; 3],
    focus_xyz: [f64; 3],
    pane_size: [u32; 2],
    zoom: f64,
    plane_index: usize,
    coarsen: u32,
) -> Result<OrthogonalPlanePlan, String> {
    let limits = LayerRenderLimits::new(4, 4);
    let (horizontal_axis, vertical_axis, cut_axis) = match plane_index {
        0 => (0, 1, 2),
        1 => (0, 2, 1),
        2 => (1, 2, 0),
        _ => return Err("orthogonal plane index is outside XY/XZ/YZ".into()),
    };
    let [width, height] = pane_size;
    let fit = (width as f64 / shape0[horizontal_axis].max(1) as f64)
        .min(height as f64 / shape0[vertical_axis].max(1) as f64);
    let scale = fit * zoom;
    if !scale.is_finite() || scale <= 0.0 {
        return Err("orthogonal viewport scale is invalid".into());
    }
    let meets_screen = |shape: [u64; 3]| {
        shape[horizontal_axis] as f64 >= shape0[horizontal_axis] as f64 * scale
            && shape[vertical_axis] as f64 >= shape0[vertical_axis] as f64 * scale
    };
    let mut candidates = Vec::new();
    let mut screen_level = 0;
    for level in 0.. {
        let Ok(requests) = session.local_layer_render_requests_at_level(limits, level) else {
            break;
        };
        let Some(request) = requests
            .into_iter()
            .find(|request| request.layer.layer_id == base.layer.layer_id)
        else {
            break;
        };
        let shape: [u64; 3] = std::array::from_fn(|axis| request.source.spatial_shape(axis));
        if meets_screen(shape) {
            screen_level = candidates.len();
        }
        candidates.push((level, request, shape));
    }
    let coarsest_level = candidates
        .len()
        .checked_sub(1)
        .ok_or_else(|| "no pyramid level to slice".to_owned())?;
    let (level, request, shape) = candidates.swap_remove(
        screen_level
            .saturating_add(coarsen as usize)
            .min(coarsest_level),
    );
    let coarsest_level = coarsest_level as u32;
    let chunk_shape: [u64; 3] =
        std::array::from_fn(|axis| request.source.spatial_chunk_shape(axis).max(1));
    let chunk_counts: [u64; 3] =
        std::array::from_fn(|axis| shape[axis].div_ceil(chunk_shape[axis]));
    let source_at = |axis: usize, pixel: f64, extent: u32| {
        let level_zero = focus_xyz[axis] + (pixel + 0.5 - extent as f64 * 0.5) / scale;
        (level_zero * shape[axis] as f64 / shape0[axis].max(1) as f64).floor() as i64
    };
    let axis_range = |axis: usize, extent: u32| {
        let first = source_at(axis, 0.0, extent);
        let last = source_at(axis, extent.saturating_sub(1) as f64, extent);
        let maximum = shape[axis].saturating_sub(1) as i64;
        (
            first.min(last).clamp(0, maximum) as u64,
            first.max(last).clamp(0, maximum) as u64,
        )
    };
    let (horizontal_min, horizontal_max) = axis_range(horizontal_axis, width);
    let (vertical_min, vertical_max) = axis_range(vertical_axis, height);
    let cut = (u64::from(crosshair_xyz[cut_axis]) * shape[cut_axis] / shape0[cut_axis].max(1))
        .min(shape[cut_axis].saturating_sub(1));
    let mut voxel_min = [0; 3];
    let mut voxel_max = shape.map(|extent| extent.saturating_sub(1));
    voxel_min[horizontal_axis] = horizontal_min;
    voxel_max[horizontal_axis] = horizontal_max;
    voxel_min[vertical_axis] = vertical_min;
    voxel_max[vertical_axis] = vertical_max;
    voxel_min[cut_axis] = cut;
    voxel_max[cut_axis] = cut;
    let chunk_min: [u64; 3] = std::array::from_fn(|axis| voxel_min[axis] / chunk_shape[axis]);
    let chunk_max: [u64; 3] = std::array::from_fn(|axis| voxel_max[axis] / chunk_shape[axis]);
    let mut chunk_indices = Vec::new();
    for z in chunk_min[2]..=chunk_max[2] {
        for y in chunk_min[1]..=chunk_max[1] {
            for x in chunk_min[0]..=chunk_max[0] {
                let index = x + chunk_counts[0] * (y + chunk_counts[1] * z);
                chunk_indices
                    .push(u32::try_from(index).map_err(|_| "slice chunk index exceeds u32")?);
            }
        }
    }
    Ok(OrthogonalPlanePlan {
        level,
        request,
        shape0,
        shape,
        chunk_shape,
        chunk_counts,
        chunk_indices,
        axes: (horizontal_axis, vertical_axis, cut_axis),
        cut,
        scale,
        focus_xyz,
        pane_size,
        coarsest_level,
    })
}

/// Refuse a view whose planes together would decode more than
/// [`MAX_ORTHOGONAL_VIEW_DECODE_BYTES`]: distinct chunks (planes share some) × channels × the
/// chunk's stored bytes. Cheap — shapes only — and run before any chunk is read, so a store
/// with huge shards and no pyramid is reported instead of decoded for minutes.
fn check_orthogonal_view_decode(
    session: &LocalSession,
    plans: &[OrthogonalPlanePlan],
) -> Result<(), String> {
    let Some(first) = plans.first() else {
        return Ok(());
    };
    let width = crate::session::portable_dtype_width(&first.request.source.dtype)
        .map_err(|error| error.to_string())? as u64;
    let mut distinct = std::collections::HashSet::new();
    let mut decode_bytes = 0_u64;
    let mut largest_chunk = [0_u64; 3];
    for plan in plans {
        let channels = plan.request.layer.channels.len().max(1) as u64;
        let chunk: [u64; 3] =
            std::array::from_fn(|axis| plan.chunk_shape[axis].min(plan.shape[axis]).max(1));
        if chunk.iter().product::<u64>() > largest_chunk.iter().product::<u64>() {
            largest_chunk = chunk;
        }
        for &index in &plan.chunk_indices {
            if distinct.insert((plan.request.layer.layer_id, plan.level, index)) {
                decode_bytes = decode_bytes
                    .saturating_add(chunk.iter().product::<u64>().saturating_mul(width) * channels);
            }
        }
    }
    if decode_bytes <= MAX_ORTHOGONAL_VIEW_DECODE_BYTES {
        return Ok(());
    }
    let (levels, budget) = session
        .layer_storage(first.request.layer.layer_id)
        .map_err(|error| error.to_string())?;
    Err(orthogonal_decode_message(
        &budget,
        &levels,
        distinct.len() as u64,
        [largest_chunk[2], largest_chunk[1], largest_chunk[0]],
        largest_chunk.iter().product::<u64>() * width,
        decode_bytes,
    ))
}

fn render_orthogonal_view_plane(
    session: &LocalSession,
    plan: &OrthogonalPlanePlan,
) -> Result<((u32, u32, Vec<u8>), u32), String> {
    let limits = LayerRenderLimits::new(4, 4);
    let OrthogonalPlanePlan {
        level,
        ref request,
        shape0,
        shape,
        chunk_shape,
        chunk_counts,
        ref chunk_indices,
        axes: (horizontal_axis, vertical_axis, _),
        cut,
        scale,
        focus_xyz,
        pane_size: [width, height],
        coarsest_level: _,
    } = *plan;
    let source_at = |axis: usize, pixel: f64, extent: u32| {
        let level_zero = focus_xyz[axis] + (pixel + 0.5 - extent as f64 * 0.5) / scale;
        (level_zero * shape[axis] as f64 / shape0[axis].max(1) as f64).floor() as i64
    };
    let channel_words = request
        .layer
        .channels
        .iter()
        .map(|channel| {
            session
                .layer_chunk_words_cached(
                    limits,
                    request.layer.layer_id,
                    level,
                    channel.source_index,
                    chunk_indices,
                )
                .map_err(|error| error.to_string())
        })
        .collect::<Result<Vec<_>, _>>()?;
    let transfers = request
        .layer
        .channels
        .iter()
        .map(newvolim_render::PortableChannelTransfer::from)
        .collect::<Vec<_>>();
    let pixels = usize::try_from(width)
        .ok()
        .and_then(|width| width.checked_mul(height as usize))
        .ok_or_else(|| "orthogonal viewport dimensions overflow".to_owned())?;
    let rgba = (0..pixels)
        .flat_map(|pixel| {
            let screen = [pixel % width as usize, pixel / width as usize];
            let mut coordinate = [cut as i64; 3];
            coordinate[horizontal_axis] = source_at(horizontal_axis, screen[0] as f64, width);
            coordinate[vertical_axis] = source_at(vertical_axis, screen[1] as f64, height);
            let samples = channel_words
                .iter()
                .map(|chunks| {
                    if coordinate
                        .iter()
                        .enumerate()
                        .any(|(axis, &value)| value < 0 || value as u64 >= shape[axis])
                    {
                        return f64::NAN;
                    }
                    let chunk_xyz: [u64; 3] =
                        std::array::from_fn(|axis| coordinate[axis] as u64 / chunk_shape[axis]);
                    let chunk_index = (chunk_xyz[0]
                        + chunk_counts[0] * (chunk_xyz[1] + chunk_counts[1] * chunk_xyz[2]))
                        as u32;
                    let Ok(chunk_position) = chunk_indices.binary_search(&chunk_index) else {
                        return f64::NAN;
                    };
                    let local: [u64; 3] = std::array::from_fn(|axis| {
                        coordinate[axis] as u64 - chunk_xyz[axis] * chunk_shape[axis]
                    });
                    let logical: [u64; 3] = std::array::from_fn(|axis| {
                        (shape[axis] - chunk_xyz[axis] * chunk_shape[axis]).min(chunk_shape[axis])
                    });
                    let offset = local[0] + logical[0] * (local[1] + logical[1] * local[2]);
                    chunks[chunk_position]
                        .get(offset as usize)
                        .copied()
                        .map(f64::from)
                        .unwrap_or(f64::NAN)
                })
                .collect::<Vec<_>>();
            let linear =
                newvolim_render::composite_portable_scene_samples(&[(&transfers, &samples)])
                    .expect("orthogonal viewport channel samples match transfers");
            portable_linear_premultiplied_to_srgb8(linear)
        })
        .collect();
    Ok(((width, height, rgba), level))
}

/// View-aware counterpart used by the socket 2D viewer. Each plane independently chooses a
/// level from its own zoom and renders exactly the pixels visible in the pane.
pub fn portable_orthogonal_slice_pngs_for_view(
    session: &LocalSession,
    crosshair_xyz: Option<[u32; 3]>,
    pane_size: [u32; 2],
    zooms: [f64; 3],
    focus_normalized_xyz: Option<[f32; 3]>,
) -> Result<([Vec<u8>; 3], PortableOrthogonalViewSlices), String> {
    if !session.has_visible_image_layer() {
        return hidden_orthogonal_slices(session, crosshair_xyz, pane_size);
    }
    if crate::comparison_slice::needs_common_frame(session) {
        let shape = session
            .summary()
            .voxel_shape_xyz
            .ok_or("reference image has no shape")?
            .map(|n| u32::try_from(n).unwrap_or(u32::MAX));
        let crosshair = crosshair_xyz.unwrap_or(shape.map(|n| n / 2)).map(|n| n);
        let crosshair = std::array::from_fn(|d| crosshair[d].min(shape[d].saturating_sub(1)));
        let focus = focus_normalized_xyz
            .map(|p| std::array::from_fn(|d| f64::from(p[d]) * f64::from(shape[d])))
            .unwrap_or(crosshair.map(|n| f64::from(n) + 0.5));
        let definitions = [
            (OrthogonalPlane::Xy, 2),
            (OrthogonalPlane::Xz, 1),
            (OrthogonalPlane::Yz, 0),
        ];
        let mut rendered = Vec::new();
        for (i, (plane, axis)) in definitions.into_iter().enumerate() {
            rendered.push(crate::comparison_slice::viewport(
                session,
                plane,
                crosshair[axis],
                focus,
                pane_size,
                zooms[i],
            )?);
        }
        let planes: [(u32, u32, Vec<u8>); 3] =
            rendered.try_into().map_err(|_| "comparison plane count")?;
        let pngs = planes
            .iter()
            .map(|p| {
                palace_png::RgbaFrame::new(p.0, p.1, p.2.clone())
                    .map(|image| palace_png::encode_rgba(&image))
                    .map_err(|e| e.to_string())
            })
            .collect::<Result<Vec<_>, _>>()?
            .try_into()
            .map_err(|_| "comparison plane count")?;
        return Ok((
            pngs,
            PortableOrthogonalViewSlices {
                planes,
                levels: [0; 3],
                voxel_shape_xyz: shape,
                crosshair_xyz: crosshair,
                pyramid_shapes_xyz: portable_pyramid_shapes_xyz(session)?,
            },
        ));
    }
    let limits = LayerRenderLimits::new(4, 4);
    let base = session
        .local_layer_render_requests(limits)
        .map_err(|error| error.to_string())?
        .into_iter()
        .next()
        .ok_or_else(|| "no image layer to slice".to_owned())?;
    let shape0: [u64; 3] = std::array::from_fn(|axis| base.source.spatial_shape(axis));
    let voxel_shape_xyz: [u32; 3] =
        std::array::from_fn(|axis| u32::try_from(shape0[axis]).unwrap_or(u32::MAX));
    let requested = crosshair_xyz.unwrap_or(std::array::from_fn(|axis| voxel_shape_xyz[axis] / 2));
    let crosshair_xyz: [u32; 3] =
        std::array::from_fn(|axis| requested[axis].min(voxel_shape_xyz[axis].saturating_sub(1)));
    let focus_xyz: [f64; 3] = focus_normalized_xyz
        .map(|focus| std::array::from_fn(|axis| f64::from(focus[axis]) * shape0[axis] as f64))
        .unwrap_or_else(|| crosshair_xyz.map(|value| value as f64 + 0.5));
    let plans = plan_orthogonal_views_within_budget(
        session,
        &base,
        shape0,
        crosshair_xyz,
        focus_xyz,
        pane_size,
        &[(0, zooms[0]), (1, zooms[1]), (2, zooms[2])],
    )?;
    let rendered = plans
        .iter()
        .map(|plan| render_orthogonal_view_plane(session, plan))
        .collect::<Result<Vec<_>, _>>()?;
    let levels: [u32; 3] = std::array::from_fn(|plane| rendered[plane].1);
    let planes: [(u32, u32, Vec<u8>); 3] = std::array::from_fn(|plane| rendered[plane].0.clone());
    let encode = |plane: &(u32, u32, Vec<u8>)| -> Result<Vec<u8>, String> {
        let frame = palace_png::RgbaFrame::new(plane.0, plane.1, plane.2.clone())
            .map_err(|error| error.to_string())?;
        Ok(palace_png::encode_rgba(&frame))
    };
    let pngs = [
        encode(&planes[0])?,
        encode(&planes[1])?,
        encode(&planes[2])?,
    ];
    let slices = PortableOrthogonalViewSlices {
        planes,
        levels,
        voxel_shape_xyz,
        crosshair_xyz,
        pyramid_shapes_xyz: portable_pyramid_shapes_xyz(session)?,
    };
    Ok((pngs, slices))
}

/// The orthogonal reply with every image layer hidden: the same geometry (level-zero shape,
/// clamped crosshair, pyramid shapes of the dataset) and transparent pane-sized slices, so the
/// panes keep their placement and draw overlays on the background alone. Nothing is read.
fn hidden_orthogonal_slices(
    session: &LocalSession,
    crosshair_xyz: Option<[u32; 3]>,
    pane_size: [u32; 2],
) -> Result<([Vec<u8>; 3], PortableOrthogonalViewSlices), String> {
    let shape0 = session
        .summary()
        .voxel_shape_xyz
        .ok_or("no image layer to slice")?;
    let voxel_shape_xyz: [u32; 3] =
        std::array::from_fn(|axis| u32::try_from(shape0[axis]).unwrap_or(u32::MAX));
    let requested = crosshair_xyz.unwrap_or(std::array::from_fn(|axis| voxel_shape_xyz[axis] / 2));
    let crosshair_xyz: [u32; 3] =
        std::array::from_fn(|axis| requested[axis].min(voxel_shape_xyz[axis].saturating_sub(1)));
    let pyramid_shapes_xyz = session
        .layer_channels()
        .first()
        .and_then(|layer| {
            session
                .layer_storage(newvolim_scene::LayerId(layer.layer_id))
                .ok()
        })
        .map(|(levels, _)| {
            levels
                .iter()
                .map(|level| {
                    level
                        .shape_xyz
                        .map(|value| u32::try_from(value).unwrap_or(u32::MAX))
                })
                .collect()
        })
        .unwrap_or_else(|| vec![voxel_shape_xyz]);
    let [width, height] = pane_size.map(|value| value.max(1));
    let blank = vec![0_u8; width as usize * height as usize * 4];
    let frame = palace_png::RgbaFrame::new(width, height, blank.clone())
        .map_err(|error| error.to_string())?;
    let png = palace_png::encode_rgba(&frame);
    Ok((
        [png.clone(), png.clone(), png],
        PortableOrthogonalViewSlices {
            planes: std::array::from_fn(|_| (width, height, blank.clone())),
            levels: [0; 3],
            voxel_shape_xyz,
            crosshair_xyz,
            pyramid_shapes_xyz,
        },
    ))
}

/// [`full_level_scene_inputs`] at the camera's levels, stepped coarser until every layer's whole
/// level fits the four static pages — the same retry the demand route makes — returning the
/// levels actually used. This is what the browser packet must use: a pane-sized frame over a
/// real volume asks for a level the pages cannot hold, and a refusal there empties the page's
/// 3D view.
pub fn full_level_scene_inputs_fitting(
    session: &LocalSession,
    request: NativePortableDrawRequest,
) -> Result<
    (
        palace_core::gpu::PortableDvrSceneFrameInput,
        palace_core::gpu::PortablePageTable,
        Vec<palace_core::gpu::PortableRayInterval>,
        Vec<u32>,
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
    let mut levels = demand_scene_levels_fitting(session, size, controls)?;
    loop {
        match full_level_scene_inputs(session, request, &levels) {
            Ok((input, table, rays)) => return Ok((input, table, rays, levels)),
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

/// The client residency plan for a camera: `prepare_demand_scene` minus the pages and rays —
/// what a browser needs to run the residency loop itself and fetch only missed chunks
/// (`newvolim_residency::ClientResidency`). `levels` overrides the camera's choice, which is
/// how a client coarsens after `ExceedsPortableBound`.
pub fn demand_scene_plan(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    levels: Option<&[u32]>,
) -> Result<
    (
        newvolim_residency::ScenePlan,
        Vec<palace_core::gpu::PortableRayInterval>,
    ),
    String,
> {
    demand_scene_plan_inner(session, request, levels, true, true)
}

/// The small plan sent to the browser. Its fitted camera replaces the per-pixel ray response.
pub fn demand_scene_plan_only(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    levels: Option<&[u32]>,
) -> Result<newvolim_residency::ScenePlan, String> {
    demand_scene_plan_inner(session, request, levels, false, true).map(|(plan, _)| plan)
}

/// Source metadata for 2D WebGL assembly. Unlike a 3D render plan this remains available when a
/// store exceeds Palace's four-page volume bound; the browser requests only plane-intersecting
/// chunks and therefore does not inherit that unrelated admission failure.
pub fn source_chunk_plan_only(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    levels: &[u32],
) -> Result<newvolim_residency::SourcePlan, String> {
    // A 2D source manifest is display-neutral: all channels of every visible image layer are
    // listed even when a channel is currently hidden. WebGL can therefore toggle visibility,
    // colour and windows without asking the server to rebuild a pixel/metadata recipe.
    let mut source_session = session.clone();
    for layer in session
        .layer_channels()
        .into_iter()
        .filter(|layer| layer.visible)
    {
        for (channel_index, channel) in layer.channels.into_iter().enumerate() {
            let state = ChannelState {
                enabled: true,
                color_srgb: channel.color_srgb,
                window: ChannelWindow::new(channel.window_start, channel.window_end)
                    .map_err(|error| format!("channel window: {error:?}"))?,
                opacity: channel.opacity,
                inverted: channel.inverted,
                volume_mode: newvolim_scene::ChannelVolumeMode::Volume,
                isosurface_value: ((channel.window_start + channel.window_end) * 0.5) as f32,
            };
            source_session
                .set_source_manifest_channel_state(
                    newvolim_scene::LayerId(layer.layer_id),
                    channel_index,
                    state,
                )
                .map_err(|error| error.to_string())?;
        }
    }
    // Validate the public extent contract even though a source manifest contains no camera.
    desktop_frame_size(request.width, request.height, 1)?;
    let requests = source_session
        .local_layer_render_requests_at_levels(
            LayerRenderLimits::new(usize::MAX, usize::MAX),
            levels,
        )
        .map_err(|error| error.to_string())?;
    let mut ordinal = 0_u32;
    let layers = requests
        .into_iter()
        .zip(levels.iter().copied())
        .map(|(request, level)| {
            let identity = source_session
                .source_identity(request.layer.layer_id, source_session.timepoint())
                .map_err(|error| error.to_string())?;
            let channels = request
                .layer
                .channels
                .into_iter()
                .map(|channel| {
                    let current = ordinal;
                    ordinal = ordinal
                        .checked_add(1)
                        .ok_or_else(|| "source plan channel ordinal overflow".to_owned())?;
                    Ok(newvolim_residency::SourcePlanChannel {
                        source_index: channel.source_index,
                        ordinal: current,
                    })
                })
                .collect::<Result<Vec<_>, String>>()?;
            let transform = source_session
                .portable_layer_level_transform(request.layer.layer_id, level)
                .map_err(|error| error.to_string())?;
            let origin = transform.voxel_to_world([0.0; 3]);
            let voxel_to_world = std::array::from_fn(|row| {
                let basis = std::array::from_fn::<_, 3, _>(|axis| {
                    let mut point = [0.0; 3];
                    point[axis] = 1.0;
                    transform.voxel_to_world(point)[row] - origin[row]
                });
                [basis[0], basis[1], basis[2], origin[row]]
            });
            Ok(newvolim_residency::SourcePlanLayer {
                layer_id: request.layer.layer_id.0,
                source: identity,
                scalar_encoding: palace_scalar_encoding(
                    portable_scalar_type(&request.source.dtype)
                        .map_err(|error| error.to_string())?,
                ) as u32,
                level,
                dimensions_xyz: std::array::from_fn(|axis| {
                    request.source.spatial_shape(axis) as u32
                }),
                chunk_shape_xyz: std::array::from_fn(|axis| {
                    request.source.spatial_chunk_shape(axis) as u32
                }),
                voxel_to_world,
                channels,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(newvolim_residency::SourcePlan { layers })
}

fn demand_scene_plan_inner(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    levels: Option<&[u32]>,
    include_rays: bool,
    enforce_three_d_admission: bool,
) -> Result<
    (
        newvolim_residency::ScenePlan,
        Vec<palace_core::gpu::PortableRayInterval>,
    ),
    String,
> {
    if enforce_three_d_admission {
        if let Some(reason) = session.three_d_unrenderable() {
            return Err(reason);
        }
    }
    if !session.has_visible_image_layer() {
        return hidden_scene_plan(session, request).map(|plan| (plan, Vec::new()));
    }
    let size = desktop_frame_size(request.width, request.height, 1)?;
    let controls = CameraControls {
        focus_xyz: request.focus_xyz,
        orientation: request.orientation,
        orbit_delta: [request.orbit_x, request.orbit_y],
        zoom: request.zoom,
    }
    .validate()
    .map_err(|error| error.to_string())?;
    let levels = match levels {
        Some(levels) => levels.to_vec(),
        None => demand_scene_levels_fitting(session, size, controls)?,
    };
    let limits = if enforce_three_d_admission {
        LayerRenderLimits::new(4, 4)
    } else {
        // WebGL2 composites layers and channels in repeated draw calls; it does not inherit the
        // statically-bound four-by-four Palace pipeline limit.
        LayerRenderLimits::new(usize::MAX, usize::MAX)
    };
    let scene = prepare_demand_scene_inner(session, request, &levels, include_rays, limits)?;
    let level_counts = demand_scene_level_counts(session)?;
    let (reference_transform, reference_dimensions) = fixed_reference_geometry(session)?;
    let dimensions_zyx = [
        reference_dimensions[2],
        reference_dimensions[1],
        reference_dimensions[0],
    ];
    let spacing_zyx = [
        reference_transform.scale[2] as f32,
        reference_transform.scale[1] as f32,
        reference_transform.scale[0] as f32,
    ];
    let basis = palace_frame::camera_ray_basis_for_geometry(dimensions_zyx, spacing_zyx, controls)
        .map_err(|error| error.to_string())?;
    let scene_minimum = std::array::from_fn(|axis| {
        scene
            .layers
            .iter()
            .map(|layer| layer.minimum[axis])
            .fold(f32::INFINITY, f32::min)
    });
    let scene_maximum = std::array::from_fn(|axis| {
        scene
            .layers
            .iter()
            .map(|layer| layer.maximum[axis])
            .fold(f32::NEG_INFINITY, f32::max)
    });
    let mut layers = Vec::with_capacity(scene.layers.len());
    let mut loop_index = 0_usize;
    for layer in &scene.layers {
        let mut channels = Vec::with_capacity(layer.channels.len());
        for selected in &layer.channels {
            let (_, source_index, tag, _) = &scene.loops[loop_index];
            let transfer = &scene.transfers[loop_index];
            channels.push(newvolim_residency::PlanChannel {
                source_index: *source_index,
                ordinal: palace_core::gpu::PortableResidencyTag::channel(*tag),
                tag: *tag,
                owner_base: scene.owners[loop_index],
                transfer_min: transfer.min(),
                transfer_max: transfer.max(),
                transfer_entries: transfer.entries().to_vec(),
                render_mode: match selected.state.volume_mode {
                    newvolim_scene::ChannelVolumeMode::Volume => 0,
                    newvolim_scene::ChannelVolumeMode::Isosurface => 1,
                },
                isosurface_value: selected.state.isosurface_value,
            });
            loop_index += 1;
        }
        layers.push(newvolim_residency::PlanLayer {
            layer_id: layer.layer_id.0,
            scalar_encoding: palace_scalar_encoding(layer.scalar_type) as u32,
            source: session
                .source_identity(layer.layer_id, session.timepoint())
                .map_err(|error| error.to_string())?,
            level: layer.level,
            dimensions_xyz: layer.dimensions,
            chunk_shape_xyz: layer.grid.chunk_shape_xyz(),
            minimum: source_layer_world_box(layer.transform, [0; 3], layer.dimensions).0,
            maximum: source_layer_world_box(layer.transform, [0; 3], layer.dimensions).1,
            scene_to_source: scene_to_source_rows(layer.transform)?,
            channels,
        });
    }
    let plan = newvolim_residency::ScenePlan {
        width: size.width,
        height: size.height,
        camera: newvolim_residency::RayCamera {
            origin_zyx: basis.origin,
            forward_zyx: basis.forward,
            right_zyx: basis.right,
            up_zyx: basis.up,
            focal_scale: basis.focal_scale,
            translation_xyz: reference_transform.translation,
            minimum: scene_minimum,
            maximum: scene_maximum,
        },
        levels,
        level_counts,
        step: scene.step,
        opacity_reference: scene.opacity_reference,
        layers,
    };
    Ok((plan, scene.rays))
}

/// The words of the named chunks of one layer, level and source channel, in request order:
/// what the client residency loop places into its pages. Each chunk is its logical (edge-
/// clipped) extent, X fastest — the same words `demand_scene_layer_pages` would page.
pub fn layer_chunk_words(
    session: &LocalSession,
    layer_id: u64,
    level: u32,
    source_index: u32,
    chunks_xyz: &[Xyz<u32>],
) -> Result<Vec<Vec<u32>>, String> {
    if chunks_xyz.is_empty() {
        return Ok(Vec::new());
    }
    // Raw source consumers composite in WebGL/WebGPU and are not constrained by Palace's
    // statically bound four-layer/four-channel shader interface.
    let request = session
        .local_layer_source_request_at_level(newvolim_scene::LayerId(layer_id), level, source_index)
        .map_err(|error| error.to_string())?;
    let limits = LayerRenderLimits::new(usize::MAX, usize::MAX);
    let counts: [u32; 3] = std::array::from_fn(|axis| {
        request
            .source
            .spatial_shape(axis)
            .div_ceil(request.source.spatial_chunk_shape(axis).max(1)) as u32
    });
    let indices = chunks_xyz
        .iter()
        .map(|chunk| {
            (chunk[Axis3::X] < counts[0]
                && chunk[Axis3::Y] < counts[1]
                && chunk[Axis3::Z] < counts[2])
                .then(|| {
                    chunk[Axis3::X] + counts[0] * (chunk[Axis3::Y] + counts[1] * chunk[Axis3::Z])
                })
                .ok_or_else(|| format!("chunk {chunk:?} is outside the {counts:?} grid"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    session
        .layer_chunk_words_cached(
            limits,
            newvolim_scene::LayerId(layer_id),
            level,
            source_index,
            &indices,
        )
        .map(|words| words.iter().map(|words| words.as_ref().clone()).collect())
        .map_err(|error| error.to_string())
}

/// Native-width X-fastest XYZ chunks for the raw 2D WebGL compositor. This shares the same
/// source planning and decoded cache as [`layer_chunk_words`] but avoids widening u8/u16 pixels.
pub fn layer_chunk_native(
    session: &LocalSession,
    layer_id: u64,
    level: u32,
    source_index: u32,
    chunks_xyz: &[Xyz<u32>],
) -> Result<(crate::session::NativeChunkScalar, Vec<Vec<u8>>), String> {
    if chunks_xyz.is_empty() {
        return Err("native chunk request is empty".into());
    }
    let request = session
        .local_layer_source_request_at_level(newvolim_scene::LayerId(layer_id), level, source_index)
        .map_err(|error| error.to_string())?;
    let limits = LayerRenderLimits::new(usize::MAX, usize::MAX);
    let counts: [u32; 3] = std::array::from_fn(|axis| {
        request
            .source
            .spatial_shape(axis)
            .div_ceil(request.source.spatial_chunk_shape(axis).max(1)) as u32
    });
    let indices = chunks_xyz
        .iter()
        .map(|chunk| {
            (chunk[Axis3::X] < counts[0]
                && chunk[Axis3::Y] < counts[1]
                && chunk[Axis3::Z] < counts[2])
                .then(|| {
                    chunk[Axis3::X] + counts[0] * (chunk[Axis3::Y] + counts[1] * chunk[Axis3::Z])
                })
                .ok_or_else(|| format!("chunk {chunk:?} is outside the {counts:?} grid"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    session
        .layer_chunk_native_cached(
            limits,
            newvolim_scene::LayerId(layer_id),
            level,
            source_index,
            &indices,
        )
        .map(|(scalar, chunks)| {
            (
                scalar,
                chunks.iter().map(|bytes| bytes.as_ref().clone()).collect(),
            )
        })
        .map_err(|error| error.to_string())
}

/// Native-width pixels for one orthogonal plane through each requested XYZ chunk. The decoded
/// source cache remains three-dimensional, but the browser receives only values it can display.
/// `cut` is a source-level voxel coordinate on `cut_axis`; `h_axis` and `v_axis` define output
/// row order, with the horizontal coordinate fastest.
pub fn layer_chunk_native_plane(
    session: &LocalSession,
    layer_id: u64,
    level: u32,
    source_index: u32,
    chunks_xyz: &[Xyz<u32>],
    frame: PlaneFrame,
    cut: u32,
) -> Result<(crate::session::NativeChunkScalar, Vec<Vec<u8>>), String> {
    let request = session
        .local_layer_source_request_at_level(newvolim_scene::LayerId(layer_id), level, source_index)
        .map_err(|error| error.to_string())?;
    let limits = LayerRenderLimits::new(usize::MAX, usize::MAX);
    let dimensions = Xyz::from_fn(|axis| request.source.spatial_shape(axis.index()) as u32);
    let chunk_shape = Xyz::from_fn(|axis| request.source.spatial_chunk_shape(axis.index()) as u32);
    if cut >= dimensions[frame.cut] {
        return Err(format!(
            "plane cut {cut} is outside source dimension {}",
            dimensions[frame.cut]
        ));
    }
    let counts = Xyz::from_fn(|axis| dimensions[axis].div_ceil(chunk_shape[axis]));
    let chunk_indices = chunks_xyz
        .iter()
        .map(|chunk| {
            (chunk[Axis3::X] < counts[Axis3::X]
                && chunk[Axis3::Y] < counts[Axis3::Y]
                && chunk[Axis3::Z] < counts[Axis3::Z])
                .then(|| {
                    chunk[Axis3::X]
                        + counts[Axis3::X] * (chunk[Axis3::Y] + counts[Axis3::Y] * chunk[Axis3::Z])
                })
                .ok_or_else(|| format!("chunk {chunk:?} is outside the {counts:?} grid"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let (scalar, chunks) = session
        .layer_chunk_native_cached(
            limits,
            newvolim_scene::LayerId(layer_id),
            level,
            source_index,
            &chunk_indices,
        )
        .map_err(|error| error.to_string())?;
    let width = scalar.bytes();
    let planes = chunks_xyz
        .iter()
        .zip(chunks)
        .map(|(chunk_xyz, bytes)| {
            let origin = Xyz::from_fn(|axis| chunk_xyz[axis] * chunk_shape[axis]);
            let extent = Xyz::from_fn(|axis| {
                chunk_shape[axis].min(dimensions[axis].saturating_sub(origin[axis]))
            });
            if cut < origin[frame.cut] || cut >= origin[frame.cut] + extent[frame.cut] {
                return Err(format!(
                    "chunk {chunk_xyz:?} does not intersect plane cut {cut}"
                ));
            }
            let expected = extent
                .0
                .iter()
                .try_fold(width, |bytes, extent| bytes.checked_mul(*extent as usize));
            if expected != Some(bytes.len()) {
                return Err(format!(
                    "chunk {chunk_xyz:?} has {} native bytes, expected {:?}",
                    bytes.len(),
                    expected
                ));
            }
            let local_cut = cut - origin[frame.cut];
            let mut output = Vec::with_capacity(
                extent[frame.horizontal] as usize * extent[frame.vertical] as usize * width,
            );
            for v in 0..extent[frame.vertical] {
                for h in 0..extent[frame.horizontal] {
                    let mut local = Xyz([0_u32; 3]);
                    local[frame.horizontal] = h;
                    local[frame.vertical] = v;
                    local[frame.cut] = local_cut;
                    let index = local[Axis3::X] as usize
                        + extent[Axis3::X] as usize
                            * (local[Axis3::Y] as usize
                                + extent[Axis3::Y] as usize * local[Axis3::Z] as usize);
                    output.extend_from_slice(&bytes[index * width..(index + 1) * width]);
                }
            }
            Ok(output)
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok((scalar, planes))
}

/// Owner identifiers reserved per channel, so two channels' planned pages can never alias.
pub const DEMAND_SCENE_OWNERS_PER_CHANNEL: u64 = 1_000_000;

/// One pyramid level per visible image layer, in plan order, chosen from the camera.
pub fn demand_scene_levels(
    session: &LocalSession,
    size: FrameSize,
    controls: CameraControls,
) -> Result<Vec<u32>, String> {
    let requests = session
        .local_layer_render_requests(LayerRenderLimits::new(4, 4))
        .map_err(|error| error.to_string())?;
    let reference = requests
        .first()
        .ok_or_else(|| "demand-driven level selection needs at least one image layer".to_owned())?
        .layer
        .layer_id;
    requests
        .iter()
        .map(|request| {
            let level = demand_scene_layer_level(
                session,
                request.layer.layer_id,
                reference,
                size,
                controls,
            )?;
            // Never sample a level whose chunks exceed a GPU page: no 3D route can place them.
            // A store whose fine levels have huge shards but whose added coarse levels do not
            // (an in-place pyramid build) then renders zoomed-in from its finest usable level.
            let finest = session
                .layer_storage_budget(request.layer.layer_id)
                .ok()
                .and_then(|budget| budget.finest_3d_level)
                .unwrap_or(0);
            Ok(level.max(finest))
        })
        .collect()
}

/// The first image layer's level: the scene's reference, and what the single-layer callers and
/// tests mean by "the level".
pub fn demand_scene_level(
    session: &LocalSession,
    size: FrameSize,
    controls: CameraControls,
) -> Result<u32, String> {
    demand_scene_levels(session, size, controls)?
        .first()
        .copied()
        .ok_or_else(|| "demand-driven level selection needs at least one image layer".to_owned())
}

/// Choose the pyramid level one layer should sample under the scene's camera.
///
/// The camera is fitted to the reference layer's geometry — it is the scene's camera — and the
/// footprint is measured between two horizontally neighbouring centre-row pixel rays where the
/// centre ray enters *this* layer's box. Two traps are recorded on the helpers used: a footprint
/// measured at the eye is zero, and two rays clipped independently do not share a
/// parameterization, so the rays are unclipped and only the centre ray's entry is taken.
pub fn demand_scene_layer_level(
    session: &LocalSession,
    layer_id: newvolim_scene::LayerId,
    reference_layer_id: newvolim_scene::LayerId,
    size: FrameSize,
    controls: CameraControls,
) -> Result<u32, String> {
    let spacings = session
        .portable_layer_level_spacings(layer_id)
        .map_err(|error| error.to_string())?;
    if spacings.len() == 1 {
        return Ok(0);
    }
    let requests = session
        .local_layer_render_requests_at_level(LayerRenderLimits::new(4, 4), 0)
        .map_err(|error| error.to_string())?;
    let geometry = |id: newvolim_scene::LayerId| -> Result<([u32; 3], newvolim_scene::LayerTransform), String> {
        let request = requests
            .iter()
            .find(|request| request.layer.layer_id == id)
            .ok_or_else(|| format!("layer {} is not in the render plan", id.0))?;
        let source = &request.source;
        let dimensions_zyx = [
            source.spatial_shape(2) as u32,
            source.spatial_shape(1) as u32,
            source.spatial_shape(0) as u32,
        ];
        let transform = session
            .portable_layer_level_transform(id, 0)
            .map_err(|error| error.to_string())?;
        Ok((dimensions_zyx, transform))
    };
    let (reference_dimensions_zyx, reference_transform) = geometry(reference_layer_id)?;
    let (dimensions_zyx, transform) = geometry(layer_id)?;
    let reference_spacing_zyx = [
        reference_transform.scale[2].abs() as f32,
        reference_transform.scale[1].abs() as f32,
        reference_transform.scale[0].abs() as f32,
    ];
    let centre = [size.width / 2, size.height / 2];
    if centre[0] + 1 >= size.width {
        return Ok(0);
    }
    // The physical box is level-invariant, so level zero's box is the box.
    let (minimum, maximum) = layer_world_box(
        transform,
        [0; 3],
        std::array::from_fn(|axis| dimensions_zyx[2 - axis]),
    );
    let ray = |x: u32| {
        demand_world_ray(
            reference_dimensions_zyx,
            reference_spacing_zyx,
            reference_transform,
            size,
            controls,
            [x, centre[1]],
        )
    };
    let first = ray(centre[0])?;
    let second = ray(centre[0] + 1)?;
    let Some(entry) = first
        .clipped_to_aabb(minimum, maximum)
        .map(|clipped| clipped.near())
        .filter(|near| near.is_finite() && *near > 0.0)
    else {
        // The centre ray misses this layer, so there is nothing to size a level against.
        return Ok(0);
    };
    let footprint = palace_core::gpu::portable_pixel_footprint(first, second, entry)
        .filter(|value| value.is_finite() && *value > 0.0)
        .ok_or_else(|| "demand-driven pixel footprint is not measurable".to_owned())?;
    let direction = first.direction();
    let selected = palace_core::gpu::select_portable_level(&spacings, &[direction], footprint, 1.0)
        .ok_or_else(|| "demand-driven level selection rejected its input".to_owned())?;
    u32::try_from(selected).map_err(|_| "selected level does not fit the wire contract".to_owned())
}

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
    let recorder = session
        .portable_recorder()
        .ok_or("scene presentation needs an eligible WGPU adapter")?;
    let vectors = session
        .portable_world_annotations()
        .filter(|_| session.portable_annotation_fusion_enabled())
        .map(|p| Ok::<_, String>((p, portable_world_camera(session, request)?, table.is_some())))
        .transpose()?;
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
    session
        .portable_recorder()?
        .record_dvr_scene_frame_with_residency(scene, Some(page_table), 4_096, 16)
        .ok()
}

pub fn palace_demand_scene_feedback_on_adapter(
    session: &LocalSession,
    scene: &palace_core::gpu::PortableDvrSceneFrameInput,
    page_table: &palace_core::gpu::PortablePageTable,
) -> Option<Vec<u32>> {
    session
        .portable_recorder()?
        .record_dvr_scene_feedback_with_residency(scene, Some(page_table), 4_096, 16)
        .ok()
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
    session
        .portable_recorder()?
        .record_dvr_scene_frame(scene)
        .ok()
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
    let frame = direct_route_frame(session, &packet, &physical_rays)?;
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
    let frame = scene_route_frame(session, request.draw)?;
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
