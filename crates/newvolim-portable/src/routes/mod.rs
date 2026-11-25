//! Portable-renderer routes shared by the desktop and the server: session-owned frames,
//! demand-driven scene rendering, picking and the payload contract.

#[cfg(test)]
pub use crate::render::overlays::depth_aware_annotation_pick;
#[cfg(test)]
use crate::render_budget::{orthogonal_decode_message, MAX_ORTHOGONAL_VIEW_DECODE_BYTES};
#[cfg(test)]
use crate::session::{
    portable_scalar_type, LocalLayerRenderRequest, LocalSession, SpatialChunkRegion,
};
#[cfg(test)]
use newvolim_protocol::{Axis3, OrthogonalPlane, PlaneFrame, Xyz};
#[cfg(test)]
use newvolim_render::{
    project_annotation_primitive_span_into, ColorEncoding, ColorFormat, DepthAttachment,
    FrameProgress, LayerRenderLimits, PhysicalExtent,
};
#[cfg(test)]
use newvolim_scene::{Annotation, ChannelState, ChannelWindow};
#[cfg(test)]
use palace_frame::{
    camera_ray_for_local_zarr, project_point_for_local_zarr, CameraControls, FrameSize,
};
#[cfg(test)]
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Mutex,
};

pub use crate::render::demand::{
    demand_scene_plan, demand_scene_plan_only, full_level_scene_inputs_fitting, layer_chunk_native,
    layer_chunk_native_plane, layer_chunk_native_plane_regions, layer_chunk_words,
    layer_chunk_words_le_bytes, source_chunk_plan_only,
};
pub use crate::render::demand_runtime::assemble::assemble_demand_scene;
pub use crate::render::demand_runtime::execute::{
    coarsen_levels, demand_driven_scene_camera_draw_with_rays,
    demand_driven_scene_camera_draw_with_rays_at_levels, demand_scene_layer_level,
    demand_scene_level, demand_scene_level_counts, demand_scene_levels,
    demand_scene_levels_fitting, full_level_scene_inputs, render_demand_driven_scene_camera_draw,
    render_demand_driven_scene_camera_draw_at_level, DEMAND_EXCEEDS_PAGE_BOUND,
};
pub use crate::render::demand_runtime::prepare::{
    demand_scene_layer_pages, demand_scene_step_size, prepare_demand_scene, PreparedDemandScene,
    DEMAND_SCENE_OWNERS_PER_CHANNEL,
};
pub use crate::render::error::{PortableRenderFailure, PortableRenderFailureKind};
pub use crate::render::geometry::layer_world_box;
pub use crate::render::model::{
    desktop_frame_size, AnnotationPickPayload, AnnotationPickRequest, AnnotationPlacement,
    BinaryFrameAttachments, BinaryOrthogonalAttachments, ExecutedRenderReceipt,
    NativeLayerAdmission, NativePortableDrawRequest, NativePortablePickRequest,
    NativePortableScenePickRequest, PortableOrthogonalSlices, PortableOrthogonalViewSlices,
    PortableSceneSliceSampling, PortableXyCrop, RouteBackendFailure, RouteFrame, RouteRenderer,
    ANNOTATION_PICK_STYLE, DEMAND_SCENE_MAX_ITERATIONS, LANDMARK_MIN_SCREEN_RADIUS,
    MAX_DESKTOP_FRAME_PIXELS,
};
#[cfg(test)]
pub(crate) use crate::render::overlays::project_session_annotation_records;
pub use crate::render::overlays::{
    annotation_placements, empty_scene_frame, palace_annotation_primitives,
    palace_annotation_primitives_for_route_into, pick_local_dataset_annotation,
    project_session_annotation_words, session_marker_camera, AnnotationProjectionScratch,
};
pub use crate::render::palace::{
    palace_demand_scene_feedback_on_adapter, palace_demand_scene_on_adapter,
    palace_portable_scene_camera_draw_on_adapter, render_palace_portable_scene_camera_draw,
};
pub use crate::render::payload::{
    composite_palace_scene_annotations, composite_scene_overlays, direct_route_frame_with_receipt,
    direct_route_frame_with_receipt_and_extensions, direct_route_physical_rays,
    execute_portable_render_plan, execute_portable_render_plan_with_extensions,
    execute_scene_route_frame_for_display_with_markers,
    execute_scene_route_frame_for_display_with_markers_and_extensions,
    palace_annotation_composite_on_adapter, palace_dvr_scene_from_native_camera,
    pick_in_route_frame, planned_scene_route_frame, planned_scene_route_frame_with_extensions,
    render_native_portable_scene_camera_draw_for_session,
    render_native_portable_scene_camera_draw_for_session_with_extensions,
    scene_overlays_need_depth, scene_render_plan, scene_render_plan_with_extensions,
};
#[cfg(test)]
pub use crate::render::payload::{
    scene_route_frame, scene_route_frame_for_display, scene_route_frame_for_display_with_markers,
    scene_route_frame_for_display_with_markers_report,
};
#[cfg(test)]
pub use crate::render::picking::portable_scene_pick_depth;
pub use crate::render::picking::{
    cache_pickable_depth, pick_native_portable_annotation_for_session,
    pick_native_portable_annotation_for_session_with_extensions,
    pick_native_portable_scene_annotation_for_session,
    pick_native_portable_scene_annotation_for_session_with_extensions, PickableDepth,
    PickableDepthCache,
};
pub use crate::render::projection::{
    native_portable_camera_draw_for_session, native_portable_draw_for_session,
    native_portable_scene_camera_draw_for_session, palace_dvr_packet_from_native_camera,
    palace_scene_slice_rgba, palace_scene_slice_rgba_with_sampling, palace_slice_aspect_ratios,
    palace_slice_layout_and_channel_pages, palace_slice_layout_and_pages, palace_slice_payload,
    palace_slice_words_from_admitted_volume,
    palace_slice_words_from_admitted_volume_with_local_wgpu,
    palace_slice_words_from_channel_with_local_wgpu, palace_transfer_from_native_camera,
    palace_transfer_from_native_volume, portable_linear_premultiplied_to_srgb8,
    render_palace_portable_camera_draw,
};
pub use crate::render::projector::DesktopAnnotationProjector;
pub use crate::render::rays::{
    demand_clipped_ray, demand_world_ray, demand_world_ray_from_camera, level_zero_spacing_xyz,
    portable_camera_rays_xyz, portable_demand_world_rays, portable_scene_world_rays,
};
pub use crate::render::slices::{
    portable_orthogonal_slice_pngs, portable_orthogonal_slice_pngs_for_view,
    portable_orthogonal_slices, portable_orthogonal_slices_for_view, portable_plane_crop_rgba,
    portable_plane_line_profile, portable_pyramid_shapes_xyz, portable_xy_crop_rgba,
    portable_xy_line_profile, rgba_over_black_rgb,
};
pub use newvolim_protocol::{ChannelStateInput, LineProfile, ProfileChannel, ProfileSample};

#[cfg(test)]
use crate::render::demand_runtime::execute::demand_scene_feedback_at_levels;
#[cfg(test)]
use crate::render::demand_runtime::prepare::demand_scene_step_fitting_rays;
#[cfg(test)]
use crate::render::overlays::palace_annotation_primitives_for_route;
#[cfg(test)]
use crate::render::payload::{direct_route_frame, overlay_camera_controls};
#[cfg(test)]
use crate::render::plan::{
    check_orthogonal_view_decode, plan_orthogonal_view_plane, plan_orthogonal_views_within_budget,
};
#[cfg(test)]
use crate::render::projector::FittedAnnotationProjector;
#[cfg(test)]
use crate::render::rays::fitted_session_basis;
pub use crate::render::transfer::{
    palace_transfer_from_channel_state, portable_opacity_reference, scene_opacity_reference,
    ChannelStateInputExt,
};

#[cfg(test)]
mod tests;
