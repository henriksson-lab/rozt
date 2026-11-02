//! Native desktop host. The UI remains the CSR bundle; this crate never renders Leptos SSR.

use std::{path::Path, sync::Mutex};

use newvolim_portable::routes::{
    annotation_placements, cache_pickable_depth, desktop_frame_size,
    direct_route_frame_with_receipt, direct_route_physical_rays,
    native_portable_camera_draw_for_session, native_portable_draw_for_session,
    native_portable_scene_camera_draw_for_session, palace_scene_slice_rgba,
    palace_slice_aspect_ratios, palace_slice_payload, pick_local_dataset_annotation,
    pick_native_portable_annotation_for_session, pick_native_portable_scene_annotation_for_session,
    project_session_annotation_words, render_native_portable_scene_camera_draw_for_session,
    AnnotationPickPayload, AnnotationPickRequest, AnnotationPlacement, ChannelStateInput,
    ChannelStateInputExt, FramePayload, NativeLayerAdmission, NativePortableDrawRequest,
    NativePortablePickRequest, NativePortableScenePickRequest, OrthogonalPayload,
    PickableDepthCache,
};
use newvolim_portable::session::{
    LoadedLocalChunk, LocalLayerChunkPlan, LocalLayerRenderRequest, LocalSession, SessionSummary,
    SpatialChunkRegion,
};
use newvolim_render::{LayerRenderLimits, LayerRenderPlan};
use newvolim_scene::Annotation;
use palace_frame::{
    render_local_zarr_attachments, render_local_zarr_orthogonal_at_png,
    render_local_zarr_orthogonal_png, render_local_zarr_with_camera_attachments,
    render_synthetic_orthogonal_at_png, render_synthetic_orthogonal_png, render_synthetic_png,
    CameraControls, FrameSize,
};

#[tauri::command]
pub(crate) fn session_summary(
    session: tauri::State<'_, Mutex<LocalSession>>,
) -> Result<SessionSummary, String> {
    let session = session
        .lock()
        .map_err(|_| "desktop session lock was poisoned".to_owned())?;
    Ok(session.summary())
}

#[tauri::command]
pub(crate) fn open_local_omezarr(
    root: String,
    session: tauri::State<'_, Mutex<LocalSession>>,
) -> Result<SessionSummary, String> {
    let mut session = session
        .lock()
        .map_err(|_| "desktop session lock was poisoned".to_owned())?;
    session
        .open_local_omezarr(root)
        .map_err(|error| error.to_string())
}

/// Explicitly bind a metadata-derived level-zero image layer for the bounded portable route.
/// This is separate from opening metadata so an arbitrary renderer cannot acquire a local source
/// merely because a dataset is visible in the desktop session.
#[tauri::command]
pub(crate) fn prepare_default_portable_image_layer(
    session: tauri::State<'_, Mutex<LocalSession>>,
) -> Result<newvolim_portable::session::LocalOmeZarrSource, String> {
    session
        .lock()
        .map_err(|_| "desktop session lock was poisoned".to_owned())?
        .prepare_default_portable_image_layer()
        .map_err(|error| error.to_string())
}

/// Add an image layer reading its own local OME-Zarr, composited over the layers before it.
/// Like `open_local_omezarr`, the path is the user's own choice on their own machine.
#[tauri::command]
pub(crate) fn add_portable_image_layer(
    root: String,
    session: tauri::State<'_, Mutex<LocalSession>>,
) -> Result<Vec<newvolim_portable::session::LayerChannelSummary>, String> {
    let mut session = session
        .lock()
        .map_err(|_| "desktop session lock was poisoned".to_owned())?;
    session
        .add_portable_image_layer(root)
        .map_err(|error| error.to_string())?;
    Ok(session.layer_channels())
}

/// Every image layer's channels for the transfer-function panel.
#[tauri::command]
pub(crate) fn layer_channels(
    session: tauri::State<'_, Mutex<LocalSession>>,
) -> Result<Vec<newvolim_portable::session::LayerChannelSummary>, String> {
    let session = session
        .lock()
        .map_err(|_| "desktop session lock was poisoned".to_owned())?;
    Ok(session.layer_channels())
}

/// Replace one channel's transfer state; the next frame of every route renders it.
#[tauri::command]
pub(crate) fn set_channel_state(
    layer_id: u64,
    channel: usize,
    state: ChannelStateInput,
    session: tauri::State<'_, Mutex<LocalSession>>,
) -> Result<Vec<newvolim_portable::session::LayerChannelSummary>, String> {
    let mut session = session
        .lock()
        .map_err(|_| "desktop session lock was poisoned".to_owned())?;
    session
        .set_channel_state(
            newvolim_scene::LayerId(layer_id),
            channel,
            state.into_state()?,
        )
        .map_err(|error| error.to_string())?;
    Ok(session.layer_channels())
}

#[tauri::command]
pub(crate) fn add_point_annotation(
    label: String,
    x: u32,
    y: u32,
    z: u32,
    session: tauri::State<'_, Mutex<LocalSession>>,
) -> Result<AnnotationPlacement, String> {
    let mut session = session
        .lock()
        .map_err(|_| "desktop session lock was poisoned".to_owned())?;
    let voxel_xyz = [u64::from(x), u64::from(y), u64::from(z)];
    let annotation = session
        .add_point_annotation(label, voxel_xyz)
        .map_err(|error| error.to_string())?;
    Ok(AnnotationPlacement {
        annotation,
        voxel_points: Some(vec![voxel_xyz]),
    })
}

/// Add a user-drawn 2D ROI as a physical polygon. The webview supplies level-zero voxel
/// vertices only; [`LocalSession`] owns bounds checks and NGFF physical-coordinate conversion.
#[tauri::command]
pub(crate) fn add_polygon_annotation(
    label: String,
    points: Vec<[u32; 3]>,
    session: tauri::State<'_, Mutex<LocalSession>>,
) -> Result<AnnotationPlacement, String> {
    let mut session = session
        .lock()
        .map_err(|_| "desktop session lock was poisoned".to_owned())?;
    let voxel_points = points
        .into_iter()
        .map(|point| point.map(u64::from))
        .collect::<Vec<_>>();
    let annotation = session
        .add_polygon_annotation(label, voxel_points.clone())
        .map_err(|error| error.to_string())?;
    Ok(AnnotationPlacement {
        annotation,
        voxel_points: Some(voxel_points),
    })
}

/// Add a rectangle ROI from opposite corners in one linked slice. `LocalSession` validates the
/// slice plane and converts the corners to physical NGFF centre/half-axis geometry.
#[tauri::command]
pub(crate) fn add_rectangle_annotation(
    label: String,
    first: [u32; 3],
    opposite: [u32; 3],
    session: tauri::State<'_, Mutex<LocalSession>>,
) -> Result<AnnotationPlacement, String> {
    let mut session = session
        .lock()
        .map_err(|_| "desktop session lock was poisoned".to_owned())?;
    let voxel_points = [first.map(u64::from), opposite.map(u64::from)];
    let annotation = session
        .add_rectangle_annotation(label, voxel_points[0], voxel_points[1])
        .map_err(|error| error.to_string())?;
    Ok(AnnotationPlacement {
        annotation,
        voxel_points: Some(voxel_points.to_vec()),
    })
}

/// Add an ellipse ROI inscribed in the physical rectangle defined by opposite slice corners.
#[tauri::command]
pub(crate) fn add_ellipse_annotation(
    label: String,
    first: [u32; 3],
    opposite: [u32; 3],
    session: tauri::State<'_, Mutex<LocalSession>>,
) -> Result<AnnotationPlacement, String> {
    let mut session = session
        .lock()
        .map_err(|_| "desktop session lock was poisoned".to_owned())?;
    let voxel_points = [first.map(u64::from), opposite.map(u64::from)];
    let annotation = session
        .add_ellipse_annotation(label, voxel_points[0], voxel_points[1])
        .map_err(|error| error.to_string())?;
    Ok(AnnotationPlacement {
        annotation,
        voxel_points: Some(voxel_points.to_vec()),
    })
}

#[tauri::command]
pub(crate) fn list_annotations(
    session: tauri::State<'_, Mutex<LocalSession>>,
) -> Result<Vec<AnnotationPlacement>, String> {
    let session = session
        .lock()
        .map_err(|_| "desktop session lock was poisoned".to_owned())?;
    Ok(annotation_placements(&session))
}

/// Return the host-owned image-layer/channel selection for a portable four-binding renderer.
/// The request is an admission boundary, so excess visible content is reported instead of being
/// silently truncated by a particular webview or native adapter.
#[tauri::command]
pub(crate) fn layer_render_plan(
    session: tauri::State<'_, Mutex<LocalSession>>,
) -> Result<LayerRenderPlan, String> {
    session
        .lock()
        .map_err(|_| "desktop session lock was poisoned".to_owned())?
        .layer_render_plan(LayerRenderLimits::new(4, 4))
        .map_err(|error| error.to_string())
}

/// Return each selected image layer together with its explicit authorized local OME-Zarr
/// address.  This is the adapter hand-off: renderers receive C/T and axis addressing rather
/// than reconstructing it from layer names or browser state.
#[tauri::command]
pub(crate) fn local_layer_render_requests(
    session: tauri::State<'_, Mutex<LocalSession>>,
) -> Result<Vec<LocalLayerRenderRequest>, String> {
    session
        .lock()
        .map_err(|_| "desktop session lock was poisoned".to_owned())?
        .local_layer_render_requests(LayerRenderLimits::new(4, 4))
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn native_layer_admission(
    session: tauri::State<'_, Mutex<LocalSession>>,
) -> Result<NativeLayerAdmission, String> {
    let (descriptors, requests) = session
        .lock()
        .map_err(|_| "desktop session lock was poisoned".to_owned())?
        .native_layer_admission(LayerRenderLimits::new(4, 4))
        .map_err(|error| error.to_string())?;
    Ok(NativeLayerAdmission {
        descriptors,
        requests,
    })
}

/// Explicitly associate an existing scene image layer with the dataset the user already opened.
/// There is no implicit fallback from a layer name to a filesystem path.
#[tauri::command]
pub(crate) fn bind_layer_to_open_dataset(
    layer_id: u64,
    session: tauri::State<'_, Mutex<LocalSession>>,
) -> Result<(), String> {
    session
        .lock()
        .map_err(|_| "desktop session lock was poisoned".to_owned())?
        .bind_layer_to_open_dataset(newvolim_scene::LayerId(layer_id))
        .map_err(|error| error.to_string())
}

/// Plan a bounded XYZ chunk box for all selected and bound image-layer C pages.  The returned
/// asset paths use the source's detected v2/v3 key encoding and coordinates retain NGFF order.
#[tauri::command]
pub(crate) fn local_layer_chunk_plan(
    origin_xyz: [u64; 3],
    extent_xyz: [u32; 3],
    session: tauri::State<'_, Mutex<LocalSession>>,
) -> Result<Vec<LocalLayerChunkPlan>, String> {
    session
        .lock()
        .map_err(|_| "desktop session lock was poisoned".to_owned())?
        .local_layer_chunk_plan(
            LayerRenderLimits::new(4, 4),
            SpatialChunkRegion::new(origin_xyz, extent_xyz),
            4_096,
        )
        .map_err(|error| error.to_string())
}

/// Read a bounded chunk box through the host's canonical source binding.  This is deliberately
/// separate from frame rendering while adapters are being connected: the returned bytes have
/// already passed asset-path, total-budget, and edge-aware size validation.
#[tauri::command]
pub(crate) fn read_local_layer_chunks(
    origin_xyz: [u64; 3],
    extent_xyz: [u32; 3],
    session: tauri::State<'_, Mutex<LocalSession>>,
) -> Result<Vec<LoadedLocalChunk>, String> {
    let session = session
        .lock()
        .map_err(|_| "desktop session lock was poisoned".to_owned())?;
    let plans = session
        .local_layer_chunk_plan(
            LayerRenderLimits::new(4, 4),
            SpatialChunkRegion::new(origin_xyz, extent_xyz),
            4_096,
        )
        .map_err(|error| error.to_string())?;
    session
        .read_local_layer_chunks(&plans, 16 * 1024 * 1024, 64 * 1024 * 1024)
        .map_err(|error| error.to_string())
}

/// Load a bounded, contiguous spatial chunk region for each selected channel and convert it to
/// the exact fixed-page contract consumed by the portable WGPU recorder. Admission preserves
/// channel page ranges and rejects gaps, overlaps, or pool overflow instead of overwriting a
/// static page.
#[tauri::command]
pub(crate) fn native_portable_page_admission(
    origin_xyz: [u64; 3],
    extent_xyz: [u32; 3],
    session: tauri::State<'_, Mutex<LocalSession>>,
) -> Result<newvolim_render::NativePortableVolumeInput, String> {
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
        .native_portable_page_admission(descriptors, &plans, &loaded)
        .map_err(|error| error.to_string())
}
