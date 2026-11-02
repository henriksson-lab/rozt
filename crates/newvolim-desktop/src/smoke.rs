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

pub(super) fn smoke_local_dataset(root: &Path) -> Result<(), String> {
    let mut session = LocalSession::default();
    let summary = session
        .open_local_omezarr(root)
        .map_err(|error| error.to_string())?;
    let root = session
        .dataset_root()
        .ok_or_else(|| "local smoke did not retain the opened dataset root".to_owned())?;
    // This is a bounded correctness probe, not a frame-rate benchmark. Keep the target small
    // enough to exercise debug Palace deterministically on software Vulkan too.
    let size = FrameSize::new(32, 24).map_err(|error| error.to_string())?;
    let volume = render_local_zarr_attachments(&root, size)
        .map_err(|error| error.to_string())
        .and_then(FramePayload::palace_attachments)?;
    let camera = render_local_zarr_with_camera_attachments(
        &root,
        size,
        CameraControls {
            focus_xyz: None,
            orientation: None,
            orbit_delta: [24, -12],
            zoom: 1.1,
        },
    )
    .map_err(|error| error.to_string())
    .and_then(FramePayload::palace_attachments)?;
    let slices =
        render_local_zarr_orthogonal_png(&root, size).map_err(|error| error.to_string())?;
    if volume.data_url.is_empty()
        || camera.data_url.is_empty()
        || volume.ray_distance_pfm_base64.is_none()
        || camera.ray_distance_pfm_base64.is_none()
        || slices.iter().any(Vec::is_empty)
    {
        return Err(
            "Palace local smoke produced an empty colour or paired-depth payload".to_owned(),
        );
    }
    println!(
        "local desktop smoke: {} default-volume bytes; {} camera-volume bytes; [{}, {}, {}] orthogonal bytes; shape {:?}",
        volume.data_url.len(),
        camera.data_url.len(),
        slices[0].len(),
        slices[1].len(),
        slices[2].len(),
        summary.voxel_shape_xyz,
    );
    Ok(())
}
