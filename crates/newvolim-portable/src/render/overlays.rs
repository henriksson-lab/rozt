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
use newvolim_render::{
    pick_annotation_primitive_batch, project_annotation_primitive_span_into, PhysicalExtent,
};
#[cfg(test)]
use newvolim_scene::Annotation;
use palace_frame::{camera_ray_for_local_zarr, CameraControls, FrameSize};
use std::path::Path;

/// A graph is a centerline glyph: do not even project its fallback world-style radius.
/// A large arbitrary world radius can cross the camera plane before a later pixel override.
struct StrokeRadiusProjector<'a> {
    physical: &'a FittedAnnotationProjector,
    screen_centerline: bool,
}
impl newvolim_render::AnnotationProjector for StrokeRadiusProjector<'_> {
    fn project(&self, position: [f64; 3]) -> Option<newvolim_render::ProjectedAnnotationVertex> {
        if self.screen_centerline {
            self.physical.projection_unbounded(position)
        } else {
            self.physical.projection(position)
        }
    }
    fn project_radius(&self, position: [f64; 3], radius: f32) -> Option<f32> {
        if self.screen_centerline {
            Some(0.)
        } else {
            self.physical.project_radius(position, radius)
        }
    }
}

/// Reusable camera-projection storage owned by a renderer service.
///
/// Palace consumes a different final packet type, so one source span is projected here and
/// immediately converted into the final packet. Capacity survives camera frames; no full-frame
/// intermediate record vector or opacity lookup table is built.
#[derive(Debug, Default)]
pub struct AnnotationProjectionScratch {
    records: Vec<newvolim_render::PortableAnnotationPrimitive>,
}

pub fn project_session_annotation_words(
    session: &LocalSession,
    root: &Path,
    size: FrameSize,
    controls: CameraControls,
) -> Result<Vec<u32>, String> {
    let mut scratch = AnnotationProjectionScratch::default();
    let mut words = Vec::new();
    visit_top_overlay(session, size, controls, |record, opacity| {
        let mut encoded = record.words();
        encoded[2] |= (((1.0 - opacity) * 255.0).round() as u32) << 24;
        words.extend(encoded);
        Ok(())
    })?;
    visit_projected_annotation_spans(
        session,
        root,
        size,
        controls,
        true,
        true,
        &mut scratch,
        |span, records| {
            words.reserve(records.len() * newvolim_render::PortableAnnotationPrimitive::WORDS);
            for record in records {
                let mut encoded = record.words();
                encoded[2] |= (((1.0 - span.opacity()) * 255.0).round() as u32) << 24;
                words.extend(encoded);
            }
            Ok(())
        },
    )?;
    Ok(words)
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
    let mut scratch = AnnotationProjectionScratch::default();
    let mut output = Vec::new();
    palace_annotation_primitives_for_route_into(
        session,
        root,
        size,
        controls,
        native_world_graphs,
        &mut scratch,
        &mut output,
    )?;
    Ok(output)
}

pub fn palace_annotation_primitives_for_route_into(
    session: &LocalSession,
    root: &Path,
    size: FrameSize,
    controls: CameraControls,
    native_world_graphs: bool,
    scratch: &mut AnnotationProjectionScratch,
    output: &mut Vec<palace_core::gpu::ProjectedAnnotationPrimitive>,
) -> Result<(), String> {
    output.clear();
    // The on-top overlay is declared first: ties at equal ray distance go to the earliest
    // primitive, and its zero ray distance puts it over every annotation and the volume.
    visit_top_overlay(session, size, controls, |record, opacity| {
        let vertex = |index: usize| {
            let vertex = record.vertices[index];
            [vertex.pixel[0], vertex.pixel[1], vertex.ray_distance]
        };
        let id = u64::from(record.annotation_id);
        let primitive = match record.kind {
            newvolim_render::PortableAnnotationPrimitiveKind::Point => {
                palace_core::gpu::ProjectedAnnotationPrimitive::point(id, record.color_srgb, record.radius, vertex(0))
            }
            _ => palace_core::gpu::ProjectedAnnotationPrimitive::segment(
                id,
                record.color_srgb,
                record.radius,
                vertex(0),
                vertex(1),
            ),
        }
        .and_then(|primitive| primitive.with_opacity(opacity))
        .ok_or_else(|| "on-top overlay primitive is not admitted by Palace".to_owned())?;
        output.push(primitive);
        Ok(())
    })?;
    if native_world_graphs
        && session.world_graph_annotations().is_some()
        && !session.has_projected_annotation_fallback()
    {
        return Ok(());
    }
    // Palace rasterizes variable-width segments directly on the GPU. Keep graph paths as one
    // record per segment here; ribbon triangles are only needed by the portable ray-surface lane
    // and double both the packet size and host preparation work.
    visit_projected_annotation_spans(
        session,
        root,
        size,
        controls,
        false,
        !native_world_graphs || session.world_graph_annotations().is_none(),
        scratch,
        |span, records| {
            output.reserve(records.len());
            for record in records {
                let vertex = |index: usize| {
                    let vertex = record.vertices[index];
                    [vertex.pixel[0], vertex.pixel[1], vertex.ray_distance]
                };
                let id = u64::from(record.annotation_id);
                let primitive = match record.kind {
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
                .and_then(|primitive| primitive.with_opacity(span.opacity()))
                .ok_or_else(|| {
                    "projected annotation record is not admitted by Palace".to_owned()
                })?;
                output.push(primitive);
            }
            Ok(())
        },
    )
}

/// The camera that 3D detection markers are projected with: the same level-zero fit as
/// annotations, so markers and annotations agree on every route.
pub fn session_marker_camera(
    session: &LocalSession,
    controls: CameraControls,
) -> Result<newvolim_render::overlay::ProjectionCamera, String> {
    let (basis, _) = fitted_session_basis(session, controls)?;
    Ok(newvolim_render::overlay::ProjectionCamera {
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
    let (rgba, depth) = newvolim_render::overlay::empty_frame(size.width, size.height);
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

#[cfg(test)]
pub(crate) fn project_session_annotation_records(
    session: &LocalSession,
    root: &Path,
    size: FrameSize,
    controls: CameraControls,
) -> Result<Vec<newvolim_render::PortableAnnotationPrimitive>, String> {
    let mut scratch = AnnotationProjectionScratch::default();
    let mut output = Vec::new();
    visit_projected_annotation_spans(
        session,
        root,
        size,
        controls,
        true,
        true,
        &mut scratch,
        |_, records| {
            output.extend_from_slice(records);
            Ok(())
        },
    )?;
    Ok(output)
}

fn visit_projected_annotation_spans(
    session: &LocalSession,
    _root: &Path,
    size: FrameSize,
    controls: CameraControls,
    graph_ribbons: bool,
    include_graphs: bool,
    scratch: &mut AnnotationProjectionScratch,
    mut visitor: impl FnMut(
        newvolim_render::AnnotationPrimitiveSpan,
        &[newvolim_render::PortableAnnotationPrimitive],
    ) -> Result<(), String>,
) -> Result<(), String> {
    visit_projected_annotation_spans_where(
        session,
        _root,
        size,
        controls,
        graph_ribbons,
        include_graphs,
        scratch,
        |_| true,
        visitor,
    )
}

fn visit_projected_annotation_spans_where(
    session: &LocalSession,
    _root: &Path,
    size: FrameSize,
    controls: CameraControls,
    graph_ribbons: bool,
    include_graphs: bool,
    scratch: &mut AnnotationProjectionScratch,
    include_source: impl Fn(newvolim_scene::AnnotationId) -> bool,
    mut visitor: impl FnMut(
        newvolim_render::AnnotationPrimitiveSpan,
        &[newvolim_render::PortableAnnotationPrimitive],
    ) -> Result<(), String>,
) -> Result<(), String> {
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
    for span in batch.spans() {
        if !include_source(span.annotation_id()) {
            continue;
        }
        if !include_graphs && session.uses_native_world_annotations(span.annotation_id()) {
            continue;
        }
        scratch.records.clear();
        let graph_centerline = session.graph_volume_mode(span.annotation_id()).is_some();
        let stroke_projector = StrokeRadiusProjector {
            physical: &projector,
            screen_centerline: graph_centerline,
        };
        match project_annotation_primitive_span_into(
            batch,
            *span,
            extent,
            &stroke_projector,
            &mut scratch.records,
        ) {
            Ok(projected_range) => {
                let projected = &mut scratch.records[projected_range.clone()];
                // Annotation strokes are navigation glyphs. A source calibrated in micrometres
                // otherwise reduces the default 0.25-world-unit line to a few hundredths of
                // a pixel, making a continuous graph appear as disconnected raster dots.
                // This screen-space readability floor does not change source coordinates or
                // any stored vessel/neuron radius.
                for primitive in projected.iter_mut() {
                    match primitive.kind {
                        newvolim_render::PortableAnnotationPrimitiveKind::Segment => {
                            primitive.radius = if graph_centerline {
                                newvolim_render::TRACE_GRAPH_LINE_SCREEN_RADIUS
                            } else {
                                primitive.radius.max(1.0)
                            }
                        }
                        newvolim_render::PortableAnnotationPrimitiveKind::Point => {
                            primitive.radius = if graph_centerline {
                                newvolim_render::TRACE_GRAPH_NODE_SCREEN_RADIUS
                            } else {
                                primitive.radius.max(1.5)
                            }
                        }
                        _ => {}
                    }
                }
                if session.is_landmark_annotation(span.annotation_id()) {
                    for primitive in projected.iter_mut() {
                        if primitive.kind == newvolim_render::PortableAnnotationPrimitiveKind::Point
                        {
                            primitive.radius = primitive.radius.max(LANDMARK_MIN_SCREEN_RADIUS);
                        }
                    }
                }
                if session.graph_volume_mode(span.annotation_id()) == Some(true)
                    || span.draw_through_volume()
                {
                    for primitive in projected.iter_mut() {
                        for vertex in &mut primitive.vertices {
                            vertex.ray_distance = 0.0;
                        }
                    }
                }
                if graph_ribbons && session.graph_volume_mode(span.annotation_id()) == Some(false) {
                    replace_tail_with_embedded_graph_ribbons(&mut scratch.records, projected_range);
                }
                visitor(*span, &scratch.records)?;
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
    Ok(())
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

#[cfg(test)]
pub fn depth_aware_annotation_pick(
    annotations: &[Annotation],
    ray: newvolim_render::PickRay,
    maximum_physical_distance: f64,
) -> Result<Option<AnnotationPickPayload>, String> {
    let batch = newvolim_render::annotation_primitive_batch(annotations, ANNOTATION_PICK_STYLE)
        .map_err(|error| error.to_string())?;
    depth_aware_annotation_batch_pick(&batch, ray, maximum_physical_distance)
}

fn projected_centerline_hit(
    record: &newvolim_render::PortableAnnotationPrimitive,
    pixel: [f32; 2],
    maximum: f32,
) -> Option<(u64, f32)> {
    use newvolim_render::PortableAnnotationPrimitiveKind as Kind;
    let [a, b, _] = record.vertices;
    let t = match record.kind {
        Kind::Point => 0.,
        Kind::Segment => {
            let dx = b.pixel[0] - a.pixel[0];
            let dy = b.pixel[1] - a.pixel[1];
            let d = dx * dx + dy * dy;
            if d > 0. {
                (((pixel[0] - a.pixel[0]) * dx + (pixel[1] - a.pixel[1]) * dy) / d).clamp(0., 1.)
            } else {
                0.
            }
        }
        _ => return None,
    };
    let center = [
        a.pixel[0] + t * (b.pixel[0] - a.pixel[0]),
        a.pixel[1] + t * (b.pixel[1] - a.pixel[1]),
    ];
    if (pixel[0] - center[0]).hypot(pixel[1] - center[1]) > record.radius {
        return None;
    }
    let depth = a.ray_distance + t * (b.ray_distance - a.ray_distance);
    if !depth.is_finite() || depth < 0. || depth > maximum {
        return None;
    }
    Some((u64::from(record.annotation_id).checked_sub(1)?, depth))
}

pub(crate) fn screen_graph_pick(
    session: &LocalSession,
    root: &Path,
    size: FrameSize,
    controls: CameraControls,
    pixel: [u32; 2],
    maximum: f32,
) -> Result<Option<AnnotationPickPayload>, String> {
    let mut scratch = AnnotationProjectionScratch::default();
    let mut hit: Option<AnnotationPickPayload> = None;
    visit_projected_annotation_spans_where(
        session,
        root,
        size,
        controls,
        false,
        true,
        &mut scratch,
        |id| session.graph_volume_mode(id).is_some(),
        |_, records| {
            for record in records {
                if let Some((annotation_id, depth)) = projected_centerline_hit(
                    record,
                    [pixel[0] as f32 + 0.5, pixel[1] as f32 + 0.5],
                    maximum,
                ) {
                    let candidate = AnnotationPickPayload {
                        annotation_id,
                        distance: f64::from(depth),
                    };
                    if hit.as_ref().is_none_or(|old| {
                        candidate.distance < old.distance
                            || (candidate.distance == old.distance
                                && annotation_id < old.annotation_id)
                    }) {
                        hit = Some(candidate);
                    }
                }
            }
            Ok(())
        },
    )?;
    Ok(hit)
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
    let maximum = f64::from(palace_distance) * physical_ray.physical_distance_per_palace_unit;
    // Physical annotation/mesh picking retains its original units and BVH. Trace
    // centerlines instead use the SAME projected pixel width as their renderer.
    let physical = newvolim_render::pick_annotation_primitive_batch_where(
        session.annotation_primitives(),
        physical_ray.ray,
        maximum,
        |id| session.graph_volume_mode(id).is_none(),
    )
    .map_err(|error| error.to_string())?
    .map(|hit| AnnotationPickPayload {
        annotation_id: hit.annotation_id.0,
        distance: hit.distance,
    });
    let screen =
        screen_graph_pick(session, root, size, controls, pixel, palace_distance)?.map(|mut hit| {
            hit.distance *= physical_ray.physical_distance_per_palace_unit;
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
        .pick_world_mesh_annotation(physical_ray.ray, maximum)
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

#[cfg(test)]
mod screen_centerline_pick_tests {
    use super::*;
    #[test]
    fn picking_uses_pixel_stroke_and_opaque_depth_not_world_width() {
        use newvolim_render::{
            PortableAnnotationPrimitive as P, PortableAnnotationPrimitiveKind as K,
            ProjectedAnnotationVertex as V,
        };
        let line = P {
            kind: K::Segment,
            annotation_id: 8,
            color_srgb: [1, 2, 3],
            radius: newvolim_render::TRACE_GRAPH_LINE_SCREEN_RADIUS,
            vertices: [
                V {
                    pixel: [10., 20.],
                    ray_distance: 4.,
                },
                V {
                    pixel: [90., 20.],
                    ray_distance: 6.,
                },
                V {
                    pixel: [90., 20.],
                    ray_distance: 6.,
                },
            ],
        };
        assert_eq!(
            projected_centerline_hit(&line, [50., 20.5], 10.),
            Some((7, 5.))
        );
        assert!(
            projected_centerline_hit(&line, [50., 22.], 10.).is_none(),
            "2pixelsawayisnotthescreenstroke"
        );
        assert!(
            projected_centerline_hit(&line, [50., 20.], 4.).is_none(),
            "opaqueforegroundstillhidesgraph"
        );
        let mut point = line;
        point.kind = K::Point;
        point.radius = newvolim_render::TRACE_GRAPH_NODE_SCREEN_RADIUS;
        assert!(projected_centerline_hit(&point, [10., 21.4], 10.).is_some());
        assert!(projected_centerline_hit(&point, [10., 22.], 10.).is_none());
    }
}

/// Project bounded authoring handles through the very same fitted reference camera as overlays.
/// Third component is homogeneous forward depth, used for exact perspective axis dragging.
pub fn project_authoring_points(session: &LocalSession, size: FrameSize, controls: CameraControls,
    points: &[[f64;3]]) -> Result<Vec<Option<[f64;3]>>,String> {
    if points.len()>4096 || points.iter().flatten().any(|v|!v.is_finite()) {return Err("invalid authoring point budget/coordinates".into());}
    let (basis,spacing)=fitted_session_basis(session,controls)?;
    let calibration=session.portable_level_transform(0).map_err(|e|e.to_string())?;
    Ok(points.iter().map(|p| {
        let [x,y,z]=calibration.world_to_voxel(*p);
        let local=[z as f32*spacing[2],y as f32*spacing[1],x as f32*spacing[0]];
        let projection=palace_frame::project_point_with_basis(basis,size,local)?;
        let depth=(0..3).map(|a|(local[a]-basis.origin[a])*basis.forward[a]).sum::<f32>();
        Some([projection.pixel[0] as f64,projection.pixel[1] as f64,depth as f64])
    }).collect())
}


/// Annotation ID carried by on-top overlay primitives (below the physical-surface ID range).
pub const TOP_OVERLAY_ANNOTATION_ID: u32 = 0x7fff_fff0;

/// Project the session's on-top overlay with the frame's own camera (the fit annotations use) into
/// primitives at ray distance zero, so the compositor draws them over the volume and every
/// annotation. Segments come first, then their end dots; within a kind, declaration order wins
/// ties, so a client puts the segment it wants on top first. `visitor` receives each primitive and
/// its opacity.
pub(crate) fn visit_top_overlay(
    session: &LocalSession,
    size: FrameSize,
    controls: CameraControls,
    mut visitor: impl FnMut(newvolim_render::PortableAnnotationPrimitive, f32) -> Result<(), String>,
) -> Result<(), String> {
    use newvolim_render::{PortableAnnotationPrimitive, PortableAnnotationPrimitiveKind, ProjectedAnnotationVertex};
    let Some(overlay) = session.top_overlay() else {
        return Ok(());
    };
    let (basis, spacing) = fitted_session_basis(session, controls)?;
    let projector = FittedAnnotationProjector {
        calibration: session.portable_level_transform(0).map_err(|e| e.to_string())?,
        shape: session.summary().voxel_shape_xyz.ok_or("overlay projection needs level-zero shape")?,
        basis,
        spacing_zyx: [spacing[2], spacing[1], spacing[0]],
        size,
    };
    let scale = if overlay.reference_width > 0 { size.width as f32 / overlay.reference_width as f32 } else { 1.0 };
    let on_top = |v: ProjectedAnnotationVertex| ProjectedAnnotationVertex { pixel: v.pixel, ray_distance: 0.0 };
    let mut ends = Vec::new();
    for segment in &overlay.segments {
        let Some((a, b)) = projector.segment_unbounded(segment.a, segment.b) else { continue };
        let (a, b) = (on_top(a), on_top(b));
        let color = [segment.rgba[0], segment.rgba[1], segment.rgba[2]];
        let opacity = f32::from(segment.rgba[3]) / 255.0;
        visitor(
            PortableAnnotationPrimitive {
                kind: PortableAnnotationPrimitiveKind::Segment,
                annotation_id: TOP_OVERLAY_ANNOTATION_ID,
                color_srgb: color,
                radius: (0.5 * segment.width * scale).max(0.5),
                vertices: [a, b, b],
            },
            opacity,
        )?;
        if segment.end_radius > 0.0 {
            for end in [a, b] {
                ends.push((
                    PortableAnnotationPrimitive {
                        kind: PortableAnnotationPrimitiveKind::Point,
                        annotation_id: TOP_OVERLAY_ANNOTATION_ID,
                        color_srgb: color,
                        radius: (segment.end_radius * scale).max(0.5),
                        vertices: [end; 3],
                    },
                    opacity,
                ));
            }
        }
    }
    for (primitive, opacity) in ends {
        visitor(primitive, opacity)?;
    }
    Ok(())
}
