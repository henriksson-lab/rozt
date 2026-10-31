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

pub fn project_session_annotation_words(
    session: &LocalSession,
    root: &Path,
    size: FrameSize,
    controls: CameraControls,
) -> Result<Vec<u32>, String> {
    let opacities = annotation_opacities(session);
    Ok(
        project_session_annotation_records(session, root, size, controls)?
            .into_iter()
            .flat_map(|record| {
                let mut words = record.words();
                let opacity = opacities.get(&record.annotation_id).copied().unwrap_or(1.0);
                words[2] |= (((1.0 - opacity) * 255.0).round() as u32) << 24;
                words
            })
            .collect(),
    )
}

/// Convert the same projected records into Palace's annotation primitives.
///
/// The desktop and Palace records have the identical thirteen-word layout, but converting from
/// the typed record rather than re-parsing the word stream keeps one projection the single
/// source: a future layout change cannot silently desynchronize the two decoders.
pub fn palace_annotation_primitives(
    session: &LocalSession,
    root: &Path,
    size: FrameSize,
    controls: CameraControls,
) -> Result<Vec<palace_core::gpu::ProjectedAnnotationPrimitive>, String> {
    palace_annotation_primitives_for_route(session, root, size, controls, true)
}

// The native Vulkan route consumes a world graph packet separately. Portable
// fallback routes do not, so their compositor must retain projected graph paths.
fn palace_annotation_primitives_for_route(
    session: &LocalSession,
    root: &Path,
    size: FrameSize,
    controls: CameraControls,
    native_world_graphs: bool,
) -> Result<Vec<palace_core::gpu::ProjectedAnnotationPrimitive>, String> {
    if native_world_graphs
        && session.world_graph_annotations().is_some()
        && !session.has_projected_annotation_fallback()
    {
        return Ok(Vec::new());
    }
    // Palace rasterizes variable-width segments directly on the GPU. Keep graph paths as one
    // record per segment here; ribbon triangles are only needed by the portable ray-surface lane
    // and double both the packet size and host preparation work.
    let opacities = annotation_opacities(session);
    project_session_annotation_records_impl(
        session,
        root,
        size,
        controls,
        false,
        !native_world_graphs || session.world_graph_annotations().is_none(),
    )?
    .into_iter()
    .map(|record| {
        let vertex = |index: usize| {
            let vertex = record.vertices[index];
            [vertex.pixel[0], vertex.pixel[1], vertex.ray_distance]
        };
        let id = u64::from(record.annotation_id);
        match record.kind {
            newvolim_render::PortableAnnotationPrimitiveKind::Point => {
                palace_core::gpu::ProjectedAnnotationPrimitive::point(
                    id,
                    record.color_srgb,
                    record.radius,
                    vertex(0),
                )
            }
            newvolim_render::PortableAnnotationPrimitiveKind::Segment => {
                palace_core::gpu::ProjectedAnnotationPrimitive::segment(
                    id,
                    record.color_srgb,
                    record.radius,
                    vertex(0),
                    vertex(1),
                )
            }
            newvolim_render::PortableAnnotationPrimitiveKind::Triangle => {
                palace_core::gpu::ProjectedAnnotationPrimitive::triangle(
                    id,
                    record.color_srgb,
                    [vertex(0), vertex(1), vertex(2)],
                )
            }
        }
        .and_then(|primitive| {
            primitive.with_opacity(opacities.get(&(id as u32)).copied().unwrap_or(1.0))
        })
        .ok_or_else(|| "projected annotation record is not admitted by Palace".to_owned())
    })
    .collect()
}

/// Resolve renderer IDs to style in one linear pass. Projected graph ribbons reserve the high
/// bit while retaining the source annotation's low bits, so both IDs are indexed here. Keeping
/// this lookup outside the primitive loop is important: a trace graph can contain tens of
/// thousands of segments, and rescanning all annotations for every segment made camera rotation
/// accidentally quadratic.
fn annotation_opacities(session: &LocalSession) -> HashMap<u32, f32> {
    let mut opacities = HashMap::with_capacity(session.annotations().len() * 2);
    for annotation in session.annotations() {
        let Some(renderer_id) = annotation
            .id
            .0
            .checked_add(1)
            .and_then(|id| u32::try_from(id).ok())
        else {
            continue;
        };
        opacities.insert(renderer_id, annotation.opacity);
        if session.graph_volume_mode(annotation.id) == Some(false) {
            opacities.insert(renderer_id | (1_u32 << 31), annotation.opacity);
        }
    }
    opacities
}

/// The fitted camera for the session's level-zero geometry and the level-zero XYZ spacing it
/// was fitted with. It depends on dataset metadata only — not on which layers are visible — so
/// overlays keep their placement when the image is hidden.
fn fitted_session_basis(
    session: &LocalSession,
    controls: CameraControls,
) -> Result<(palace_frame::CameraRayBasis, [f32; 3]), String> {
    let shape = session
        .summary()
        .voxel_shape_xyz
        .ok_or("annotation projection needs level-zero XYZ shape")?;
    let dimensions_zyx = [shape[2], shape[1], shape[0]]
        .map(|value| u32::try_from(value).map_err(|_| "annotation volume dimension exceeds u32"))
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
    let spacing = session
        .portable_level_spacings()
        .map_err(|error| error.to_string())?
        .into_iter()
        .next()
        .ok_or("annotation projection needs level-zero spacing")?;
    let basis = palace_frame::camera_ray_basis_for_geometry(
        [dimensions_zyx[0], dimensions_zyx[1], dimensions_zyx[2]],
        [spacing[2], spacing[1], spacing[0]],
        controls,
    )
    .map_err(|error| error.to_string())?;
    Ok((basis, spacing))
}

/// The camera that 3D detection markers are projected with: the same level-zero fit as
/// annotations, so markers and annotations agree on every route.
pub fn session_marker_camera(
    session: &LocalSession,
    controls: CameraControls,
) -> Result<newvolim_residency::points::ProjectionCamera, String> {
    let (basis, _) = fitted_session_basis(session, controls)?;
    Ok(newvolim_residency::points::ProjectionCamera {
        origin: basis.origin,
        forward: basis.forward,
        right: basis.right,
        up: basis.up,
        focal_scale: basis.focal_scale,
    })
}

/// The 3D frame when no image layer is visible: background colour, no first-opacity hit, the
/// requested size. Annotations and detection markers are composited over it like over a volume.
pub fn empty_scene_frame(
    request: NativePortableDrawRequest,
) -> Result<palace_core::gpu::PortableFrameAttachments, String> {
    let size = desktop_frame_size(request.width, request.height, 1)?;
    let (rgba, depth) = newvolim_residency::points::empty_frame(size.width, size.height);
    palace_core::gpu::PortableFrameAttachments::new(size.width, size.height, rgba, depth)
        .ok_or_else(|| "empty frame attachments are invalid".to_owned())
}

/// The browser plan with no image layer visible: the fitted level-zero camera and scene box and
/// no layers. A client draws an empty frame from it and composites overlays as usual.
fn hidden_scene_plan(
    session: &LocalSession,
    request: NativePortableDrawRequest,
) -> Result<newvolim_residency::ScenePlan, String> {
    let size = desktop_frame_size(request.width, request.height, 1)?;
    let controls = CameraControls {
        focus_xyz: request.focus_xyz,
        orientation: request.orientation,
        orbit_delta: [request.orbit_x, request.orbit_y],
        zoom: request.zoom,
    }
    .validate()
    .map_err(|error| error.to_string())?;
    let (basis, _) = fitted_session_basis(session, controls)?;
    let shape = session
        .summary()
        .voxel_shape_xyz
        .ok_or("scene plan needs level-zero XYZ shape")?;
    let transform = session
        .portable_level_transform(0)
        .map_err(|error| error.to_string())?;
    let dimensions = shape.map(|value| u32::try_from(value).unwrap_or(u32::MAX));
    let (minimum, maximum) = layer_world_box(transform, [0; 3], dimensions);
    Ok(newvolim_residency::ScenePlan {
        width: size.width,
        height: size.height,
        camera: newvolim_residency::RayCamera {
            origin_zyx: basis.origin,
            forward_zyx: basis.forward,
            right_zyx: basis.right,
            up_zyx: basis.up,
            focal_scale: basis.focal_scale,
            translation_xyz: transform.translation,
            minimum,
            maximum,
        },
        levels: Vec::new(),
        level_counts: Vec::new(),
        step: 1.0,
        opacity_reference: 1.0,
        layers: Vec::new(),
    })
}

pub fn project_session_annotation_records(
    session: &LocalSession,
    root: &Path,
    size: FrameSize,
    controls: CameraControls,
) -> Result<Vec<newvolim_render::PortableAnnotationPrimitive>, String> {
    project_session_annotation_records_impl(session, root, size, controls, true, true)
}

fn project_session_annotation_records_impl(
    session: &LocalSession,
    _root: &Path,
    size: FrameSize,
    controls: CameraControls,
    graph_ribbons: bool,
    include_graphs: bool,
) -> Result<Vec<newvolim_render::PortableAnnotationPrimitive>, String> {
    let overlays = session.annotation_overlays();
    let (basis, spacing) = fitted_session_basis(session, controls)?;
    let projector = FittedAnnotationProjector {
        calibration: session
            .portable_level_transform(0)
            .map_err(|e| e.to_string())?,
        shape: session
            .summary()
            .voxel_shape_xyz
            .ok_or("annotation projection needs level-zero shape")?,
        basis,
        spacing_zyx: [spacing[2], spacing[1], spacing[0]],
        size,
    };
    let extent = PhysicalExtent::new(size.width, size.height).map_err(|error| error.to_string())?;
    let mut records = Vec::new();
    for (annotation, overlay) in session.annotations().iter().zip(overlays) {
        if !include_graphs && session.graph_volume_mode(annotation.id).is_some() {
            continue;
        }
        match project_annotation_overlays(std::slice::from_ref(overlay), extent, &projector) {
            Ok(mut projected) => {
                // Annotation strokes are navigation glyphs. A source calibrated in micrometres
                // otherwise reduces the default 0.25-world-unit line to a few hundredths of
                // a pixel, making a continuous graph appear as disconnected raster dots.
                // This screen-space readability floor does not change source coordinates or
                // any stored vessel/neuron radius.
                for primitive in &mut projected {
                    match primitive.kind {
                        newvolim_render::PortableAnnotationPrimitiveKind::Segment => {
                            primitive.radius = primitive.radius.max(1.0)
                        }
                        newvolim_render::PortableAnnotationPrimitiveKind::Point => {
                            primitive.radius = primitive.radius.max(1.5)
                        }
                        _ => {}
                    }
                }
                if session.is_landmark_annotation(annotation.id) {
                    for primitive in &mut projected {
                        if primitive.kind == newvolim_render::PortableAnnotationPrimitiveKind::Point
                        {
                            primitive.radius = primitive.radius.max(LANDMARK_MIN_SCREEN_RADIUS);
                        }
                    }
                }
                if session.graph_volume_mode(annotation.id) == Some(true)
                    || annotation.label.starts_with("\0rozt-object:")
                {
                    for primitive in &mut projected {
                        for vertex in &mut primitive.vertices {
                            vertex.ray_distance = 0.0;
                        }
                    }
                }
                if graph_ribbons && session.graph_volume_mode(annotation.id) == Some(false) {
                    records.extend(embedded_graph_ribbons(&projected));
                } else {
                    records.append(&mut projected);
                }
            }
            // When a close camera crosses an annotation plane, a vertex can lie behind the
            // eye. The volume frame remains valid; only that overlay is unavailable.
            Err(
                newvolim_render::AnnotationProjectionError::ProjectionUnavailable(_)
                | newvolim_render::AnnotationProjectionError::InvalidRadius(_),
            ) => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(records)
}

/// Camera-facing display ribbons at true graph depth, admitted as volume surface events.
/// Width is a screen-space style, not an estimate of vessel caliber.
fn embedded_graph_ribbons(
    records: &[newvolim_render::PortableAnnotationPrimitive],
) -> Vec<newvolim_render::PortableAnnotationPrimitive> {
    use newvolim_render::{PortableAnnotationPrimitiveKind as Kind, ProjectedAnnotationVertex};
    let mut output = Vec::with_capacity(records.len() * 2);
    for record in records {
        let a = record.vertices[0];
        let b = if record.kind == Kind::Point {
            a
        } else {
            record.vertices[1]
        };
        let dx = b.pixel[0] - a.pixel[0];
        let dy = b.pixel[1] - a.pixel[1];
        let length = dx.hypot(dy);
        let radius = record.radius.max(1.0);
        let offset = if length > 0.0001 {
            [-dy / length * radius, dx / length * radius]
        } else {
            [radius, 0.0]
        };
        let shift = |v: ProjectedAnnotationVertex, x: f32, y: f32| ProjectedAnnotationVertex {
            pixel: [v.pixel[0] + x, v.pixel[1] + y],
            ray_distance: v.ray_distance,
        };
        let corners = if length > 0.0001 {
            [
                shift(a, offset[0], offset[1]),
                shift(a, -offset[0], -offset[1]),
                shift(b, -offset[0], -offset[1]),
                shift(b, offset[0], offset[1]),
            ]
        } else {
            [
                shift(a, -radius, -radius),
                shift(a, radius, -radius),
                shift(a, radius, radius),
                shift(a, -radius, radius),
            ]
        };
        for indices in [[0, 1, 2], [0, 2, 3]] {
            let mut triangle = *record;
            triangle.kind = Kind::Triangle;
            triangle.annotation_id |= 1_u32 << 31;
            triangle.vertices = indices.map(|i| corners[i]);
            output.push(triangle);
        }
    }
    output
}

pub fn depth_aware_annotation_pick(
    annotations: &[Annotation],
    ray: newvolim_render::PickRay,
    maximum_physical_distance: f64,
) -> Result<Option<AnnotationPickPayload>, String> {
    let overlays = annotations
        .iter()
        .map(|annotation| annotation_overlay(annotation, ANNOTATION_PICK_STYLE))
        .collect::<Vec<_>>();
    pick_annotation_overlays(&overlays, ray, maximum_physical_distance)
        .map(|hit| {
            hit.map(|hit| AnnotationPickPayload {
                annotation_id: hit.annotation_id.0,
                distance: hit.distance,
            })
        })
        .map_err(|error| error.to_string())
}

pub fn pick_local_dataset_annotation(
    session: &LocalSession,
    root: &Path,
    size: FrameSize,
    controls: CameraControls,
    pixel: [u32; 2],
    depth: &palace_png::RayDistanceFrame,
) -> Result<Option<AnnotationPickPayload>, String> {
    if session.dataset_root().as_deref() != Some(root) {
        return Err(
            "the opened dataset changed while resolving an annotation pick; retry".to_owned(),
        );
    }
    let palace_ray = camera_ray_for_local_zarr(root, size, controls, pixel)
        .map_err(|error| error.to_string())?;
    let physical_ray = session
        .palace_ray_to_physical(
            palace_ray.origin.map(f64::from),
            palace_ray.direction.map(f64::from),
        )
        .map_err(|error| error.to_string())?;
    let index = usize::try_from(pixel[1])
        .ok()
        .and_then(|row| row.checked_mul(depth.width() as usize))
        .and_then(|row| row.checked_add(pixel[0] as usize))
        .ok_or_else(|| "annotation-pick pixel offset overflows usize".to_owned())?;
    let palace_distance = *depth
        .distances()
        .get(index)
        .ok_or_else(|| "annotation-pick pixel is outside the paired depth attachment".to_owned())?;
    depth_aware_annotation_pick(
        session.annotations(),
        physical_ray.ray,
        f64::from(palace_distance) * physical_ray.physical_distance_per_palace_unit,
    )
}

/// Derive ephemeral slice-marker coordinates from the physical, persisted annotations. A
/// malformed or non-point imported annotation remains visible but is not given a misleading
/// marker.
pub fn annotation_placements(session: &LocalSession) -> Vec<AnnotationPlacement> {
    session
        .annotations()
        .iter()
        .map(|annotation| AnnotationPlacement {
            annotation: annotation.clone(),
            voxel_points: session.annotation_voxel_points(annotation).ok(),
        })
        .collect()
}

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

pub fn plan_direct_route(
    packet: &newvolim_render::NativePortableCameraDrawInput,
) -> DirectRoutePlan {
    // Palace's direct page renderer has no projected-annotation input.  Declaring that
    // capability here prevents an executor from accidentally dropping those records.
    let candidates = if packet.draw.annotation_words.is_empty() {
        vec![RouteRenderer::Palace, RouteRenderer::Native]
    } else {
        vec![RouteRenderer::Native]
    };
    DirectRoutePlan { candidates }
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

/// Build the complete portable fallback order before executing any renderer.  Store-specific
/// admission can still reject an individual candidate, but an executor cannot silently choose a
/// different backend.
pub fn plan_scene_route(session: &LocalSession) -> Result<SceneRoutePlan, String> {
    if let Some(reason) = session.three_d_unrenderable() {
        return Err(reason);
    }
    Ok(SceneRoutePlan {
        candidates: vec![
            RouteRenderer::Demand,
            RouteRenderer::Palace,
            RouteRenderer::Native,
        ],
    })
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

/// Pick against a route frame at one pixel: the annotation nearest along that pixel's ray, no
/// further than the frame's first-opacity distance there (`+infinity` where the ray found no
/// volume, so nothing is occluded).
pub fn pick_in_route_frame(
    frame: &RouteFrame,
    index: usize,
    annotations: &[Annotation],
) -> Result<Option<AnnotationPickPayload>, String> {
    let distance = *frame
        .attachments
        .first_opacity_distance
        .get(index)
        .ok_or_else(|| "the route frame omitted the requested depth pixel".to_owned())?;
    let ray = *frame
        .rays
        .get(index)
        .ok_or_else(|| "the route frame omitted the requested pixel ray".to_owned())?;
    depth_aware_annotation_pick(annotations, ray, f64::from(distance))
}

/// The direct route's rays in the physical annotation frame, with the factor that takes the
/// native recorder's voxel-space ray parameter to physical distance.
pub fn direct_route_physical_rays(
    session: &LocalSession,
    packet: &newvolim_render::NativePortableCameraDrawInput,
) -> Result<Vec<crate::session::PalacePhysicalRay>, String> {
    packet
        .rays
        .iter()
        .map(|ray| {
            let global_origin = std::array::from_fn(|axis| {
                f64::from(ray.origin_xyz[axis]) + packet.voxel_origin_xyz[axis] as f64
            });
            session
                .portable_voxel_ray_to_physical(global_origin, ray.direction_xyz.map(f64::from))
                .map_err(|error| error.to_string())
        })
        .collect()
}

/// The frame the direct route displays for an admitted packet.
///
/// Palace's page DVR owns an annotation-free packet. A packet carrying projected annotation
/// records is composited by the native recorder until Palace's overlay pass reaches this route,
/// and its depth is then the surface on screen. The native recorder's distances are its
/// voxel-space ray parameter; they are converted per ray to physical here, so the transported
/// PFM and the pick share one unit, as `newvolim-render`'s `RayDistanceF32` contract requires.
pub fn direct_route_frame(
    session: &LocalSession,
    packet: &newvolim_render::NativePortableCameraDrawInput,
    physical_rays: &[crate::session::PalacePhysicalRay],
) -> Result<RouteFrame, String> {
    if physical_rays.len() != packet.rays.len() {
        return Err("direct route rays do not match the packet".into());
    }
    let plan = plan_direct_route(packet);
    let mut failures = Vec::new();
    for renderer in plan.candidates() {
        match execute_direct_route_backend(session, packet, physical_rays, *renderer) {
            Ok(frame) => return Ok(frame),
            Err(failure) => failures.push(failure),
        }
    }
    Err(failures
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("; "))
}

fn execute_direct_route_backend(
    session: &LocalSession,
    packet: &newvolim_render::NativePortableCameraDrawInput,
    physical_rays: &[crate::session::PalacePhysicalRay],
    renderer: RouteRenderer,
) -> Result<RouteFrame, RouteBackendFailure> {
    let fail = |message: String| RouteBackendFailure { renderer, message };
    let rays = physical_rays.iter().map(|ray| ray.ray).collect::<Vec<_>>();
    match renderer {
        RouteRenderer::Palace => {
            if !packet.draw.annotation_words.is_empty() {
                return Err(fail("projected annotation records are unsupported".into()));
            }
            let attachments = render_palace_portable_camera_draw(session, packet).map_err(fail)?;
            Ok(RouteFrame {
                attachments,
                rays,
                renderer,
            })
        }
        RouteRenderer::Native => {
            let frame =
                newvolim_wgpu_frame::render_portable_camera_draw(packet, 0).map_err(fail)?;
            let distances = frame
                .ray_distances
                .iter()
                .zip(physical_rays)
                .map(|(distance, ray)| {
                    if distance.is_finite() {
                        (f64::from(*distance) * ray.physical_distance_per_palace_unit) as f32
                    } else {
                        *distance
                    }
                })
                .collect();
            let attachments = palace_core::gpu::PortableFrameAttachments::new(
                packet.draw.extent_pixels[0],
                packet.draw.extent_pixels[1],
                frame.rgba.into_iter().flatten().collect(),
                distances,
            )
            .ok_or_else(|| fail("native WGPU renderer returned an invalid paired frame".into()))?;
            Ok(RouteFrame {
                attachments,
                rays,
                renderer,
            })
        }
        RouteRenderer::Demand => Err(fail(
            "demand rendering requires a scene plan, not a direct packet".into(),
        )),
    }
}

/// The volume frame the scene route displays for a request, in the display's own order of
/// preference: renderer-driven demand over the whole level first (the webview's chunk region is
/// not consulted), then Palace's static-page scene over that region, then the native scene
/// recorder. Annotation compositing is the render command's step on top; the pick needs only the
/// volume surface, which compositing leaves untouched.
pub fn scene_route_frame(
    session: &LocalSession,
    request: NativePortableDrawRequest,
) -> Result<RouteFrame, String> {
    scene_route_frame_inner(session, request, true)
}

/// Render for display without constructing one `PickRay` per pixel. A pick calls
/// [`scene_route_frame`] and receives the matching rays from that render instead.
pub fn scene_route_frame_for_display(
    session: &LocalSession,
    request: NativePortableDrawRequest,
) -> Result<(palace_core::gpu::PortableFrameAttachments, RouteRenderer), String> {
    let frame = scene_route_frame_inner(session, request, false)?;
    Ok((frame.attachments, frame.renderer))
}

/// Prepare detection geometry independently of the image attachments, then resolve it
/// on the resident DVR output before vector annotations and the final readback.
pub fn scene_route_frame_for_display_with_markers(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    markers: &newvolim_residency::points::MarkerSet,
) -> Result<(palace_core::gpu::PortableFrameAttachments, RouteRenderer), String> {
    let frame = scene_route_frame_for_display_with_markers_report(session, request, markers)?;
    Ok((frame.attachments, frame.renderer))
}

pub fn scene_route_frame_for_display_with_markers_report(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    markers: &newvolim_residency::points::MarkerSet,
) -> Result<PortableExecutedFrame, String> {
    if markers.points.is_empty() && markers.segments.is_empty() && markers.masks.is_empty() {
        let (attachments, renderer) = scene_route_frame_for_display(session, request)?;
        let backend_composition = backend_composition(session, markers, &attachments);
        return Ok(PortableExecutedFrame {
            attachments,
            renderer,
            backend_composition,
        });
    }
    let (attachments, renderer) = if session.portable_recorder().is_some() {
        let controls = overlay_camera_controls(request)?;
        let camera = session_marker_camera(session, controls)?;
        let packet = newvolim_residency::points::prepare_scene_overlay_fragments(
            request.width,
            request.height,
            &camera,
            markers,
        )?;
        scene_route_frame_for_display(&session.with_prepared_scene_overlay(packet), request)?
    } else {
        scene_route_frame_for_display(&session.with_deferred_portable_annotations(), request)?
    };
    let backend_composition = backend_composition(session, markers, &attachments);
    Ok(PortableExecutedFrame {
        attachments,
        renderer,
        backend_composition,
    })
}

/// Execute one already-selected portable scene backend.  This is the server planner boundary:
/// the executor may reject the concrete backend, but it cannot silently advance to another
/// renderer.  Fallback order belongs to the caller that owns the complete render plan.
pub fn execute_scene_route_frame_for_display_with_markers(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    markers: &newvolim_residency::points::MarkerSet,
    renderer: RouteRenderer,
) -> Result<PortableExecutedFrame, RouteBackendFailure> {
    let prepared_session =
        if markers.points.is_empty() && markers.segments.is_empty() && markers.masks.is_empty() {
            session.clone()
        } else if session.portable_recorder().is_some() {
            let controls = overlay_camera_controls(request)
                .map_err(|message| RouteBackendFailure { renderer, message })?;
            let camera = session_marker_camera(session, controls)
                .map_err(|message| RouteBackendFailure { renderer, message })?;
            let packet = newvolim_residency::points::prepare_scene_overlay_fragments(
                request.width,
                request.height,
                &camera,
                markers,
            )
            .map_err(|message| RouteBackendFailure { renderer, message })?;
            session.with_prepared_scene_overlay(packet)
        } else {
            session.with_deferred_portable_annotations()
        };
    let frame = execute_scene_route_backend_planned(&prepared_session, request, false, renderer)?;
    let backend_composition = backend_composition(session, markers, &frame.attachments);
    Ok(PortableExecutedFrame {
        attachments: frame.attachments,
        renderer: frame.renderer,
        backend_composition,
    })
}

fn backend_composition(
    session: &LocalSession,
    markers: &newvolim_residency::points::MarkerSet,
    attachments: &palace_core::gpu::PortableFrameAttachments,
) -> newvolim_render::ExecutedComposition {
    use newvolim_render::{CompositionOwner, CompositionSemantic};

    let mut executed = newvolim_render::ExecutedComposition::default();
    if attachments.annotation_revision.is_some() {
        if session.has_projected_annotation_fallback() {
            executed.consumed(
                CompositionSemantic::ProjectedAnnotations,
                CompositionOwner::Backend,
            );
        }
        if session.world_graph_annotations().is_some() {
            executed.consumed(
                CompositionSemantic::WorldAnnotations,
                CompositionOwner::Backend,
            );
        }
    }
    if attachments.scene_overlay_revision.is_some() {
        if !markers.points.is_empty() {
            executed.consumed(CompositionSemantic::MarkerPoints, CompositionOwner::Backend);
        }
        if !markers.segments.is_empty() {
            executed.consumed(
                CompositionSemantic::MarkerSegments,
                CompositionOwner::Backend,
            );
        }
        if !markers.masks.is_empty() {
            executed.consumed(CompositionSemantic::MaskVolumes, CompositionOwner::Backend);
        }
    }
    executed
}

fn overlay_camera_controls(request: NativePortableDrawRequest) -> Result<CameraControls, String> {
    CameraControls {
        focus_xyz: request.focus_xyz,
        orientation: request.orientation,
        orbit_delta: [request.orbit_x, request.orbit_y],
        zoom: request.zoom,
    }
    .validate()
    .map_err(|e| e.to_string())
}

fn scene_route_frame_inner(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    include_pick_rays: bool,
) -> Result<RouteFrame, String> {
    let plan = plan_scene_route(session)?;
    let mut packet = None;
    let mut failures = Vec::new();
    for renderer in plan.candidates() {
        if *renderer != RouteRenderer::Demand && packet.is_none() {
            match native_portable_scene_camera_draw_for_session(request, session) {
                Ok(prepared) => packet = Some(prepared),
                Err(message) => {
                    failures.push(RouteBackendFailure {
                        renderer: *renderer,
                        message: format!("static scene preparation failed: {message}"),
                    });
                    // Palace and native WGPU consume the same immutable prepared packet. If its
                    // construction failed, neither executor can legally run.
                    if *renderer == RouteRenderer::Palace {
                        failures.push(RouteBackendFailure {
                            renderer: RouteRenderer::Native,
                            message: format!("static scene preparation failed: {message}"),
                        });
                    }
                    break;
                }
            }
        }
        match execute_scene_route_backend(
            session,
            request,
            include_pick_rays,
            *renderer,
            packet.as_ref(),
        ) {
            Ok(frame) => return Ok(frame),
            Err(failure) => failures.push(failure),
        }
    }
    Err(failures
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("; "))
}

/// Prepare immutable inputs for, and execute, exactly one scene backend.
fn execute_scene_route_backend_planned(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    include_pick_rays: bool,
    renderer: RouteRenderer,
) -> Result<RouteFrame, RouteBackendFailure> {
    let packet = if renderer == RouteRenderer::Demand {
        None
    } else {
        Some(
            native_portable_scene_camera_draw_for_session(request, session).map_err(|message| {
                RouteBackendFailure {
                    renderer,
                    message: format!("static scene preparation failed: {message}"),
                }
            })?,
        )
    };
    execute_scene_route_backend(
        session,
        request,
        include_pick_rays,
        renderer,
        packet.as_ref(),
    )
}

/// Execute exactly one backend from an already-declared scene route plan.  This function never
/// falls back; callers must record the typed rejection before advancing the plan.
fn execute_scene_route_backend(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    include_pick_rays: bool,
    renderer: RouteRenderer,
    packet: Option<&newvolim_render::NativePortableSceneCameraDrawInput>,
) -> Result<RouteFrame, RouteBackendFailure> {
    let fail = |message: String| RouteBackendFailure { renderer, message };
    match renderer {
        RouteRenderer::Demand => {
            let (attachments, rays) =
                demand_driven_scene_camera_draw_with_rays(session, request).map_err(fail)?;
            let rays = if include_pick_rays {
                rays.iter()
                    .map(|ray| {
                        newvolim_render::PickRay::new(
                            ray.origin().map(f64::from),
                            ray.direction().map(f64::from),
                        )
                        .map_err(|error| fail(error.to_string()))
                    })
                    .collect::<Result<Vec<_>, _>>()?
            } else {
                Vec::new()
            };
            Ok(RouteFrame {
                attachments,
                rays,
                renderer,
            })
        }
        RouteRenderer::Palace => {
            let packet = packet.ok_or_else(|| fail("prepared scene packet is absent".into()))?;
            let scene = palace_dvr_scene_from_native_camera(packet).map_err(fail)?;
            let (attachments, _, _) =
                palace_annotated_scene_on_adapter(session, request, &scene, None).map_err(fail)?;
            Ok(RouteFrame {
                attachments,
                rays: scene_packet_rays(packet, include_pick_rays).map_err(fail)?,
                renderer,
            })
        }
        RouteRenderer::Native => {
            let packet = packet.ok_or_else(|| fail("prepared scene packet is absent".into()))?;
            let frame =
                newvolim_wgpu_frame::render_portable_scene_camera_draw(packet, 0).map_err(fail)?;
            let attachments = palace_core::gpu::PortableFrameAttachments::new(
                packet.draw.extent_pixels[0],
                packet.draw.extent_pixels[1],
                frame.rgba.into_iter().flatten().collect(),
                frame.ray_distances,
            )
            .ok_or_else(|| fail("native scene renderer returned an invalid paired frame".into()))?;
            Ok(RouteFrame {
                attachments,
                rays: scene_packet_rays(packet, include_pick_rays).map_err(fail)?,
                renderer,
            })
        }
    }
}

fn scene_packet_rays(
    packet: &newvolim_render::NativePortableSceneCameraDrawInput,
    include_pick_rays: bool,
) -> Result<Vec<newvolim_render::PickRay>, String> {
    if !include_pick_rays {
        return Ok(Vec::new());
    }
    packet
        .rays
        .iter()
        .map(|ray| {
            newvolim_render::PickRay::new(ray.origin_world, ray.direction_world)
                .map_err(|error| error.to_string())
        })
        .collect()
}

/// Convert the already-admitted ordered scene and its one-authority world rays to Palace's
/// bounded physical scene contract.  Page owners are global static binding slots, never channel
/// ordinals, so a channel cannot accidentally read a neighbour's resident scalar range.
pub fn palace_dvr_scene_from_native_camera(
    input: &newvolim_render::NativePortableSceneCameraDrawInput,
) -> Result<palace_core::gpu::PortableDvrSceneFrameInput, String> {
    let scene = &input.draw.scene;
    let pages = &scene.frame.page_submission.pages;
    let mut layers = Vec::new();
    for layer in &scene.layers {
        let (minimum, maximum) = source_layer_world_box(
            layer.transform,
            layer.voxel_origin_xyz,
            layer.dimensions_xyz,
        );
        let mut channels = Vec::new();
        for channel in &layer.channels {
            let first = channel.page_offset as usize;
            let end = first
                .checked_add(channel.page_count as usize)
                .ok_or("scene page range overflows")?;
            let channel_pages = pages
                .get(first..end)
                .ok_or("scene page range is outside admission")?
                .iter()
                .enumerate()
                .map(|(offset, words)| {
                    palace_core::gpu::PortableTensorPage::new(
                        (first + offset + 1) as u64,
                        words.clone(),
                    )
                    .ok_or("scene page is not admitted")
                })
                .collect::<Result<Vec<_>, _>>()?;
            let volume = palace_core::gpu::PortableDvrVolumeLevel::new(
                layer.dimensions_xyz,
                minimum,
                maximum,
                channel_pages,
            )
            .ok_or("scene volume is invalid")?;
            let transfer = channel.transfer;
            let lo = transfer.window_start as f32;
            let hi = transfer.window_end as f32;
            if !lo.is_finite() || !hi.is_finite() || hi <= lo {
                return Err("scene transfer window is invalid".into());
            }
            let lut = (0..256)
                .map(|i| {
                    let intensity = i as f32 / 255.0;
                    let intensity = if transfer.inverted {
                        1.0 - intensity
                    } else {
                        intensity
                    };
                    [
                        transfer.color_srgb[0],
                        transfer.color_srgb[1],
                        transfer.color_srgb[2],
                        (intensity * transfer.opacity * 255.0) as u8,
                    ]
                })
                .collect();
            let transfer = palace_core::gpu::PortableTransferFunction::new(lo, hi, lut)
                .ok_or("scene transfer is invalid")?;
            channels.push(
                palace_core::gpu::PortableDvrSceneChannel::new(volume, transfer)
                    .with_scalar_encoding(palace_scalar_encoding(layer.scalar_type))
                    .with_scene_to_source(scene_to_source_rows(layer.transform)?)
                    .ok_or("scene channel has invalid rigid placement")?,
            );
        }
        layers.push(
            palace_core::gpu::PortableDvrSceneLayer::new(channels)
                .ok_or("scene channels exceed bound")?,
        );
    }
    let scene_minimum = scene
        .layers
        .iter()
        .fold([f32::INFINITY; 3], |minimum, layer| {
            let (origin, _) = layer_world_box(
                layer.transform,
                layer.voxel_origin_xyz,
                layer.dimensions_xyz,
            );
            std::array::from_fn(|axis| minimum[axis].min(origin[axis]))
        });
    let scene_maximum = scene
        .layers
        .iter()
        .fold([f32::NEG_INFINITY; 3], |maximum, layer| {
            let (_, end) = layer_world_box(
                layer.transform,
                layer.voxel_origin_xyz,
                layer.dimensions_xyz,
            );
            std::array::from_fn(|axis| maximum[axis].max(end[axis]))
        });
    // A framed camera necessarily has pixels that miss the admitted scene.  Such a ray is
    // admitted as a degenerate `near == far` interval, which carries no samples and renders as a
    // transparent pixel with `+infinity` depth on both the core oracle and the WGPU shader.
    // Rejecting the packet instead would push almost every realistic camera back onto the native
    // renderer because one pixel missed.
    let rays = input
        .rays
        .iter()
        .map(|ray| {
            let origin = ray.origin_world.map(|v| v as f32);
            let direction = ray.direction_world.map(|v| v as f32);
            let ray = palace_core::gpu::PortableRayInterval::new(origin, direction, 0.0, f32::MAX)
                .ok_or("scene world ray is invalid")?;
            ray.clipped_to_aabb(scene_minimum, scene_maximum)
                .or_else(|| palace_core::gpu::PortableRayInterval::new(origin, direction, 0.0, 0.0))
                .ok_or("scene world ray is not representable as a transparent interval")
        })
        .collect::<Result<Vec<_>, _>>()?;
    let step = scene
        .layers
        .iter()
        .flat_map(|layer| layer.transform.scale)
        .map(|v| v.abs() as f32 * 0.5)
        .filter(|v| v.is_finite() && *v > 0.0)
        .fold(f32::INFINITY, f32::min);
    palace_core::gpu::PortableDvrSceneFrameInput::new(
        input.draw.extent_pixels[0],
        input.draw.extent_pixels[1],
        layers,
        rays,
        step,
        portable_opacity_reference(std::array::from_fn(|axis| {
            (scene_maximum[axis] - scene_minimum[axis]).abs()
        }))?,
    )
    .ok_or_else(|| "scene DVR packet is not admitted".into())
}

/// Palace now owns both passes of an ordered scene frame: the volume raymarch and the
/// depth-tested projected-annotation composite over its own first-opacity attachment. An
/// annotation-bearing packet is no longer a reason to leave the portable route. The native scene
/// renderer remains the fallback for a packet Palace cannot admit, a host without an eligible
/// adapter, or a projected record Palace rejects.
pub fn render_native_portable_scene_camera_draw_for_session(
    request: NativePortableDrawRequest,
    session: &LocalSession,
) -> Result<FramePayload, String> {
    // One frame decision for display and pick alike (`scene_route_frame`): renderer-driven
    // demand first — the scene pass decides which chunks it needs, so the webview-supplied chunk
    // region is not consulted — then the region-based Palace scene, then the native recorder.
    let (attachments, renderer) = scene_route_frame_for_display(session, request)?;
    let overlay_plan = renderer.overlay_plan();
    let attachments = if overlay_plan.composite_annotations {
        // A projected record Palace rejects is an error here rather than a quiet switch to the
        // native recorder: that switch would put a different surface on screen from the one the
        // pick command tests against.
        composite_palace_scene_annotations_inner(
            session,
            request,
            attachments,
            overlay_plan.physical_surfaces_are_integrated,
        )?
    } else {
        attachments
    };
    FramePayload::portable_frame_attachments(attachments)
}

/// Composite this session's projected annotations over a Palace-rendered scene frame.
///
/// The returned frame keeps the volume's first-opacity attachment untouched, so the picker and
/// any later pass still test against the surface the raymarch produced. An empty annotation set
/// is a no-op, which is why this is on the common path rather than behind a branch.
pub fn composite_palace_scene_annotations(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    frame: palace_core::gpu::PortableFrameAttachments,
) -> Result<palace_core::gpu::PortableFrameAttachments, String> {
    composite_palace_scene_annotations_inner(session, request, frame, false)
}

fn composite_palace_scene_annotations_inner(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    frame: palace_core::gpu::PortableFrameAttachments,
    physical_surfaces_are_integrated: bool,
) -> Result<palace_core::gpu::PortableFrameAttachments, String> {
    if session.annotations().is_empty() {
        return Ok(frame);
    }
    if let Some(packet) = session.portable_world_annotations() {
        if frame.annotation_revision == Some(packet.cache_id()) {
            return Ok(frame);
        }
        if let Some(recorder) = session.portable_recorder() {
            return recorder.record_world_annotation_composite(
                &frame,
                packet,
                portable_world_camera(session, request)?,
                physical_surfaces_are_integrated,
            );
        }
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
    let root = session
        .dataset_root()
        .ok_or_else(|| "open a local OME-Zarr dataset before compositing annotations".to_owned())?;
    let mut primitives =
        palace_annotation_primitives_for_route(session, &root, size, controls, false)?;
    if physical_surfaces_are_integrated {
        primitives.retain(|primitive| {
            primitive.kind() != palace_core::gpu::ProjectedPrimitiveKind::Triangle
                || primitive.annotation_id() <= (1_u32 << 31)
        });
    }
    // Hidden image volumes use an empty frame rather than the native world-graph pass.
    // Large graph polylines can exceed the static GPU packet even when their raster work is
    // small. Keep every segment and composite them with one global private-depth buffer.
    if primitives.len() > palace_core::gpu::PortableAnnotationCompositeInput::MAX_PRIMITIVES {
        return palace_core::gpu::PortableAnnotationCompositeInput::composite_sparse_cpu(
            frame, primitives, 32_000_000,
        )
        .ok_or_else(|| {
            "projected annotation overlay exceeds the sparse CPU work budget".to_owned()
        });
    }
    let input = palace_core::gpu::PortableAnnotationCompositeInput::new(frame, primitives)
        .ok_or_else(|| "projected annotation packet exceeds the portable bound".to_owned())?;
    if input.primitives().is_empty() {
        return Ok(input.frame().clone());
    }
    if let Some(composited) = palace_annotation_composite_on_adapter(session, &input) {
        return Ok(composited);
    }
    input.composite_cpu().ok_or_else(|| {
        "portable annotation composite oracle rejected its admitted input".to_owned()
    })
}

/// Composite the 3D overlays over a finished frame of any route. Detection markers and trails are
/// ordered in a private depth buffer and remain deliberately visible. Selected masks use the
/// volume's paired depth and accumulated alpha: masks in front composite over it, while embedded
/// masks are attenuated by its remaining transparency. The returned first-opacity attachment
/// remains the volume's own and is available to the separate vector-annotation picker.
pub fn composite_scene_overlays(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    mut frame: palace_core::gpu::PortableFrameAttachments,
    markers: &newvolim_residency::points::MarkerSet,
    annotations: bool,
    physical_surfaces_are_integrated: bool,
) -> Result<palace_core::gpu::PortableFrameAttachments, String> {
    if markers.points.is_empty() && markers.segments.is_empty() && markers.masks.is_empty() {
        return if annotations {
            composite_palace_scene_annotations_inner(
                session,
                request,
                frame,
                physical_surfaces_are_integrated,
            )
        } else {
            Ok(frame)
        };
    }
    if frame.scene_overlay_revision.is_some() {
        return if annotations {
            composite_palace_scene_annotations_inner(
                session,
                request,
                frame,
                physical_surfaces_are_integrated,
            )
        } else {
            Ok(frame)
        };
    }
    let controls = overlay_camera_controls(request)?;
    let camera = session_marker_camera(session, controls)?;
    if let Some(recorder) = session.portable_recorder() {
        if frame.annotation_revision.is_none() {
            let overlay = newvolim_residency::points::prepare_scene_overlay_fragments(
                request.width,
                request.height,
                &camera,
                markers,
            )?;
            let vectors = if annotations {
                session
                    .portable_world_annotations()
                    .map(|p| {
                        Ok::<_, String>((
                            p,
                            portable_world_camera(session, request)?,
                            physical_surfaces_are_integrated,
                        ))
                    })
                    .transpose()?
            } else {
                None
            };
            let frame =
                recorder.composite_scene_overlays_and_world(&frame, Some(&overlay), vectors)?;
            return if annotations {
                composite_palace_scene_annotations_inner(
                    session,
                    request,
                    frame,
                    physical_surfaces_are_integrated,
                )
            } else {
                Ok(frame)
            };
        }
    }
    if frame.annotation_revision.is_some() {
        return Err("detection overlays must precede vector annotations".into());
    }
    newvolim_residency::points::overlay_marker_set_with_volume_depth(
        &mut frame.rgba,
        &frame.first_opacity_distance,
        frame.width,
        frame.height,
        &camera,
        markers,
    )?;
    if annotations {
        frame = composite_palace_scene_annotations_inner(
            session,
            request,
            frame,
            physical_surfaces_are_integrated,
        )?;
    }
    Ok(frame)
}

/// Whether a finished volume frame needs a physical depth attachment for visible overlays.
/// This is evaluated before native Palace readback so an image-only scene does not copy an f32
/// surface to the CPU only to discover that no consumer exists.
pub fn scene_overlays_need_depth(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    markers: &newvolim_residency::points::MarkerSet,
) -> Result<bool, String> {
    if !(markers.points.is_empty() && markers.segments.is_empty() && markers.masks.is_empty()) {
        return Ok(true);
    }
    let root = session
        .dataset_root()
        .ok_or_else(|| "open a local OME-Zarr dataset before projecting annotations".to_owned())?;
    Ok(!palace_annotation_primitives(
        session,
        &root,
        FrameSize::new(request.width, request.height).map_err(|error| error.to_string())?,
        CameraControls {
            focus_xyz: request.focus_xyz,
            orientation: request.orientation,
            orbit_delta: [request.orbit_x, request.orbit_y],
            zoom: request.zoom,
        },
    )?
    .is_empty())
}

/// Acquire a local adapter and composite, returning `None` for every host-capability or recording
/// failure so the caller can fall back to the core oracle.
pub fn palace_annotation_composite_on_adapter(
    session: &LocalSession,
    input: &palace_core::gpu::PortableAnnotationCompositeInput,
) -> Option<palace_core::gpu::PortableFrameAttachments> {
    session
        .portable_recorder()?
        .record_annotation_composite(input)
        .ok()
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
mod tests {
    use super::*;
    use palace_frame::render_local_zarr_with_camera_attachments;

    #[test]
    fn portable_scene_fallback_order_is_an_explicit_plan() {
        let plan = plan_scene_route(&LocalSession::default()).unwrap();
        assert_eq!(
            plan.candidates(),
            &[
                RouteRenderer::Demand,
                RouteRenderer::Palace,
                RouteRenderer::Native,
            ]
        );
    }

    #[test]
    fn rgba_model_input_composites_straight_alpha_over_black() {
        assert_eq!(
            rgba_over_black_rgb(&[255, 255, 255, 144, 200, 100, 50, 128, 7, 8, 9, 0]),
            vec![144, 144, 144, 100, 50, 25, 0, 0, 0]
        );
    }

    #[test]
    fn source_chunk_plan_lists_more_than_four_channels_without_relaxing_volume_limit() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("six-channel.zarr");
        crate::session::write_placement_test_store(&root, 6, 1, [1.0; 3]);
        // Match a normal many-channel microscopy image: all channels exist, but only one is in
        // the initial display recipe. The source manifest must still enumerate the other five.
        let metadata_path = root.join("zarr.json");
        let mut metadata: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&metadata_path).unwrap()).unwrap();
        for (index, channel) in metadata["attributes"]["omero"]["channels"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .enumerate()
        {
            channel["active"] = serde_json::json!(index == 0);
        }
        std::fs::write(&metadata_path, serde_json::to_vec(&metadata).unwrap()).unwrap();
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let request = NativePortableDrawRequest {
            focus_xyz: None,
            orientation: None,
            origin_xyz: [0; 3],
            extent_xyz: [1; 3],
            width: 32,
            height: 24,
            orbit_x: 0,
            orbit_y: 0,
            zoom: 1.0,
        };

        let plan = source_chunk_plan_only(&session, request, &[0]).unwrap();
        assert_eq!(plan.layers.len(), 1);
        assert_eq!(plan.layers[0].channels.len(), 6);
        assert_eq!(
            session.layer_channels()[0]
                .channels
                .iter()
                .filter(|channel| channel.enabled)
                .count(),
            1,
            "building a display-neutral source plan must not mutate renderer state"
        );
        let layer = newvolim_scene::LayerId(plan.layers[0].layer_id);
        for index in 1..4 {
            let channel = session.layer_channels()[0].channels[index].clone();
            let state = ChannelState {
                enabled: true,
                color_srgb: channel.color_srgb,
                window: ChannelWindow::new(channel.window_start, channel.window_end).unwrap(),
                opacity: channel.opacity,
                inverted: channel.inverted,
                volume_mode: newvolim_scene::ChannelVolumeMode::Volume,
                isosurface_value: ((channel.window_start + channel.window_end) * 0.5) as f32,
            };
            session.set_channel_state(layer, index, state).unwrap();
        }
        let channel = session.layer_channels()[0].channels[4].clone();
        let fifth = ChannelState {
            enabled: true,
            color_srgb: channel.color_srgb,
            window: ChannelWindow::new(channel.window_start, channel.window_end).unwrap(),
            opacity: channel.opacity,
            inverted: channel.inverted,
            volume_mode: newvolim_scene::ChannelVolumeMode::Volume,
            isosurface_value: ((channel.window_start + channel.window_end) * 0.5) as f32,
        };
        assert!(
            session.set_channel_state(layer, 4, fifth).is_err(),
            "the source manifest must not relax Palace's volume channel limit"
        );
    }

    #[test]
    fn scene_step_fits_long_oblique_rays_without_coarsening_short_views() {
        let short = palace_core::gpu::PortableRayInterval::new(
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            0.0,
            100.0,
        )
        .unwrap();
        assert_eq!(demand_scene_step_fitting_rays(0.25, &[short]), 0.25);

        let long = palace_core::gpu::PortableRayInterval::new(
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            0.0,
            1_400.0,
        )
        .unwrap();
        let step = demand_scene_step_fitting_rays(0.25, &[long]);
        assert!(step > 0.25);
        assert!(
            (1_400.0_f32 / step).ceil()
                <= palace_core::gpu::PortableTransferFunction::MAX_DVR_SAMPLES_PER_RAY as f32
        );
    }

    /// The session's chunk cache: the second frame's pages are the first's, word for word, and
    /// read nothing from disk; a zoomed-out camera picks the level that fits without trying the
    /// ones that cannot, while a zoomed-in camera keeps the camera's level.
    #[test]
    fn chunk_cache_serves_repeat_frames_and_level_choice_skips_levels_that_cannot_fit() {
        let dir = tempfile::tempdir().unwrap();
        // Level 0 is 256×256×96 = 6.3 M words, beyond the four pages (4.2 M); level 1 is
        // 128×128×48 = 0.8 M words in 8 chunks of 64×64×32 (the last z chunk half-height).
        let root = chunked_two_level_store(
            dir.path(),
            [(256, 256, 96), (128, 128, 48)],
            [1, 32, 64, 64],
        );
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let limits = LayerRenderLimits::new(4, 4);
        let layer_id = session.local_layer_render_requests(limits).unwrap()[0]
            .layer
            .layer_id;
        // Level 1: demand every chunk twice.
        let grid = palace_core::gpu::PortableChunkGrid::new([128, 128, 48], [64, 64, 32]).unwrap();
        let tag = palace_core::gpu::PortableResidencyTag::compose(0, 1).unwrap();
        let mut residency =
            palace_core::gpu::PortableResidencyLoop::new(tag, grid, 1, 4_096, 16, 24).unwrap();
        let keys: Vec<_> = (0..8)
            .map(|index| palace_core::gpu::PortableFeedbackKey::new(index, tag).unwrap())
            .collect();
        assert!(matches!(
            residency.absorb(keys).unwrap(),
            palace_core::gpu::PortableResidencyStep::Planned
        ));
        let first =
            demand_scene_layer_pages(&session, limits, layer_id, 1, &residency, 0, 1).unwrap();
        let (hits, misses, held, words) = session.chunk_cache_stats();
        assert_eq!(
            (hits, misses, held, words),
            (0, 8, 8, 4 * 131072 + 4 * 65536),
            "first frame reads every chunk"
        );
        assert_eq!(session.page_cache_stats().0, 0);
        let second =
            demand_scene_layer_pages(&session, limits, layer_id, 1, &residency, 0, 1).unwrap();
        assert_eq!(first, second);
        let (hits, misses, _, _) = session.chunk_cache_stats();
        assert_eq!(
            (hits, misses),
            (0, 8),
            "second frame does not revisit the chunk cache"
        );
        assert_eq!(
            session.page_cache_stats().0,
            1,
            "second frame reuses the packed pages"
        );
        // A clone (what the server hands out) shares the cache.
        let clone = session.clone();
        let third =
            demand_scene_layer_pages(&clone, limits, layer_id, 1, &residency, 0, 1).unwrap();
        assert_eq!(first, third);
        assert_eq!(
            session.chunk_cache_stats().1,
            8,
            "the clone read nothing either"
        );
        assert_eq!(
            session.page_cache_stats().0,
            2,
            "session clones share packed pages"
        );
        // The chunk route reads through the same cache.
        let words = layer_chunk_words(&session, layer_id.0, 1, 0, &[Xyz::from([1, 1, 0])]).unwrap();
        assert_eq!(
            words[0].as_slice(),
            &first[0].words()[3 * 131072..4 * 131072],
            "chunk 3 is the fourth in page 0"
        );
        assert!(
            layer_chunk_words(&session, layer_id.0, 1, 0, &[Xyz::from([2, 0, 0])]).is_err(),
            "outside the grid"
        );
        let summary = session.layer_channels()[0].channels[0].clone();
        session
            .set_channel_state(
                layer_id,
                0,
                ChannelState {
                    enabled: false,
                    color_srgb: summary.color_srgb,
                    window: ChannelWindow::new(summary.window_start, summary.window_end).unwrap(),
                    opacity: summary.opacity,
                    inverted: summary.inverted,
                    volume_mode: newvolim_scene::ChannelVolumeMode::Volume,
                    isosurface_value: 0.0,
                },
            )
            .unwrap();
        assert!(session
            .local_layer_render_requests(limits)
            .unwrap()
            .is_empty());
        assert_eq!(
            layer_chunk_words(&session, layer_id.0, 1, 0, &[Xyz::from([1, 1, 0])]).unwrap()[0],
            words[0],
            "immutable source access must not depend on display enablement"
        );
        session
            .set_channel_state(
                layer_id,
                0,
                ChannelState {
                    enabled: true,
                    color_srgb: summary.color_srgb,
                    window: ChannelWindow::new(summary.window_start, summary.window_end).unwrap(),
                    opacity: summary.opacity,
                    inverted: summary.inverted,
                    volume_mode: newvolim_scene::ChannelVolumeMode::Volume,
                    isosurface_value: 0.0,
                },
            )
            .unwrap();

        // Level choice: the whole store seen at zoom 1 needs level 1; close to the volume the
        // camera's level 0 stands (a fraction of it may be the working set).
        let size = FrameSize::new(640, 480).unwrap();
        let wide = CameraControls {
            focus_xyz: None,
            orientation: None,
            orbit_delta: [0, 0],
            zoom: 1.0,
        };
        assert_eq!(demand_scene_levels(&session, size, wide).unwrap(), vec![0]);
        assert_eq!(
            demand_scene_levels_fitting(&session, size, wide).unwrap(),
            vec![1]
        );
        let close = CameraControls {
            focus_xyz: None,
            orientation: None,
            orbit_delta: [0, 0],
            zoom: 0.4,
        };
        assert_eq!(
            demand_scene_levels_fitting(&session, size, close).unwrap(),
            vec![0]
        );
        session.open_local_omezarr(&root).unwrap();
        assert_eq!(
            session.chunk_cache_stats(),
            (0, 0, 0, 0),
            "reopening discards decoded chunks"
        );
        assert_eq!(
            session.page_cache_stats(),
            (0, 0, 0, 0),
            "reopening discards packed pages"
        );
        assert_eq!(
            clone.page_cache_stats().0,
            2,
            "an earlier clone keeps its own dataset cache"
        );
    }

    #[test]
    fn viewer_warmed_xy_chunks_feed_the_same_sam_crop_without_source_reads() {
        let dir = tempfile::tempdir().unwrap();
        let root = chunked_two_level_store(dir.path(), [(64, 64, 1), (32, 32, 1)], [1, 1, 32, 32]);
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let cache = session.dataset_pixels().cache();

        let (_, extent) = portable_xy_tile_png(&session, 0, 0, 0, 64, &[]).unwrap();
        assert_eq!(extent, [64, 64]);
        let warmed = cache.stats();
        assert_eq!(
            warmed.source_reads, 4,
            "the viewer warms four source chunks"
        );

        let crop = portable_xy_crop_rgba(&session, 0, [0.0, 0.0, 64.0, 64.0], 64).unwrap();
        let reused = cache.stats();
        assert_eq!((crop.width, crop.height, crop.level), (64, 64, 0));
        assert_eq!(crop.rgba.len(), 64 * 64 * 4);
        assert_eq!(
            reused.source_reads, warmed.source_reads,
            "SAM composition must reuse the viewer's decoded chunks"
        );
        assert!(
            reused.hits_decoded > warmed.hits_decoded,
            "the SAM crop should register decoded cache hits"
        );
    }

    #[test]
    #[ignore = "requires a local WGPU adapter"]
    fn full_level_shortcut_matches_feedback_frame_and_rays() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let mut request = NativePortableDrawRequest {
            focus_xyz: None,
            origin_xyz: [0; 3],
            extent_xyz: [1; 3],
            width: 64,
            height: 48,
            orbit_x: 0,
            orbit_y: 0,
            zoom: 1.0,
            orientation: Some([0.0, -0.24740396, 0.0, 0.9689124]),
        };
        for zoom in [1.0, 0.5, 0.25] {
            request.zoom = zoom;
            let levels = demand_scene_levels_fitting(
                &session,
                FrameSize::new(64, 48).unwrap(),
                CameraControls {
                    focus_xyz: None,
                    orbit_delta: [0, 0],
                    zoom,
                    orientation: request.orientation,
                },
            )
            .unwrap();
            let shortcut =
                demand_driven_scene_camera_draw_with_rays_at_levels(&session, request, &levels)
                    .unwrap();
            let feedback = demand_scene_feedback_at_levels(&session, request, &levels).unwrap();
            assert_eq!(shortcut, feedback, "zoom {zoom}");
            let (display, route) = scene_route_frame_for_display(&session, request).unwrap();
            let pick = scene_route_frame(&session, request).unwrap();
            assert_eq!(route, pick.renderer);
            assert_eq!(display, pick.attachments, "zoom {zoom}");
            assert_eq!(pick.rays.len(), 64 * 48);
        }
    }

    /// Every chunk the scene shader asks for lies inside its channel's grid. A sample point just
    /// inside a layer's far face passes the box test, but `floor((p − min) / (max − min) · dims)`
    /// in f32 can round up to `dims`, one voxel past the volume — the CPU oracle clamps, the
    /// shader did not, and the demand loop then refused the frame ("scene shader demanded a
    /// chunk outside its own channel"; the IDR image at pane size was a 500). Checked on the
    /// bootstrap pass, which records every chunk the rays cross, over several cameras and the
    /// stores at hand; a mirrored public store joins in when present.
    #[test]
    #[ignore = "requires a local WGPU adapter"]
    fn scene_shader_requests_only_chunks_inside_the_grid() {
        let dir = tempfile::tempdir().unwrap();
        let mut roots = vec![
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../test-data/cells3d-anisotropic.ome.zarr"),
            chunked_two_level_store(
                dir.path(),
                [(256, 256, 64), (128, 128, 32)],
                [1, 32, 64, 64],
            ),
        ];
        for mirrored in [
            "/big/henriksson/omezarr-public/6001240.zarr",
            "/big/henriksson/omezarr-public/backpack.ome.zarr",
        ] {
            if PathBuf::from(mirrored).exists() {
                roots.push(PathBuf::from(mirrored));
            }
        }
        let mut checked = 0_usize;
        for root in roots {
            let mut session = LocalSession::default();
            session.open_local_omezarr(&root).unwrap();
            session.prepare_default_portable_image_layer().unwrap();
            let counts = demand_scene_level_counts(&session).unwrap();
            // The last camera is the page's pane at the orbit that first showed the defect.
            for (orbit, zoom, (width, height)) in [
                ([0, 0], 1.0_f32, (320, 240)),
                ([30, -20], 1.0, (320, 240)),
                ([157, 0], 1.0, (320, 240)),
                ([0, 120], 0.6, (320, 240)),
                ([200, 60], 2.5, (320, 240)),
                ([30, -20], 1.0, (560, 406)),
            ] {
                for level in 0..counts[0] as u32 {
                    let request = NativePortableDrawRequest {
                        focus_xyz: None,
                        orientation: None,
                        origin_xyz: [0; 3],
                        extent_xyz: [1; 3],
                        width,
                        height,
                        orbit_x: orbit[0],
                        orbit_y: orbit[1],
                        zoom,
                    };
                    let scene = prepare_demand_scene(&session, request, &vec![level; counts.len()])
                        .unwrap();
                    let (input, table) = assemble_demand_scene(&session, &scene).unwrap();
                    let (_, _, requests) = palace_demand_scene_on_adapter(&session, &input, &table)
                        .expect("local adapter");
                    for packed in requests.into_iter().filter(|w| *w != u32::MAX) {
                        let key = palace_core::gpu::PortableFeedbackKey::new(
                            packed & 0x00ff_ffff,
                            packed >> 24,
                        )
                        .unwrap();
                        let ordinal =
                            palace_core::gpu::PortableResidencyTag::channel(key.level()) as usize;
                        let (layer_index, _, tag, _) = &scene.loops[ordinal];
                        let grid_counts = scene.layers[*layer_index].grid.counts_xyz();
                        let total = grid_counts[0] * grid_counts[1] * grid_counts[2];
                        assert_eq!(key.level(), *tag, "{}: key for another tag", root.display());
                        assert!(key.chunk_index() < total, "{}: level {level} orbit {orbit:?} zoom {zoom}: chunk {} of {total} ({grid_counts:?})", root.display(), key.chunk_index());
                        checked += 1;
                    }
                }
            }
        }
        assert!(checked > 100, "{checked} keys checked");
        eprintln!("checked {checked} recorded keys");
    }

    /// Where a server frame's time goes on a real store at the page's pane size. Prints, does
    /// not assert: a measurement, run by hand.
    #[test]
    #[ignore = "measurement on the local adapter against the mirrored public stores"]
    fn measure_demand_frame_phases() {
        use std::time::Instant;
        for (name, root) in [
            ("idr6001240", "/big/henriksson/omezarr-public/6001240.zarr"),
            (
                "backpack",
                "/big/henriksson/omezarr-public/backpack.ome.zarr",
            ),
        ] {
            let root = PathBuf::from(root);
            if !root.exists() {
                eprintln!("MEASURE {name}: not mirrored, skipped");
                continue;
            }
            let mut session = LocalSession::default();
            session.open_local_omezarr(&root).unwrap();
            session.prepare_default_portable_image_layer().unwrap();
            let _ = session.portable_device();
            let request = NativePortableDrawRequest {
                focus_xyz: None,
                orientation: None,
                origin_xyz: [0; 3],
                extent_xyz: [1; 3],
                width: 560,
                height: 406,
                orbit_x: 30,
                orbit_y: -20,
                zoom: 1.0,
            };
            let size = FrameSize::new(560, 406).unwrap();
            let controls = CameraControls {
                focus_xyz: None,
                orientation: None,
                orbit_delta: [30, -20],
                zoom: 1.0,
            };
            let t = Instant::now();
            let mut levels = demand_scene_levels_fitting(&session, size, controls).unwrap();
            let counts = demand_scene_level_counts(&session).unwrap();
            eprintln!(
                "MEASURE {name}: level choice (budget-aware) {levels:?} of {counts:?} in {:.1} ms",
                t.elapsed().as_secs_f64() * 1e3
            );
            let whole = Instant::now();
            'levels: loop {
                let t = Instant::now();
                let mut scene = prepare_demand_scene(&session, request, &levels).unwrap();
                eprintln!("MEASURE {name}: levels {levels:?}: prepare (camera rays, planning setup) {:.1} ms", t.elapsed().as_secs_f64() * 1e3);
                for iteration in 0..=DEMAND_SCENE_MAX_ITERATIONS {
                    let t = Instant::now();
                    let (input, table) = assemble_demand_scene(&session, &scene).unwrap();
                    let assemble_ms = t.elapsed().as_secs_f64() * 1e3;
                    let planned: usize = scene
                        .loops
                        .iter()
                        .map(|(_, _, _, l)| l.plan().chunks().len())
                        .sum();
                    let words: usize = input
                        .to_gpu_input()
                        .map(|g| g.pages.iter().map(Vec::len).sum())
                        .unwrap_or(0);
                    let t = Instant::now();
                    let (frame, _, requests) =
                        palace_demand_scene_on_adapter(&session, &input, &table).unwrap();
                    let dispatch_ms = t.elapsed().as_secs_f64() * 1e3;
                    let misses = requests.iter().filter(|w| **w != u32::MAX).count();
                    eprintln!("MEASURE {name}: iteration {iteration}: {planned} chunks resident ({:.1} MiB) — read+assemble {assemble_ms:.1} ms, dispatch+readback {dispatch_ms:.1} ms, {misses} misses", words as f64 * 4.0 / 1048576.0);
                    let mut per_loop = vec![Vec::new(); scene.loops.len()];
                    for packed in requests.into_iter().filter(|w| *w != u32::MAX) {
                        let key = palace_core::gpu::PortableFeedbackKey::new(
                            packed & 0x00ff_ffff,
                            packed >> 24,
                        )
                        .unwrap();
                        per_loop
                            [palace_core::gpu::PortableResidencyTag::channel(key.level()) as usize]
                            .push(key);
                    }
                    let mut complete = true;
                    let mut exceeded = false;
                    for ((layer_index, _, tag, residency), keys) in
                        scene.loops.iter_mut().zip(per_loop)
                    {
                        let grid = scene.layers[*layer_index].grid;
                        let counts = grid.counts_xyz();
                        let total = counts[0] * counts[1] * counts[2];
                        let bad: Vec<_> = keys
                            .iter()
                            .filter(|k| k.level() != *tag || k.chunk_index() >= total)
                            .map(|k| (k.level(), k.chunk_index()))
                            .collect();
                        if !bad.is_empty() {
                            eprintln!("MEASURE {name}: loop tag {tag} grid counts {counts:?} ({total} chunks) got {} keys, {} invalid, e.g. {:?}", keys.len(), bad.len(), &bad[..bad.len().min(6)]);
                        }
                        match residency
                            .absorb(
                                keys.iter()
                                    .copied()
                                    .filter(|k| k.level() == *tag && k.chunk_index() < total),
                            )
                            .unwrap()
                        {
                            palace_core::gpu::PortableResidencyStep::Complete => {}
                            palace_core::gpu::PortableResidencyStep::Planned => complete = false,
                            palace_core::gpu::PortableResidencyStep::ExceedsPortableBound {
                                required_pages,
                            } => {
                                eprintln!("MEASURE {name}: level {levels:?} exceeds the pages ({required_pages} needed) after {iteration} iterations");
                                exceeded = true;
                            }
                            other => panic!("{other:?}"),
                        }
                    }
                    if exceeded {
                        levels = coarsen_levels(&levels, &counts).unwrap();
                        continue 'levels;
                    }
                    if complete {
                        let t = Instant::now();
                        let encoded = palace_png::encode_portable_frame_attachments(&frame);
                        let (png, pfm) = encoded.into_parts();
                        eprintln!("MEASURE {name}: PNG {} KB + PFM {} KB encode {:.1} ms; whole frame {:.0} ms", png.len() / 1024, pfm.map(|p| p.len()).unwrap_or(0) / 1024, t.elapsed().as_secs_f64() * 1e3, whole.elapsed().as_secs_f64() * 1e3);
                        break 'levels;
                    }
                }
            }
            // A second frame, camera nudged: the chunk cache should make it read nothing.
            let t = Instant::now();
            let nudged = NativePortableDrawRequest {
                orbit_x: 34,
                ..request
            };
            let (_, ray_table) =
                demand_driven_scene_camera_draw_with_rays(&session, nudged).unwrap();
            let (hits, misses, held, cached_words) = session.chunk_cache_stats();
            eprintln!("MEASURE {name}: second frame (route, cache warm) {:.0} ms; cache hits {hits} misses {misses}, {held} chunks / {:.1} MiB", t.elapsed().as_secs_f64() * 1e3, cached_words as f64 * 4.0 / 1048576.0);
            let t = Instant::now();
            let picks: Vec<_> = ray_table
                .iter()
                .map(|ray| {
                    newvolim_render::PickRay::new(
                        ray.origin().map(f64::from),
                        ray.direction().map(f64::from),
                    )
                    .unwrap()
                })
                .collect();
            eprintln!(
                "MEASURE {name}: display's unused PickRay conversion {} rays in {:.1} ms",
                picks.len(),
                t.elapsed().as_secs_f64() * 1e3
            );
            let preview = NativePortableDrawRequest {
                width: 280,
                height: 203,
                orbit_x: 38,
                ..request
            };
            let t = Instant::now();
            let _ = demand_driven_scene_camera_draw_with_rays(&session, preview).unwrap();
            eprintln!(
                "MEASURE {name}: interaction preview (route, cache warm) {:.0} ms",
                t.elapsed().as_secs_f64() * 1e3
            );
            // The same dispatch twice: does the recorder's per-call pipeline creation dominate?
            let (input, table) = full_level_scene_inputs_fitting(&session, request)
                .map(|(i, t, _, _)| (i, t))
                .unwrap();
            for pass in 0..3 {
                let t = Instant::now();
                let _ = palace_demand_scene_on_adapter(&session, &input, &table).unwrap();
                eprintln!(
                    "MEASURE {name}: full-level dispatch pass {pass}: {:.1} ms",
                    t.elapsed().as_secs_f64() * 1e3
                );
            }
            let t = Instant::now();
            let (input, table, _) = full_level_scene_inputs(&session, nudged, &levels).unwrap();
            let plan_ms = t.elapsed().as_secs_f64() * 1e3;
            let t = Instant::now();
            let (frame, _, _) = palace_demand_scene_on_adapter(&session, &input, &table).unwrap();
            let gpu_ms = t.elapsed().as_secs_f64() * 1e3;
            let t = Instant::now();
            let _ = palace_png::encode_portable_frame_attachments(&frame);
            eprintln!("MEASURE {name}: warm phases plan+pages {plan_ms:.1} ms, GPU {gpu_ms:.1} ms, PNG+PFM {:.1} ms", t.elapsed().as_secs_f64() * 1e3);
            // The browser's per-frame downloads.
            let t = Instant::now();
            let (plan, rays) = demand_scene_plan(&session, request, None).unwrap();
            let plan_ms = t.elapsed().as_secs_f64() * 1e3;
            let t = Instant::now();
            let words = newvolim_residency::ray_words(&rays);
            eprintln!("MEASURE {name}: browser plan {plan_ms:.1} ms ({} bytes JSON), rays {} MB in {:.1} ms", serde_json::to_string(&plan).unwrap().len(), words.len() * 4 / 1000000, t.elapsed().as_secs_f64() * 1e3);
        }
    }

    /// The depth scale multiplies the opacity reference every route renders with: the plan the
    /// browser receives and the reference the direct route computes both scale by it, and the
    /// session refuses a scale outside its bounds.
    #[test]
    fn depth_scale_multiplies_the_opacity_reference_of_every_route() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let request = NativePortableDrawRequest {
            focus_xyz: None,
            orientation: None,
            origin_xyz: [0; 3],
            extent_xyz: [1; 3],
            width: 32,
            height: 24,
            orbit_x: 0,
            orbit_y: 0,
            zoom: 1.0,
        };
        let (plan_at_one, _) = demand_scene_plan(&session, request, None).unwrap();
        let direct_at_one = scene_opacity_reference(&session, [3.0, 4.0, 12.0]).unwrap();
        assert!(
            (direct_at_one - 13.0 / 256.0).abs() < 1e-6,
            "diagonal / 256 at scale 1: {direct_at_one}"
        );
        assert_eq!(session.depth_scale(), 1.0);
        session.set_depth_scale(4.0).unwrap();
        let (plan_at_four, _) = demand_scene_plan(&session, request, None).unwrap();
        assert!(
            (plan_at_four.opacity_reference / plan_at_one.opacity_reference - 4.0).abs() < 1e-5,
            "{} vs {}",
            plan_at_four.opacity_reference,
            plan_at_one.opacity_reference
        );
        assert!(
            (scene_opacity_reference(&session, [3.0, 4.0, 12.0]).unwrap() / direct_at_one - 4.0)
                .abs()
                < 1e-5
        );
        session.set_depth_scale(100.0).unwrap();
        let (plan_at_hundred, _) = demand_scene_plan(&session, request, None).unwrap();
        assert!(
            (plan_at_hundred.opacity_reference / plan_at_one.opacity_reference - 100.0).abs()
                < 1e-3
        );
        for bad in [0.0, -1.0, f32::NAN, f32::INFINITY, 100.01] {
            assert!(session.set_depth_scale(bad).is_err(), "{bad} accepted");
        }
        assert_eq!(
            session.depth_scale(),
            100.0,
            "a refused scale leaves the old one"
        );
    }

    #[test]
    fn plan_camera_expands_to_the_demand_routes_exact_ray_words() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        for (orbit_x, orbit_y, zoom) in [(0, 0, 1.0), (37, -21, 1.4), (-180, 63, 2.5)] {
            let request = NativePortableDrawRequest {
                focus_xyz: None,
                orientation: None,
                origin_xyz: [0; 3],
                extent_xyz: [1; 3],
                width: 43,
                height: 31,
                orbit_x,
                orbit_y,
                zoom,
            };
            for level in [0, 1] {
                let (plan, server_rays) =
                    demand_scene_plan(&session, request, Some(&[level])).unwrap();
                let small_plan = demand_scene_plan_only(&session, request, Some(&[level])).unwrap();
                assert_eq!(plan, small_plan);
                let received: newvolim_residency::ScenePlan =
                    serde_json::from_str(&serde_json::to_string(&small_plan).unwrap()).unwrap();
                assert_eq!(
                    newvolim_residency::ray_words_for_plan(&received).unwrap(),
                    newvolim_residency::ray_words(&server_rays),
                    "camera {orbit_x}/{orbit_y} zoom {zoom} level {level}"
                );
            }
        }
        let angle = 0.5_f32;
        let oriented_request = NativePortableDrawRequest {
            focus_xyz: None,
            orientation: Some([0.0, -angle.sin(), 0.0, angle.cos()]),
            origin_xyz: [0; 3],
            extent_xyz: [1; 3],
            width: 43,
            height: 31,
            orbit_x: 0,
            orbit_y: 0,
            zoom: 1.0,
        };
        let (plan, server_rays) =
            demand_scene_plan(&session, oriented_request, Some(&[0])).unwrap();
        let received: newvolim_residency::ScenePlan =
            serde_json::from_str(&serde_json::to_string(&plan).unwrap()).unwrap();
        assert_eq!(
            newvolim_residency::ray_words_for_plan(&received).unwrap(),
            newvolim_residency::ray_words(&server_rays)
        );
        let focused = NativePortableDrawRequest {
            focus_xyz: Some([0.2, 0.7, 0.4]),
            ..oriented_request
        };
        let (focused_plan, focused_rays) =
            demand_scene_plan(&session, focused, Some(&[0])).unwrap();
        assert_ne!(focused_plan.camera.origin_zyx, plan.camera.origin_zyx);
        let received: newvolim_residency::ScenePlan =
            serde_json::from_str(&serde_json::to_string(&focused_plan).unwrap()).unwrap();
        assert_eq!(
            newvolim_residency::ray_words_for_plan(&received).unwrap(),
            newvolim_residency::ray_words(&focused_rays)
        );
        // Above the scanline parallelism threshold, the native route must still emit the
        // browser's exact word sequence, including clipping and pixel order.
        let large_request = NativePortableDrawRequest {
            width: 320,
            height: 240,
            ..oriented_request
        };
        let (plan, server_rays) = demand_scene_plan(&session, large_request, Some(&[0])).unwrap();
        assert_eq!(
            newvolim_residency::ray_words_for_plan(&plan).unwrap(),
            newvolim_residency::ray_words(&server_rays)
        );
        let gradient = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/two-channel-gradient.ome.zarr");
        session.add_portable_image_layer(&gradient).unwrap();
        let request = NativePortableDrawRequest {
            focus_xyz: None,
            orientation: None,
            origin_xyz: [0; 3],
            extent_xyz: [1; 3],
            width: 43,
            height: 31,
            orbit_x: 37,
            orbit_y: -21,
            zoom: 1.4,
        };
        let (plan, server_rays) = demand_scene_plan(&session, request, Some(&[1, 0])).unwrap();
        assert_eq!(plan.layers.len(), 2);
        assert_eq!(
            newvolim_residency::ray_words_for_plan(
                &demand_scene_plan_only(&session, request, Some(&[1, 0])).unwrap()
            )
            .unwrap(),
            newvolim_residency::ray_words(&server_rays),
            "the fitted first-layer camera clips to both layers' union box"
        );
    }

    /// Seen through the demand route on the adapter: a larger depth scale lets light through
    /// deeper, so the accumulated opacity over the frame falls while the set of pixels that hit
    /// the volume at all stays the same.
    #[test]
    #[ignore = "requires a local WGPU adapter"]
    fn depth_scale_lets_light_through_deeper_on_the_adapter() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let request = NativePortableDrawRequest {
            focus_xyz: None,
            orientation: None,
            origin_xyz: [0; 3],
            extent_xyz: [1; 3],
            width: 64,
            height: 48,
            orbit_x: 20,
            orbit_y: -10,
            zoom: 1.0,
        };
        let mut alphas = Vec::new();
        let mut hit_sets = Vec::new();
        for scale in [0.25_f32, 1.0, 4.0] {
            session.set_depth_scale(scale).unwrap();
            let (frame, _) = demand_driven_scene_camera_draw_with_rays(&session, request).unwrap();
            let alpha: f64 = frame
                .rgba
                .chunks_exact(4)
                .map(|px| px[3] as f64)
                .sum::<f64>()
                / (64.0 * 48.0);
            alphas.push(alpha);
            hit_sets.push(
                frame
                    .first_opacity_distance
                    .iter()
                    .map(|d| d.is_finite())
                    .collect::<Vec<_>>(),
            );
        }
        assert!(
            alphas[0] > alphas[1] && alphas[1] > alphas[2],
            "mean alpha must fall with depth scale: {alphas:?}"
        );
        assert_eq!(hit_sets[0], hit_sets[1]);
        assert_eq!(hit_sets[1], hit_sets[2]);
        eprintln!("mean alpha at scale 0.25 / 1 / 4: {alphas:?}");
    }

    /// The client residency loop assembles, from the plan and fetched chunk words alone, the
    /// same nine bindings the server's demand route packs for the same demanded chunks —
    /// pages, residency map, scene data and parameters word for word. Both sides absorb the
    /// same keys (every other chunk of each channel's grid), so this pins the plan, the chunk
    /// route and the client's page placement against the server's own assembly.
    #[test]
    fn client_residency_assembles_the_servers_dispatch_word_for_word() {
        // 256×256×64 in 64×64×32 chunks: 32 chunks of 131072 words; every other one demanded
        // is 16 chunks over two full pages, so placement across pages is exercised.
        let dir = tempfile::tempdir().unwrap();
        let root = chunked_two_level_store(
            dir.path(),
            [(256, 256, 64), (128, 128, 32)],
            [1, 32, 64, 64],
        );
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let request = NativePortableDrawRequest {
            focus_xyz: None,
            orientation: None,
            origin_xyz: [0; 3],
            extent_xyz: [1; 3],
            width: 96,
            height: 64,
            orbit_x: 12,
            orbit_y: -7,
            zoom: 1.3,
        };
        let levels = vec![0];

        // Server side: absorb every other chunk into each loop, assemble, pack.
        let mut scene = prepare_demand_scene(&session, request, &levels).unwrap();
        let mut demanded_keys = Vec::new();
        for (layer_index, _, tag, residency) in scene.loops.iter_mut() {
            let counts = scene.layers[*layer_index].grid.counts_xyz();
            let keys: Vec<_> = (0..counts[0] * counts[1] * counts[2])
                .step_by(2)
                .map(|index| palace_core::gpu::PortableFeedbackKey::new(index, *tag).unwrap())
                .collect();
            demanded_keys.extend(keys.iter().map(|key| key.packed()));
            assert!(matches!(
                residency.absorb(keys).unwrap(),
                palace_core::gpu::PortableResidencyStep::Planned
            ));
        }
        let (server_input, server_table) = assemble_demand_scene(&session, &scene).unwrap();
        let server_dispatch =
            palace_core::gpu::scene_dvr_dispatch(&server_input, Some(&server_table), 4_096, 16)
                .unwrap();
        assert_eq!(demanded_keys.len(), 16, "half of the 32 level-zero chunks");
        assert_eq!(
            server_dispatch
                .pages
                .iter()
                .filter(|page| !page.is_empty())
                .count(),
            2,
            "two pages in use"
        );
        assert_eq!(
            server_dispatch.pages.iter().map(Vec::len).sum::<usize>(),
            16 * 64 * 64 * 32
        );

        // Client side: the plan over the wire, rays expanded locally, the keys through the
        // request buffer, the chunks through the chunk route, then the page assembly.
        let (plan, rays) = demand_scene_plan(&session, request, Some(&levels)).unwrap();
        let plan: newvolim_residency::ScenePlan =
            serde_json::from_str(&serde_json::to_string(&plan).unwrap()).unwrap();
        let local_rays = newvolim_residency::ray_words_for_plan(&plan).unwrap();
        assert_eq!(local_rays, newvolim_residency::ray_words(&rays));
        let mut client = newvolim_residency::ClientResidency::new(
            plan,
            &local_rays,
            newvolim_residency::ChunkCache::new(1 << 24),
        )
        .unwrap();
        let capacity = newvolim_residency::PAGE_TABLE_CAPACITY;
        let mut requests = vec![u32::MAX; capacity];
        for (slot, key) in demanded_keys.iter().enumerate() {
            requests[slot * 3 % capacity] = *key;
        }
        assert_eq!(
            client.absorb_requests(&requests).unwrap(),
            newvolim_residency::StepOutcome::Planned
        );
        let missing = client.missing_chunks();
        assert_eq!(missing.len(), demanded_keys.len());
        for request in &missing {
            let words = layer_chunk_words(
                &session,
                request.layer_id,
                request.level,
                request.source_index,
                &[request.chunk_xyz],
            )
            .unwrap()
            .remove(0);
            client.insert_chunk(request, words);
        }
        let client_dispatch = client.dispatch().unwrap();
        assert_eq!(client_dispatch.params, server_dispatch.params, "uniform");
        assert_eq!(
            client_dispatch.scene_data, server_dispatch.scene_data,
            "scene data and residency map"
        );
        assert_eq!(client_dispatch.rays, server_dispatch.rays, "rays");
        for page in 0..4 {
            assert_eq!(
                client_dispatch.pages[page], server_dispatch.pages[page],
                "page {page}"
            );
        }
        assert_eq!(client_dispatch, server_dispatch);
        assert_eq!(
            client
                .absorb_requests(&vec![u32::MAX; newvolim_residency::PAGE_TABLE_CAPACITY])
                .unwrap(),
            newvolim_residency::StepOutcome::Complete
        );
    }

    /// The client loop, driven on the local adapter with the session's reads for the chunk
    /// route, converges to exactly the server's demand frame: colour and depth pixel for pixel,
    /// and it fetched only the chunks the shader asked for.
    #[test]
    #[ignore = "requires a local WGPU adapter"]
    fn client_residency_loop_renders_the_servers_demand_frame() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let request = NativePortableDrawRequest {
            focus_xyz: None,
            orientation: None,
            origin_xyz: [0; 3],
            extent_xyz: [1; 3],
            width: 96,
            height: 64,
            orbit_x: 12,
            orbit_y: -7,
            zoom: 1.3,
        };
        let size = FrameSize::new(96, 64).unwrap();
        let controls = CameraControls {
            focus_xyz: None,
            orientation: None,
            orbit_delta: [12, -7],
            zoom: 1.3,
        };
        let levels = demand_scene_levels(&session, size, controls).unwrap();
        let (server_frame, _) =
            demand_driven_scene_camera_draw_with_rays_at_levels(&session, request, &levels)
                .unwrap();

        let (plan, rays) = demand_scene_plan(&session, request, Some(&levels)).unwrap();
        let local_rays = newvolim_residency::ray_words_for_plan(&plan).unwrap();
        assert_eq!(local_rays, newvolim_residency::ray_words(&rays));
        let mut client = newvolim_residency::ClientResidency::new(
            plan,
            &local_rays,
            newvolim_residency::ChunkCache::new(1 << 24),
        )
        .unwrap();
        let mut fetched = 0_usize;
        let mut frame = None;
        for _ in 0..=newvolim_residency::MAX_ITERATIONS {
            let (input, table) = client.assemble().unwrap();
            let (attachments, _, requests) =
                palace_demand_scene_on_adapter(&session, &input, &table).expect("local adapter");
            match client.absorb_requests(&requests).unwrap() {
                newvolim_residency::StepOutcome::Complete => {
                    frame = Some(attachments);
                    break;
                }
                newvolim_residency::StepOutcome::Planned => {
                    for missing in client.missing_chunks() {
                        let words = layer_chunk_words(
                            &session,
                            missing.layer_id,
                            missing.level,
                            missing.source_index,
                            &[missing.chunk_xyz],
                        )
                        .unwrap()
                        .remove(0);
                        client.insert_chunk(&missing, words);
                        fetched += 1;
                    }
                }
                other => panic!("{other:?}"),
            }
        }
        let frame = frame.expect("the client loop converges");
        assert_eq!(frame.width, server_frame.width);
        assert_eq!(frame.rgba, server_frame.rgba, "colour");
        assert_eq!(
            frame.first_opacity_distance, server_frame.first_opacity_distance,
            "depth"
        );
        let total_chunks: usize = client
            .plan()
            .layers
            .iter()
            .map(|layer| {
                let grid = palace_core::gpu::PortableChunkGrid::new(
                    layer.dimensions_xyz,
                    layer.chunk_shape_xyz,
                )
                .unwrap();
                let counts = grid.counts_xyz();
                (counts[0] * counts[1] * counts[2]) as usize * layer.channels.len()
            })
            .sum();
        assert!(
            fetched > 0 && fetched <= total_chunks,
            "fetched {fetched} of {total_chunks}"
        );
        eprintln!("client residency fetched {fetched} of {total_chunks} chunks");
    }

    /// The camera's orbit is a screen drag: a horizontal drag yaws about the screen-vertical
    /// axis and a vertical drag pitches about the screen-horizontal axis, with the near face
    /// following the pointer. Measured by projecting physical points through
    /// `palace_frame`'s camera on the cells3d fixture (128×128×32 voxels at 0.26/0.26/0.29):
    /// under a yaw the point on the vertical axis stays put and the near point moves right for
    /// a rightward drag; under a pitch the point on the horizontal axis stays put and the near
    /// point moves down for a downward drag. Every route derives its rays from this camera,
    /// so the page's `dx → orbitX, dy → orbitY` is right only if this holds.
    #[test]
    fn horizontal_orbit_yaws_and_vertical_orbit_pitches() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let size = FrameSize::new(400, 300).unwrap();
        let project = |orbit: [i32; 2], point: [f32; 3]| -> [f32; 2] {
            project_point_for_local_zarr(
                &root,
                size,
                CameraControls {
                    focus_xyz: None,
                    orientation: None,
                    orbit_delta: orbit,
                    zoom: 1.0,
                },
                point,
            )
            .unwrap()
            .expect("the point is in front of the camera")
            .pixel
        };
        // Physical zyx: the centre and points displaced along image x, image y and toward the
        // camera (+z is the near side at rest: the fitted eye sits on +z looking at the centre).
        let centre = [4.64_f32, 16.64, 16.64];
        let plus_x = [4.64, 16.64, 29.952];
        let plus_y = [4.64, 29.952, 16.64];
        let near = [8.352, 16.64, 16.64];
        let close =
            |a: [f32; 2], b: [f32; 2]| (a[0] - b[0]).abs() < 0.01 && (a[1] - b[1]).abs() < 0.01;
        let rest = project([0, 0], centre);
        assert!(
            close(rest, [199.5, 149.5]),
            "the centre is mid-frame: {rest:?}"
        );
        assert!(
            close(project([0, 0], near), rest),
            "the near point is on the view axis at rest"
        );
        let rest_x = project([0, 0], plus_x);
        let rest_y = project([0, 0], plus_y);
        assert!(
            (rest_x[1] - rest[1]).abs() < 0.01 && rest_x[0] > rest[0] + 50.0,
            "+x is to the right: {rest_x:?}"
        );
        assert!(
            (rest_y[0] - rest[0]).abs() < 0.01 && rest_y[1] < rest[1] - 50.0,
            "+y is up: {rest_y:?}"
        );

        // Horizontal drag to the right: a yaw. The vertical-axis point stays; +x moves along the
        // horizontal axis; the near face moves right.
        assert!(
            close(project([200, 0], plus_y), rest_y),
            "yaw keeps the vertical axis: {:?}",
            project([200, 0], plus_y)
        );
        let yawed_x = project([200, 0], plus_x);
        assert!(
            (yawed_x[1] - rest[1]).abs() < 0.01 && yawed_x[0] < rest_x[0],
            "yaw moves +x along the horizontal: {yawed_x:?}"
        );
        let yawed_near = project([200, 0], near);
        assert!(
            yawed_near[0] > rest[0] + 10.0 && (yawed_near[1] - rest[1]).abs() < 0.01,
            "near face follows a right drag: {yawed_near:?}"
        );

        // Vertical drag downward: a pitch. The horizontal-axis point stays; the near face moves down.
        assert!(
            close(project([0, 200], plus_x), rest_x),
            "pitch keeps the horizontal axis: {:?}",
            project([0, 200], plus_x)
        );
        let pitched_near = project([0, 200], near);
        assert!(
            pitched_near[1] > rest[1] + 10.0 && (pitched_near[0] - rest[0]).abs() < 0.01,
            "near face follows a down drag: {pitched_near:?}"
        );
        assert!(
            close(project([0, 0], centre), project([200, 200], centre)),
            "the centre never moves"
        );

        // A true rotation, not a nudge: a half turn (π / 0.01 rad per pixel = 314 px) shows the
        // volume from behind, so +x is mirrored to the left and the near face is now the far
        // one; a quarter turn puts +x on the view axis. The tilt is clamped short of the poles,
        // so an absurd vertical drag still yields a camera.
        let half_turn = project([314, 0], plus_x);
        assert!(
            half_turn[0] < rest[0] - 50.0 && (half_turn[1] - rest[1]).abs() < 0.5,
            "half turn mirrors +x: {half_turn:?}"
        );
        let quarter_turn = project([157, 0], plus_x);
        assert!(
            (quarter_turn[0] - rest[0]).abs() < 1.0 && (quarter_turn[1] - rest[1]).abs() < 0.5,
            "quarter turn puts +x on the view axis: {quarter_turn:?}"
        );
        let near_behind = project_point_for_local_zarr(
            &root,
            size,
            CameraControls {
                focus_xyz: None,
                orientation: None,
                orbit_delta: [314, 0],
                zoom: 1.0,
            },
            near,
        )
        .unwrap()
        .unwrap();
        let near_front = project_point_for_local_zarr(
            &root,
            size,
            CameraControls {
                focus_xyz: None,
                orientation: None,
                orbit_delta: [0, 0],
                zoom: 1.0,
            },
            near,
        )
        .unwrap()
        .unwrap();
        assert!(
            near_behind.ray_distance > near_front.ray_distance + 1.0,
            "the near face is far after a half turn"
        );
        assert!(
            project_point_for_local_zarr(
                &root,
                size,
                CameraControls {
                    focus_xyz: None,
                    orientation: None,
                    orbit_delta: [0, 2000],
                    zoom: 1.0
                },
                centre
            )
            .unwrap()
            .is_some(),
            "tilt is clamped"
        );
    }

    #[test]
    fn quaternion_camera_keeps_drag_axes_and_rotates_past_the_pole() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let size = FrameSize::new(400, 300).unwrap();
        let centre = [4.64_f32, 16.64, 16.64];
        let near = [8.352_f32, 16.64, 16.64];
        let project = |orientation: [f32; 4], point| {
            project_point_for_local_zarr(
                &root,
                size,
                CameraControls {
                    focus_xyz: None,
                    orientation: Some(orientation),
                    orbit_delta: [0, 0],
                    zoom: 1.0,
                },
                point,
            )
            .unwrap()
            .unwrap()
            .pixel
        };
        let identity = [0.0, 0.0, 0.0, 1.0];
        let rest = project(identity, centre);
        let angle = 0.5_f32;
        let right = [0.0, -angle.sin(), 0.0, angle.cos()];
        let down = [-angle.sin(), 0.0, 0.0, angle.cos()];
        let moved_right = project(right, near);
        let moved_down = project(down, near);
        assert!(
            moved_right[0] > rest[0] + 10.0 && (moved_right[1] - rest[1]).abs() < 0.1,
            "right drag: {moved_right:?}"
        );
        assert!(
            moved_down[1] > rest[1] + 10.0 && (moved_down[0] - rest[0]).abs() < 0.1,
            "down drag: {moved_down:?}"
        );
        // A vertical half-turn remains valid and retains a rotatable screen-horizontal axis.
        let flipped = [-1.0, 0.0, 0.0, 0.0];
        let flipped_and_turned = [-right[3], 0.0, -right[1], 0.0];
        let geometry = [32, 128, 128];
        let spacing = [0.29, 0.26, 0.26];
        let basis = |orientation| {
            palace_frame::camera_ray_basis_for_geometry(
                geometry,
                spacing,
                CameraControls {
                    focus_xyz: None,
                    orientation: Some(orientation),
                    orbit_delta: [0, 0],
                    zoom: 1.0,
                },
            )
            .unwrap()
        };
        let at_pole = basis(flipped);
        let after_turn = basis(flipped_and_turned);
        assert!(
            at_pole.origin[0] < after_turn.origin[0] - 1.0,
            "horizontal drag still moves the eye after a vertical half-turn"
        );
        assert!(at_pole.up.iter().all(|value| value.is_finite()));
        assert!((project(flipped, centre)[0] - rest[0]).abs() < 0.1);
    }

    #[test]
    fn coarsen_levels_steps_every_layer_that_can_and_stops_at_the_coarsest() {
        assert_eq!(coarsen_levels(&[0, 1], &[3, 3]), Some(vec![1, 2]));
        // A layer at its coarsest stays; the other still moves.
        assert_eq!(coarsen_levels(&[0, 2], &[3, 3]), Some(vec![1, 2]));
        // Nobody can move: the caller must stop.
        assert_eq!(coarsen_levels(&[2, 2], &[3, 3]), None);
        assert_eq!(coarsen_levels(&[0], &[1]), None);
        assert_eq!(coarsen_levels(&[], &[]), None);
    }

    /// A two-level store whose level zero needs more than the four static pages while level
    /// one fits: 1 channel, 512×512×40 uint16 (10.5 M words, 40 MiB) over 256×256×20 (5 MiB).
    fn oversized_two_level_store(dir: &std::path::Path) -> std::path::PathBuf {
        chunked_two_level_store(dir, [(512, 512, 40), (256, 256, 20)], [1, 20, 128, 128])
    }

    /// A two-level single-channel uint16 store of the given (x, y, z) shapes with one chunk
    /// shape (c, z, y, x), a smooth ramp with a bright core.
    fn chunked_two_level_store(
        dir: &std::path::Path,
        shapes: [(u64, u64, u64); 2],
        chunk: [u64; 4],
    ) -> std::path::PathBuf {
        use std::sync::Arc;
        use zarrs::{
            array::{codec, ArrayBuilder, DataType, FillValue},
            array_subset::ArraySubset,
            filesystem::FilesystemStore,
        };
        let root = dir.join("oversized.zarr");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("zarr.json"),
            r#"{"zarr_format":3,"node_type":"group","attributes":{"multiscales":[{"axes":[{"name":"c","type":"channel"},{"name":"z","type":"space"},{"name":"y","type":"space"},{"name":"x","type":"space"}],"datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":[1.0,1.0,1.0,1.0]}]},{"path":"1","coordinateTransformations":[{"type":"scale","scale":[1.0,2.0,2.0,2.0]}]}]}],"omero":{"channels":[{"active":true,"color":"FFFFFF","window":{"start":0,"end":4000,"min":0,"max":65535}}]}}}"#,
        )
        .unwrap();
        let store = Arc::new(FilesystemStore::new(&root).unwrap());
        for (path, (sx, sy, sz)) in [("/0", shapes[0]), ("/1", shapes[1])] {
            let mut builder = ArrayBuilder::new(
                vec![1, sz, sy, sx],
                DataType::UInt16,
                chunk.to_vec().try_into().unwrap(),
                FillValue::from(0_u16),
            );
            builder.bytes_to_bytes_codecs(vec![Arc::new(codec::ZstdCodec::new(1, false))]);
            let array = builder.build(store.clone(), path).unwrap();
            array.store_metadata().unwrap();
            // A smooth ramp with a bright core, so the volume is not empty at either level.
            let mut values = Vec::with_capacity((sx * sy * sz) as usize);
            for z in 0..sz {
                for y in 0..sy {
                    for x in 0..sx {
                        let dx = x as f64 / sx as f64 - 0.5;
                        let dy = y as f64 / sy as f64 - 0.5;
                        let dz = z as f64 / sz as f64 - 0.5;
                        let r = (dx * dx + dy * dy + dz * dz).sqrt();
                        values.push(((1.0 - r.min(0.5) * 2.0) * 4000.0) as u16);
                    }
                }
            }
            array
                .store_array_subset_elements::<u16>(
                    &ArraySubset::new_with_shape(vec![1, sz, sy, sx]),
                    &values,
                )
                .unwrap();
        }
        root
    }

    /// Metadata only, no chunk written: one level shaped like the clearmap autofluorescence store
    /// (1030×2387×1422 uint16 in 160×640×640 shards). The guards must refuse it without reading
    /// a chunk, so the missing chunk files are never noticed.
    fn huge_shard_single_level_store(dir: &std::path::Path) -> std::path::PathBuf {
        use std::sync::Arc;
        use zarrs::{
            array::{ArrayBuilder, DataType, FillValue},
            filesystem::FilesystemStore,
        };
        let root = dir.join("huge-shards.zarr");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("zarr.json"),
            r#"{"zarr_format":3,"node_type":"group","attributes":{"multiscales":[{"axes":[{"name":"z","type":"space"},{"name":"y","type":"space"},{"name":"x","type":"space"}],"datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":[1.0,1.0,1.0]}]}]}]}}"#,
        )
        .unwrap();
        let store = Arc::new(FilesystemStore::new(&root).unwrap());
        ArrayBuilder::new(
            vec![1030, 2387, 1422],
            DataType::UInt16,
            vec![160_u64, 640, 640].try_into().unwrap(),
            FillValue::from(0_u16),
        )
        .build(store, "/0")
        .unwrap()
        .store_metadata()
        .unwrap();
        root
    }

    /// The real clearmap store after a pyramid was added in place: level 0 keeps its
    /// 160×640×640 shards, levels 1–4 are unsharded 32×128×128 chunks with half-voxel
    /// translations. The live store has since been rechunked, so this reads the kept copy of
    /// that layout. Read-only; skipped on machines without the store.
    #[test]
    fn real_clearmap_store_with_added_levels_renders_from_its_coarse_levels() {
        let root = std::path::Path::new(
            "/husky/otherdataset/teresa-clearmap-old-sharded/osf-cztq2/autofluorescence.zarr",
        );
        if !root.join("4/zarr.json").is_file() {
            eprintln!("skipped: {} is not available", root.display());
            return;
        }
        let mut session = LocalSession::default();
        session.open_local_omezarr(root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let storage = session.layer_channels()[0].storage.clone().unwrap();
        assert_eq!(storage.levels, 5);
        assert_eq!(storage.finest_3d_level, Some(1));
        assert!(storage.overview_3d);
        assert_eq!(storage.three_d_error, None);
        assert_eq!(storage.two_d_error, None);
        assert_eq!(session.three_d_unrenderable(), None);

        // 3D: fitted and zoomed in, the demand plan never picks level 0's oversized shards.
        for zoom in [0.25, 1.0, 4.0] {
            let request = NativePortableDrawRequest {
                focus_xyz: None,
                orientation: None,
                origin_xyz: [0; 3],
                extent_xyz: [1; 3],
                width: 512,
                height: 512,
                orbit_x: 0,
                orbit_y: 0,
                zoom,
            };
            let plan = demand_scene_plan_only(&session, request, None).unwrap();
            assert!(
                plan.layers[0].level >= 1,
                "zoom {zoom}: level {}",
                plan.layers[0].level
            );
        }

        // 2D, fitted (zoomed out): a coarse level is chosen and the view is within budget.
        let base = session
            .local_layer_render_requests(LayerRenderLimits::new(4, 4))
            .unwrap()
            .remove(0);
        let shape0 = [1422, 2387, 1030];
        let centre = [711_u32, 1193, 515];
        // An 800×600 pane asks for level 0 in XZ (level 1 is 711 voxels wide), whose 21
        // crossed shards would decode 2.75 GB; the planner steps that plane to level 1.
        let screen = plan_orthogonal_view_plane(
            &session,
            &base,
            shape0,
            centre,
            centre.map(|value| value as f64 + 0.5),
            [800, 600],
            1.0,
            1,
        )
        .unwrap();
        assert_eq!(screen.level, 0);
        let plans = plan_orthogonal_views_within_budget(
            &session,
            &base,
            shape0,
            centre,
            centre.map(|value| value as f64 + 0.5),
            [800, 600],
            &[(0, 1.0), (1, 1.0), (2, 1.0)],
        )
        .unwrap();
        let levels = plans.iter().map(|plan| plan.level).collect::<Vec<_>>();
        assert!(levels.iter().all(|&level| level >= 1), "{levels:?}");
        check_orthogonal_view_decode(&session, &plans).unwrap();
        // And the fitted views render (decoding only the coarse levels' small chunks).
        let (pngs, _) =
            portable_orthogonal_slice_pngs_for_view(&session, None, [256, 256], [1.0; 3], None)
                .unwrap();
        assert!(pngs.iter().all(|png| !png.is_empty()));
    }

    #[test]
    fn huge_shards_without_a_pyramid_are_refused_up_front_in_3d_and_2d() {
        use crate::render_budget::{is_unrenderable, UNRENDERABLE_2D, UNRENDERABLE_3D};
        let dir = tempfile::tempdir().unwrap();
        let root = huge_shard_single_level_store(dir.path());
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();

        let storage = session.layer_channels()[0].storage.clone().unwrap();
        assert_eq!(storage.levels, 1);
        assert!(!storage.pyramid);
        assert_eq!(storage.level0_chunk_zyx, [160, 640, 640]);
        assert_eq!(storage.finest_3d_level, None);

        let reason = session.three_d_unrenderable().unwrap();
        assert!(reason.starts_with(UNRENDERABLE_3D), "{reason}");
        let request = NativePortableDrawRequest {
            focus_xyz: None,
            orientation: None,
            origin_xyz: [0; 3],
            extent_xyz: [1; 3],
            width: 64,
            height: 64,
            orbit_x: 0,
            orbit_y: 0,
            zoom: 1.0,
        };
        // Every 3D entry point refuses with the same reason, before any route is tried.
        let display = scene_route_frame_for_display(&session, request)
            .err()
            .unwrap();
        assert_eq!(display, reason);
        let plan = demand_scene_plan_only(&session, request, None)
            .err()
            .unwrap();
        assert_eq!(plan, reason);

        // A fitted 2D view crosses 48 distinct shards (6.3 GB); a zoomed-in one stays under the
        // budget. Only the plans are checked: decoding even a few such shards is slow.
        let fitted =
            portable_orthogonal_slice_pngs_for_view(&session, None, [256, 256], [1.0; 3], None)
                .err()
                .unwrap();
        assert!(fitted.starts_with(UNRENDERABLE_2D), "{fitted}");
        assert!(fitted.contains("48 chunks"), "{fitted}");
        assert!(is_unrenderable(&fitted));
        let base = session
            .local_layer_render_requests(LayerRenderLimits::new(4, 4))
            .unwrap()
            .remove(0);
        let shape0 = [1422, 2387, 1030];
        let centre = [711, 1193, 515];
        let zoomed = (0..3)
            .map(|plane| {
                plan_orthogonal_view_plane(
                    &session,
                    &base,
                    shape0,
                    centre,
                    centre.map(|value| value as f64 + 0.5),
                    [64, 64],
                    16.0,
                    plane,
                )
                .unwrap()
            })
            .collect::<Vec<_>>();
        assert!(check_orthogonal_view_decode(&session, &zoomed).is_ok());
    }

    /// The browser packet's full-level planning steps coarser the same way: the camera wants
    /// level zero, level zero alone is refused, and the fitting planner settles on level one.
    /// CPU only — planning and page assembly touch no adapter.
    #[test]
    fn full_level_planning_coarsens_the_level_when_the_pages_cannot_hold_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = oversized_two_level_store(dir.path());
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let request = NativePortableDrawRequest {
            focus_xyz: None,
            orientation: None,
            origin_xyz: [0; 3],
            extent_xyz: [1; 3],
            width: 640,
            height: 480,
            orbit_x: 30,
            orbit_y: -20,
            zoom: 1.0,
        };
        let refused = full_level_scene_inputs(&session, request, &[0]).unwrap_err();
        assert!(refused.starts_with(DEMAND_EXCEEDS_PAGE_BOUND), "{refused}");
        let (_, _, rays, levels) = full_level_scene_inputs_fitting(&session, request).unwrap();
        assert_eq!(levels, vec![1]);
        assert_eq!(rays.len(), 640 * 480);
        // The first assembly cached the exact full-level plan. Repeating it must reuse those
        // pages rather than feeding resident keys back to the feedback loop as fresh misses.
        let (_, _, repeated_rays, repeated_levels) =
            full_level_scene_inputs_fitting(&session, request).unwrap();
        assert_eq!(repeated_levels, levels);
        assert_eq!(repeated_rays.len(), rays.len());
    }

    /// At a pane-sized frame the camera picks level zero, whose working set exceeds the four
    /// pages; the demand route must step to level one and render there rather than decline.
    #[test]
    #[ignore = "requires a local WGPU adapter"]
    fn demand_route_coarsens_the_level_when_the_pages_cannot_hold_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = oversized_two_level_store(dir.path());
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let request = NativePortableDrawRequest {
            focus_xyz: None,
            orientation: None,
            origin_xyz: [0; 3],
            extent_xyz: [1; 3],
            width: 640,
            height: 480,
            orbit_x: 0,
            orbit_y: 0,
            zoom: 1.0,
        };
        let size = FrameSize::new(640, 480).unwrap();
        let controls = CameraControls {
            focus_xyz: None,
            orientation: None,
            orbit_delta: [0, 0],
            zoom: 1.0,
        };
        assert_eq!(
            demand_scene_levels(&session, size, controls).unwrap(),
            vec![0],
            "the camera wants level zero"
        );
        let at_zero = demand_driven_scene_camera_draw_with_rays_at_levels(&session, request, &[0])
            .unwrap_err();
        assert!(at_zero.starts_with(DEMAND_EXCEEDS_PAGE_BOUND), "{at_zero}");
        let (attachments, rays) =
            demand_driven_scene_camera_draw_with_rays(&session, request).unwrap();
        assert_eq!(rays.len(), 640 * 480);
        let hits = attachments
            .first_opacity_distance
            .iter()
            .filter(|d| d.is_finite())
            .count();
        assert!(
            hits > 640 * 480 / 10,
            "the coarser level still renders the volume: {hits} hits"
        );
        let frame = scene_route_frame(&session, request).unwrap();
        assert_eq!(frame.renderer, RouteRenderer::Demand);
    }

    /// A store whose every voxel has a unique value: `v = 256 * (x + 8 * y + 64 * z)` for an
    /// 8×8×4 volume, one channel, white, window 0..65535, so a slice pixel's red byte is the
    /// voxel index and the mapping from pixel to voxel is read straight off the image.
    fn unique_voxel_store(dir: &std::path::Path) -> std::path::PathBuf {
        use std::sync::Arc;
        use zarrs::{
            array::{ArrayBuilder, DataType, FillValue},
            array_subset::ArraySubset,
            filesystem::FilesystemStore,
        };
        let root = dir.join("unique.zarr");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("zarr.json"),
            r#"{"zarr_format":3,"node_type":"group","attributes":{"multiscales":[{"axes":[{"name":"c","type":"channel"},{"name":"z","type":"space"},{"name":"y","type":"space"},{"name":"x","type":"space"}],"datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":[1.0,1.0,1.0,1.0]}]}]}],"omero":{"channels":[{"active":true,"color":"FFFFFF","window":{"start":0,"end":65535,"min":0,"max":65535}}]}}}"#,
        )
        .unwrap();
        let (sx, sy, sz) = (8_u64, 8_u64, 4_u64);
        let mut values = Vec::new();
        for z in 0..sz {
            for y in 0..sy {
                for x in 0..sx {
                    values.push((256 * (x + sx * y + sx * sy * z)) as u16);
                }
            }
        }
        let store = Arc::new(FilesystemStore::new(&root).unwrap());
        let array = ArrayBuilder::new(
            vec![1, sz, sy, sx],
            DataType::UInt16,
            vec![1, 2, 4, 4].try_into().unwrap(),
            FillValue::from(0_u16),
        )
        .build(store, "/0")
        .unwrap();
        array.store_metadata().unwrap();
        array
            .store_array_subset_elements::<u16>(
                &ArraySubset::new_with_shape(vec![1, sz, sy, sx]),
                &values,
            )
            .unwrap();
        root
    }

    #[test]
    fn orthogonal_tiles_and_profiles_decode_float_and_signed_pyramid_samples() {
        // Every XYZ coordinate has a distinct fractional or signed value. Test every plane,
        // border chunks and both native/coarse levels against the original numeric samples.
        for dtype in ["<f4", "<i2", "<u2"] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            std::fs::write(root.join(".zgroup"), r#"{"zarr_format":2}"#).unwrap();
            std::fs::write(root.join(".zattrs"), r#"{"multiscales":[{"axes":[{"name":"z"},{"name":"y"},{"name":"x"}],"datasets":[{"path":"0"},{"path":"1"}]}]}"#).unwrap();
            let sample = |xyz: [u64; 3]| {
                let base = (xyz[0] + 10 * xyz[1] + 100 * xyz[2]) as f32;
                if dtype == "<f4" {
                    base + 0.25
                } else if dtype == "<i2" {
                    base - 100.
                } else {
                    base
                }
            };
            for level in 0..2 {
                let shape = if level == 0 { [5, 7, 9] } else { [3, 4, 5] };
                let array = root.join(level.to_string());
                std::fs::create_dir_all(&array).unwrap();
                std::fs::write(
                    array.join(".zarray"),
                    serde_json::to_vec(&serde_json::json!({
                        "zarr_format":2,"shape":shape,"chunks":[2,3,4],"dtype":dtype,
                        "compressor":null,"fill_value":0,"order":"C","filters":null
                    }))
                    .unwrap(),
                )
                .unwrap();
                for cz in 0..(shape[0] + 1) / 2 {
                    for cy in 0..(shape[1] + 2) / 3 {
                        for cx in 0..(shape[2] + 3) / 4 {
                            let mut bytes = Vec::new();
                            for z in 0..2 {
                                for y in 0..3 {
                                    for x in 0..4 {
                                        let value = sample([cx * 4 + x, cy * 3 + y, cz * 2 + z]);
                                        match dtype {
                                            "<f4" => bytes.extend_from_slice(&value.to_le_bytes()),
                                            "<i2" => bytes
                                                .extend_from_slice(&(value as i16).to_le_bytes()),
                                            _ => bytes
                                                .extend_from_slice(&(value as u16).to_le_bytes()),
                                        }
                                    }
                                }
                            }
                            std::fs::write(array.join(format!("{cz}.{cy}.{cx}")), bytes).unwrap();
                        }
                    }
                }
            }
            let mut session = LocalSession::default();
            session.open_local_omezarr(root).unwrap();
            session.prepare_default_portable_image_layer().unwrap();
            for level in 0..2 {
                for plane in [
                    OrthogonalPlane::Xy,
                    OrthogonalPlane::Xz,
                    OrthogonalPlane::Yz,
                ] {
                    let (png, extent) = portable_plane_tile_png(
                        &session,
                        plane,
                        level,
                        0,
                        0,
                        0,
                        64,
                        &[(0, [-100., 700.])],
                    )
                    .unwrap();
                    let mut reader = png::Decoder::new(std::io::Cursor::new(png))
                        .read_info()
                        .unwrap();
                    let mut rgba = vec![0; reader.output_buffer_size()];
                    reader.next_frame(&mut rgba).unwrap();
                    for v in 0..extent[1] {
                        for u in 0..extent[0] {
                            let xyz = plane.frame().plane_to_xyz([u as u64, v as u64], 0);
                            let expected = ((sample(xyz) + 100.) / 800. * 255.).round() as i32;
                            let offset = ((v * extent[0] + u) * 4) as usize;
                            assert!((rgba[offset+3] as i32 - expected).abs() <= 1, "{dtype} level {level} {plane:?} {xyz:?}: alpha {} expected {expected}",rgba[offset+3]);
                        }
                    }
                    let end = [(extent[0] - 1) as f64, (extent[1] - 1) as f64];
                    let shape0 = [9u64, 7, 5];
                    let shape = if level == 0 { shape0 } else { [5u64, 4, 3] };
                    let (ha, va, _) = plane.frame().axis_indices();
                    let end0 = [
                        end[0] * shape0[ha] as f64 / shape[ha] as f64,
                        end[1] * shape0[va] as f64 / shape[va] as f64,
                    ];
                    let profile = portable_plane_line_profile(
                        &session,
                        plane,
                        level,
                        [0., 0.],
                        end0,
                        0.,
                        &[0],
                        64,
                    )
                    .unwrap();
                    let values = &profile.channels[0].values;
                    assert_eq!(values[0], sample([0, 0, 0]));
                    assert_eq!(
                        *values.last().unwrap(),
                        sample(
                            plane
                                .frame()
                                .plane_to_xyz([end[0] as u64, end[1] as u64], 0)
                        )
                    );
                }
            }
        }
    }
    fn surface_opacity_test_input(
        opacity: f32,
    ) -> palace_core::gpu::PortableAnnotationCompositeInput {
        use palace_core::gpu::*;
        let frame = PortableFrameAttachments::new(
            3,
            1,
            vec![20, 40, 60, 255, 40, 80, 120, 128, 0, 0, 0, 0],
            vec![2.0, 2.0, 0.5],
        )
        .unwrap();
        let primitives = (0..3)
            .map(|x| {
                ProjectedAnnotationPrimitive::point(1, [255, 0, 0], 0.1, [x as f32, 0.0, 1.0])
                    .unwrap()
                    .with_opacity(opacity)
                    .unwrap()
            })
            .collect();
        PortableAnnotationCompositeInput::new(frame, primitives).unwrap()
    }
    #[test]
    fn surface_opacity_blends_preserves_depth_and_keeps_legacy_opaque_encoding() {
        for opacity in [0.0, 0.25, 0.5, 1.0] {
            let input = surface_opacity_test_input(opacity);
            let frame = input.composite_cpu().unwrap();
            let a = input.primitives()[0].opacity();
            assert_eq!(frame.rgba[0], (255.0 * a + 20.0 * (1.0 - a)).round() as u8);
            assert_eq!(frame.rgba[1], (40.0 * (1.0 - a)).round() as u8);
            assert_eq!(frame.rgba[3], 255);
            let dst_a = 128.0 / 255.0;
            let out_a = a + dst_a * (1.0 - a);
            assert_eq!(
                frame.rgba[4],
                ((255.0 * a + 40.0 * dst_a * (1.0 - a)) / out_a).round() as u8
            );
            assert_eq!(frame.rgba[7], (out_a * 255.0).round() as u8);
            assert_eq!(
                &frame.rgba[8..12],
                &[0, 0, 0, 0],
                "occluded surface does not paint"
            );
            assert_eq!(
                frame.first_opacity_distance,
                input.frame().first_opacity_distance
            );
        }
        let opaque =
            palace_core::gpu::ProjectedAnnotationPrimitive::point(1, [1, 2, 3], 1., [0., 0., 0.])
                .unwrap();
        assert_eq!(opaque.words()[2], 0x00010203);
        assert!(opaque.with_opacity(-1.).is_none());
        assert!(opaque.with_opacity(f32::NAN).is_none());
    }
    #[test]
    #[ignore = "requires a local WGPU adapter"]
    fn surface_opacity_gpu_matches_cpu() {
        let session = LocalSession::default();
        for opacity in [0.0, 0.25, 0.5, 1.0] {
            let input = surface_opacity_test_input(opacity);
            let cpu = input.composite_cpu().unwrap();
            let gpu = palace_annotation_composite_on_adapter(&session, &input)
                .expect("WGPU annotation pass");
            assert_eq!(gpu.rgba, cpu.rgba);
            assert_eq!(gpu.first_opacity_distance, cpu.first_opacity_distance);
        }
    }
    #[test]
    fn line_profiles_permute_plane_coordinates_without_changing_voxel_identity() {
        let dir = tempfile::tempdir().unwrap();
        let root = unique_voxel_store(dir.path());
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let cases = [
            (
                OrthogonalPlane::Xy,
                [0.0, 0.0],
                [7.0, 7.0],
                2.0,
                [0.0, 0.0, 2.0],
                [7.0, 7.0, 2.0],
            ),
            (
                OrthogonalPlane::Xz,
                [0.0, 0.0],
                [7.0, 3.0],
                5.0,
                [0.0, 5.0, 0.0],
                [7.0, 5.0, 3.0],
            ),
            (
                OrthogonalPlane::Yz,
                [0.0, 0.0],
                [7.0, 3.0],
                3.0,
                [3.0, 0.0, 0.0],
                [3.0, 7.0, 3.0],
            ),
        ];
        for (plane, from, to, cut, first, last) in cases {
            let profile =
                portable_plane_line_profile(&session, plane, 0, from, to, cut, &[0], 64).unwrap();
            assert_eq!(profile.plane, plane);
            assert_eq!(profile.samples.first().unwrap().xyz.map(f64::from), first);
            assert_eq!(profile.samples.last().unwrap().xyz.map(f64::from), last);
            let voxel_value = |xyz: [f64; 3]| 256.0 * (xyz[0] + 8.0 * xyz[1] + 64.0 * xyz[2]);
            assert_eq!(profile.channels[0].values[0] as f64, voxel_value(first));
            assert_eq!(
                *profile.channels[0].values.last().unwrap() as f64,
                voxel_value(last)
            );
        }
    }

    /// Pixel → voxel of the portable orthogonal slices, measured, not assumed.
    #[test]
    fn portable_orthogonal_slice_pixels_map_to_voxels_as_documented() {
        let dir = tempfile::tempdir().unwrap();
        let root = unique_voxel_store(dir.path());
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let slices = portable_orthogonal_slices(&session, Some([2, 5, 3])).unwrap();
        assert_eq!(slices.voxel_shape_xyz, [8, 8, 4]);
        // The slice is straight-alpha: RGB is the channel colour (white) and alpha the
        // windowed value, `round(256·index · 255 / 65535)`, so the alpha byte decodes to the
        // voxel index `x + 8y + 64z` after undoing that scale.
        let voxel_of = |rgba: &[u8], width: u32, col: u32, row: u32| -> (u32, u32, u32) {
            let at = ((row * width + col) * 4) as usize;
            assert_eq!(&rgba[at..at + 3], &[255, 255, 255], "white channel colour");
            let index = (rgba[at + 3] as f64 * 65535.0 / 255.0 / 256.0).round() as u32;
            (index % 8, (index / 8) % 8, index / 64)
        };
        let [(xy_w, xy_h, ref xy), (xz_w, xz_h, ref xz), (yz_w, yz_h, ref yz)] = slices.planes;
        // The documented contract: XY is x across and y down at the crosshair z; XZ is x across
        // and z down at the crosshair y; YZ is y across and z down at the crosshair x.
        assert_eq!((xy_w, xy_h, xz_w, xz_h, yz_w, yz_h), (8, 8, 8, 4, 8, 4));
        for row in 0..8 {
            for col in 0..8 {
                assert_eq!(
                    voxel_of(xy, xy_w, col, row),
                    (col, row, 3),
                    "XY pixel ({col},{row})"
                );
            }
        }
        for row in 0..4 {
            for col in 0..8 {
                assert_eq!(
                    voxel_of(xz, xz_w, col, row),
                    (col, 5, row),
                    "XZ pixel ({col},{row})"
                );
                assert_eq!(
                    voxel_of(yz, yz_w, col, row),
                    (2, col, row),
                    "YZ pixel ({col},{row})"
                );
            }
        }
    }

    /// The three orthogonal slices agree with one another voxel for voxel: the XY slice's row
    /// at the crosshair y and the XZ slice's row at the crosshair z both sample the voxels
    /// (x, y_c, z_c), so they must be the same pixels; likewise XZ/YZ along z at x_c. The
    /// planes have the level's dimensions and the crosshair is clamped into the volume.
    #[test]
    fn portable_orthogonal_slices_agree_across_planes_and_report_their_level() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/two-channel-gradient.ome.zarr");
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let slices = portable_orthogonal_slices(&session, Some([5, 7, 3])).unwrap();
        let shape = slices.voxel_shape_xyz;
        assert_eq!(
            slices.level, 0,
            "the fixture's level zero fits the page budget"
        );
        assert_eq!(slices.crosshair_xyz, [5, 7, 3]);
        let [(xy_w, xy_h, ref xy), (xz_w, xz_h, ref xz), (yz_w, yz_h, ref yz)] = slices.planes;
        assert_eq!((xy_w, xy_h), (shape[0], shape[1]));
        assert_eq!((xz_w, xz_h), (shape[0], shape[2]));
        assert_eq!((yz_w, yz_h), (shape[1], shape[2]));
        let pixel = |rgba: &[u8], width: u32, x: u32, y: u32| {
            let at = ((y * width + x) * 4) as usize;
            rgba[at..at + 4].to_vec()
        };
        let mut distinct = std::collections::HashSet::new();
        for x in 0..shape[0] {
            // (x, 7, 3): XY slice at z=3 row 7; XZ slice at y=7 row 3.
            assert_eq!(
                pixel(xy, xy_w, x, 7),
                pixel(xz, xz_w, x, 3),
                "x={x}: XY and XZ disagree"
            );
            distinct.insert(pixel(xy, xy_w, x, 7));
        }
        for z in 0..shape[2] {
            // (5, 7, z): XZ slice at y=7 column 5; YZ slice at x=5 column 7.
            assert_eq!(
                pixel(xz, xz_w, 5, z),
                pixel(yz, yz_w, 7, z),
                "z={z}: XZ and YZ disagree"
            );
        }
        assert!(distinct.len() > 1, "a gradient row is not one colour");
        // A crosshair beyond the volume is clamped, not refused; omitted, it is the centre.
        let clamped = portable_orthogonal_slices(&session, Some([u32::MAX; 3])).unwrap();
        assert_eq!(
            clamped.crosshair_xyz,
            [shape[0] - 1, shape[1] - 1, shape[2] - 1]
        );
        let centred = portable_orthogonal_slices(&session, None).unwrap();
        assert_eq!(
            centred.crosshair_xyz,
            [shape[0] / 2, shape[1] / 2, shape[2] / 2]
        );
        let (pngs, _) = portable_orthogonal_slice_pngs(&session, Some([5, 7, 3])).unwrap();
        for png in &pngs {
            assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        }
        assert_eq!(
            u32::from_be_bytes(pngs[0][16..20].try_into().unwrap()),
            shape[0],
            "XY PNG width"
        );
        assert_eq!(
            u32::from_be_bytes(pngs[1][20..24].try_into().unwrap()),
            shape[2],
            "XZ PNG height"
        );
    }
    #[test]
    fn desktop_frame_budget_bounds_colour_and_optional_depth_payloads() {
        assert_eq!(desktop_frame_size(4096, 4096, 1).unwrap().width, 4096);
        assert!(desktop_frame_size(4097, 4096, 1).is_err());
        assert!(desktop_frame_size(4096, 4096, 3).is_err());
        assert!(desktop_frame_size(0, 1, 1).is_err());
        assert!(desktop_frame_size(u32::MAX, u32::MAX, u64::MAX).is_err());
    }

    #[test]
    fn png_frame_payload_is_a_self_contained_canvas_source() {
        let payload = FramePayload::png(2, 1, vec![137, 80, 78, 71]);

        assert_eq!(payload.mime_type, "image/png");
        assert_eq!((payload.width, payload.height), (2, 1));
        assert_eq!(payload.target.extent, PhysicalExtent::new(2, 1).unwrap());
        assert_eq!(payload.target.color_encoding, ColorEncoding::Srgb);
        assert_eq!(payload.target.depth, DepthAttachment::None);
        assert_eq!(payload.progress, FrameProgress::Final);
        assert_eq!(payload.data_url, "data:image/png;base64,iVBORw==");
        assert_eq!(
            serde_json::to_value(&payload).unwrap(),
            serde_json::json!({
                "mimeType": "image/png",
                "width": 2,
                "height": 1,
                "target": {
                    "extent": { "width": 2, "height": 1 },
                    "colorFormat": "rgba8Unorm",
                    "colorEncoding": "srgb",
                    "depth": "none",
                },
                "progress": "final",
                "dataUrl": "data:image/png;base64,iVBORw==",
            })
        );
    }

    #[test]
    fn paired_palace_attachment_is_serialized_as_depth_aware() {
        let color = palace_png::RgbaFrame::new(2, 1, vec![1, 2, 3, 255, 4, 5, 6, 255]).unwrap();
        let depth = palace_png::RayDistanceFrame::new(2, 1, vec![0.25, f32::INFINITY]).unwrap();
        let payload = FramePayload::palace_attachments(
            palace_png::FrameAttachments::new(color, Some(depth)).unwrap(),
        )
        .unwrap();

        assert_eq!(payload.target.depth, DepthAttachment::RayDistanceF32);
        assert!(payload.ray_distance_pfm_base64.is_some());
        let json = serde_json::to_value(payload).unwrap();
        assert_eq!(json["target"]["depth"], "rayDistanceF32");
        assert!(json["rayDistancePfmBase64"].as_str().is_some());
    }

    #[test]
    fn portable_frame_payload_preserves_its_paired_depth_sidecar() {
        let payload = FramePayload::portable_frame_attachments(
            palace_core::gpu::PortableFrameAttachments::new(
                2,
                1,
                vec![1, 2, 3, 255, 4, 5, 6, 255],
                vec![0.25, f32::INFINITY],
            )
            .unwrap(),
        )
        .unwrap();

        assert_eq!(payload.target.depth, DepthAttachment::RayDistanceF32);
        assert_eq!(
            STANDARD
                .decode(payload.ray_distance_pfm_base64.unwrap())
                .unwrap(),
            b"Pf\n2 1\n-1.0\n\0\0\x80>\0\0\x80\x7f"
        );
    }

    #[test]
    fn cached_annotation_calibration_matches_ngff_projection() {
        let dir = tempfile::tempdir().unwrap();
        let root =
            chunked_two_level_store(dir.path(), [(32, 32, 16), (16, 16, 8)], [1, 16, 16, 16]);
        let file = root.join("zarr.json");
        let mut metadata: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        metadata["attributes"]["multiscales"][0]["datasets"][0]["coordinateTransformations"] = serde_json::json!([
            {"type":"scale","scale":[1.,0.7,1.3,2.1]},
            {"type":"translation","translation":[0.,-5.,7.,-11.]}
        ]);
        std::fs::write(&file, serde_json::to_vec(&metadata).unwrap()).unwrap();
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let controls = CameraControls::default();
        let (basis, spacing) = fitted_session_basis(&session, controls).unwrap();
        let fast = FittedAnnotationProjector {
            calibration: session.portable_level_transform(0).unwrap(),
            shape: session.summary().voxel_shape_xyz.unwrap(),
            basis,
            spacing_zyx: [spacing[2], spacing[1], spacing[0]],
            size: FrameSize::new(320, 240).unwrap(),
        };
        for i in 0..257 {
            let voxel = [
                1. + (i * 17 % 29) as f64,
                1. + (i * 13 % 29) as f64,
                1. + (i * 7 % 13) as f64,
            ];
            let world = fast.calibration.voxel_to_world(voxel);
            let old = session.physical_point_voxel_xyz_f64(world).unwrap();
            let expected = palace_frame::project_point_with_basis(
                basis,
                fast.size,
                [
                    old[2] as f32 * spacing[2],
                    old[1] as f32 * spacing[1],
                    old[0] as f32 * spacing[0],
                ],
            );
            let actual = fast.projection(world);
            assert_eq!(actual.is_some(), expected.is_some());
            if let (Some(a), Some(b)) = (actual, expected) {
                assert!((a.pixel[0] - b.pixel[0]).abs() < 0.0001);
                assert!((a.pixel[1] - b.pixel[1]).abs() < 0.0001);
                assert!((a.ray_distance - b.ray_distance).abs() < 0.0001);
            }
        }
        let outside = fast.calibration.voxel_to_world([-1., 5., 5.]);
        assert!(fast.projection(outside).is_none());
        assert!(session.physical_point_voxel_xyz_f64(outside).is_err());
    }

    #[test]
    fn native_annotation_pick_respects_the_renderer_depth_bound() {
        let visible = Annotation::new(
            newvolim_scene::AnnotationId(4),
            "visible",
            newvolim_scene::AnnotationGeometry::Point([1.0, 0.0, 0.0]),
            [255, 216, 72],
        )
        .unwrap();
        let occluded = Annotation::new(
            newvolim_scene::AnnotationId(2),
            "occluded",
            newvolim_scene::AnnotationGeometry::Point([3.0, 0.0, 0.0]),
            [255, 216, 72],
        )
        .unwrap();
        let ray = newvolim_render::PickRay::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0]).unwrap();
        assert_eq!(
            depth_aware_annotation_pick(&[visible.clone(), occluded], ray, 1.0).unwrap(),
            Some(AnnotationPickPayload {
                annotation_id: 4,
                distance: 1.0,
            })
        );
        assert_eq!(
            depth_aware_annotation_pick(&[visible], ray, 0.9).unwrap(),
            None
        );
    }

    #[test]
    fn portable_fallback_composites_world_graphs_without_changing_depth() {
        let dir = tempfile::tempdir().unwrap();
        let root =
            chunked_two_level_store(dir.path(), [(32, 32, 16), (16, 16, 8)], [1, 16, 16, 16]);
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let mut graph: newvolim_protocol::TraceGraphData = serde_json::from_value(serde_json::json!({
            "graphId":"fallback", "coordinateSystem":{"id":"test","datasetId":"test","sourceRevision":"r","axes":["x","y","z"],"units":[null,null,null],"space":"levelZeroVoxelCenter"},
            "showThroughVolume":true,
            "nodes":[{"id":"a","position":[8.,16.,8.]},{"id":"b","position":[24.,16.,8.]}],
            "edges":[{"id":"ab","source":"a","target":"b"}]
        })).unwrap();
        let item = |g| newvolim_scene::qupath::Annotation {
            semantic: Some(newvolim_protocol::AnnotationSemantic::Graph(g)),
            ..Default::default()
        };
        session
            .set_qupath_annotations(&[item(graph.clone())])
            .unwrap();
        assert!(session.world_graph_annotations().is_some());
        let request = NativePortableDrawRequest {
            focus_xyz: None,
            orientation: None,
            origin_xyz: [0; 3],
            extent_xyz: [1; 3],
            width: 64,
            height: 48,
            orbit_x: 0,
            orbit_y: 0,
            zoom: 1.,
        };
        let size = FrameSize::new(64, 48).unwrap();
        let controls = CameraControls {
            focus_xyz: None,
            orientation: None,
            orbit_delta: [0, 0],
            zoom: 1.,
        }
        .validate()
        .unwrap();
        // The optimized native path still omits graphs from its projected copy.
        assert!(
            palace_annotation_primitives(&session, &root, size, controls)
                .unwrap()
                .is_empty()
        );
        let frame = palace_core::gpu::PortableFrameAttachments::new(
            64,
            48,
            [0, 0, 0, 255].repeat(64 * 48),
            vec![0.001; 64 * 48],
        )
        .unwrap();
        let output = composite_palace_scene_annotations(&session, request, frame.clone()).unwrap();
        assert_ne!(
            output.rgba, frame.rgba,
            "portable fallback must draw its graph"
        );
        assert_eq!(output.first_opacity_distance, frame.first_opacity_distance);
        graph.show_through_volume = false;
        session.set_qupath_annotations(&[item(graph)]).unwrap();
        let hidden = composite_palace_scene_annotations(&session, request, frame.clone()).unwrap();
        assert_eq!(
            hidden.rgba, frame.rgba,
            "embedded graph respects opaque foreground depth"
        );
        assert_eq!(hidden.first_opacity_distance, frame.first_opacity_distance);
    }

    #[test]
    #[ignore = "requires a local WGPU adapter"]
    fn fused_detection_overlays_precede_complete_graphs_with_one_final_frame() {
        use newvolim_residency::points::{
            overlay_marker_set_with_volume_depth, MarkerPoint, MarkerSet, MaskVolume,
        };
        let dir = tempfile::tempdir().unwrap();
        let root =
            chunked_two_level_store(dir.path(), [(32, 32, 16), (16, 16, 8)], [1, 16, 16, 16]);
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let points: Vec<_> = (0..=5000)
            .map(|i| {
                let t = i as f64 / 5000.;
                [8. + 16. * t, 16. + 3. * (t * 10.).sin(), 8.]
            })
            .collect();
        let graph:newvolim_protocol::TraceGraphData=serde_json::from_value(serde_json::json!({"graphId":"overlay-order","coordinateSystem":{"id":"test","datasetId":"test","sourceRevision":"r","axes":["x","y","z"],"units":[null,null,null],"space":"levelZeroVoxelCenter"},"showThroughVolume":true,"nodes":[{"id":"a","position":points[0]},{"id":"b","position":points[5000]}],"edges":[{"id":"ab","source":"a","target":"b","points":points}]})).unwrap();
        session
            .set_qupath_annotations(&[newvolim_scene::qupath::Annotation {
                semantic: Some(newvolim_protocol::AnnotationSemantic::Graph(graph)),
                ..Default::default()
            }])
            .unwrap();
        let request = NativePortableDrawRequest {
            focus_xyz: None,
            orientation: None,
            origin_xyz: [0; 3],
            extent_xyz: [1; 3],
            width: 64,
            height: 48,
            orbit_x: 0,
            orbit_y: 0,
            zoom: 1.,
        };
        let markers = MarkerSet {
            points: vec![MarkerPoint {
                position_zyx: [8., 16., 16.],
                radius_world: 3.,
                radius_pixels: 4.,
                rgba: [20, 50, 230, 255],
            }],
            masks: vec![MaskVolume {
                cache_id: 30,
                placement: newvolim_protocol::RigidPlacement::IDENTITY,
                dimensions_xyz: [32, 32, 16],
                occupied_min_xyz: [0; 3],
                occupied_max_xyz: [32, 32, 16],
                voxel_size_xyz: [1.; 3],
                occupancy: vec![255; 2048].into(),
                palette_indices: Vec::new().into(),
                palette: Vec::new().into(),
                rgba: [90, 220, 40, 140],
                shaded: true,
                surface_only: false,
                exclude_volume_boundary: false,
            }],
            ..Default::default()
        };
        let controls = overlay_camera_controls(request).unwrap();
        let camera = session_marker_camera(&session, controls).unwrap();
        let primitives = palace_annotation_primitives_for_route(
            &session,
            &root,
            FrameSize::new(64, 48).unwrap(),
            controls,
            false,
        )
        .unwrap();
        assert!(primitives.len() > 4096);
        let deferred = session.with_deferred_portable_annotations();
        let (base, _) =
            demand_driven_scene_camera_draw_with_rays_at_levels(&deferred, request, &[0]).unwrap();
        for hidden in [false, true] {
            let base = if hidden {
                empty_scene_frame(request).unwrap()
            } else {
                base.clone()
            };
            let mut expected = base.clone();
            overlay_marker_set_with_volume_depth(
                &mut expected.rgba,
                &expected.first_opacity_distance,
                64,
                48,
                &camera,
                &markers,
            )
            .unwrap();
            let expected =
                palace_core::gpu::PortableAnnotationCompositeInput::composite_sparse_cpu(
                    expected,
                    primitives.clone(),
                    32_000_000,
                )
                .unwrap();
            let actual = if hidden {
                composite_scene_overlays(&session, request, base.clone(), &markers, true, false)
                    .unwrap()
            } else {
                let (frame, route) =
                    scene_route_frame_for_display_with_markers(&session, request, &markers)
                        .unwrap();
                assert!(frame.scene_overlay_revision.is_some());
                assert!(frame.annotation_revision.is_some());
                composite_scene_overlays(
                    &session,
                    request,
                    frame,
                    &markers,
                    true,
                    matches!(route, RouteRenderer::Demand),
                )
                .unwrap()
            };
            assert!(actual.scene_overlay_revision.is_some());
            assert!(actual.annotation_revision.is_some());
            assert_eq!(actual.first_opacity_distance, base.first_opacity_distance);
            let mismatch = actual
                .rgba
                .iter()
                .zip(&expected.rgba)
                .enumerate()
                .find(|(_, (a, b))| a.abs_diff(**b) > 1);
            assert!(mismatch.is_none(), "hidden={hidden}, mismatch={mismatch:?}");
            let repeat =
                composite_scene_overlays(&session, request, actual.clone(), &markers, true, false)
                    .unwrap();
            assert_eq!(
                actual, repeat,
                "the GPU receipts must prevent duplicate overlays"
            );
        }
    }

    #[test]
    #[ignore = "requires a local WGPU adapter"]
    fn fused_annotation_outside_reference_image_remains_pickable() {
        let dir = tempfile::tempdir().unwrap();
        let root =
            chunked_two_level_store(dir.path(), [(32, 32, 16), (16, 16, 8)], [1, 16, 16, 16]);
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let request = NativePortableDrawRequest {
            focus_xyz: None,
            orientation: None,
            origin_xyz: [0; 3],
            extent_xyz: [1; 3],
            width: 64,
            height: 48,
            orbit_x: 0,
            orbit_y: 0,
            zoom: 1.,
        };
        let controls = CameraControls::default();
        let (basis, spacing) = fitted_session_basis(&session, controls).unwrap();
        let size = FrameSize::new(64, 48).unwrap();
        let voxel = [-2., 16., 8.];
        let physical = session
            .portable_level_transform(0)
            .unwrap()
            .voxel_to_world(voxel);
        let projection = palace_frame::project_point_with_basis(
            basis,
            size,
            [
                voxel[2] as f32 * spacing[2],
                voxel[1] as f32 * spacing[1],
                voxel[0] as f32 * spacing[0],
            ],
        )
        .unwrap();
        let x = projection.pixel[0].round() as usize;
        let y = projection.pixel[1].round() as usize;
        assert!(x < 64 && y < 48);
        let index = y * 64 + x;
        let initial = scene_route_frame(&session, request).unwrap();
        let ray = initial.rays[index];
        let distance = (0..3)
            .map(|k| (physical[k] - ray.origin[k]) * ray.direction[k])
            .sum();
        let id = place_on_ray(
            &mut session,
            "outside-reference",
            ray.origin,
            ray.direction,
            distance,
        );
        let point = std::array::from_fn(|k| ray.origin[k] + ray.direction[k] * distance);
        assert!(
            session.physical_point_voxel_xyz_f64(point).is_err(),
            "the case must be outside image sampling bounds"
        );
        let frame = scene_route_frame(&session, request).unwrap();
        assert!(frame.attachments.annotation_revision.is_some());
        assert_eq!(
            &frame.attachments.rgba[index * 4..index * 4 + 4],
            &[255, 216, 72, 255]
        );
        assert_eq!(
            pick_in_route_frame(&frame, index, session.annotations())
                .unwrap()
                .unwrap()
                .annotation_id,
            id
        );
    }

    #[test]
    #[ignore = "requires a local WGPU adapter"]
    fn fused_world_graph_route_matches_deferred_composite_and_keeps_depth() {
        let dir = tempfile::tempdir().unwrap();
        let root =
            chunked_two_level_store(dir.path(), [(32, 32, 16), (16, 16, 8)], [1, 16, 16, 16]);
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        session
            .add_point_annotation("visible point", [16, 16, 8])
            .unwrap();
        let request = NativePortableDrawRequest {
            focus_xyz: None,
            orientation: None,
            origin_xyz: [0; 3],
            extent_xyz: [1; 3],
            width: 64,
            height: 48,
            orbit_x: 0,
            orbit_y: 0,
            zoom: 1.,
        };
        let (fused, _) =
            demand_driven_scene_camera_draw_with_rays_at_levels(&session, request, &[0]).unwrap();
        let revision = session.portable_world_annotations().unwrap().cache_id();
        assert_eq!(fused.annotation_revision, Some(revision));
        let deferred = session.with_deferred_portable_annotations();
        let (base, _) =
            demand_driven_scene_camera_draw_with_rays_at_levels(&deferred, request, &[0]).unwrap();
        assert_eq!(base.annotation_revision, None);
        let expected =
            composite_palace_scene_annotations(&deferred, request, base.clone()).unwrap();
        assert_eq!(fused.rgba, expected.rgba);
        assert_eq!(fused.first_opacity_distance, base.first_opacity_distance);
        let repeated =
            composite_palace_scene_annotations(&session, request, fused.clone()).unwrap();
        assert_eq!(fused, repeated, "fused annotations must not be drawn twice");
    }

    #[test]
    fn hidden_image_large_graph_updates_with_camera_without_changing_depth() {
        let dir = tempfile::tempdir().unwrap();
        let root =
            chunked_two_level_store(dir.path(), [(32, 32, 16), (16, 16, 8)], [1, 16, 16, 16]);
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let layer = newvolim_scene::LayerId(session.layer_channels()[0].layer_id);
        session.set_layer_visible(layer, false).unwrap();
        let points: Vec<_> = (0..=5000)
            .map(|i| {
                let t = f64::from(i) / 5000.;
                [8. + 16. * t, 12. + 6. * (t * 10.).sin(), 5. + 5. * t]
            })
            .collect();
        let graph: newvolim_protocol::TraceGraphData = serde_json::from_value(serde_json::json!({
            "graphId":"large-hidden", "coordinateSystem":{"id":"test","datasetId":"test","sourceRevision":"r","axes":["x","y","z"],"units":[null,null,null],"space":"levelZeroVoxelCenter"},
            "nodes":[{"id":"a","position":points[0]},{"id":"b","position":points[5000]}],
            "edges":[{"id":"ab","source":"a","target":"b","points":points}]
        })).unwrap();
        session
            .set_qupath_annotations(&[newvolim_scene::qupath::Annotation {
                semantic: Some(newvolim_protocol::AnnotationSemantic::Graph(graph)),
                ..Default::default()
            }])
            .unwrap();
        let mut request = NativePortableDrawRequest {
            focus_xyz: None,
            orientation: None,
            origin_xyz: [0; 3],
            extent_xyz: [1; 3],
            width: 64,
            height: 48,
            orbit_x: 0,
            orbit_y: 0,
            zoom: 1.,
        };
        let primitives = palace_annotation_primitives_for_route(
            &session,
            &root,
            FrameSize::new(64, 48).unwrap(),
            CameraControls::default(),
            false,
        )
        .unwrap();
        assert!(
            primitives.len() > palace_core::gpu::PortableAnnotationCompositeInput::MAX_PRIMITIVES
        );
        let background = empty_scene_frame(request).unwrap();
        let first =
            composite_palace_scene_annotations(&session, request, background.clone()).unwrap();
        assert_ne!(first.rgba, background.rgba);
        assert_eq!(
            first.first_opacity_distance,
            background.first_opacity_distance
        );
        request.orbit_x = 90;
        let second =
            composite_palace_scene_annotations(&session, request, background.clone()).unwrap();
        assert_ne!(
            first.rgba, second.rgba,
            "graph-only frames must respond to orbit changes"
        );
        assert_eq!(
            second.first_opacity_distance,
            background.first_opacity_distance
        );
    }

    #[test]
    fn fixture_annotations_project_to_the_portable_gpu_record_stream() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.add_point_annotation("centre", [16, 16, 4]).unwrap();
        let words = project_session_annotation_words(
            &session,
            &root,
            FrameSize::new(64, 48).unwrap(),
            CameraControls::default(),
        )
        .unwrap();
        assert_eq!(
            words.len(),
            newvolim_render::PortableAnnotationPrimitive::WORDS
        );
        assert_eq!(&words[..2], &[1, 1]);
        assert_eq!(words[2], 0x00ff_d848);
        assert!(f32::from_bits(words[6]).is_finite());
    }

    #[test]
    fn a_close_camera_keeps_the_frame_when_an_annotation_is_behind_its_eye() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        let size = FrameSize::new(64, 48).unwrap();
        let controls = CameraControls {
            zoom: 4.0,
            ..CameraControls::default()
        };
        let projector = DesktopAnnotationProjector {
            session: &session,
            root: &root,
            size,
            controls,
        };
        let near = [16.64, 16.64, 1000.0];
        let far = session.voxel_point_physical_f64([64.0, 64.0, 0.5]).unwrap();
        assert!(
            projector.projection(near).is_none(),
            "the point is behind the camera"
        );
        assert!(projector.projection(far).is_some());
        session
            .add_point_annotation_physical("behind", near)
            .unwrap();
        session.add_point_annotation_physical("front", far).unwrap();
        let records = project_session_annotation_words(&session, &root, size, controls).unwrap();
        assert_eq!(
            records.len(),
            newvolim_render::PortableAnnotationPrimitive::WORDS
        );
    }

    #[test]
    fn fitted_annotation_projection_matches_palace_file_projection() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.add_point_annotation("point", [16, 21, 4]).unwrap();
        let size = FrameSize::new(160, 120).unwrap();
        let extent = PhysicalExtent::new(size.width, size.height).unwrap();
        let shape = session.summary().voxel_shape_xyz.unwrap();
        let centre_voxel = shape.map(|extent| extent as f64 * 0.5);
        let centre = session.voxel_point_physical_f64(centre_voxel).unwrap();
        let projected_centre = DesktopAnnotationProjector {
            session: &session,
            root: &root,
            size,
            controls: CameraControls::default(),
        }
        .projection(centre)
        .unwrap();
        assert!((projected_centre.pixel[0] - 79.5).abs() < 1e-4);
        assert!((projected_centre.pixel[1] - 59.5).abs() < 1e-4);
        for controls in [
            CameraControls::default(),
            CameraControls {
                orbit_delta: [80, -30],
                zoom: 0.7,
                ..CameraControls::default()
            },
            CameraControls {
                focus_xyz: Some([0.2, 0.4, 0.6]),
                zoom: 2.0,
                ..CameraControls::default()
            },
        ] {
            let direct = project_annotation_overlays(
                &[annotation_overlay(
                    &session.annotations()[0],
                    ANNOTATION_PICK_STYLE,
                )],
                extent,
                &DesktopAnnotationProjector {
                    session: &session,
                    root: &root,
                    size,
                    controls,
                },
            )
            .unwrap();
            let fitted =
                project_session_annotation_records(&session, &root, size, controls).unwrap();
            assert_eq!(direct.len(), fitted.len());
            for (a, b) in direct.iter().zip(&fitted) {
                for (a, b) in a.vertices.iter().zip(&b.vertices) {
                    assert!((a.pixel[0] - b.pixel[0]).abs() < 1e-4);
                    assert!((a.pixel[1] - b.pixel[1]).abs() < 1e-4);
                    assert!((a.ray_distance - b.ray_distance).abs() < 1e-4);
                }
            }
        }
    }

    /// The direct portable volume's rays are the fitted Palace ray reordered ZYX → XYZ **and**
    /// taken from physical units into level-zero voxel units. The fixture's anisotropic
    /// `0.29 × 0.26 × 0.26` spacing makes the two conversions distinguishable: an identity
    /// mapping, or a scale applied on the wrong axis, changes the origin by a factor of four.
    #[test]
    fn fitted_palace_camera_rays_are_reordered_and_rescaled_for_the_portable_xyz_volume() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let size = FrameSize::new(3, 2).unwrap();
        let controls = CameraControls {
            focus_xyz: None,
            orientation: None,
            orbit_delta: [37, -19],
            zoom: 1.2,
        };
        let spacing = [0.26_f32, 0.26, 0.29];
        let palace = camera_ray_for_local_zarr(&root, size, controls, [0, 0]).unwrap();
        let rays = portable_camera_rays_xyz(&root, size, controls, [0, 0, 0], spacing).unwrap();
        assert_eq!(rays.len(), 6);
        assert_eq!(
            rays[0].origin_xyz,
            [
                palace.origin[2] / 0.26,
                palace.origin[1] / 0.26,
                palace.origin[0] / 0.29
            ]
        );
        let translated =
            portable_camera_rays_xyz(&root, size, controls, [5, 7, 2], spacing).unwrap();
        assert_eq!(
            translated[0].origin_xyz,
            [
                palace.origin[2] / 0.26 - 5.0,
                palace.origin[1] / 0.26 - 7.0,
                palace.origin[0] / 0.29 - 2.0,
            ]
        );
        assert_eq!(translated[0].direction_xyz, rays[0].direction_xyz);
        let raw = [
            palace.direction[2] / 0.26,
            palace.direction[1] / 0.26,
            palace.direction[0] / 0.29,
        ];
        let length = raw.iter().map(|value| value * value).sum::<f32>().sqrt();
        for axis in 0..3 {
            assert!((rays[0].direction_xyz[axis] - raw[axis] / length).abs() < 1e-6);
        }
        assert!(
            portable_camera_rays_xyz(&root, size, controls, [0, 0, 0], [0.0, 1.0, 1.0]).is_err()
        );
    }

    /// The demand route's world ray is the physical Palace ray plus the layer translation —
    /// nothing else. Applying the layer scale to an already-physical origin was the defect that
    /// put the camera inside the fixture's box; a translation-only mapping under an anisotropic
    /// scale distinguishes the two.
    #[test]
    fn demand_world_ray_adds_only_the_layer_translation_to_the_physical_palace_ray() {
        let transform =
            newvolim_scene::LayerTransform::new([0.5, 0.25, 2.0], [10.0, 20.0, 30.0]).unwrap();
        let ray = palace_frame::CameraRay {
            origin: [1.0, 2.0, 3.0],
            direction: [0.0, 0.6, 0.8],
        };
        let world = demand_world_ray_from_camera(ray, transform).unwrap();
        assert_eq!(world.origin(), [13.0, 22.0, 31.0]);
        assert_eq!(world.direction(), [0.8, 0.6, 0.0]);
        assert_eq!((world.near(), world.far()), (0.0, f32::MAX));
    }

    #[test]
    fn fitted_native_camera_and_page_submission_adapt_to_palace_dvr() {
        let submission = newvolim_render::PortablePageSubmission::from_uploads([
            newvolim_render::PortablePageUpload {
                page: 0,
                words: vec![0, 1],
            },
        ])
        .unwrap();
        let frame = newvolim_render::NativePortableFrameInput::new(
            vec![newvolim_render::NativeLayerDescriptor {
                layer_id: newvolim_scene::LayerId(1),
                page_offset: 0,
                page_count: 1,
                transform: newvolim_scene::LayerTransform::IDENTITY,
            }],
            submission,
        )
        .unwrap();
        let volume = newvolim_render::NativePortableVolumeInput::new(
            frame,
            [2, 1, 1],
            newvolim_render::PortableScalarType::Uint16,
            newvolim_render::PortableChannelTransfer {
                color_srgb: [255, 0, 0],
                window_start: 0.0,
                window_end: 1.0,
                opacity: 1.0,
                inverted: false,
            },
        )
        .unwrap();
        let draw = newvolim_render::NativePortableDrawInput::new(
            volume,
            [1, 1],
            newvolim_render::PortableCameraControls::new([0, 0], 1.0).unwrap(),
            vec![],
        )
        .unwrap();
        let camera = newvolim_render::NativePortableCameraDrawInput::new(
            draw,
            vec![newvolim_render::PortableCameraRay {
                origin_xyz: [-1.0, 0.5, 0.5],
                direction_xyz: [1.0, 0.0, 0.0],
            }],
        )
        .unwrap();
        assert_eq!(
            palace_slice_words_from_admitted_volume(&camera.draw.volume, 2, 0).unwrap(),
            vec![0, 1]
        );
        let (level, rays) = palace_dvr_packet_from_native_camera(&camera).unwrap();
        let input = level.raymarch_input(1, 1, rays, 1.0).unwrap();
        let transfer = palace_transfer_from_native_camera(&camera).unwrap();
        assert_eq!(transfer.classify(0.0), [255, 0, 0, 0]);
        assert_eq!(transfer.classify(1.0), [255, 0, 0, 255]);
        // Voxel-centred box over the two voxels: x from -0.5 to 1.5. From x = -1 the ray enters
        // at 0.5 and samples every unit from there: x = -0.5 reads the transparent voxel 0, and
        // x = 0.5 — half a voxel before voxel 1's position at x = 1 — reads the opaque one.
        assert_eq!(
            input
                .render_cpu(&transfer, 1.0 / 256.0)
                .unwrap()
                .first_opacity_distance,
            [1.5]
        );
        let resident_chunk_camera =
            newvolim_render::NativePortableCameraDrawInput::new_with_voxel_origin(
                camera.draw.clone(),
                [7, 0, 0],
                camera.rays.clone(),
            )
            .unwrap();
        let (_, rays) = palace_dvr_packet_from_native_camera(&resident_chunk_camera).unwrap();
        assert_eq!(rays[0].point_at(0.0), Some([6.0, 0.5, 0.5]));
        let (level, rays) = palace_dvr_packet_from_native_camera(&resident_chunk_camera).unwrap();
        let input = level.raymarch_input(1, 1, rays, 1.0).unwrap();
        assert_eq!(
            input
                .render_cpu(&transfer, 1.0 / 256.0)
                .unwrap()
                .first_opacity_distance,
            [1.5]
        );
        let mut transformed = camera.clone();
        transformed.draw.volume.frame.descriptors[0].transform =
            newvolim_scene::LayerTransform::new([2.0, 1.0, 1.0], [0.0; 3]).unwrap();
        let (level, rays) = palace_dvr_packet_from_native_camera(&transformed).unwrap();
        let input = level.raymarch_input(1, 1, rays, 1.0).unwrap();
        // Scale 2 on x: voxels at x = 0 and 2, box from -1 to 3, entered from x = -2 after one
        // unit; unit samples at x = -1 and 0 read voxel 0, x = 1 reads the opaque voxel 1.
        assert_eq!(
            input
                .render_cpu(&transfer, 1.0 / 256.0)
                .unwrap()
                .first_opacity_distance,
            [3.0]
        );
    }

    #[test]
    fn palace_slice_adapter_reads_an_admitted_four_page_channel_in_order() {
        let transfer = newvolim_render::PortableChannelTransfer {
            color_srgb: [255, 255, 255],
            window_start: 0.0,
            window_end: 1.0,
            opacity: 1.0,
            inverted: false,
        };
        let volume = newvolim_render::NativePortableVolumeInput {
            frame: newvolim_render::NativePortableFrameInput {
                descriptors: vec![],
                page_submission: newvolim_render::PortablePageSubmission {
                    pages: [vec![0], vec![1], vec![2], vec![3]],
                },
            },
            dimensions_xyz: [2, 2, 1],
            scalar_type: newvolim_render::PortableScalarType::Uint16,
            channels: vec![newvolim_render::PortableVolumeChannel {
                page_offset: 0,
                page_count: 4,
                transfer,
            }],
        };

        assert_eq!(
            palace_slice_words_from_admitted_volume(&volume, 2, 0).unwrap(),
            vec![0, 1, 2, 3]
        );
        assert_eq!(
            palace_slice_words_from_admitted_volume_with_local_wgpu(
                &LocalSession::default(),
                &volume,
                2,
                0
            )
            .unwrap(),
            vec![0, 1, 2, 3]
        );
        let payload = palace_slice_payload(&LocalSession::default(), &volume, 2, 0).unwrap();
        assert_eq!((payload.width, payload.height), (2, 2));
        assert!(payload.data_url.starts_with("data:image/png;base64,"));
    }

    #[test]
    fn portable_ball_fixture_matches_palaces_linked_orthogonal_panes() {
        const EDGE: u32 = 32;
        let words = (0..EDGE)
            .flat_map(|z| {
                (0..EDGE).flat_map(move |y| {
                    (0..EDGE).map(move |x| {
                        let centered =
                            [x, y, z].map(|coordinate| coordinate as f32 / EDGE as f32 - 0.5);
                        let distance = centered
                            .iter()
                            .map(|value| value * value)
                            .sum::<f32>()
                            .sqrt();
                        (10.0 * (0.5 - distance))
                            .clamp(0.0, 1.0)
                            .mul_add(65535.0, 0.0) as u32
                    })
                })
            })
            .collect::<Vec<_>>();
        let volume = newvolim_render::NativePortableVolumeInput {
            frame: newvolim_render::NativePortableFrameInput {
                descriptors: vec![],
                page_submission: newvolim_render::PortablePageSubmission {
                    pages: [words, vec![], vec![], vec![]],
                },
            },
            dimensions_xyz: [EDGE, EDGE, EDGE],
            scalar_type: newvolim_render::PortableScalarType::Uint16,
            channels: vec![newvolim_render::PortableVolumeChannel {
                page_offset: 0,
                page_count: 1,
                transfer: newvolim_render::PortableChannelTransfer {
                    color_srgb: [255, 255, 255],
                    window_start: 0.0,
                    window_end: 65535.0,
                    opacity: 1.0,
                    inverted: false,
                },
            }],
        };
        let transfer = palace_core::gpu::PortableTransferFunction::new(
            0.0,
            65535.0,
            // Palace's `grey_ramp` slice fixture uses the ramp intensity for both RGB and
            // alpha, preserving transparent empty pixels without a separate compositing pass.
            (0..=255)
                .map(|value| [value, value, value, value])
                .collect(),
        )
        .unwrap();
        let portable = [0, 1, 2].map(|axis| {
            palace_slice_words_from_admitted_volume(&volume, axis, EDGE / 2)
                .unwrap()
                .into_iter()
                .flat_map(|word| transfer.classify(word as f32))
                .collect::<Vec<_>>()
        });
        let palace = palace_frame::render_synthetic_orthogonal_at_rgba(
            EDGE,
            FrameSize::new(EDGE, EDGE).unwrap(),
            [EDGE / 2; 3],
        )
        .unwrap();
        for (portable, palace) in portable.into_iter().zip(palace) {
            assert_eq!(portable.len(), palace.pixels().len());
            let errors = portable
                .iter()
                .copied()
                .zip(palace.pixels())
                .enumerate()
                .fold([0_u8; 4], |mut errors, (index, (left, right))| {
                    errors[index % 4] = errors[index % 4].max(left.abs_diff(*right));
                    errors
                });
            assert!(
                errors.iter().all(|&error| error <= 2),
                "portable/PALACE RGBA errors: {errors:?}; first portable {:?}, Palace {:?}",
                &portable[..4],
                &palace.pixels()[..4],
            );
        }

        let red_transfer = palace_core::gpu::PortableTransferFunction::new(
            0.0,
            65535.0,
            (0..=255).map(|value| [value, 0, 0, value]).collect(),
        )
        .unwrap();
        let portable = [0, 1, 2].map(|axis| {
            palace_slice_words_from_admitted_volume(&volume, axis, EDGE / 2)
                .unwrap()
                .into_iter()
                .flat_map(|word| red_transfer.classify(word as f32))
                .collect::<Vec<_>>()
        });
        let palace = palace_frame::render_synthetic_orthogonal_red_ramp_at_rgba(
            EDGE,
            FrameSize::new(EDGE, EDGE).unwrap(),
            [EDGE / 2; 3],
        )
        .unwrap();
        for (portable, palace) in portable.into_iter().zip(palace) {
            let maximum_error = portable
                .into_iter()
                .zip(palace.pixels())
                .map(|(left, right)| left.abs_diff(*right))
                .max()
                .unwrap();
            assert!(
                maximum_error <= 1,
                "portable/Palace red-ramp fixture differed by {maximum_error}"
            );
        }

        let mut anisotropic = volume.clone();
        anisotropic.frame.descriptors = vec![newvolim_render::NativeLayerDescriptor {
            layer_id: newvolim_scene::LayerId(1),
            page_offset: 0,
            page_count: 1,
            transform: newvolim_scene::LayerTransform::new([0.26, 0.26, 0.29], [0.0; 3]).unwrap(),
        }];
        let [xy, xz, yz] = palace_slice_aspect_ratios(&anisotropic);
        assert!((xy - 1.0).abs() < 1e-12);
        assert!((xz - (0.26 / 0.29)).abs() < 1e-12);
        assert!((yz - (0.26 / 0.29)).abs() < 1e-12);
    }

    #[test]
    fn declared_channel_window_colour_and_opacity_map_to_the_portable_slice_lut() {
        let volume = newvolim_render::NativePortableVolumeInput {
            frame: newvolim_render::NativePortableFrameInput {
                descriptors: vec![],
                page_submission: newvolim_render::PortablePageSubmission {
                    pages: [vec![10], vec![], vec![], vec![]],
                },
            },
            dimensions_xyz: [1, 1, 1],
            scalar_type: newvolim_render::PortableScalarType::Uint16,
            channels: vec![newvolim_render::PortableVolumeChannel {
                page_offset: 0,
                page_count: 1,
                transfer: newvolim_render::PortableChannelTransfer {
                    color_srgb: [255, 32, 64],
                    window_start: 10.0,
                    window_end: 20.0,
                    opacity: 0.5,
                    inverted: false,
                },
            }],
        };
        let transfer = palace_transfer_from_native_volume(&volume).unwrap();
        assert_eq!(transfer.classify(10.0), [255, 32, 64, 0]);
        assert_eq!(transfer.classify(15.0), [255, 32, 64, 64]);
        assert_eq!(transfer.classify(20.0), [255, 32, 64, 127]);
    }

    #[test]
    fn ordered_multi_channel_slice_composites_its_distinct_page_ranges() {
        let transfer = |color_srgb| newvolim_render::PortableChannelTransfer {
            color_srgb,
            window_start: 0.0,
            window_end: 1.0,
            opacity: 0.5,
            inverted: false,
        };
        let volume = newvolim_render::NativePortableVolumeInput {
            frame: newvolim_render::NativePortableFrameInput {
                descriptors: vec![],
                page_submission: newvolim_render::PortablePageSubmission {
                    pages: [vec![1], vec![1], vec![], vec![]],
                },
            },
            dimensions_xyz: [1, 1, 1],
            scalar_type: newvolim_render::PortableScalarType::Uint16,
            channels: vec![
                newvolim_render::PortableVolumeChannel {
                    page_offset: 0,
                    page_count: 1,
                    transfer: transfer([255, 0, 0]),
                },
                newvolim_render::PortableVolumeChannel {
                    page_offset: 1,
                    page_count: 1,
                    transfer: transfer([0, 255, 0]),
                },
            ],
        };
        assert_eq!(
            palace_slice_words_from_channel_with_local_wgpu(
                &LocalSession::default(),
                &volume,
                0,
                2,
                0
            )
            .unwrap(),
            vec![1]
        );
        assert_eq!(
            palace_slice_words_from_channel_with_local_wgpu(
                &LocalSession::default(),
                &volume,
                1,
                2,
                0
            )
            .unwrap(),
            vec![1]
        );
        let linear = newvolim_render::composite_portable_scene_samples(&[(
            &[volume.channels[0].transfer, volume.channels[1].transfer],
            &[1.0, 1.0],
        )])
        .unwrap();
        assert_eq!(linear, [0.5, 0.5, 0.0, 1.0]);
        assert_eq!(
            portable_linear_premultiplied_to_srgb8(linear),
            [188, 188, 0, 255]
        );
        assert!(
            palace_slice_payload(&LocalSession::default(), &volume, 2, 0)
                .unwrap()
                .data_url
                .starts_with("data:image/png;base64,")
        );
    }

    #[test]
    fn co_registered_portable_scene_slice_composites_layers_in_declared_order() {
        let layer = |id, page, color_srgb| newvolim_render::PortableSceneLayerInput {
            layer_id: newvolim_scene::LayerId(id),
            transform: newvolim_scene::LayerTransform::IDENTITY,
            voxel_origin_xyz: [0; 3],
            dimensions_xyz: [1, 1, 1],
            scalar_type: newvolim_render::PortableScalarType::Uint16,
            channels: vec![newvolim_render::PortableVolumeChannel {
                page_offset: page,
                page_count: 1,
                transfer: newvolim_render::PortableChannelTransfer {
                    color_srgb,
                    window_start: 0.0,
                    window_end: 1.0,
                    opacity: 0.5,
                    inverted: false,
                },
            }],
        };
        let scene = newvolim_render::NativePortableSceneInput {
            frame: newvolim_render::NativePortableFrameInput {
                descriptors: vec![],
                page_submission: newvolim_render::PortablePageSubmission {
                    pages: [vec![1], vec![1], vec![], vec![]],
                },
            },
            layers: vec![layer(1, 0, [255, 0, 0]), layer(2, 1, [0, 255, 0])],
        };
        assert_eq!(
            palace_scene_slice_rgba(&scene, 2, 0).unwrap(),
            // The shared oracle is premultiplied `[0.25, 0.5, 0.0, 0.75]`; PNG stores its
            // RGB components straight, after un-premultiplication and sRGB encoding.
            (1, 1, vec![156, 213, 0, 191])
        );
        let mut transformed = scene.clone();
        transformed.layers[1].transform =
            newvolim_scene::LayerTransform::new([2.0, 1.0, 1.0], [0.0; 3]).unwrap();
        assert_eq!(
            palace_scene_slice_rgba(&transformed, 2, 0).unwrap(),
            (1, 1, vec![156, 213, 0, 191])
        );
        transformed.layers[1].transform =
            newvolim_scene::LayerTransform::new([1.0; 3], [2.0, 0.0, 0.0]).unwrap();
        assert_eq!(
            palace_scene_slice_rgba(&transformed, 2, 0).unwrap(),
            (1, 1, vec![255, 0, 0, 128])
        );
    }

    #[test]
    fn transformed_portable_scene_slice_uses_floor_nearest_physical_sampling() {
        let layer = |id, page, color_srgb| newvolim_render::PortableSceneLayerInput {
            layer_id: newvolim_scene::LayerId(id),
            transform: newvolim_scene::LayerTransform::IDENTITY,
            voxel_origin_xyz: [0; 3],
            dimensions_xyz: [1, 1, 1],
            scalar_type: newvolim_render::PortableScalarType::Uint16,
            channels: vec![newvolim_render::PortableVolumeChannel {
                page_offset: page,
                page_count: 1,
                transfer: newvolim_render::PortableChannelTransfer {
                    color_srgb,
                    window_start: 0.0,
                    window_end: 1.0,
                    opacity: 0.5,
                    inverted: false,
                },
            }],
        };
        let mut scene = newvolim_render::NativePortableSceneInput {
            frame: newvolim_render::NativePortableFrameInput {
                descriptors: vec![],
                // The second layer's first target voxel is green and its second is transparent.
                // At physical x=0.5 with target scale=0.6, floor(0.5 / 0.6) selects voxel 0;
                // a round-to-nearest implementation would incorrectly select voxel 1.
                page_submission: newvolim_render::PortablePageSubmission {
                    pages: [vec![1], vec![1, 0], vec![], vec![]],
                },
            },
            layers: vec![layer(1, 0, [255, 0, 0]), layer(2, 1, [0, 255, 0])],
        };
        scene.layers[1].dimensions_xyz = [2, 1, 1];
        scene.layers[1].transform =
            newvolim_scene::LayerTransform::new([0.6, 1.0, 1.0], [0.0; 3]).unwrap();
        assert_eq!(
            palace_scene_slice_rgba(&scene, 2, 0).unwrap(),
            (1, 1, vec![156, 213, 0, 191])
        );

        // Translating the target's voxel-0 boundary onto the reference centre still selects its
        // first voxel. This fixes the convention at an exact transformed boundary.
        scene.layers[1].transform =
            newvolim_scene::LayerTransform::new([0.6, 1.0, 1.0], [0.5, 0.0, 0.0]).unwrap();
        assert_eq!(
            palace_scene_slice_rgba(&scene, 2, 0).unwrap(),
            (1, 1, vec![156, 213, 0, 191])
        );
    }

    /// The direct portable route's pick occludes behind, and admits in front of, the surface of
    /// the frame the route displays for the same packet — read through the same
    /// `direct_route_frame` the render command uses.
    #[test]
    #[ignore = "requires a local WGPU adapter"]
    fn native_portable_picker_uses_its_matching_camera_packet_and_depth() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let draw = NativePortableDrawRequest {
            focus_xyz: None,
            orientation: None,
            origin_xyz: [2, 2, 0],
            extent_xyz: [1, 1, 1],
            width: 64,
            height: 48,
            orbit_x: 0,
            orbit_y: 0,
            zoom: 1.0,
        };
        let packet = native_portable_camera_draw_for_session(draw, &session).unwrap();
        let physical_rays = direct_route_physical_rays(&session, &packet).unwrap();
        let frame = direct_route_frame(&session, &packet, &physical_rays).unwrap();
        let (index, origin, direction, near, surface, far) = roomiest_pixel(
            frame.rays.len(),
            |pixel| (frame.rays[pixel].origin, frame.rays[pixel].direction),
            |pixel| f64::from(frame.attachments.first_opacity_distance[pixel]),
        );
        let request = NativePortablePickRequest {
            draw,
            x: (index % 64) as u32,
            y: (index / 64) as u32,
        };

        let behind = place_on_ray(
            &mut session,
            "behind",
            origin,
            direction,
            surface + (far - surface) / 2.0,
        );
        assert_eq!(
            pick_native_portable_annotation_for_session(request, &session).unwrap(),
            None,
            "an annotation behind the first-opacity surface must be occluded"
        );
        let front_distance = near + (surface - near) / 2.0;
        let front = place_on_ray(&mut session, "front", origin, direction, front_distance);
        assert_ne!(front, behind);
        let hit = pick_native_portable_annotation_for_session(request, &session)
            .unwrap()
            .expect("an annotation in front of the first-opacity surface must be selectable");
        assert_eq!(hit.annotation_id, front);
        assert!((hit.distance - front_distance).abs() < 0.5);
    }

    /// The frame the direct route displays carries **physical** distances whichever renderer
    /// produced it. On this fixture Palace's page DVR does not admit a fitted camera packet
    /// ("raymarch input is not admitted"), so the route is the native recorder's — whose own
    /// distances are the voxel-space ray parameter. The route frame must convert them per ray
    /// by the same factor the picker uses, and the anisotropic fixture makes that factor
    /// distinguishable from one.
    #[test]
    #[ignore = "requires a local WGPU adapter"]
    fn direct_route_frame_reports_physical_distances() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let draw = NativePortableDrawRequest {
            focus_xyz: None,
            orientation: None,
            origin_xyz: [2, 2, 0],
            extent_xyz: [1, 1, 1],
            width: 64,
            height: 48,
            orbit_x: 0,
            orbit_y: 0,
            zoom: 1.0,
        };
        let packet = native_portable_camera_draw_for_session(draw, &session).unwrap();
        let physical_rays = direct_route_physical_rays(&session, &packet).unwrap();
        let frame = direct_route_frame(&session, &packet, &physical_rays).unwrap();
        assert_eq!(frame.renderer, RouteRenderer::Native);
        let native = newvolim_wgpu_frame::render_portable_camera_draw(&packet, 0).unwrap();
        let mut converted = 0_usize;
        for (pixel, (shown, raw)) in frame
            .attachments
            .first_opacity_distance
            .iter()
            .zip(&native.ray_distances)
            .enumerate()
        {
            let factor = physical_rays[pixel].physical_distance_per_palace_unit;
            if raw.is_finite() {
                let expected = (f64::from(*raw) * factor) as f32;
                assert_eq!(
                    *shown, expected,
                    "pixel {pixel}: {raw} voxel units × {factor}"
                );
                converted += usize::from((factor - 1.0).abs() > 1e-3);
            } else {
                assert_eq!(*shown, *raw);
            }
        }
        assert!(
            converted > 0,
            "the anisotropic fixture must give a per-ray factor other than one somewhere"
        );
        // And the pick reads that same frame: identical depth at every pixel.
        let again = direct_route_frame(&session, &packet, &physical_rays).unwrap();
        assert_eq!(
            again.attachments.first_opacity_distance,
            frame.attachments.first_opacity_distance
        );
    }

    #[test]
    #[ignore = "requires a local WGPU adapter"]
    fn demand_driven_scene_admits_the_two_channel_fixture() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/two-channel-gradient.ome.zarr");
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let request = NativePortableDrawRequest {
            focus_xyz: None,
            orientation: None,
            origin_xyz: [0, 0, 0],
            extent_xyz: [1, 1, 1],
            width: 16,
            height: 12,
            orbit_x: 0,
            orbit_y: 0,
            zoom: 1.0,
        };
        let frame = render_demand_driven_scene_camera_draw(&session, request).unwrap();
        assert_eq!((frame.width, frame.height), (16, 12));
        assert!(frame.rgba.chunks_exact(4).any(|pixel| pixel[3] > 0));
    }

    /// Level selection must actually drive the frame, not answer zero forever.
    ///
    /// `select_portable_level` and the per-level geometry were implemented and tested separately;
    /// what this covers is that the desktop route consults them, that the answer responds to the
    /// camera in the right direction, and that a *coarse* level renders — which exercises a
    /// different source array, transform and chunk grid than level zero.
    #[test]
    fn demand_scene_level_follows_the_camera_and_frame_extent() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let level = |width: u32, height: u32, zoom: f32| {
            let controls = CameraControls {
                focus_xyz: None,
                orientation: None,
                orbit_delta: [0, 0],
                zoom,
            }
            .validate()
            .unwrap();
            demand_scene_level(&session, FrameSize::new(width, height).unwrap(), controls).unwrap()
        };

        // More pixels over the same volume means a finer footprint, so a larger frame must never
        // choose a coarser level than a smaller one.
        let small = level(16, 12, 1.0);
        let large = level(256, 192, 1.0);
        assert!(
            large <= small,
            "a {large}-level 256x192 frame is coarser than a {small}-level 16x12 frame"
        );
        assert!(
            small > large,
            "this fixture must distinguish the two extents"
        );

        // Pulling the camera back enlarges the footprint, which may only coarsen the level. At
        // 16x12 every zoom already sits on the coarsest level (two microns per pixel against a
        // one-micron coarsest spacing), so the distance pair uses a frame where the fixture's
        // three levels are all reachable: 128x96 selects 0, 1 and 2 at zoom 0.5, 1 and 2.
        let near = level(128, 96, 0.5);
        let far = level(128, 96, 2.0);
        assert!(
            far >= near,
            "moving out chose a finer level: {far} after {near}"
        );
        assert!(
            far > near,
            "this fixture must distinguish the two distances"
        );

        // The fixture declares three levels and selection must reach beyond the finest.
        assert_eq!(session.portable_level_spacings().unwrap().len(), 3);
        assert!(far >= 1, "selection never left level zero");
    }

    /// A coarse level must render end to end: a different source array, a different physical
    /// transform, and a different chunk grid than level zero all have to line up.
    #[test]
    #[ignore = "requires a local WGPU adapter"]
    fn demand_driven_scene_renders_a_coarse_level() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        // A small frame pulled back selects a coarse level for this fixture.
        let request = NativePortableDrawRequest {
            focus_xyz: None,
            orientation: None,
            origin_xyz: [0, 0, 0],
            extent_xyz: [1, 1, 1],
            width: 16,
            height: 12,
            orbit_x: 0,
            orbit_y: 0,
            zoom: 2.0,
        };
        let size = desktop_frame_size(request.width, request.height, 1).unwrap();
        let controls = CameraControls {
            focus_xyz: None,
            orientation: None,
            orbit_delta: [request.orbit_x, request.orbit_y],
            zoom: request.zoom,
        }
        .validate()
        .unwrap();
        let chosen = demand_scene_level(&session, size, controls).unwrap();
        assert!(chosen > 0, "this fixture must select a coarse level here");

        let frame = render_demand_driven_scene_camera_draw(&session, request).unwrap();
        assert_eq!((frame.width, frame.height), (16, 12));
        assert!(
            frame.rgba.chunks_exact(4).any(|pixel| pixel[3] > 0),
            "the coarse-level frame must actually render volume"
        );
        // Renderer-owned depth still pairs with colour at a coarse level.
        for (pixel, distance) in frame
            .rgba
            .chunks_exact(4)
            .zip(&frame.first_opacity_distance)
        {
            if pixel[3] > 0 {
                assert!(distance.is_finite() && *distance > 0.0, "got {distance}");
            } else {
                assert_eq!(*distance, f32::INFINITY);
            }
        }
    }

    /// Palace's own Vulkan raycaster against the desktop's portable demand route, with everything
    /// that is *not* the renderer matched: the same fitted camera, the same transfer table, no
    /// shading, and level zero forced on both sides.
    ///
    /// What still differs is the compositor itself, and each difference is known and measured
    /// (report in `STAGE0.md`):
    ///
    /// - **Hit set.** Identical: every ray that finds volume on one side finds it on the other.
    /// - **Depth.** Both sample the nearest voxel of the same voxel-centred grid, but from
    ///   different entry faces: Palace's entry/exit pass rasterizes the corner box
    ///   `[0, dims × spacing]` and its sample *on* that face rounds to an index outside the
    ///   array and is skipped, so its first contribution is one step (`|dir ⊙ spacing|`) in;
    ///   the portable pass enters its voxel-centred box half a voxel later and samples half a
    ///   step (0.065) in. The difference is a constant per ray, `−0.076` on the fixture's centre
    ///   rays (it was `−0.224` before the desktop's box was voxel-centred), and never exceeds
    ///   one Palace step.
    /// - **Colour.** Palace keeps its accumulated colour in 8 bits between steps and truncates
    ///   (`from_uniform` is `uint(v * 255)`), which loses small increments — most of all in the
    ///   weak channels, so the fixture's `[255, 51, 85]` transfer comes back with green and blue
    ///   proportionally low. The portable pass accumulates in `f32`, so its hue is the
    ///   transfer's exactly. Per-pixel alpha scatters by tens of levels either way from the
    ///   different sample positions through membrane-thin structure; in aggregate the two agree.
    ///
    /// Run with `--nocapture` for the full report. The assertions are the bounds those
    /// differences permit, set from the measured report.
    #[test]
    #[ignore = "comparison; requires a local WGPU adapter and Vulkan"]
    fn compare_desktop_portable_and_server_renderers() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let size = FrameSize::new(64, 48).unwrap();
        let controls = CameraControls::default().validate().unwrap();
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();

        // The demand route's transfer, rebuilt as Palace's table so both classify identically.
        let probe = session
            .local_layer_chunk_plan_for_chunks_at_level(
                LayerRenderLimits::new(4, 4),
                0,
                &[[0, 0, 0]],
                8,
            )
            .unwrap();
        let state = probe[0].request.layer.channels[0].state.clone();
        let portable_transfer = palace_transfer_from_channel_state(&state).unwrap();
        let entries = portable_transfer.entries().to_vec();
        let transfer = palace_frame::TransFuncOperator::gen(
            portable_transfer.min(),
            portable_transfer.max(),
            entries.len(),
            |index| palace_core::data::Vector::<palace_core::dim::D4, u8>::from(entries[index]),
        );

        let server = palace_frame::render_local_zarr_with_camera_attachments_using(
            &root,
            size,
            controls,
            palace_frame::CameraRenderOptions {
                shading: palace_frame::Shading::None,
                transfer,
                lod_coarseness: 0.0,
                ..Default::default()
            },
        )
        .unwrap();
        let server_colour = server.color().pixels().to_vec();
        let server_depth = server.ray_distance().unwrap();

        let portable = render_demand_driven_scene_camera_draw_at_level(
            &session,
            NativePortableDrawRequest {
                focus_xyz: None,
                orientation: None,
                origin_xyz: [0, 0, 0],
                extent_xyz: [1, 1, 1],
                width: 64,
                height: 48,
                orbit_x: 0,
                orbit_y: 0,
                zoom: 1.0,
            },
            0,
        )
        .unwrap();

        assert_eq!(server_colour.len(), portable.rgba.len());
        let pixels = portable.first_opacity_distance.len();
        let mut colour_differs = 0_usize;
        let mut max_channel = 0_i32;
        let mut sum_channel = 0_i64;
        let mut server_hits = 0_usize;
        let mut portable_hits = 0_usize;
        let mut both = 0_usize;
        let mut only_one = 0_usize;
        let mut depth_delta_sum = 0.0_f64;
        let mut depth_delta_max = 0.0_f32;
        let mut signed_depth_sum = 0.0_f64;
        let mut within_a_voxel = 0_usize;
        for pixel in 0..pixels {
            let a = &portable.rgba[pixel * 4..pixel * 4 + 4];
            let b = &server_colour[pixel * 4..pixel * 4 + 4];
            if a != b {
                colour_differs += 1;
            }
            for channel in 0..4 {
                let delta = (i32::from(a[channel]) - i32::from(b[channel])).abs();
                max_channel = max_channel.max(delta);
                sum_channel += i64::from(delta);
            }
            let pd = portable.first_opacity_distance[pixel];
            let sd = server_depth.distances()[pixel];
            server_hits += usize::from(sd.is_finite());
            portable_hits += usize::from(pd.is_finite());
            match (sd.is_finite(), pd.is_finite()) {
                (true, true) => {
                    both += 1;
                    let delta = (pd - sd).abs();
                    depth_delta_sum += f64::from(delta);
                    depth_delta_max = depth_delta_max.max(delta);
                    signed_depth_sum += f64::from(pd - sd);
                    within_a_voxel += usize::from(delta <= 0.29);
                }
                (false, false) => {}
                _ => only_one += 1,
            }
        }
        let mean_depth_delta = if both == 0 {
            0.0
        } else {
            depth_delta_sum / both as f64
        };
        let mean_signed = if both == 0 {
            0.0
        } else {
            signed_depth_sum / both as f64
        };
        println!("pixels: {pixels}");
        println!(
            "colour: {colour_differs} differing ({:.1}%), max channel delta {max_channel}, mean \
             channel delta {:.2}",
            100.0 * colour_differs as f64 / pixels as f64,
            sum_channel as f64 / (pixels * 4) as f64
        );
        println!(
            "finite depth: server {server_hits}, portable {portable_hits}, both {both}, only one \
             side {only_one}; where both: mean |delta| {mean_depth_delta:.4}, max {depth_delta_max:.4}, \
             mean signed (portable - server) {mean_signed:+.4}, within one z voxel (0.29) \
             {within_a_voxel}"
        );
        println!(
            "transfer: window [{}, {}], colour {:?}, opacity {}, {} entries, entry 128 = {:?}",
            portable_transfer.min(),
            portable_transfer.max(),
            state.color_srgb,
            state.opacity,
            entries.len(),
            entries[128]
        );
        let hits = (0..pixels)
            .filter(|pixel| server_depth.distances()[*pixel].is_finite())
            .collect::<Vec<_>>();
        let mean_alpha = |colour: &[u8]| {
            hits.iter()
                .map(|pixel| f64::from(colour[pixel * 4 + 3]))
                .sum::<f64>()
                / hits.len() as f64
        };
        let mut alpha_delta = hits
            .iter()
            .map(|pixel| {
                i32::from(portable.rgba[pixel * 4 + 3]) - i32::from(server_colour[pixel * 4 + 3])
            })
            .collect::<Vec<_>>();
        alpha_delta.sort_unstable();
        println!(
            "alpha over {} hit pixels: mean server {:.1}, mean portable {:.1}; portable - server \
             percentiles 5/25/50/75/95: {} {} {} {} {}",
            hits.len(),
            mean_alpha(&server_colour),
            mean_alpha(&portable.rgba),
            alpha_delta[hits.len() / 20],
            alpha_delta[hits.len() / 4],
            alpha_delta[hits.len() / 2],
            alpha_delta[3 * hits.len() / 4],
            alpha_delta[19 * hits.len() / 20]
        );
        for &pixel in hits.iter().step_by(hits.len() / 8).take(8) {
            println!(
                "  pixel {pixel}: server {:?} d={} | portable {:?} d={}",
                &server_colour[pixel * 4..pixel * 4 + 4],
                server_depth.distances()[pixel],
                &portable.rgba[pixel * 4..pixel * 4 + 4],
                portable.first_opacity_distance[pixel]
            );
        }

        // The same camera over the same box must find volume on the same rays: a pixel that is
        // finite on one side only can be a boundary voxel caught by one sampling grid and not the
        // other, never a systematic set.
        assert!(server_hits > 0 && portable_hits > 0);
        assert!(
            only_one * 20 <= both,
            "{only_one} pixels have a first-opacity surface on one side only against {both} shared"
        );
        // Depth: Palace's skipped face sample puts its first contribution one step (at most the
        // largest spacing, 0.29) further in than the portable pass's half-step start; nothing
        // else moves the surface, so every shared depth agrees within that step, and the signed
        // offset is bounded by it too.
        assert!(
            within_a_voxel == both,
            "only {within_a_voxel} of {both} shared depths agree within one voxel"
        );
        assert!(
            mean_signed.abs() <= 0.29,
            "depth differs systematically by {mean_signed:+.4} (portable - server)"
        );
        // Colour: the same transfer over the same rays must accumulate the same opacity in
        // aggregate. This is what caught the Vulkan raycaster compositing exactly one sample per
        // ray (mean alpha 19 against 208); after that fix the means are 202 and 208.
        let server_alpha = mean_alpha(&server_colour);
        let portable_alpha = mean_alpha(&portable.rgba);
        assert!(
            (server_alpha - portable_alpha).abs() <= 0.1 * portable_alpha,
            "mean alpha over hit pixels: server {server_alpha:.1}, portable {portable_alpha:.1}"
        );
        // The portable pass accumulates in f32, so its hue is the transfer's own at every pixel
        // with measurable colour.
        for &pixel in &hits {
            let colour = &portable.rgba[pixel * 4..pixel * 4 + 4];
            if colour[0] >= 64 {
                let expected_g = f64::from(colour[0]) * f64::from(state.color_srgb[1]) / 255.0;
                assert!(
                    (f64::from(colour[1]) - expected_g).abs() <= 2.0,
                    "pixel {pixel}: portable colour {colour:?} is not the transfer's hue"
                );
            }
        }
        // Palace keeps its state in 8 bits between steps, so its hue can only follow the
        // transfer if each conversion *rounds*: truncation dropped the weak channels' small
        // increments every step and the fixture's green came back a third low (28 for a red of
        // 206, against 41). Rounding is unbiased, so the error is a few levels of scatter per
        // pixel and nothing on average.
        let mut hue_error_sum = 0.0_f64;
        let mut hue_error_max = 0.0_f64;
        let mut hue_pixels = 0_usize;
        for &pixel in &hits {
            let colour = &server_colour[pixel * 4..pixel * 4 + 4];
            if colour[0] >= 64 {
                let expected_g = f64::from(colour[0]) * f64::from(state.color_srgb[1]) / 255.0;
                let error = f64::from(colour[1]) - expected_g;
                hue_error_max = hue_error_max.max(error.abs());
                hue_error_sum += error;
                hue_pixels += 1;
            }
        }
        assert!(hue_pixels > 0);
        let hue_bias = hue_error_sum / hue_pixels as f64;
        println!(
            "Palace hue over {hue_pixels} bright pixels: green bias {hue_bias:+.2} levels, worst \
             {hue_error_max:.1}"
        );
        assert!(
            hue_bias.abs() <= 1.0,
            "Palace's green is biased by {hue_bias:+.2} levels against the transfer's hue"
        );
        assert!(
            hue_error_max <= 12.0,
            "a pixel's green is {hue_error_max} levels off"
        );
    }

    /// Side-by-side portable-versus-native rendering of the **same packet**, reported rather than
    /// asserted.
    ///
    /// Rendering one packet both ways isolates the two things that actually differ in the
    /// compositor — the blend rule and the first-opacity rule — from residency and level choice,
    /// which are properties of the demand route rather than of the renderer. Findings are recorded
    /// in `STAGE0.md`; run with `--nocapture`.
    #[test]
    #[ignore = "comparison report; requires a local WGPU adapter"]
    fn compare_portable_and_native_scene_rendering() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let request = NativePortableDrawRequest {
            focus_xyz: None,
            orientation: None,
            origin_xyz: [0, 0, 0],
            extent_xyz: [2, 2, 2],
            width: 64,
            height: 48,
            orbit_x: 0,
            orbit_y: 0,
            zoom: 1.0,
        };
        let packet = native_portable_scene_camera_draw_for_session(request, &session).unwrap();
        assert!(
            packet.draw.annotation_words.is_empty(),
            "compare volume rendering only"
        );
        let scene = palace_dvr_scene_from_native_camera(&packet).unwrap();
        let palace = render_palace_portable_scene_camera_draw(&session, &scene).unwrap();
        let native = newvolim_wgpu_frame::render_portable_scene_camera_draw(&packet, 0).unwrap();

        assert_eq!(
            palace.first_opacity_distance.len(),
            native.ray_distances.len()
        );
        let pixels = native.ray_distances.len();
        let mut colour_differs = 0_usize;
        let mut max_channel = 0_i32;
        let mut sum_channel = 0_i64;
        let mut palace_opaque = 0_usize;
        let mut native_opaque = 0_usize;
        let mut depth_differs = 0_usize;
        let mut max_depth = 0.0_f32;
        let mut palace_hits = 0_usize;
        let mut native_hits = 0_usize;
        for pixel in 0..pixels {
            let a = &palace.rgba[pixel * 4..pixel * 4 + 4];
            let b = native.rgba[pixel];
            if a != b {
                colour_differs += 1;
            }
            for channel in 0..4 {
                let delta = i32::from(a[channel]) - i32::from(b[channel]);
                max_channel = max_channel.max(delta.abs());
                sum_channel += i64::from(delta.abs());
            }
            if a[3] == 255 {
                palace_opaque += 1;
            }
            if b[3] == 255 {
                native_opaque += 1;
            }
            let pd = palace.first_opacity_distance[pixel];
            let nd = native.ray_distances[pixel];
            if pd.is_finite() {
                palace_hits += 1;
            }
            if nd.is_finite() {
                native_hits += 1;
            }
            if pd.is_finite() && nd.is_finite() {
                let delta = (pd - nd).abs();
                if delta > 1e-4 {
                    depth_differs += 1;
                }
                max_depth = max_depth.max(delta);
            } else if pd.is_finite() != nd.is_finite() {
                depth_differs += 1;
            }
        }
        println!("pixels: {pixels}");
        println!(
            "colour: {colour_differs} differing pixels ({:.1}%), max channel delta {max_channel}, \
             mean channel delta {:.2}",
            100.0 * colour_differs as f64 / pixels as f64,
            sum_channel as f64 / (pixels * 4) as f64
        );
        println!("fully opaque pixels: palace {palace_opaque}, native {native_opaque}");
        println!(
            "depth: {depth_differs} differing pixels, max finite delta {max_depth}; \
             finite-depth pixels palace {palace_hits}, native {native_hits}"
        );
        println!("step size: {}", scene.step_size());
        for pixel in [0_usize, pixels / 4, pixels / 2, pixels / 2 + 7, pixels - 1] {
            println!(
                "  pixel {pixel}: palace {:?} d={} | native {:?} d={}",
                &palace.rgba[pixel * 4..pixel * 4 + 4],
                palace.first_opacity_distance[pixel],
                native.rgba[pixel],
                native.ray_distances[pixel]
            );
        }
    }

    /// Cost of building a frame's native ray table. Run in **release** with `--nocapture`.
    #[test]
    #[ignore = "measurement, not an assertion"]
    fn measure_native_camera_ray_table_cost() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let controls = CameraControls::default().validate().unwrap();
        for (width, height) in [(64_u32, 48_u32), (256, 192)] {
            let size = FrameSize::new(width, height).unwrap();
            let start = std::time::Instant::now();
            let rays =
                portable_camera_rays_xyz(&root, size, controls, [0, 0, 0], [0.26, 0.26, 0.29])
                    .unwrap();
            println!(
                "{width}x{height}: {:?} for {} rays",
                start.elapsed(),
                rays.len()
            );
        }
    }

    /// Interactive cost of the demand route, reported rather than asserted.
    ///
    /// Run with `--nocapture`. The numbers are recorded in `STAGE0.md`; this exists so the claim
    /// "the portable route is interactive" can be checked rather than assumed, and so a regression
    /// has something to be compared against. It asserts only that a frame completes, because a
    /// timing threshold on a shared machine would be a flaky test rather than evidence.
    #[test]
    #[ignore = "measurement, not an assertion; requires a local WGPU adapter"]
    fn measure_demand_driven_scene_frame_cost() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        for (width, height) in [(64_u32, 48_u32), (256, 192)] {
            let request = NativePortableDrawRequest {
                focus_xyz: None,
                orientation: None,
                origin_xyz: [0, 0, 0],
                extent_xyz: [1, 1, 1],
                width,
                height,
                orbit_x: 0,
                orbit_y: 0,
                zoom: 1.0,
            };
            let size = desktop_frame_size(width, height, 1).unwrap();
            let controls = CameraControls {
                focus_xyz: None,
                orientation: None,
                orbit_delta: [0, 0],
                zoom: 1.0,
            }
            .validate()
            .unwrap();
            let level = demand_scene_level(&session, size, controls).unwrap();

            // Breakdown probe: how much of a frame is camera-ray construction?
            {
                let transform = session.portable_level_transform(level).unwrap();
                let probe = session
                    .local_layer_chunk_plan_for_chunks_at_level(
                        LayerRenderLimits::new(4, 4),
                        level,
                        &[[0, 0, 0]],
                        8,
                    )
                    .unwrap();
                let source = &probe[0].request.source;
                let spatial: [usize; 3] = source.spatial_axes_xyz.map(|axis| axis as usize);
                let dimensions: [u32; 3] =
                    std::array::from_fn(|axis| source.shape[spatial[axis]] as u32);
                let (minimum, maximum) = layer_world_box(transform, [0; 3], dimensions);
                let start = std::time::Instant::now();
                let rays = portable_demand_world_rays(
                    dimensions, size, controls, transform, minimum, maximum,
                )
                .unwrap();
                println!("  rays only: {:?} for {} rays", start.elapsed(), rays.len());
            }
            let cold = std::time::Instant::now();
            let frame = render_demand_driven_scene_camera_draw(&session, request).unwrap();
            let cold = cold.elapsed();
            assert!(frame.rgba.chunks_exact(4).any(|pixel| pixel[3] > 0));

            let mut warm = Vec::new();
            for orbit in 1..=5 {
                let request = NativePortableDrawRequest {
                    orbit_x: orbit,
                    ..request
                };
                let start = std::time::Instant::now();
                render_demand_driven_scene_camera_draw(&session, request).unwrap();
                warm.push(start.elapsed());
            }
            let total: std::time::Duration = warm.iter().sum();
            let mean = total / warm.len() as u32;
            println!(
                "{width}x{height} level {level}: cold {cold:?}, warm mean {mean:?} over {} frames \
                 (min {:?}, max {:?})",
                warm.len(),
                warm.iter().min().unwrap(),
                warm.iter().max().unwrap()
            );
        }
    }

    /// The device cache, proven by counting acquisitions rather than by timing.
    ///
    /// The device is owned by the **session**, not by a process-wide static. A static is never
    /// dropped, which leaves the graphics driver's background threads alive at `exit()`; on this
    /// host that faulted in the driver's `[vkps] Update` thread on roughly a third of runs, and a
    /// minimal probe confirmed the cause — dropping a device before exit crashed 0/20 times,
    /// leaking one crashed 8/20. Session ownership keeps the sharing that matters, every pass of
    /// one frame, while guaranteeing the device is destroyed before the process tears down.
    #[test]
    #[ignore = "requires a local WGPU adapter"]
    fn portable_routes_share_one_wgpu_device_per_session() {
        use crate::session::PORTABLE_DEVICE_ACQUISITIONS;
        use std::sync::atomic::Ordering;

        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        session.add_point_annotation("centre", [16, 16, 4]).unwrap();

        let before = PORTABLE_DEVICE_ACQUISITIONS.load(Ordering::Relaxed);
        let first = session.portable_device();
        assert!(first.is_some(), "this host has an eligible WGPU adapter");
        assert_eq!(
            PORTABLE_DEVICE_ACQUISITIONS.load(Ordering::Relaxed) - before,
            1,
            "the first use must acquire exactly once"
        );
        for _ in 0..8 {
            assert!(std::ptr::eq(
                first.unwrap(),
                session.portable_device().unwrap()
            ));
        }
        let recorder = session.portable_recorder().unwrap();
        for _ in 0..8 {
            assert!(std::ptr::eq(recorder, session.portable_recorder().unwrap(),));
        }
        assert_eq!(
            PORTABLE_DEVICE_ACQUISITIONS.load(Ordering::Relaxed) - before,
            1
        );

        // A converging demand frame re-renders several times and then composites annotations,
        // exercising several routes; none of them may acquire again.
        let request = NativePortableDrawRequest {
            focus_xyz: None,
            orientation: None,
            origin_xyz: [0, 0, 0],
            extent_xyz: [1, 1, 1],
            width: 24,
            height: 18,
            orbit_x: 0,
            orbit_y: 0,
            zoom: 1.0,
        };
        let frame = render_demand_driven_scene_camera_draw(&session, request).unwrap();
        let composited = composite_palace_scene_annotations(&session, request, frame).unwrap();
        assert_eq!(composited.width, 24);
        assert_eq!(
            PORTABLE_DEVICE_ACQUISITIONS.load(Ordering::Relaxed) - before,
            1,
            "a converging demand frame plus an annotation composite must reuse the one device"
        );

        // A clone shares the same device, so handing the session to a render path costs nothing.
        let shared = session.clone();
        assert!(std::ptr::eq(
            first.unwrap(),
            shared.portable_device().unwrap()
        ));
        assert!(std::ptr::eq(recorder, shared.portable_recorder().unwrap(),));
        assert_eq!(
            PORTABLE_DEVICE_ACQUISITIONS.load(Ordering::Relaxed) - before,
            1
        );

        // A genuinely separate session acquires its own, which is the scope that makes teardown
        // deterministic.
        let other = LocalSession::default();
        assert!(other.portable_device().is_some());
        assert_eq!(
            PORTABLE_DEVICE_ACQUISITIONS.load(Ordering::Relaxed) - before,
            2
        );

        // A server-owned context deliberately crosses otherwise independent dataset sessions.
        // It is still dropped normally with the application, unlike the unsafe leaked static
        // which motivated session ownership originally.
        let context = crate::session::PortableRendererContext::default();
        let first_dataset =
            LocalSession::with_dataset_pixels_and_renderer(Default::default(), context.clone());
        let second_dataset =
            LocalSession::with_dataset_pixels_and_renderer(Default::default(), context);
        let process_recorder = first_dataset.portable_recorder().unwrap();
        assert!(std::ptr::eq(
            process_recorder,
            second_dataset.portable_recorder().unwrap(),
        ));
        assert_eq!(
            PORTABLE_DEVICE_ACQUISITIONS.load(Ordering::Relaxed) - before,
            3,
            "two independent datasets in one server context acquire only once"
        );
    }

    /// The milestone claim, tested directly: chunk demand comes from the renderer, so the
    /// webview-supplied chunk region no longer influences what is rendered. Two requests with
    /// deliberately different regions must produce byte-identical frames, and the frame must
    /// actually contain volume — an all-transparent frame would pass trivially.
    #[test]
    #[ignore = "requires a local WGPU adapter"]
    fn demand_driven_scene_ignores_the_webview_chunk_region() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let camera = |origin_xyz, extent_xyz| NativePortableDrawRequest {
            focus_xyz: None,
            orientation: None,
            origin_xyz,
            extent_xyz,
            width: 24,
            height: 18,
            orbit_x: 0,
            orbit_y: 0,
            zoom: 1.0,
        };
        let first =
            render_demand_driven_scene_camera_draw(&session, camera([0, 0, 0], [1, 1, 1])).unwrap();
        let second =
            render_demand_driven_scene_camera_draw(&session, camera([3, 2, 1], [1, 1, 1])).unwrap();
        assert_eq!(
            first, second,
            "the webview chunk region must no longer decide what is rendered"
        );
        let wider =
            render_demand_driven_scene_camera_draw(&session, camera([0, 0, 0], [4, 4, 4])).unwrap();
        assert_eq!(first, wider);

        assert_eq!(first.width, 24);
        assert_eq!(first.height, 18);
        assert!(
            first.rgba.chunks_exact(4).any(|pixel| pixel[3] > 0),
            "the demand-driven frame must actually render volume"
        );
        // Renderer-owned depth still pairs with that colour: an opacified pixel carries a finite
        // physical distance, and a transparent one stays at positive infinity.
        for (pixel, distance) in first
            .rgba
            .chunks_exact(4)
            .zip(&first.first_opacity_distance)
        {
            if pixel[3] > 0 {
                assert!(distance.is_finite() && *distance > 0.0, "got {distance}");
            } else {
                assert_eq!(*distance, f32::INFINITY);
            }
        }
    }

    /// Palace owns both passes of an ordered scene frame.  This covers the desktop wiring of the
    /// second one: the session's projected annotations reach Palace as admitted primitives, the
    /// composite paints over the raymarched colour, the local adapter agrees with the core
    /// oracle exactly, and the volume's first-opacity attachment survives untouched — the picker
    /// depends on that last property.
    #[test]
    #[ignore = "requires a local WGPU adapter"]
    fn palace_scene_annotation_composite_paints_over_its_own_frame_and_keeps_volume_depth() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        session.add_point_annotation("centre", [16, 16, 4]).unwrap();
        let request = NativePortableDrawRequest {
            focus_xyz: None,
            orientation: None,
            origin_xyz: [0, 0, 0],
            extent_xyz: [1, 1, 1],
            width: 32,
            height: 24,
            orbit_x: 0,
            orbit_y: 0,
            zoom: 1.0,
        };
        let size = desktop_frame_size(request.width, request.height, 1).unwrap();
        let controls = CameraControls {
            focus_xyz: None,
            orientation: None,
            orbit_delta: [request.orbit_x, request.orbit_y],
            zoom: request.zoom,
        }
        .validate()
        .unwrap();

        // The session's own annotations must be admissible as Palace primitives.
        let projected = palace_annotation_primitives(&session, &root, size, controls).unwrap();
        assert_eq!(projected.len(), 1);
        assert_eq!(projected[0].annotation_id(), 1);

        let packet = native_portable_scene_camera_draw_for_session(request, &session).unwrap();
        let scene = palace_dvr_scene_from_native_camera(&packet).unwrap();
        let frame = render_palace_portable_scene_camera_draw(&session, &scene).unwrap();
        let hit = frame
            .first_opacity_distance
            .iter()
            .position(|distance| distance.is_finite() && *distance > 0.0)
            .expect("the admitted fixture camera must opacify at least one pixel");

        // A primitive at distance zero over that pixel is unconditionally in front of the
        // volume, so the composite must paint it whatever the fixture's depths happen to be.
        let painted = palace_core::gpu::ProjectedAnnotationPrimitive::point(
            1,
            [255, 0, 255],
            0.5,
            [
                (hit % frame.width as usize) as f32,
                (hit / frame.width as usize) as f32,
                0.0,
            ],
        )
        .unwrap();
        let input = palace_core::gpu::PortableAnnotationCompositeInput::new(
            frame.clone(),
            vec![painted, projected[0]],
        )
        .unwrap();
        let expected = input.composite_cpu().unwrap();
        assert_eq!(
            &expected.rgba[hit * 4..hit * 4 + 4],
            &[255, 0, 255, 255],
            "the composite must paint an annotation in front of the first-opacity surface"
        );
        assert_eq!(
            expected.first_opacity_distance, frame.first_opacity_distance,
            "the composite must leave the volume first-opacity attachment untouched"
        );
        let composited = palace_annotation_composite_on_adapter(&session, &input)
            .expect("this host has an eligible WGPU adapter");
        assert_eq!(composited, expected);

        // The desktop wiring itself renders and composites without falling back.
        let payload =
            render_native_portable_scene_camera_draw_for_session(request, &session).unwrap();
        assert_eq!(payload.target.depth, DepthAttachment::RayDistanceF32);
    }

    /// Pins the routing the loose picker smoke cannot: the occluding distance a scene annotation
    /// pick is tested against must be Palace's own ordered-scene attachment, bit for bit, and it
    /// must be volume-only.  With that real depth in hand the fixture then proves the intended
    /// behaviour directly — an annotation in front of the first-opacity surface is selectable and
    /// one behind it is not.
    #[test]
    #[ignore = "requires a local WGPU adapter"]
    fn portable_scene_pick_depth_is_palace_volume_depth_and_occludes_behind_annotations() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let packet = native_portable_scene_camera_draw_for_session(
            NativePortableDrawRequest {
                focus_xyz: None,
                orientation: None,
                origin_xyz: [0, 0, 0],
                extent_xyz: [1, 1, 1],
                width: 32,
                height: 24,
                orbit_x: 0,
                orbit_y: 0,
                zoom: 1.0,
            },
            &session,
        )
        .unwrap();
        let scene = palace_dvr_scene_from_native_camera(&packet).unwrap();
        let palace = palace_portable_scene_camera_draw_on_adapter(&session, &scene)
            .expect("this host has an eligible WGPU adapter");

        // A framed camera must contain both kinds of pixel, so the degenerate transparent-ray
        // admission is genuinely exercised here rather than only in the core fixtures.
        let hit = palace
            .first_opacity_distance
            .iter()
            .position(|distance| distance.is_finite() && *distance > 0.0)
            .expect("the admitted fixture camera must opacify at least one pixel");
        let miss = palace
            .first_opacity_distance
            .iter()
            .position(|distance| *distance == f32::INFINITY)
            .expect("the admitted fixture camera must have at least one ray miss the scene");

        // Routing: a hit pixel, a missed pixel and both frame edges resolve to the Palace word.
        // Each call re-renders the frame, so this samples rather than sweeping all of them.
        for index in [hit, miss, 0, palace.first_opacity_distance.len() - 1] {
            assert_eq!(
                portable_scene_pick_depth(&session, &packet, index).unwrap(),
                f64::from(palace.first_opacity_distance[index]),
                "pick depth at pixel {index} did not come from the Palace scene attachment"
            );
        }

        // Behaviour: straddle the first-opacity surface of a pixel that actually hit the volume.
        let index = hit;
        let depth = portable_scene_pick_depth(&session, &packet, index).unwrap();
        assert!(depth.is_finite() && depth > 0.0);
        let ray = packet.rays[index];
        let at = |factor: f64| -> [f64; 3] {
            std::array::from_fn(|axis| {
                f64::from(ray.origin_world[axis])
                    + f64::from(ray.direction_world[axis]) * depth * factor
            })
        };
        let front = Annotation::new(
            newvolim_scene::AnnotationId(7),
            "front",
            newvolim_scene::AnnotationGeometry::Point(at(0.5)),
            [255, 216, 72],
        )
        .unwrap();
        let behind = Annotation::new(
            newvolim_scene::AnnotationId(9),
            "behind",
            newvolim_scene::AnnotationGeometry::Point(at(1.5)),
            [255, 216, 72],
        )
        .unwrap();
        let pick_ray =
            newvolim_render::PickRay::new(ray.origin_world, ray.direction_world).unwrap();
        let hit = depth_aware_annotation_pick(&[front.clone(), behind.clone()], pick_ray, depth)
            .unwrap()
            .expect("an annotation in front of the first-opacity surface must be selectable");
        assert_eq!(hit.annotation_id, 7);
        assert_eq!(
            depth_aware_annotation_pick(&[behind], pick_ray, depth).unwrap(),
            None,
            "an annotation behind the Palace first-opacity surface must stay occluded"
        );
    }

    /// The ordered-scene pick occludes behind, and admits in front of, the surface of the frame
    /// the scene route displays — the demand-driven frame, read through the same
    /// `scene_route_frame` the render command uses.
    #[test]
    #[ignore = "requires a local WGPU adapter"]
    fn native_portable_scene_picker_uses_ordered_scene_renderer_depth() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        // 128x96 at zoom 0.5 selects level zero on the corrected camera; at the coarsest level
        // every ray's first sample contributes, leaving no room in front of the surface.
        let draw = NativePortableDrawRequest {
            focus_xyz: None,
            orientation: None,
            origin_xyz: [2, 2, 0],
            extent_xyz: [1, 1, 1],
            width: 128,
            height: 96,
            orbit_x: 0,
            orbit_y: 0,
            zoom: 0.5,
        };
        let frame = scene_route_frame(&session, draw).unwrap();
        assert_eq!(frame.renderer, RouteRenderer::Demand);
        let (index, origin, direction, near, surface, far) = roomiest_pixel(
            frame.rays.len(),
            |pixel| (frame.rays[pixel].origin, frame.rays[pixel].direction),
            |pixel| f64::from(frame.attachments.first_opacity_distance[pixel]),
        );
        let request = NativePortableScenePickRequest {
            draw,
            x: (index % 128) as u32,
            y: (index / 128) as u32,
        };

        let behind = place_on_ray(
            &mut session,
            "behind",
            origin,
            direction,
            surface + (far - surface) / 2.0,
        );
        assert_eq!(
            pick_native_portable_scene_annotation_for_session(request, &session).unwrap(),
            None,
            "an annotation behind the first-opacity surface must be occluded"
        );
        let front_distance = near + (surface - near) / 2.0;
        let front = place_on_ray(&mut session, "front", origin, direction, front_distance);
        assert_ne!(front, behind);
        let hit = pick_native_portable_scene_annotation_for_session(request, &session)
            .unwrap()
            .expect("an annotation in front of the first-opacity surface must be selectable");
        assert_eq!(hit.annotation_id, front);
        assert!((hit.distance - front_distance).abs() < 0.5);
    }

    /// The scene display is the demand-driven frame over the whole level; the region-bounded
    /// static packet the picker used to read has no volume outside its chunk. On a ray where
    /// the displayed frame finds volume and the one-chunk packet finds none, an annotation
    /// behind the displayed surface must be occluded — the old pick would have found it.
    #[test]
    #[ignore = "requires a local WGPU adapter"]
    fn scene_pick_is_occluded_by_the_displayed_demand_frame_not_the_region_packet() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        // 128x96 at zoom 0.5 selects level zero on the corrected camera; at the coarsest level
        // every ray's first sample contributes, leaving no room in front of the surface.
        let draw = NativePortableDrawRequest {
            focus_xyz: None,
            orientation: None,
            origin_xyz: [2, 2, 0],
            extent_xyz: [1, 1, 1],
            width: 128,
            height: 96,
            orbit_x: 0,
            orbit_y: 0,
            zoom: 0.5,
        };
        let displayed = scene_route_frame(&session, draw).unwrap();
        assert_eq!(displayed.renderer, RouteRenderer::Demand);
        let packet = native_portable_scene_camera_draw_for_session(draw, &session).unwrap();
        let scene = palace_dvr_scene_from_native_camera(&packet).unwrap();
        let region_only = palace_portable_scene_camera_draw_on_adapter(&session, &scene)
            .expect("this host has an eligible WGPU adapter");

        let mut best: Option<(usize, f64, f64, f64, f64)> = None;
        for pixel in 0..displayed.rays.len() {
            let shown = f64::from(displayed.attachments.first_opacity_distance[pixel]);
            if !shown.is_finite() || region_only.first_opacity_distance[pixel].is_finite() {
                continue;
            }
            let ray = displayed.rays[pixel];
            let Some((near, far)) = fixture_box_crossing(ray.origin, ray.direction) else {
                continue;
            };
            let room = (shown - near).min(far - shown);
            if best.is_none_or(|(_, _, _, _, current)| room > current) {
                best = Some((pixel, near, shown, far, room));
            }
        }
        let (index, near, shown, far, room) =
            best.expect("the displayed frame must find volume the one-chunk packet does not");
        assert!(
            room >= 0.02,
            "no such ray has 0.02 um of room (best {room})"
        );
        let ray = displayed.rays[index];
        let request = NativePortableScenePickRequest {
            draw,
            x: (index % 128) as u32,
            y: (index / 128) as u32,
        };
        let behind = place_on_ray(
            &mut session,
            "behind",
            ray.origin,
            ray.direction,
            shown + (far - shown) / 2.0,
        );
        assert_eq!(
            pick_native_portable_scene_annotation_for_session(request, &session).unwrap(),
            None,
            "occluded by the displayed surface at {shown}; the region packet saw no volume here"
        );
        let front_distance = near + (shown - near) / 2.0;
        let front = place_on_ray(
            &mut session,
            "front",
            ray.origin,
            ray.direction,
            front_distance,
        );
        assert_ne!(front, behind);
        let hit = pick_native_portable_scene_annotation_for_session(request, &session)
            .unwrap()
            .expect("visible in front of the displayed surface");
        assert_eq!(hit.annotation_id, front);
    }

    /// The scene render command, fed the request shape the webview builds, returns the payload
    /// the webview's validator accepts (final, sRGB RGBA8, paired `rayDistanceF32` PFM of the
    /// frame's extent), and its depth is the route frame's — the surface the pick command reads.
    #[test]
    #[ignore = "requires a local WGPU adapter"]
    fn scene_render_command_payload_is_the_webview_contract_over_the_route_frame() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        session
            .add_point_annotation("marker", [64, 64, 16])
            .unwrap();
        // What `newvolimNativePortableDrawRequest` produces: a chunk region (irrelevant to the
        // demand-driven frame) plus the canvas extent and camera.
        let request = NativePortableDrawRequest {
            focus_xyz: None,
            orientation: None,
            origin_xyz: [1, 1, 1],
            extent_xyz: [2, 2, 2],
            width: 96,
            height: 64,
            orbit_x: 5,
            orbit_y: -3,
            zoom: 1.1,
        };
        let payload =
            render_native_portable_scene_camera_draw_for_session(request, &session).unwrap();
        assert_eq!(
            (payload.mime_type, payload.width, payload.height),
            ("image/png", 96, 64)
        );
        assert_eq!(payload.progress, FrameProgress::Final);
        assert_eq!(payload.target.depth, DepthAttachment::RayDistanceF32);
        assert_eq!(payload.target.color_format, ColorFormat::Rgba8Unorm);
        assert_eq!(payload.target.color_encoding, ColorEncoding::Srgb);
        assert!(payload.data_url.starts_with("data:image/png;base64,"));
        let pfm = STANDARD
            .decode(
                payload
                    .ray_distance_pfm_base64
                    .expect("scene payload carries the PFM"),
            )
            .unwrap();
        // PFM as `palace_png` writes it: header, then rows bottom-to-top, little-endian f32.
        let header = b"Pf\n96 64\n-1.0\n";
        assert!(pfm.starts_with(header));
        let body = &pfm[header.len()..];
        assert_eq!(body.len(), 96 * 64 * 4);
        let mut distances = body
            .chunks_exact(4)
            .map(|word| f32::from_le_bytes([word[0], word[1], word[2], word[3]]))
            .collect::<Vec<_>>()
            .chunks_exact(96)
            .rev()
            .flat_map(|row| row.to_vec())
            .collect::<Vec<_>>();
        let frame = scene_route_frame(&session, request).unwrap();
        assert_eq!(frame.renderer, RouteRenderer::Demand);
        assert_eq!(
            distances.len(),
            frame.attachments.first_opacity_distance.len()
        );
        assert_eq!(distances, frame.attachments.first_opacity_distance);
        assert!(distances.iter().any(|distance| distance.is_finite()));
        distances.clear();
    }

    /// The convention, stated as an invariant: the position an annotation is stored at for voxel
    /// `i` (`voxel_to_world`, NGFF's `translation + i × scale`) is the *centre* of the cell the
    /// layer box assigns to voxel `i` — so the sampling rule `floor((p - min) / extent × dims)`
    /// reads voxel `i` there, on every axis, at any page origin, under anisotropic scale and
    /// translation. A corner-based box puts it on the cell's edge instead.
    #[test]
    fn layer_world_box_centres_each_voxel_on_its_annotation_position() {
        let transform =
            newvolim_scene::LayerTransform::new([0.26, 0.5, 0.29], [10.0, -3.0, 7.25]).unwrap();
        let origin = [5_u64, 0, 12];
        let dimensions = [8_u32, 3, 4];
        let (minimum, maximum) = layer_world_box(transform, origin, dimensions);
        let corner = transform.voxel_to_world(origin.map(|v| v as f64 - 0.5));
        for axis in 0..3 {
            assert!((f64::from(minimum[axis]) - corner[axis]).abs() < 1e-5);
        }
        for x in 0..u64::from(dimensions[0]) {
            for y in 0..u64::from(dimensions[1]) {
                for z in 0..u64::from(dimensions[2]) {
                    let voxel = [origin[0] + x, origin[1] + y, origin[2] + z];
                    let placed = transform.voxel_to_world(voxel.map(|v| v as f64));
                    for (axis, local) in [x, y, z].into_iter().enumerate() {
                        let cell = (placed[axis] - f64::from(minimum[axis]))
                            / f64::from(maximum[axis] - minimum[axis])
                            * f64::from(dimensions[axis]);
                        assert!(
                            (cell - (local as f64 + 0.5)).abs() < 1e-4,
                            "voxel {voxel:?} axis {axis}: annotation position falls at cell \
                             coordinate {cell}, not the centre of cell {local}"
                        );
                    }
                }
            }
        }
    }

    /// The channel-state transfer is the table the demand route classifies with: below the
    /// window nothing, at the window's end full opacity scaled by the channel's opacity, the
    /// channel's colour throughout.
    #[test]
    fn channel_state_transfer_maps_window_and_opacity_to_the_table() {
        let state = ChannelState {
            enabled: true,
            color_srgb: [10, 200, 30],
            window: ChannelWindow::new(1000.0, 3000.0).unwrap(),
            opacity: 0.5,
            inverted: false,
            volume_mode: newvolim_scene::ChannelVolumeMode::Volume,
            isosurface_value: 2000.0,
        };
        let transfer = palace_transfer_from_channel_state(&state).unwrap();
        assert_eq!((transfer.min(), transfer.max()), (1000.0, 3000.0));
        assert_eq!(transfer.classify(999.0), [10, 200, 30, 0]);
        assert_eq!(transfer.classify(1000.0), [10, 200, 30, 0]);
        assert_eq!(transfer.classify(2000.0)[3], 64);
        assert_eq!(transfer.classify(3000.0), [10, 200, 30, 127]);
        assert_eq!(transfer.classify(60000.0), [10, 200, 30, 127]);
        let mut degenerate = state;
        degenerate.window = ChannelWindow {
            start: 5.0,
            end: 5.0,
        };
        assert!(palace_transfer_from_channel_state(&degenerate).is_err());
    }

    /// Channel edits change what the demand route displays: zero opacity empties the frame and
    /// its first-opacity surface, and a raised window start finds less volume than the default.
    #[test]
    #[ignore = "requires a local WGPU adapter"]
    fn channel_state_drives_the_displayed_demand_frame() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let request = NativePortableDrawRequest {
            focus_xyz: None,
            orientation: None,
            origin_xyz: [0, 0, 0],
            extent_xyz: [1, 1, 1],
            width: 64,
            height: 48,
            orbit_x: 0,
            orbit_y: 0,
            zoom: 1.0,
        };
        let hits = |frame: &palace_core::gpu::PortableFrameAttachments| {
            frame
                .first_opacity_distance
                .iter()
                .filter(|distance| distance.is_finite())
                .count()
        };
        let layer = newvolim_scene::LayerId(session.layer_channels()[0].layer_id);
        let default_frame = render_demand_driven_scene_camera_draw(&session, request).unwrap();
        let default_hits = hits(&default_frame);
        assert!(default_hits > 0);

        let mut state = ChannelState {
            enabled: true,
            color_srgb: [255, 51, 85],
            window: ChannelWindow::new(0.0, 65535.0).unwrap(),
            opacity: 0.0,
            inverted: false,
            volume_mode: newvolim_scene::ChannelVolumeMode::Volume,
            isosurface_value: 32767.5,
        };
        session.set_channel_state(layer, 0, state.clone()).unwrap();
        let transparent = render_demand_driven_scene_camera_draw(&session, request).unwrap();
        assert_eq!(
            hits(&transparent),
            0,
            "zero opacity must leave no first-opacity surface"
        );
        assert!(transparent.rgba.chunks_exact(4).all(|pixel| pixel[3] == 0));

        state.opacity = 1.0;
        state.window = ChannelWindow::new(20000.0, 65535.0).unwrap();
        session.set_channel_state(layer, 0, state).unwrap();
        let raised = render_demand_driven_scene_camera_draw(&session, request).unwrap();
        assert!(
            hits(&raised) < default_hits,
            "a window starting at 20000 must find less volume than [0, 65535]: {} against {default_hits}",
            hits(&raised)
        );
    }

    /// A second image layer reads its own dataset and is rendered in its own box. The
    /// two-channel gradient fixture (16x16x8 voxels at 0.25x0.25x0.5 um) sits in the corner of
    /// the cells fixture's box; with the cells layer silenced (opacity 0, which leaves it in
    /// the scene) the demand frame's first-opacity surface exists exactly on rays that cross
    /// the gradient's box, and its colour is the gradient channels' own.
    ///
    /// Adding a layer also changes the scene-wide step (the finest layer's) and the union box,
    /// so a byte comparison against the one-layer frame would differ on every ray for reasons
    /// that have nothing to do with compositing; the silenced-layer frame is the exact test.
    #[test]
    #[ignore = "requires a local WGPU adapter"]
    fn demand_scene_renders_a_second_layer_from_its_own_dataset_in_its_own_box() {
        let cells = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let gradient = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/two-channel-gradient.ome.zarr");
        let mut session = LocalSession::default();
        session.open_local_omezarr(&cells).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let first = newvolim_scene::LayerId(session.layer_channels()[0].layer_id);
        let second = session.add_portable_image_layer(&gradient).unwrap();
        let mut silent = session
            .layer_render_plan(LayerRenderLimits::new(4, 4))
            .unwrap()
            .image_layers[0]
            .channels[0]
            .state
            .clone();
        silent.opacity = 0.0;
        session.set_channel_state(first, 0, silent).unwrap();
        let request = NativePortableDrawRequest {
            focus_xyz: None,
            orientation: None,
            origin_xyz: [0; 3],
            extent_xyz: [1; 3],
            width: 128,
            height: 96,
            orbit_x: 30,
            orbit_y: -20,
            // Pulled back (zoom above one moves the eye out) so the whole cells box, corner
            // included, is in the frame.
            zoom: 1.5,
        };
        let (frame, rays) = demand_driven_scene_camera_draw_with_rays(&session, request).unwrap();
        let transform = session.portable_layer_level_transform(second, 0).unwrap();
        let (minimum, maximum) = layer_world_box(transform, [0; 3], [16, 16, 8]);
        let mut crossing = 0_usize;
        let mut hits = 0_usize;
        for pixel in 0..rays.len() {
            let crosses = rays[pixel]
                .clipped_to_aabb(minimum, maximum)
                .is_some_and(|clipped| clipped.far() > clipped.near());
            crossing += usize::from(crosses);
            let depth = frame.first_opacity_distance[pixel];
            let colour = &frame.rgba[pixel * 4..pixel * 4 + 4];
            if depth.is_finite() {
                hits += 1;
                assert!(crosses, "pixel {pixel} has a surface at {depth} but its ray misses the second layer's box");
                // Red ramps along x, green along y; the silenced cells layer adds no blue.
                assert!(
                    colour[3] > 0 && colour[2] == 0 && (colour[0] > 0 || colour[1] > 0),
                    "pixel {pixel}: {colour:?}"
                );
            } else {
                assert_eq!(colour[3], 0, "pixel {pixel} has colour without a surface");
            }
        }
        assert!(crossing > 0, "the camera must see the second layer's box");
        // The gradient is zero along its first column and row, so not every crossing ray finds
        // volume; most do.
        assert!(
            hits * 2 >= crossing,
            "{hits} hits on {crossing} crossing rays"
        );
        // And this is the scene route's frame — what the desktop and server display.
        let route = scene_route_frame(&session, request).unwrap();
        assert_eq!(route.renderer, RouteRenderer::Demand);
        assert_eq!(
            route.attachments.first_opacity_distance,
            frame.first_opacity_distance
        );
    }

    /// CPU oracle for picking against a route frame: the pixel's own ray and its own depth,
    /// `+infinity` occluding nothing, and out-of-frame pixels refused.
    #[test]
    fn pick_in_route_frame_uses_the_pixels_own_ray_and_depth() {
        let frame = RouteFrame {
            attachments: palace_core::gpu::PortableFrameAttachments::new(
                2,
                1,
                vec![0; 8],
                vec![5.0, f32::INFINITY],
            )
            .unwrap(),
            rays: vec![
                newvolim_render::PickRay::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0]).unwrap(),
                newvolim_render::PickRay::new([0.0, 10.0, 0.0], [1.0, 0.0, 0.0]).unwrap(),
            ],
            renderer: RouteRenderer::Native,
        };
        let point = |id: u64, at: [f64; 3]| {
            Annotation::new(
                newvolim_scene::AnnotationId(id),
                "p",
                newvolim_scene::AnnotationGeometry::Point(at),
                [255, 216, 72],
            )
            .unwrap()
        };
        let near = point(1, [3.0, 0.0, 0.0]);
        let behind = point(2, [7.0, 0.0, 0.0]);
        let other_row = point(3, [7.0, 10.0, 0.0]);
        let all = [near.clone(), behind.clone(), other_row.clone()];
        let hit = pick_in_route_frame(&frame, 0, &all).unwrap().unwrap();
        assert_eq!((hit.annotation_id, hit.distance), (1, 3.0));
        assert_eq!(pick_in_route_frame(&frame, 0, &[behind]).unwrap(), None);
        let hit = pick_in_route_frame(&frame, 1, &all).unwrap().unwrap();
        assert_eq!((hit.annotation_id, hit.distance), (3, 7.0));
        assert!(pick_in_route_frame(&frame, 2, &all).is_err());
    }

    /// Place a point annotation exactly on a physical world ray at `distance` from its origin
    /// and return its id. The point is not rounded to a voxel: the pick tests reason about
    /// distances of hundredths of a micron either side of a first-opacity surface, and the pick
    /// itself compares the exact closest-approach distance against the frame's `f32` depth.
    fn place_on_ray(
        session: &mut LocalSession,
        label: &str,
        origin: [f64; 3],
        direction: [f64; 3],
        distance: f64,
    ) -> u64 {
        let physical = std::array::from_fn(|axis| origin[axis] + direction[axis] * distance);
        session
            .add_point_annotation_physical(label, physical)
            .unwrap()
            .id
            .0
    }

    /// Entry and exit distances of a physical world ray through the fixture's level-zero box:
    /// 128x128x32 voxels at 0.26x0.26x0.29 um with no translation, voxel-centred (half a voxel
    /// either side of the first and last voxel positions), as `layer_world_box` builds it.
    fn fixture_box_crossing(origin: [f64; 3], direction: [f64; 3]) -> Option<(f64, f64)> {
        let spacing = [0.26, 0.26, 0.29];
        let minimum = spacing.map(|s| -0.5 * s);
        let maximum = [127.5 * 0.26, 127.5 * 0.26, 31.5 * 0.29];
        let mut near = 0.0_f64;
        let mut far = f64::INFINITY;
        for axis in 0..3 {
            if direction[axis].abs() < 1e-12 {
                if origin[axis] < minimum[axis] || origin[axis] > maximum[axis] {
                    return None;
                }
                continue;
            }
            let first = (minimum[axis] - origin[axis]) / direction[axis];
            let second = (maximum[axis] - origin[axis]) / direction[axis];
            near = near.max(first.min(second));
            far = far.min(first.max(second));
        }
        (far >= near).then_some((near, far))
    }

    /// The pixel whose ray leaves the most room on both sides of the route's first-opacity
    /// surface inside the fixture box, with that ray and its entry/surface/exit distances. The
    /// annotations are placed exactly on the ray at half the room, so the margin against the
    /// surface is half the room; 0.02 um of room keeps that margin three orders above the
    /// `f32` depth's resolution at these distances. Little room is the fixture's nature: its
    /// volume begins at the entry face on nearly every ray, so a route sampling every 0.13 um
    /// puts its surface 0.065 um in, and the server's saturating transfer under a voxel.
    fn roomiest_pixel(
        pixels: usize,
        ray: impl Fn(usize) -> ([f64; 3], [f64; 3]),
        depth: impl Fn(usize) -> f64,
    ) -> (usize, [f64; 3], [f64; 3], f64, f64, f64) {
        let mut best: Option<(usize, [f64; 3], [f64; 3], f64, f64, f64, f64)> = None;
        for pixel in 0..pixels {
            let surface = depth(pixel);
            if !surface.is_finite() {
                continue;
            }
            let (origin, direction) = ray(pixel);
            let Some((near, far)) = fixture_box_crossing(origin, direction) else {
                continue;
            };
            let room = (surface - near).min(far - surface);
            if best.is_none_or(|current| room > current.6) {
                best = Some((pixel, origin, direction, near, surface, far, room));
            }
        }
        let (pixel, origin, direction, near, surface, far, room) =
            best.expect("the fixture camera must find volume on at least one ray");
        assert!(
            room >= 0.02,
            "no ray has 0.02 um of room on both sides of its surface (best {room})"
        );
        (pixel, origin, direction, near, surface, far)
    }

    /// The legacy pick against the server's own Vulkan frame: its paired attachment occludes an
    /// annotation behind the first-opacity surface and admits one in front, at the pixel the
    /// annotation projects to.
    ///
    /// This asserted `None`, which every camera and depth defect found on 2026-09-19 satisfied.
    /// Now that the depth is real and eye-relative and the NGFF bridge takes the physical Palace
    /// ray into the annotation frame, it pins the contract instead.
    #[test]
    fn fixture_native_pick_uses_the_paired_palace_depth_and_ngff_bridge() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        let root = session
            .dataset_root()
            .expect("open must retain dataset root");
        let size = FrameSize::new(32, 24).unwrap();
        let controls = CameraControls::default();
        let attachments = render_local_zarr_with_camera_attachments(&root, size, controls).unwrap();
        let depth = attachments
            .ray_distance()
            .expect("fixture render must supply paired Palace depth");
        let palace_rays = palace_frame::camera_rays_for_local_zarr(&root, size, controls).unwrap();
        let physical_rays = palace_rays
            .iter()
            .map(|ray| {
                let bridged = session
                    .palace_ray_to_physical(ray.origin.map(f64::from), ray.direction.map(f64::from))
                    .unwrap();
                // Palace's frame is already physical, so the bridge's unit factor is one.
                assert!((bridged.physical_distance_per_palace_unit - 1.0).abs() < 1e-6);
                (bridged.ray.origin, bridged.ray.direction)
            })
            .collect::<Vec<_>>();
        let (index, origin, direction, near, surface, far) = roomiest_pixel(
            physical_rays.len(),
            |pixel| physical_rays[pixel],
            |pixel| f64::from(depth.distances()[pixel]),
        );
        let pixel = [(index % 32) as u32, (index / 32) as u32];

        let behind = place_on_ray(
            &mut session,
            "behind",
            origin,
            direction,
            surface + (far - surface) / 2.0,
        );
        assert_eq!(
            pick_local_dataset_annotation(&session, &root, size, controls, pixel, depth).unwrap(),
            None,
            "an annotation behind the first-opacity surface must be occluded"
        );
        let front_distance = near + (surface - near) / 2.0;
        let front = place_on_ray(&mut session, "front", origin, direction, front_distance);
        assert_ne!(front, behind);
        let hit = pick_local_dataset_annotation(&session, &root, size, controls, pixel, depth)
            .unwrap()
            .expect("an annotation in front of the first-opacity surface must be selectable");
        assert_eq!(hit.annotation_id, front);
        assert!(
            (hit.distance - front_distance).abs() < 0.5,
            "picked at {} for an annotation placed at {front_distance}",
            hit.distance
        );
    }

    #[test]
    fn depth_cache_requires_an_exact_frame_tuple() {
        let root = PathBuf::from("dataset-a");
        let size = FrameSize::new(2, 1).unwrap();
        let controls = CameraControls::default();
        let depth = palace_png::RayDistanceFrame::new(2, 1, vec![1.0, f32::INFINITY]).unwrap();
        let mut cache = PickableDepthCache::default();
        cache.replace(root.clone(), size, controls, Some(&depth));

        assert_eq!(cache.depth_for(&root, size, controls), Some(depth));
        assert!(cache
            .depth_for(&root, FrameSize::new(1, 2).unwrap(), controls)
            .is_none());
        assert!(cache
            .depth_for(
                &root,
                size,
                CameraControls {
                    orbit_delta: [1, 0],
                    ..controls
                },
            )
            .is_none());
        assert!(cache
            .depth_for(Path::new("dataset-b"), size, controls)
            .is_none());
    }

    #[test]
    fn fixture_palace_attachment_reaches_the_native_depth_aware_payload() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let attachments = render_local_zarr_with_camera_attachments(
            root,
            FrameSize::new(32, 24).unwrap(),
            CameraControls::default(),
        )
        .unwrap();
        let payload = FramePayload::palace_attachments(attachments).unwrap();
        assert_eq!((payload.width, payload.height), (32, 24));
        assert_eq!(payload.target.depth, DepthAttachment::RayDistanceF32);
        let pfm = payload
            .ray_distance_pfm_base64
            .expect("fixture render must preserve the paired Palace PFM");
        assert!(STANDARD
            .decode(pfm)
            .unwrap()
            .starts_with(b"Pf\n32 24\n-1.0\n"));
    }

    /// With its only image layer hidden, a session still answers every view: the browser plan
    /// carries the camera and no layers, the 3D frame is the background with markers splatted
    /// at the fitted camera's projection, and the 2D reply keeps the dataset geometry.
    #[test]
    fn hidden_image_layers_give_empty_frames_plans_and_slices_with_markers_on_top() {
        use newvolim_residency::points::{MarkerPoint, ProjectionCamera, EMPTY_FRAME_RGBA};
        let dir = tempfile::tempdir().unwrap();
        let root =
            chunked_two_level_store(dir.path(), [(32, 32, 16), (16, 16, 8)], [1, 16, 16, 16]);
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let layer = newvolim_scene::LayerId(session.layer_channels()[0].layer_id);
        assert!(session.has_visible_image_layer());
        session.set_layer_visible(layer, false).unwrap();
        assert!(!session.has_visible_image_layer());
        assert!(!session.layer_channels()[0].visible);
        assert!(session.three_d_unrenderable().is_none());

        let request = NativePortableDrawRequest {
            origin_xyz: [0; 3],
            extent_xyz: [1; 3],
            width: 48,
            height: 40,
            orbit_x: 0,
            orbit_y: 0,
            zoom: 1.0,
            focus_xyz: None,
            orientation: None,
        };
        let plan = demand_scene_plan_only(&session, request, None).unwrap();
        assert!(plan.layers.is_empty() && plan.levels.is_empty());
        assert_eq!((plan.width, plan.height), (48, 40));
        let controls = CameraControls {
            orbit_delta: [0, 0],
            zoom: 1.0,
            focus_xyz: None,
            orientation: None,
        }
        .validate()
        .unwrap();
        let camera = session_marker_camera(&session, controls).unwrap();
        assert_eq!(ProjectionCamera::from(&plan.camera), camera);

        // The volume centre (voxel (15.5, 15.5, 7.5), unit spacing) lands mid-frame.
        let centre = [7.5_f32, 15.5, 15.5];
        let projected = camera.project(centre, 48, 40).unwrap();
        assert!((projected.pixel[0] - 23.5).abs() < 1.0 && (projected.pixel[1] - 19.5).abs() < 1.0);
        let marker = MarkerPoint {
            position_zyx: centre,
            radius_world: 0.0,
            radius_pixels: 3.0,
            rgba: [200, 10, 10, 255],
        };
        let frame = composite_scene_overlays(
            &session,
            request,
            empty_scene_frame(request).unwrap(),
            &newvolim_residency::points::MarkerSet {
                points: vec![marker],
                ..Default::default()
            },
            true,
            false,
        )
        .unwrap();
        let at = |x: f32, y: f32| {
            let index = (y.round() as usize * 48 + x.round() as usize) * 4;
            [
                frame.rgba[index],
                frame.rgba[index + 1],
                frame.rgba[index + 2],
                frame.rgba[index + 3],
            ]
        };
        assert!(at(projected.pixel[0], projected.pixel[1])[0] > 100);
        assert_eq!(at(0.0, 0.0), EMPTY_FRAME_RGBA);
        assert!(
            frame
                .first_opacity_distance
                .iter()
                .all(|value| *value == f32::INFINITY),
            "markers do not become pickable volume depth"
        );

        let (pngs, slices) = portable_orthogonal_slice_pngs_for_view(
            &session,
            Some([40, 3, 2]),
            [20, 10],
            [1.0; 3],
            None,
        )
        .unwrap();
        assert_eq!(slices.voxel_shape_xyz, [32, 32, 16]);
        assert_eq!(slices.crosshair_xyz, [31, 3, 2]);
        assert_eq!(slices.pyramid_shapes_xyz, vec![[32, 32, 16], [16, 16, 8]]);
        assert!(slices
            .planes
            .iter()
            .all(|(w, h, rgba)| (*w, *h) == (20, 10) && rgba.iter().all(|byte| *byte == 0)));
        assert!(pngs.iter().all(|png| png.starts_with(b"\x89PNG")));

        session.set_layer_visible(layer, true).unwrap();
        assert!(!demand_scene_plan_only(&session, request, None)
            .unwrap()
            .layers
            .is_empty());
    }
}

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
