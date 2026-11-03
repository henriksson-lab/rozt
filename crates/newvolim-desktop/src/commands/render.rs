//! Native desktop host. The UI remains the CSR bundle; this crate never renders Leptos SSR.

use std::sync::Mutex;

use super::frame_transport::{FramePayload, OrthogonalPayload};
use newvolim_portable::render::{
    model::{
        desktop_frame_size, AnnotationPickPayload, AnnotationPickRequest, AnnotationPlacement,
        NativePortableDrawRequest, NativePortablePickRequest, NativePortableScenePickRequest,
    },
    overlays::{
        annotation_placements, pick_local_dataset_annotation, project_session_annotation_words,
    },
    payload::{
        direct_route_frame_with_receipt_and_extensions, direct_route_physical_rays,
        render_native_portable_scene_camera_draw_for_session_with_extensions,
    },
    picking::{
        cache_pickable_depth, pick_native_portable_annotation_for_session_with_extensions,
        pick_native_portable_scene_annotation_for_session_with_extensions, PickableDepthCache,
    },
    projection::{
        native_portable_camera_draw_for_session, native_portable_draw_for_session,
        native_portable_scene_camera_draw_for_session, palace_scene_slice_rgba,
        palace_slice_aspect_ratios, palace_slice_payload,
    },
};
use newvolim_portable::session::{LocalSession, SpatialChunkRegion};
use newvolim_render::LayerRenderLimits;
use newvolim_scene::Annotation;
use palace_frame::{
    render_local_zarr_attachments, render_local_zarr_orthogonal_at_png,
    render_local_zarr_orthogonal_png, render_local_zarr_with_camera_attachments,
    render_synthetic_orthogonal_at_png, render_synthetic_orthogonal_png, render_synthetic_png,
    CameraControls,
};

/// One renderer/overlay authority installed by the desktop composition root and shared by render
/// and pick commands. Keeping this in host state prevents the two paths from silently selecting
/// different built-in registries.
pub(crate) struct DesktopRenderExtensions(pub(crate) newvolim_render::RenderExtensions);

impl Default for DesktopRenderExtensions {
    fn default() -> Self {
        Self(newvolim_render::RenderExtensions::new(
            newvolim_render::RendererRegistry::builtin(),
            newvolim_render::OverlayRegistry::builtin(),
        ))
    }
}

#[tauri::command]
pub(crate) fn native_portable_scene_page_admission(
    origin_xyz: [u64; 3],
    extent_xyz: [u32; 3],
    session: tauri::State<'_, Mutex<LocalSession>>,
) -> Result<newvolim_render::NativePortableSceneInput, String> {
    let session = session
        .lock()
        .map_err(|_| "desktop session lock was poisoned".to_owned())?;
    let limits = LayerRenderLimits::new(4, 4);
    let (descriptors, _) = session
        .native_layer_admission(limits)
        .map_err(|error| error.to_string())?;
    let plans = session
        .local_layer_chunk_plan(
            limits,
            SpatialChunkRegion::new(origin_xyz, extent_xyz),
            4_096,
        )
        .map_err(|error| error.to_string())?;
    let loaded = session
        .read_local_layer_chunks(&plans, 16 * 1024 * 1024, 64 * 1024 * 1024)
        .map_err(|error| error.to_string())?;
    session
        .native_portable_scene_page_admission(descriptors, &plans, &loaded)
        .map_err(|error| error.to_string())
}

/// Build the complete trusted scene-camera packet: source admission, Palace camera projection,
/// stable annotation records, and world-ray conversion occur under one desktop session lock.
#[tauri::command]
pub(crate) fn native_portable_scene_camera_draw_admission(
    request: NativePortableDrawRequest,
    session: tauri::State<'_, Mutex<LocalSession>>,
) -> Result<newvolim_render::NativePortableSceneCameraDrawInput, String> {
    let session = session
        .lock()
        .map_err(|_| "desktop session lock was poisoned".to_owned())?;
    native_portable_scene_camera_draw_for_session(request, &session)
}

/// Build one camera-specific native recorder packet. The annotation stream is projected by the
/// trusted host for this exact Palace camera and extent, and travels with the direct-volume
/// admission rather than as an independently replayable webview payload.
#[tauri::command]
pub(crate) fn native_portable_draw_admission(
    request: NativePortableDrawRequest,
    session: tauri::State<'_, Mutex<LocalSession>>,
) -> Result<newvolim_render::NativePortableDrawInput, String> {
    let session = session
        .lock()
        .map_err(|_| "desktop session lock was poisoned".to_owned())?;
    native_portable_draw_for_session(request, &session).map(|(draw, _, _)| draw)
}

/// Build the full portable camera packet. Palace's fitted per-pixel rays are converted from its
/// raw ZYX array order to the direct portable volume's XYZ order, preserving the same camera
/// that projected the annotation records.
#[tauri::command]
pub(crate) fn native_portable_camera_draw_admission(
    request: NativePortableDrawRequest,
    session: tauri::State<'_, Mutex<LocalSession>>,
) -> Result<newvolim_render::NativePortableCameraDrawInput, String> {
    let session = {
        let session = session
            .lock()
            .map_err(|_| "desktop session lock was poisoned".to_owned())?;
        session.clone()
    };
    native_portable_camera_draw_for_session(request, &session)
}

/// Render the three linked panes directly from the crosshair-selected bounded portable page
/// admission. Inputs outside the selected resident box return an error so the caller can retain
/// the established full-volume Palace route instead of rendering a misleading slice.
#[tauri::command]
pub(crate) fn render_native_portable_orthogonal(
    request: NativePortableDrawRequest,
    x: u32,
    y: u32,
    z: u32,
    session: tauri::State<'_, Mutex<LocalSession>>,
) -> Result<OrthogonalPayload, String> {
    let (draw, voxel_origin_xyz) = {
        let session = session
            .lock()
            .map_err(|_| "desktop session lock was poisoned".to_owned())?;
        let (draw, _, origin) = native_portable_draw_for_session(request, &session)?;
        (draw, origin)
    };
    // The portable slice routes share this session's WGPU device; clone the handle rather than
    // holding the session lock across rendering.
    let slice_session = {
        let session = session
            .lock()
            .map_err(|_| "desktop session lock was poisoned".to_owned())?;
        session.clone()
    };
    let local = std::array::from_fn(|axis| {
        u64::from([x, y, z][axis])
            .checked_sub(voxel_origin_xyz[axis])
            .and_then(|value| u32::try_from(value).ok())
            .ok_or_else(|| "crosshair is outside the admitted portable slice viewport".to_owned())
    });
    let [local_x, local_y, local_z] = local;
    let local = [local_x?, local_y?, local_z?];
    if local
        .iter()
        .zip(draw.volume.dimensions_xyz)
        .any(|(&coordinate, dimension)| coordinate >= dimension)
    {
        return Err("crosshair is outside the admitted portable slice viewport".into());
    }
    let volume = &draw.volume;
    Ok(OrthogonalPayload {
        xy: palace_slice_payload(&slice_session, volume, 2, local[2])?.into(),
        xz: palace_slice_payload(&slice_session, volume, 1, local[1])?.into(),
        yz: palace_slice_payload(&slice_session, volume, 0, local[0])?.into(),
        aspect_ratios: palace_slice_aspect_ratios(volume),
        viewport_origin_xyz: Some(voxel_origin_xyz),
        viewport_dimensions_xyz: Some(volume.dimensions_xyz),
    })
}

/// Render the admitted native portable packet. The webview receives an encoded frame and paired
/// first-opacity attachment, never a backend-specific GPU handle or an untrusted depth surface.
#[tauri::command]
pub(crate) fn render_native_portable_camera_draw(
    request: NativePortableDrawRequest,
    session: tauri::State<'_, Mutex<LocalSession>>,
    extensions: tauri::State<'_, DesktopRenderExtensions>,
) -> Result<FramePayload, String> {
    let owned = {
        let session = session
            .lock()
            .map_err(|_| "desktop session lock was poisoned".to_owned())?;
        session.clone()
    };
    let packet = native_portable_camera_draw_for_session(request, &owned)?;
    let rays = direct_route_physical_rays(&owned, &packet)?;
    let (frame, _receipt) = direct_route_frame_with_receipt_and_extensions(
        &owned,
        &packet,
        &rays,
        &extensions.inner().0,
    )?;
    FramePayload::portable_frame_attachments(frame.attachments)
}

/// Render the trusted multi-layer scene packet and return the same bounded colour/depth payload
/// as the direct recorder route.
#[tauri::command]
pub(crate) fn render_native_portable_scene_camera_draw(
    request: NativePortableDrawRequest,
    session: tauri::State<'_, Mutex<LocalSession>>,
    extensions: tauri::State<'_, DesktopRenderExtensions>,
) -> Result<FramePayload, String> {
    let session = session
        .lock()
        .map_err(|_| "desktop session lock was poisoned".to_owned())?;
    render_native_portable_scene_camera_draw_for_session_with_extensions(
        request,
        &session,
        &extensions.inner().0,
    )
    .map(Into::into)
}

/// Render ordered scene layers as linked portable panes. The compositor nearest-samples each
/// axis-aligned layer at the reference layer's physical voxel centers; unrepresentable scene
/// admissions still return an error so callers can retain the Palace slice route.
#[tauri::command]
pub(crate) fn render_native_portable_scene_orthogonal(
    request: NativePortableDrawRequest,
    x: u32,
    y: u32,
    z: u32,
    session: tauri::State<'_, Mutex<LocalSession>>,
) -> Result<OrthogonalPayload, String> {
    let scene = {
        let session = session
            .lock()
            .map_err(|_| "desktop session lock was poisoned".to_owned())?;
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
        session
            .native_portable_scene_page_admission(descriptors, &plans, &loaded)
            .map_err(|error| error.to_string())?
    };
    let first = scene
        .layers
        .first()
        .ok_or_else(|| "portable Palace scene slice has no layers".to_owned())?;
    let local = std::array::from_fn(|axis| {
        u64::from([x, y, z][axis])
            .checked_sub(first.voxel_origin_xyz[axis])
            .and_then(|value| u32::try_from(value).ok())
            .filter(|&value| value < first.dimensions_xyz[axis])
            .ok_or_else(|| "crosshair is outside the admitted portable scene viewport".to_owned())
    });
    let [local_x, local_y, local_z] = local;
    let local = [local_x?, local_y?, local_z?];
    let encode = |axis, index| {
        let (width, height, rgba) = palace_scene_slice_rgba(&scene, axis, index)?;
        let frame =
            palace_png::RgbaFrame::new(width, height, rgba).map_err(|error| error.to_string())?;
        Ok::<FramePayload, String>(FramePayload::png(
            width,
            height,
            palace_png::encode_rgba(&frame),
        ))
    };
    let volume = newvolim_render::NativePortableVolumeInput {
        frame: scene.frame.clone(),
        dimensions_xyz: first.dimensions_xyz,
        scalar_type: first.scalar_type,
        channels: first.channels.clone(),
    };
    Ok(OrthogonalPayload {
        xy: encode(2, local[2])?,
        xz: encode(1, local[1])?,
        yz: encode(0, local[0])?,
        aspect_ratios: palace_slice_aspect_ratios(&volume),
        viewport_origin_xyz: Some(first.voxel_origin_xyz),
        viewport_dimensions_xyz: Some(first.dimensions_xyz),
    })
}

/// Pick an annotation against a freshly recorded native-portable frame. Re-recording avoids
/// accepting a browser-owned depth sidecar and makes the camera/volume/annotation tuple exact.
#[tauri::command]
pub(crate) fn pick_native_portable_annotation(
    request: NativePortablePickRequest,
    session: tauri::State<'_, Mutex<LocalSession>>,
    extensions: tauri::State<'_, DesktopRenderExtensions>,
) -> Result<Option<AnnotationPickPayload>, String> {
    let session = session
        .lock()
        .map_err(|_| "desktop session lock was poisoned".to_owned())?;
    pick_native_portable_annotation_for_session_with_extensions(
        request,
        &session,
        &extensions.inner().0,
    )
}

/// Pick an annotation against a newly rendered ordered portable scene. Scene DVR rays and
/// first-opacity distances are physical world units, so no single-layer voxel conversion or
/// browser-provided depth may enter this path.
#[tauri::command]
pub(crate) fn pick_native_portable_scene_annotation(
    request: NativePortableScenePickRequest,
    session: tauri::State<'_, Mutex<LocalSession>>,
    extensions: tauri::State<'_, DesktopRenderExtensions>,
) -> Result<Option<AnnotationPickPayload>, String> {
    let session = session
        .lock()
        .map_err(|_| "desktop session lock was poisoned".to_owned())?;
    pick_native_portable_scene_annotation_for_session_with_extensions(
        request,
        &session,
        &extensions.inner().0,
    )
}

#[tauri::command]
pub(crate) fn delete_annotation(
    id: u64,
    session: tauri::State<'_, Mutex<LocalSession>>,
) -> Result<Annotation, String> {
    let mut session = session
        .lock()
        .map_err(|_| "desktop session lock was poisoned".to_owned())?;
    session
        .remove_annotation(newvolim_scene::AnnotationId(id))
        .map_err(|error| error.to_string())
}

/// Explicit user-selected export; no automatic background write is performed.
#[tauri::command]
pub(crate) fn export_annotations(
    path: String,
    session: tauri::State<'_, Mutex<LocalSession>>,
) -> Result<(), String> {
    let session = session
        .lock()
        .map_err(|_| "desktop session lock was poisoned".to_owned())?;
    session
        .export_annotations(path)
        .map_err(|error| error.to_string())
}

/// Import is dataset-bound and validated by [`LocalSession`] before it replaces scene state.
#[tauri::command]
pub(crate) fn import_annotations(
    path: String,
    session: tauri::State<'_, Mutex<LocalSession>>,
) -> Result<Vec<AnnotationPlacement>, String> {
    let mut session = session
        .lock()
        .map_err(|_| "desktop session lock was poisoned".to_owned())?;
    session
        .import_annotations(path)
        .map_err(|error| error.to_string())?;
    Ok(annotation_placements(&session))
}

/// Append a physical annotation document without replacing existing review annotations.
#[tauri::command]
pub(crate) fn merge_annotations(
    path: String,
    session: tauri::State<'_, Mutex<LocalSession>>,
) -> Result<Vec<AnnotationPlacement>, String> {
    let mut session = session
        .lock()
        .map_err(|_| "desktop session lock was poisoned".to_owned())?;
    session
        .merge_annotations(path)
        .map_err(|error| error.to_string())?;
    Ok(annotation_placements(&session))
}

/// A transport proof that the CSR canvas can request a real native Palace frame. It is kept
/// separate from `render_open_dataset` so source authorization can never be confused with the
/// deterministic smoke volume.
#[tauri::command]
pub(crate) fn render_synthetic_preview(width: u32, height: u32) -> Result<FramePayload, String> {
    let size = desktop_frame_size(width, height, 1)?;
    render_synthetic_png(64, size)
        .map(|png| FramePayload::png(width, height, png))
        .map_err(|error| error.to_string())
}

/// Palace sliceviewer transport proof for the three linked 2D panes.
#[tauri::command]
pub(crate) fn render_synthetic_orthogonal_preview(
    width: u32,
    height: u32,
) -> Result<OrthogonalPayload, String> {
    let size = desktop_frame_size(width, height, 3)?;
    let [xy, xz, yz] =
        render_synthetic_orthogonal_png(64, size).map_err(|error| error.to_string())?;
    Ok(OrthogonalPayload {
        xy: FramePayload::png(width, height, xy),
        xz: FramePayload::png(width, height, xz),
        yz: FramePayload::png(width, height, yz),
        aspect_ratios: [1.0; 3],
        viewport_origin_xyz: None,
        viewport_dimensions_xyz: None,
    })
}

#[tauri::command]
pub(crate) fn render_synthetic_orthogonal_at(
    width: u32,
    height: u32,
    x: u32,
    y: u32,
    z: u32,
) -> Result<OrthogonalPayload, String> {
    let size = desktop_frame_size(width, height, 3)?;
    let [xy, xz, yz] = render_synthetic_orthogonal_at_png(64, size, [z, y, x])
        .map_err(|error| error.to_string())?;
    Ok(OrthogonalPayload {
        xy: FramePayload::png(width, height, xy),
        xz: FramePayload::png(width, height, xz),
        yz: FramePayload::png(width, height, yz),
        aspect_ratios: [1.0; 3],
        viewport_origin_xyz: None,
        viewport_dimensions_xyz: None,
    })
}

#[tauri::command]
pub(crate) fn render_open_dataset(
    width: u32,
    height: u32,
    session: tauri::State<'_, Mutex<LocalSession>>,
    depth_cache: tauri::State<'_, Mutex<PickableDepthCache>>,
) -> Result<FramePayload, String> {
    let root = session
        .lock()
        .map_err(|_| "desktop session lock was poisoned".to_owned())?
        .dataset_root()
        .ok_or_else(|| "open a local OME-Zarr dataset before requesting a frame".to_owned())?;
    let size = desktop_frame_size(width, height, 1)?;
    let attachments =
        render_local_zarr_attachments(&root, size).map_err(|error| error.to_string())?;
    cache_pickable_depth(
        &depth_cache,
        root,
        size,
        CameraControls::default(),
        &attachments,
    )?;
    FramePayload::palace_attachments(attachments)
}

/// Render the opened local dataset after applying the UI's bounded trackball controls.
#[tauri::command]
pub(crate) fn render_open_dataset_camera(
    width: u32,
    height: u32,
    orbit_x: i32,
    orbit_y: i32,
    zoom: f32,
    session: tauri::State<'_, Mutex<LocalSession>>,
    depth_cache: tauri::State<'_, Mutex<PickableDepthCache>>,
) -> Result<FramePayload, String> {
    let root = session
        .lock()
        .map_err(|_| "desktop session lock was poisoned".to_owned())?
        .dataset_root()
        .ok_or_else(|| "open a local OME-Zarr dataset before requesting a frame".to_owned())?;
    let size = desktop_frame_size(width, height, 1)?;
    let controls = CameraControls {
        focus_xyz: None,
        orbit_delta: [orbit_x, orbit_y],
        zoom,
        orientation: None,
    };
    let attachments = render_local_zarr_with_camera_attachments(&root, size, controls)
        .map_err(|error| error.to_string())?;
    cache_pickable_depth(&depth_cache, root, size, controls, &attachments)?;
    FramePayload::palace_attachments(attachments)
}

/// Produce the bounded portable GPU record stream for the current desktop frame. The webview may
/// submit these words to its annotation pass only with the same extent and camera controls; they
/// are intentionally derived in the trusted host from persisted physical geometry.
#[tauri::command]
pub(crate) fn project_open_dataset_annotations(
    width: u32,
    height: u32,
    orbit_x: i32,
    orbit_y: i32,
    zoom: f32,
    session: tauri::State<'_, Mutex<LocalSession>>,
) -> Result<Vec<u32>, String> {
    let size = desktop_frame_size(width, height, 1)?;
    let controls = CameraControls {
        focus_xyz: None,
        orbit_delta: [orbit_x, orbit_y],
        zoom,
        orientation: None,
    }
    .validate()
    .map_err(|error| error.to_string())?;
    let session = session
        .lock()
        .map_err(|_| "desktop session lock was poisoned".to_owned())?;
    let root = session
        .dataset_root()
        .ok_or_else(|| "open a local OME-Zarr dataset before projecting annotations".to_owned())?;
    project_session_annotation_words(&session, &root, size, controls)
}

/// Select the nearest visible annotation using the renderer-owned first-opacity distance.
///
/// A matching renderer-owned sidecar is reused; otherwise the host rerenders the bounded frame.
/// The browser never supplies depth, and the reconstructed Palace ray and sampled attachment
/// always belong to the same local camera/extent/controls tuple.
#[tauri::command]
pub(crate) fn pick_open_dataset_annotation(
    request: AnnotationPickRequest,
    session: tauri::State<'_, Mutex<LocalSession>>,
    depth_cache: tauri::State<'_, Mutex<PickableDepthCache>>,
) -> Result<Option<AnnotationPickPayload>, String> {
    let size = desktop_frame_size(request.width, request.height, 1)?;
    let controls = CameraControls {
        focus_xyz: None,
        orientation: None,
        orbit_delta: [request.orbit_x, request.orbit_y],
        zoom: request.zoom,
    };
    let root = session
        .lock()
        .map_err(|_| "desktop session lock was poisoned".to_owned())?;
    let root = root
        .dataset_root()
        .ok_or_else(|| "open a local OME-Zarr dataset before picking an annotation".to_owned())?;
    let depth = depth_cache
        .lock()
        .map_err(|_| "desktop depth cache lock was poisoned".to_owned())?
        .depth_for(&root, size, controls);
    let depth = match depth {
        Some(depth) => depth,
        None => {
            let attachments = render_local_zarr_with_camera_attachments(&root, size, controls)
                .map_err(|error| error.to_string())?;
            let depth = attachments.ray_distance().cloned().ok_or_else(|| {
                "Palace render did not supply a paired ray-distance attachment".to_owned()
            })?;
            cache_pickable_depth(&depth_cache, root.clone(), size, controls, &attachments)?;
            depth
        }
    };
    let session = session
        .lock()
        .map_err(|_| "desktop session lock was poisoned".to_owned())?;
    pick_local_dataset_annotation(
        &session,
        &root,
        size,
        controls,
        [request.x, request.y],
        &depth,
    )
}

#[tauri::command]
pub(crate) fn render_open_dataset_orthogonal(
    width: u32,
    height: u32,
    session: tauri::State<'_, Mutex<LocalSession>>,
) -> Result<OrthogonalPayload, String> {
    let (root, aspect_ratios) = {
        let session = session
            .lock()
            .map_err(|_| "desktop session lock was poisoned".to_owned())?;
        (
            session.dataset_root().ok_or_else(|| {
                "open a local OME-Zarr dataset before requesting slices".to_owned()
            })?,
            session.orthogonal_physical_aspect_ratios(),
        )
    };
    let size = desktop_frame_size(width, height, 3)?;
    let [xy, xz, yz] =
        render_local_zarr_orthogonal_png(root, size).map_err(|error| error.to_string())?;
    Ok(OrthogonalPayload {
        xy: FramePayload::png(width, height, xy),
        xz: FramePayload::png(width, height, xz),
        yz: FramePayload::png(width, height, yz),
        aspect_ratios,
        viewport_origin_xyz: None,
        viewport_dimensions_xyz: None,
    })
}

#[tauri::command]
pub(crate) fn render_open_dataset_orthogonal_at(
    width: u32,
    height: u32,
    x: u32,
    y: u32,
    z: u32,
    session: tauri::State<'_, Mutex<LocalSession>>,
) -> Result<OrthogonalPayload, String> {
    let (root, crosshair_xyz, aspect_ratios) = {
        let session = session
            .lock()
            .map_err(|_| "desktop session lock was poisoned".to_owned())?;
        let root = session
            .dataset_root()
            .ok_or_else(|| "open a local OME-Zarr dataset before requesting slices".to_owned())?;
        let crosshair_xyz = session
            .clamp_crosshair_xyz([x, y, z])
            .map_err(|error| error.to_string())?;
        (
            root,
            crosshair_xyz,
            session.orthogonal_physical_aspect_ratios(),
        )
    };
    let size = desktop_frame_size(width, height, 3)?;
    let [xy, xz, yz] = render_local_zarr_orthogonal_at_png(
        root,
        size,
        [crosshair_xyz[2], crosshair_xyz[1], crosshair_xyz[0]],
    )
    .map_err(|error| error.to_string())?;
    Ok(OrthogonalPayload {
        xy: FramePayload::png(width, height, xy),
        xz: FramePayload::png(width, height, xz),
        yz: FramePayload::png(width, height, yz),
        aspect_ratios,
        viewport_origin_xyz: None,
        viewport_dimensions_xyz: None,
    })
}
