//! Context picking: all mesh hits, plus image channels whose placed volume holds displayed
//! tissue along the ray (3D) or at the plane point (2D).
use super::error::AnnotationError;
use newvolim_api_contracts::endpoints::{
    SceneObjectHit, SceneObjectPickRequest, SceneObjectPickResponse, SceneObjectTarget,
};
use newvolim_portable::{render::rays::portable_scene_world_ray, session::LocalSession};
use palace_frame::{CameraControls, FrameSize};

pub(super) fn pick(session:LocalSession,request:SceneObjectPickRequest)->Result<SceneObjectPickResponse,AnnotationError> {
    if let Some(world) = request.plane_world_xyz {
        return pick_plane(session, request, world);
    }
    pick_with_ray(session,request).map(|r|r.0)
}

/// Coarsest pyramid level used for 3D ray content tests: about this many voxels on the
/// longest axis, so one ray costs at most a few hundred samples per instance.
const RAY_PROBE_MAX_AXIS: u64 = 256;
/// 2D plane picks sample a finer level so that thin tissue edges still count.
const PLANE_PROBE_MAX_AXIS: u64 = 1_024;

fn channel_label(name: &str, channel: &newvolim_portable::session::ChannelSummary) -> String {
    format!(
        "{} · {}",
        name,
        channel
            .label
            .clone()
            .unwrap_or_else(|| format!("Channel {}", channel.source_index + 1))
    )
}

/// 2D pick: image channels drawn on the plane (visible layer, enabled channel with opacity)
/// whose placed volume holds tissue at the clicked point.
fn pick_plane(
    mut session: LocalSession,
    request: SceneObjectPickRequest,
    world: [f64; 3],
) -> Result<SceneObjectPickResponse, AnnotationError> {
    crate::movie_job::apply_scene(&mut session, &request.scene)
        .map_err(AnnotationError::bad_request)?;
    let mut hits = Vec::new();
    for image in session
        .layer_channels()
        .into_iter()
        .filter(|l| l.visible && !request.excluded_instances.contains(&l.instance_id))
    {
        let transform: newvolim_scene::LayerTransform =
            super::binding::scene_layer_transform(image.transform);
        let local = transform.world_to_voxel(world);
        for channel in image.channels.iter().filter(|c| c.enabled && c.opacity > 0.) {
            let mut probe = super::tissue_probe::TissueProbe::new(
                &session,
                newvolim_scene::LayerId(image.layer_id),
                channel.source_index,
                PLANE_PROBE_MAX_AXIS,
                channel.window_start,
            )?;
            if probe.tissue_at_edge_coordinate(local)? {
                hits.push(SceneObjectHit {
                    target: SceneObjectTarget::ImageChannel {
                        layer_id: image.layer_id,
                        channel: channel.source_index,
                    },
                    label: channel_label(&image.name, channel),
                    distance: 0.,
                    surface_position: None,
                });
            }
        }
    }
    hits.sort_by(|a, b| a.label.cmp(&b.label));
    Ok(SceneObjectPickResponse { hits })
}
pub(super) fn pick_surfaces(session:LocalSession,request:SceneObjectPickRequest)->Result<newvolim_api_contracts::endpoints::SceneObjectSurfacePickResponse,AnnotationError> {
    let (_,coordinate_units)=session.spatial_calibration().map_err(|e|AnnotationError::bad_request(e.to_string()))?;
    let (response,ray)=pick_with_ray(session,request)?;
    Ok(newvolim_api_contracts::endpoints::SceneObjectSurfacePickResponse {
        coordinate_units,
        hits:response.hits.into_iter().map(|hit|newvolim_api_contracts::endpoints::SceneObjectSurfaceHit {physical_xyz:std::array::from_fn(|d|ray.origin[d]+ray.direction[d]*hit.distance),hit}).collect(),
    })
}

fn pick_with_ray(
    mut session: LocalSession,
    request: SceneObjectPickRequest,
) -> Result<(SceneObjectPickResponse,newvolim_render::PickRay), AnnotationError> {
    crate::render::validation::validate_render_extent(
        request.width,
        request.height,
        newvolim_protocol::RenderView::Volume,
    )
    .map_err(AnnotationError::bad_request)?;
    if request.pixel[0] >= request.width || request.pixel[1] >= request.height {
        return Err(AnnotationError::bad_request("pick pixel is outside frame"));
    }
    crate::movie_job::apply_scene(&mut session, &request.scene)
        .map_err(AnnotationError::bad_request)?;
    let controls = CameraControls {
        orbit_delta: [0, 0],
        orientation: Some(request.scene.camera.orientation),
        zoom: request.scene.camera.zoom,
        focus_xyz: request.focus_xyz,
    }
    .validate()
    .map_err(|e| AnnotationError::bad_request(e.to_string()))?;
    let size = FrameSize::new(request.width, request.height)
        .map_err(|e| AnnotationError::bad_request(e.to_string()))?;
    let ray = portable_scene_world_ray(&session, size, controls, request.pixel)
        .map_err(AnnotationError::bad_request)?;
    let (_,coordinate_units)=session.spatial_calibration().map_err(|e|AnnotationError::bad_request(e.to_string()))?;
    let draw = newvolim_portable::render::model::NativePortableDrawRequest {
        orientation: controls.orientation,
        focus_xyz: controls.focus_xyz,
        origin_xyz: [0; 3],
        extent_xyz: [1; 3],
        width: size.width,
        height: size.height,
        orbit_x: controls.orbit_delta[0],
        orbit_y: controls.orbit_delta[1],
        zoom: controls.zoom,
    };
    let pixel_index =
        request.pixel[1] as usize * request.width as usize + request.pixel[0] as usize;
    let mut hits = Vec::new();
    for hit in session
        .pick_world_mesh_candidates(ray)
        .map_err(|e| AnnotationError::bad_request(e.to_string()))?
    {
        if let Some(annotation) = session
            .annotations()
            .iter()
            .find(|a| a.id == hit.annotation_id)
        {
            hits.push(SceneObjectHit {
                target: SceneObjectTarget::Mesh {
                    id: hit.annotation_id.0,
                },
                label: annotation.label.clone(),
                distance: hit.distance,
                surface_position: Some(newvolim_api_contracts::endpoints::ScenePhysicalPosition {
                    physical_xyz: std::array::from_fn(|d|ray.origin[d]+ray.direction[d]*hit.distance),
                    coordinate_units: coordinate_units.clone(),
                    voxel_xyz: None,
                }),
            });
        }
    }
    if request.image_volume_visible {
        for image in session
            .layer_channels()
            .into_iter()
            .filter(|l| l.visible && !request.excluded_instances.contains(&l.instance_id))
        {
            for channel in image
                .channels
                .iter()
                .filter(|c| c.enabled && c.opacity > 0.)
            {
                let state = request.scene.channels.iter().find(|c| {
                    c.layer_key == format!("image:{}", image.instance_id)
                        && c.source_index_fallback == channel.source_index
                });
                if state.is_some_and(|c| !c.volume_enabled || c.rendering_mode == "hidden") {
                    continue;
                }
                let source = session
                    .local_layer_source_request_at_level(
                        newvolim_scene::LayerId(image.layer_id),
                        0,
                        channel.source_index,
                    )
                    .map_err(|e| AnnotationError::bad_request(e.to_string()))?;
                let transform: newvolim_scene::LayerTransform =
                    super::binding::scene_layer_transform(image.transform);
                // Intersect in the actual placed voxel frame; an axis-aligned world bounding
                // box alone would offer false candidates around rotated image corners.
                let origin = transform.world_to_voxel(ray.origin);
                let endpoint = transform
                    .world_to_voxel(std::array::from_fn(|d| ray.origin[d] + ray.direction[d]));
                let direction = std::array::from_fn(|d| endpoint[d] - origin[d]);
                let dimensions: [f64; 3] =
                    std::array::from_fn(|d| source.source.spatial_shape(d) as f64);
                let Some((near, far)) = box_span(origin, direction, dimensions) else {
                    continue;
                };
                // List the channel only where the ray meets displayed tissue, not merely its
                // canvas: whole-organ instances share large, mostly empty canvases.
                let mut probe = super::tissue_probe::TissueProbe::new(
                    &session,
                    newvolim_scene::LayerId(image.layer_id),
                    channel.source_index,
                    RAY_PROBE_MAX_AXIS,
                    state.map_or(channel.window_start, |c| f64::from(c.window[0])),
                )?;
                let Some(tissue) = probe.first_tissue_on_ray(origin, direction, near, far)?
                else {
                    continue;
                };
                {
                    let mut distance = tissue;
                    // Only a displayed isosurface defines a surface point; direct volume
                    // rendering has no well-defined surface, so it keeps the bounds-only hit.
                    let mut surface_position = None;
                    if let Some(state) = state.filter(|c| c.rendering_mode == "isosurface") {
                        let value = state
                            .isosurface_value
                            .unwrap_or((state.window[0] + state.window[1]) * 0.5);
                        if let Some(physical_xyz) = isosurface_hit(
                            &session,
                            image.layer_id,
                            channel.source_index,
                            value,
                            draw,
                            pixel_index,
                        )? {
                            // Distance along the context ray keeps ordering comparable with meshes.
                            let length2: f64 = ray.direction.iter().map(|v| v * v).sum();
                            distance = (0..3)
                                .map(|d| (physical_xyz[d] - ray.origin[d]) * ray.direction[d])
                                .sum::<f64>()
                                / length2;
                            surface_position =
                                Some(newvolim_api_contracts::endpoints::ScenePhysicalPosition {
                                    physical_xyz,
                                    coordinate_units: coordinate_units.clone(),
                                    voxel_xyz: Some(transform.world_to_voxel(physical_xyz)),
                                });
                        }
                    }
                    hits.push(SceneObjectHit {
                        target: SceneObjectTarget::ImageChannel {
                            layer_id: image.layer_id,
                            channel: channel.source_index,
                        },
                        label: format!(
                            "{} · {}",
                            image.name,
                            channel
                                .label
                                .clone()
                                .unwrap_or_else(|| format!("Channel {}", channel.source_index + 1))
                        ),
                        distance,
                        surface_position,
                    });
                }
            }
        }
    }
    hits.sort_by(|a, b| {
        a.distance
            .total_cmp(&b.distance)
            .then(a.label.cmp(&b.label))
    });
    Ok((SceneObjectPickResponse { hits },ray))
}
/// First visible point of one displayed isosurface under the pixel, using the same
/// depth-render path as landmark picking. `None` when the ray misses the surface.
fn isosurface_hit(
    session: &LocalSession,
    layer_id: u64,
    channel: u32,
    isosurface_value: f32,
    draw: newvolim_portable::render::model::NativePortableDrawRequest,
    index: usize,
) -> Result<Option<[f64; 3]>, AnnotationError> {
    if !isosurface_value.is_finite() {
        return Ok(None);
    }
    let frame = super::service::render_surface_target(
        session,
        newvolim_protocol::LandmarkSurfaceTarget {
            layer_id,
            channel,
            isosurface_value,
        },
        draw,
    )
    .map_err(AnnotationError::bad_request)?;
    let (Some(&distance), Some(ray)) = (
        frame.attachments.first_opacity_distance.get(index),
        frame.rays.get(index),
    ) else {
        return Err(AnnotationError::bad_request(
            "renderer omitted the selected pixel depth",
        ));
    };
    if !distance.is_finite() || distance < 0. {
        return Ok(None);
    }
    Ok(Some(std::array::from_fn(|d| {
        ray.origin[d] + ray.direction[d] * f64::from(distance)
    })))
}

#[cfg(test)]
fn box_entry(origin: [f64; 3], direction: [f64; 3], shape: [f64; 3]) -> Option<f64> {
    box_span(origin, direction, shape).map(|(near, _)| near)
}

/// Ray parameters where the ray enters and leaves the voxel-centre box (entry clamped to 0).
fn box_span(origin: [f64; 3], direction: [f64; 3], shape: [f64; 3]) -> Option<(f64, f64)> {
    let mut near = 0f64;
    let mut far = f64::INFINITY;
    for d in 0..3 {
        let lo = -0.5;
        let hi = shape[d] - 0.5;
        if direction[d].abs() < 1e-12 {
            if origin[d] < lo || origin[d] > hi {
                return None;
            }
            continue;
        }
        let a = (lo - origin[d]) / direction[d];
        let b = (hi - origin[d]) / direction[d];
        near = near.max(a.min(b));
        far = far.min(a.max(b));
        if near > far {
            return None;
        }
    }
    Some((near, far))
}

#[cfg(test)]
mod tests {
    use super::box_entry;
    #[test]
    fn volume_domain_uses_voxel_centres_and_preserves_ray_distance() {
        assert_eq!(
            box_entry([2., 2., -2.], [0., 0., 1.], [4., 4., 4.]),
            Some(1.5)
        );
        assert_eq!(
            box_entry([2., 2., 2.], [0., 0., 1.], [4., 4., 4.]),
            Some(0.)
        );
        assert_eq!(box_entry([5., 2., -2.], [0., 0., 1.], [4., 4., 4.]), None);
        assert_eq!(box_entry([2., 2., -2.], [0., 0., -1.], [4., 4., 4.]), None);
        // A transformed ray need not remain unit length in voxel coordinates.
        assert_eq!(
            box_entry([2., 2., -2.], [0., 0., 0.5], [4., 4., 4.]),
            Some(3.)
        );
    }
}
