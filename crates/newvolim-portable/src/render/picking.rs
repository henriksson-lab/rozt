use super::model::{
    desktop_frame_size, AnnotationPickPayload, NativePortablePickRequest,
    NativePortableScenePickRequest, RouteFrame,
};
#[cfg(test)]
use super::palace::palace_portable_scene_camera_draw_on_adapter;
#[cfg(test)]
use super::payload::palace_dvr_scene_from_native_camera;
use super::payload::{
    direct_route_frame_with_receipt_and_extensions, direct_route_physical_rays,
    planned_scene_route_frame_for_picking_with_extensions,
};
use super::projection::native_portable_draw_for_session;
use super::rays::{level_zero_spacing_xyz, portable_camera_rays_xyz};
use crate::session::LocalSession;
use palace_frame::{CameraControls, FrameSize};
use std::{
    path::{Path, PathBuf},
    sync::Mutex,
};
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
pub fn pick_native_portable_annotation_for_session(
    request: NativePortablePickRequest,
    session: &LocalSession,
) -> Result<Option<AnnotationPickPayload>, String> {
    pick_native_portable_annotation_for_session_with_extensions(
        request,
        session,
        newvolim_render::RenderExtensions::builtin(),
    )
}

pub fn pick_native_portable_annotation_for_session_with_extensions(
    request: NativePortablePickRequest,
    session: &LocalSession,
    extensions: &newvolim_render::RenderExtensions,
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
    let (frame, _receipt) = direct_route_frame_with_receipt_and_extensions(
        session,
        &packet,
        &physical_rays,
        extensions,
    )?;
    pick_session_in_route_frame(&frame, index, session, &root, size, controls)
}

pub fn pick_native_portable_scene_annotation_for_session(
    request: NativePortableScenePickRequest,
    session: &LocalSession,
) -> Result<Option<AnnotationPickPayload>, String> {
    pick_native_portable_scene_annotation_for_session_with_extensions(
        request,
        session,
        newvolim_render::RenderExtensions::builtin(),
    )
}

pub fn pick_native_portable_scene_annotation_for_session_with_extensions(
    request: NativePortableScenePickRequest,
    session: &LocalSession,
    extensions: &newvolim_render::RenderExtensions,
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
    let markers = newvolim_render::overlay::MarkerSet::default();
    let (plan, mut receipt) = planned_scene_route_frame_for_picking_with_extensions(
        session,
        request.draw,
        &markers,
        false,
        extensions,
    )?;
    let composition = plan.composition_for(&receipt.backend_composition);
    newvolim_render::planner::finish_composition(&composition, &mut receipt.backend_composition)
        .map_err(|error| format!("composition receipt failed: {error:?}"))?;
    let frame = RouteFrame {
        attachments: receipt.attachments,
        rays: receipt.rays,
        renderer: receipt.renderer,
    };
    let root = session
        .dataset_root()
        .ok_or("scene graph picking requires dataset identity")?;
    let controls = CameraControls {
        focus_xyz: request.draw.focus_xyz,
        orientation: request.draw.orientation,
        orbit_delta: [request.draw.orbit_x, request.draw.orbit_y],
        zoom: request.draw.zoom,
    }
    .validate()
    .map_err(|e| e.to_string())?;
    pick_session_in_route_frame(&frame, index, session, &root, size, controls)
}

fn pick_session_in_route_frame(
    frame: &RouteFrame,
    index: usize,
    session: &LocalSession,
    root: &Path,
    size: FrameSize,
    controls: CameraControls,
) -> Result<Option<AnnotationPickPayload>, String> {
    let maximum = f64::from(
        *frame
            .attachments
            .first_opacity_distance
            .get(index)
            .ok_or_else(|| "the route frame omitted the requested depth pixel".to_owned())?,
    );
    let ray = *frame
        .rays
        .get(index)
        .ok_or_else(|| "the route frame omitted the requested pixel ray".to_owned())?;
    let physical = newvolim_render::pick_annotation_primitive_batch_where(
        session.annotation_primitives(),
        ray,
        maximum,
        |id| session.graph_volume_mode(id).is_none(),
    )
    .map_err(|e| e.to_string())?
    .map(|hit| AnnotationPickPayload {
        annotation_id: hit.annotation_id.0,
        distance: hit.distance,
    });
    let pixel = [
        (index % size.width as usize) as u32,
        (index / size.width as usize) as u32,
    ];
    let palace_ray = palace_frame::camera_ray_for_local_zarr(root, size, controls, pixel)
        .map_err(|e| e.to_string())?;
    let factor = session
        .palace_ray_to_physical(
            palace_ray.origin.map(f64::from),
            palace_ray.direction.map(f64::from),
        )
        .map_err(|e| e.to_string())?
        .physical_distance_per_palace_unit;
    let screen = super::overlays::screen_graph_pick(
        session,
        root,
        size,
        controls,
        pixel,
        (maximum / factor) as f32,
    )?
    .map(|mut hit| {
        hit.distance *= factor;
        hit
    });
    let sparse = match (physical, screen) {
        (Some(a), Some(b)) => Some(
            if a.distance < b.distance
                || (a.distance == b.distance && a.annotation_id < b.annotation_id)
            {
                a
            } else {
                b
            },
        ),
        (a, b) => a.or(b),
    };
    let mesh = session
        .pick_world_mesh_annotation(ray, maximum)
        .map_err(|error| error.to_string())?
        .map(|hit| AnnotationPickPayload {
            annotation_id: hit.annotation_id.0,
            distance: hit.distance,
        });
    Ok(match (sparse, mesh) {
        (Some(left), Some(right)) => Some(
            if left.distance < right.distance
                || (left.distance == right.distance && left.annotation_id < right.annotation_id)
            {
                left
            } else {
                right
            },
        ),
        (left, right) => left.or(right),
    })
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
