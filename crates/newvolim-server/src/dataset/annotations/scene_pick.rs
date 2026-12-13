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

/// 2D pick, in probe voxels: displayed signal this close to the click on the plane counts,
/// so a click just beside a thin edge or a small blob still finds its image.
const PLANE_NEAR_STEPS: f64 = 2.0;
/// 2D pick, in probe voxels: how far to look on the plane for tissue surrounding the click.
/// Vessel lumens and ducts are dark (often exactly zero after masking), so a click inside one
/// finds the image only by the tissue around it.
const PLANE_ENCLOSURE_STEPS: usize = 64;
/// In-plane directions searched around a 2D pick.
const PLANE_DIRECTIONS: usize = 16;
/// Directions that must meet tissue for the click to count as enclosed. A few may stay open:
/// a vessel cut lengthwise or a notch at the tissue border is not closed on every side.
const PLANE_ENCLOSED_DIRECTIONS: usize = 12;

/// How a 2D pick met an image channel, best first. Only the best kind found is reported, so a
/// click on one image's tissue does not also list a neighbour whose tissue merely surrounds it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum PlaneContact {
    /// Displayed signal at the clicked point.
    AtPoint,
    /// Displayed signal within [`PLANE_NEAR_STEPS`] on the plane.
    Near,
    /// The point lies in a dark hole that the image's tissue surrounds on the plane.
    Enclosed,
}

/// Placed level-0 voxel-edge coordinate of a world point, following the layer's B-spline
/// displacement when it has one (the same pull-back the 2D renderer draws; see `plane_warp`).
fn layer_voxel(
    transform: newvolim_scene::LayerTransform,
    deformation: Option<&newvolim_protocol::BSplineDisplacementV1>,
    world: [f64; 3],
) -> [f64; 3] {
    let Some(field) = deformation else {
        return transform.world_to_voxel(world);
    };
    let Ok(axes) = field.field_axes() else {
        return transform.world_to_voxel(world);
    };
    let local = transform.placement.inverse_point(world);
    let half: [f64; 3] = transform.scale.map(|value| value * 0.5);
    let mut physical: [f64; 3] = std::array::from_fn(|d| local[d] - half[d]);
    let at: [f64; 3] =
        std::array::from_fn(|d| axes.get(d).map_or(0.0, |axis| physical[*axis]));
    let displacement = field.displacement3(at);
    for (component, axis) in axes.iter().enumerate() {
        physical[*axis] += displacement[component];
    }
    std::array::from_fn(|d| (physical[d] + half[d] - transform.translation[d]) / transform.scale[d])
}

/// Unit in-plane directions spanned by the pane's two world axes.
fn plane_directions(axes: [[f64; 3]; 2]) -> Option<Vec<[f64; 3]>> {
    let norm = |v: [f64; 3]| v.iter().map(|x| x * x).sum::<f64>().sqrt();
    let a = axes[0];
    let length_a = norm(a);
    if !(length_a > 0.0) || !length_a.is_finite() {
        return None;
    }
    let a: [f64; 3] = a.map(|x| x / length_a);
    // Orthogonalise the vertical axis against the horizontal one.
    let dot: f64 = (0..3).map(|d| axes[1][d] * a[d]).sum();
    let b: [f64; 3] = std::array::from_fn(|d| axes[1][d] - dot * a[d]);
    let length_b = norm(b);
    if !(length_b > 0.0) || !length_b.is_finite() {
        return None;
    }
    let b: [f64; 3] = b.map(|x| x / length_b);
    Some(
        (0..PLANE_DIRECTIONS)
            .map(|k| {
                let angle = std::f64::consts::TAU * k as f64 / PLANE_DIRECTIONS as f64;
                std::array::from_fn(|d| angle.cos() * a[d] + angle.sin() * b[d])
            })
            .collect(),
    )
}

/// Polarity-free contact of one channel with a 2D pick: signal at the point, near it, or
/// tissue around a dark hole containing it. `None` when the channel shows nothing there.
fn plane_contact(
    probe: &mut super::tissue_probe::TissueProbe<'_>,
    transform: newvolim_scene::LayerTransform,
    deformation: Option<&newvolim_protocol::BSplineDisplacementV1>,
    world: [f64; 3],
    directions: Option<&[[f64; 3]]>,
) -> Result<Option<PlaneContact>, AnnotationError> {
    let local = layer_voxel(transform, deformation, world);
    if probe.tissue_at_edge_coordinate(local)? {
        return Ok(Some(PlaneContact::AtPoint));
    }
    let Some(directions) = directions else {
        return Ok(None);
    };
    // One probe voxel in world units (smallest physical voxel edge times the level factor).
    let voxel_um = transform
        .scale
        .iter()
        .copied()
        .map(f64::abs)
        .fold(f64::INFINITY, f64::min);
    let step = probe.level0_step() * voxel_um;
    if !(step > 0.0) || !step.is_finite() {
        return Ok(None);
    }
    if !probe.reaches(local, probe.level0_step() * PLANE_ENCLOSURE_STEPS as f64) {
        return Ok(None);
    }
    let mut tissue_at = |direction: &[f64; 3], distance: f64| {
        let point: [f64; 3] = std::array::from_fn(|d| world[d] + direction[d] * distance * step);
        probe.tissue_at_edge_coordinate(layer_voxel(transform, deformation, point))
    };
    // Edge tolerance: half steps out to PLANE_NEAR_STEPS in every direction.
    let near_samples = (PLANE_NEAR_STEPS * 2.0) as usize;
    for i in 1..=near_samples {
        for direction in directions {
            if tissue_at(direction, i as f64 * 0.5)? {
                return Ok(Some(PlaneContact::Near));
            }
        }
    }
    // Enclosure: whole steps further out; stop once too many directions stay open.
    let mut enclosed = 0;
    for (index, direction) in directions.iter().enumerate() {
        for i in (PLANE_NEAR_STEPS as usize + 1)..=PLANE_ENCLOSURE_STEPS {
            if tissue_at(direction, i as f64)? {
                enclosed += 1;
                break;
            }
        }
        let remaining = directions.len() - index - 1;
        if enclosed + remaining < PLANE_ENCLOSED_DIRECTIONS {
            return Ok(None);
        }
    }
    Ok((enclosed >= PLANE_ENCLOSED_DIRECTIONS).then_some(PlaneContact::Enclosed))
}

/// 2D pick: image channels drawn on the plane (visible layer, channel shown in 2D with
/// opacity) whose placed volume shows tissue at, beside or around the clicked point.
fn pick_plane(
    mut session: LocalSession,
    request: SceneObjectPickRequest,
    world: [f64; 3],
) -> Result<SceneObjectPickResponse, AnnotationError> {
    crate::movie_job::apply_scene(&mut session, &request.scene)
        .map_err(AnnotationError::bad_request)?;
    let directions = request.plane_world_axes.and_then(plane_directions);
    let mut found = Vec::new();
    for (layer_index, image) in session.layer_channels().into_iter().enumerate() {
        if !image.visible || request.excluded_instances.contains(&image.instance_id) {
            continue;
        }
        let transform: newvolim_scene::LayerTransform =
            super::binding::scene_layer_transform(image.transform);
        let deformation = image
            .deformation
            .as_ref()
            .filter(|value| value.displaces())
            .map(|value| &value.field);
        for channel in &image.channels {
            // The 2D panes draw a channel by its slice state; hiding it only in 3D (which
            // `apply_scene` folds into the session's channel switch) must not hide it here.
            let captured =
                crate::movie_job::captured_channel(&request.scene, &image, layer_index, channel);
            let (shown, threshold) = match captured {
                Some(state) => (state.enabled && state.opacity > 0., f64::from(state.window[0])),
                None => (channel.enabled && channel.opacity > 0., channel.window_start),
            };
            if !shown {
                continue;
            }
            let mut probe = super::tissue_probe::TissueProbe::new(
                &session,
                newvolim_scene::LayerId(image.layer_id),
                channel.source_index,
                PLANE_PROBE_MAX_AXIS,
                threshold,
            )?;
            if let Some(contact) =
                plane_contact(&mut probe, transform, deformation, world, directions.as_deref())?
            {
                found.push((
                    contact,
                    SceneObjectHit {
                        target: SceneObjectTarget::ImageChannel {
                            layer_id: image.layer_id,
                            channel: channel.source_index,
                        },
                        label: channel_label(&image.name, channel),
                        distance: 0.,
                        surface_position: None,
                    },
                ));
            }
        }
    }
    let best = found.iter().map(|(contact, _)| *contact).min();
    let mut hits: Vec<_> = found
        .into_iter()
        .filter(|(contact, _)| Some(*contact) == best)
        .map(|(_, hit)| hit)
        .collect();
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
    use super::{box_entry, layer_voxel, plane_directions, PLANE_DIRECTIONS};
    #[test]
    fn plane_directions_are_unit_and_in_plane() {
        // An XZ pane of an anisotropic reference: one voxel is 80 um in x and 160 um in z.
        let directions = plane_directions([[80., 0., 0.], [0., 0., 160.]]).unwrap();
        assert_eq!(directions.len(), PLANE_DIRECTIONS);
        for d in directions {
            assert!((d.iter().map(|v| v * v).sum::<f64>() - 1.).abs() < 1e-12);
            assert!(d[1].abs() < 1e-12);
        }
        assert!(plane_directions([[0.; 3], [0., 1., 0.]]).is_none());
    }
    #[test]
    fn undeformed_layer_voxel_is_the_affine_inverse() {
        let transform = newvolim_scene::LayerTransform {
            scale: [80., 80., 80.],
            translation: [-1000., 200., 0.],
            placement: Default::default(),
        };
        let world = [600., 1000., 4040.];
        assert_eq!(layer_voxel(transform, None, world), transform.world_to_voxel(world));
        assert_eq!(layer_voxel(transform, None, world), [20., 10., 50.5]);
    }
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
