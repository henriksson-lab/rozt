use super::geometry::layer_world_box;
#[cfg(test)]
use super::model::ANNOTATION_PICK_STYLE;
use super::model::{
    desktop_frame_size, AnnotationPickPayload, AnnotationPlacement, NativePortableDrawRequest,
    LANDMARK_MIN_SCREEN_RADIUS,
};
use super::projector::FittedAnnotationProjector;
use super::rays::fitted_session_basis;
use crate::session::LocalSession;
#[cfg(test)]
use newvolim_render::{annotation_overlay, pick_annotation_overlays};
use newvolim_render::{
    pick_annotation_primitive_batch, project_annotation_primitive_span_into, PhysicalExtent,
};
#[cfg(test)]
use newvolim_scene::Annotation;
use palace_frame::{camera_ray_for_local_zarr, CameraControls, FrameSize};
use std::{collections::HashMap, path::Path};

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
pub(crate) fn palace_annotation_primitives_for_route(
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
pub(crate) fn hidden_scene_plan(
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
    let batch = session.annotation_primitives();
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
    for span in batch.spans() {
        if !include_graphs && session.graph_volume_mode(span.annotation_id).is_some() {
            continue;
        }
        match project_annotation_primitive_span_into(batch, *span, extent, &projector, &mut records)
        {
            Ok(projected_range) => {
                let projected = &mut records[projected_range.clone()];
                // Annotation strokes are navigation glyphs. A source calibrated in micrometres
                // otherwise reduces the default 0.25-world-unit line to a few hundredths of
                // a pixel, making a continuous graph appear as disconnected raster dots.
                // This screen-space readability floor does not change source coordinates or
                // any stored vessel/neuron radius.
                for primitive in projected.iter_mut() {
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
                if session.is_landmark_annotation(span.annotation_id) {
                    for primitive in projected.iter_mut() {
                        if primitive.kind == newvolim_render::PortableAnnotationPrimitiveKind::Point
                        {
                            primitive.radius = primitive.radius.max(LANDMARK_MIN_SCREEN_RADIUS);
                        }
                    }
                }
                if session.graph_volume_mode(span.annotation_id) == Some(true)
                    || span.draw_through_volume
                {
                    for primitive in projected.iter_mut() {
                        for vertex in &mut primitive.vertices {
                            vertex.ray_distance = 0.0;
                        }
                    }
                }
                if graph_ribbons && session.graph_volume_mode(span.annotation_id) == Some(false) {
                    replace_tail_with_embedded_graph_ribbons(&mut records, projected_range);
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

/// Replace a just-appended projection range with camera-facing ribbon triangles in the same
/// renderer-owned buffer. The source range must be the tail, which lets the frame path avoid a
/// temporary vector per graph annotation.
fn replace_tail_with_embedded_graph_ribbons(
    records: &mut Vec<newvolim_render::PortableAnnotationPrimitive>,
    range: std::ops::Range<usize>,
) {
    debug_assert_eq!(range.end, records.len());
    records.reserve(range.len());
    for index in range {
        let [first, second] = embedded_graph_ribbon_pair(records[index]);
        records[index] = first;
        records.push(second);
    }
}

fn embedded_graph_ribbon_pair(
    record: newvolim_render::PortableAnnotationPrimitive,
) -> [newvolim_render::PortableAnnotationPrimitive; 2] {
    use newvolim_render::{PortableAnnotationPrimitiveKind as Kind, ProjectedAnnotationVertex};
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
    [[0, 1, 2], [0, 2, 3]].map(|indices| {
        let mut triangle = record;
        triangle.kind = Kind::Triangle;
        triangle.annotation_id |= 1_u32 << 31;
        triangle.vertices = indices.map(|i| corners[i]);
        triangle
    })
}

/// Camera-facing display ribbons at true graph depth, admitted as volume surface events.
/// Width is a screen-space style, not an estimate of vessel caliber.
#[cfg(test)]
pub(crate) fn embedded_graph_ribbons(
    records: &[newvolim_render::PortableAnnotationPrimitive],
) -> Vec<newvolim_render::PortableAnnotationPrimitive> {
    let mut output = Vec::with_capacity(records.len() * 2);
    for record in records {
        output.extend(embedded_graph_ribbon_pair(*record));
    }
    output
}

#[cfg(test)]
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

pub fn depth_aware_annotation_batch_pick(
    batch: &newvolim_render::AnnotationPrimitiveBatch,
    ray: newvolim_render::PickRay,
    maximum_physical_distance: f64,
) -> Result<Option<AnnotationPickPayload>, String> {
    pick_annotation_primitive_batch(batch, ray, maximum_physical_distance)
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
    depth_aware_annotation_batch_pick(
        session.annotation_primitives(),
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
#[cfg(test)]
mod embedded_graph_tests {
    use super::embedded_graph_ribbons;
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
