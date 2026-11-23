use crate::contracts::PhysicalExtent;
#[cfg(test)]
use crate::contracts::RayDistance;
use newvolim_scene::{Annotation, AnnotationGeometry, AnnotationId, PhysicalVec3, SceneError};
use std::{
    fmt,
    ops::Range,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
};

/// Trace graphs are centerline navigation strokes, not calibrated vessel/neuron tubes.
/// These radii are render-target pixels, independent of source units, calibration and zoom.
pub const TRACE_GRAPH_LINE_SCREEN_RADIUS: f32 = 1.0;
pub const TRACE_GRAPH_NODE_SCREEN_RADIUS: f32 = 1.5;

static NEXT_ANNOTATION_BATCH_ID: AtomicU64 = AtomicU64::new(1);

/// Backend-neutral geometric packet for annotation compositing. Positions remain in physical
/// `[x, y, z]` coordinates; a Vulkan or wgpu backend is responsible for camera-facing expansion
/// and testing it against [`DepthAttachment::RayDistanceF32`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum OverlayPrimitive {
    Point {
        center: PhysicalVec3,
        radius: f32,
        color_srgb: [u8; 3],
    },
    Segment {
        start: PhysicalVec3,
        end: PhysicalVec3,
        radius: f32,
        color_srgb: [u8; 3],
    },
    /// A filled coplanar annotation face. The original boundary segments remain present as an
    /// outline, while a backend can render these triangles as a depth-tested mesh.
    Triangle {
        vertices: [PhysicalVec3; 3],
        color_srgb: [u8; 3],
    },
}

/// One annotation after expansion into draw-ready primitive intent. A renderer may batch packets
/// by colour and primitive kind but must retain `annotation_id` for future picking.
#[cfg(test)]
#[derive(Clone, Debug, PartialEq)]
pub struct AnnotationOverlay {
    pub annotation_id: AnnotationId,
    pub primitives: Vec<OverlayPrimitive>,
}

/// One source annotation's range in an immutable flat primitive batch.
///
/// Source identity and style are recorded once per span instead of repeated for every graph
/// segment. `start..end` indexes [`AnnotationPrimitiveBatch::primitives`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AnnotationPrimitiveSpan {
    batch_id: u64,
    annotation_id: AnnotationId,
    range: PrimitiveRange,
    opacity: f32,
    draw_through_volume: bool,
}

/// A non-empty range created only by [`AnnotationPrimitiveBatchBuilder`].
#[derive(Clone, Copy, Debug, PartialEq)]
struct PrimitiveRange {
    start: usize,
    end: usize,
}

impl AnnotationPrimitiveSpan {
    pub fn annotation_id(self) -> AnnotationId {
        self.annotation_id
    }

    pub fn opacity(self) -> f32 {
        self.opacity
    }

    pub fn draw_through_volume(self) -> bool {
        self.draw_through_volume
    }

    pub fn primitive_count(self) -> usize {
        self.range.end - self.range.start
    }
}

/// Revision-derived renderer input with one allocation for all points, segments, and triangles.
///
/// The batch is immutable and cheap to share across frame/session clones. Dense label and mask
/// volumes intentionally do not enter this representation; they remain texture/volume inputs.
#[derive(Clone, Debug)]
pub struct AnnotationPrimitiveBatch {
    batch_id: u64,
    primitives: Arc<[OverlayPrimitive]>,
    spans: Arc<[AnnotationPrimitiveSpan]>,
}

impl AnnotationPrimitiveBatch {
    pub fn primitives(&self) -> &[OverlayPrimitive] {
        &self.primitives
    }

    pub fn spans(&self) -> &[AnnotationPrimitiveSpan] {
        &self.spans
    }

    pub fn primitives_for(&self, span: AnnotationPrimitiveSpan) -> Option<&[OverlayPrimitive]> {
        (span.batch_id == self.batch_id)
            .then(|| self.primitives.get(span.range.start..span.range.end))
            .flatten()
    }
}

impl Default for AnnotationPrimitiveBatch {
    fn default() -> Self {
        Self {
            batch_id: NEXT_ANNOTATION_BATCH_ID.fetch_add(1, Ordering::Relaxed),
            primitives: Arc::default(),
            spans: Arc::default(),
        }
    }
}

impl PartialEq for AnnotationPrimitiveBatch {
    fn eq(&self, other: &Self) -> bool {
        self.primitives == other.primitives
            && self.spans.len() == other.spans.len()
            && self
                .spans
                .iter()
                .zip(other.spans.iter())
                .all(|(left, right)| {
                    left.annotation_id == right.annotation_id
                        && left.range == right.range
                        && left.opacity == right.opacity
                        && left.draw_through_volume == right.draw_through_volume
                })
    }
}

/// Allocation-owning construction boundary for immutable renderer batches.
///
/// Semantic adapters append complete source spans here at revision-binding time. Frame paths only
/// borrow the finished batch; they never rebuild source objects or allocate per primitive.
#[derive(Debug, Default)]
pub struct AnnotationPrimitiveBatchBuilder {
    primitives: Vec<OverlayPrimitive>,
    spans: Vec<AnnotationPrimitiveSpan>,
}

impl AnnotationPrimitiveBatchBuilder {
    pub fn with_source_capacity(sources: usize) -> Self {
        Self {
            primitives: Vec::new(),
            spans: Vec::with_capacity(sources),
        }
    }

    pub fn append_annotation(
        &mut self,
        annotation: &Annotation,
        style: OverlayStyle,
    ) -> Result<(), SceneError> {
        annotation.validate()?;
        let color = annotation
            .color_override_srgb
            .unwrap_or(annotation.color_srgb);
        self.append_source(
            annotation.id,
            std::iter::once(&annotation.geometry),
            color,
            annotation.opacity(),
            annotation.label.starts_with("\0rozt-object:"),
            annotation.visible,
            style,
        )
    }

    /// Append any number of geometries as one source/picking span.
    ///
    /// This is the semantic projection sink used by graph annotations: many edges and nodes keep
    /// one source identity without allocating one scene annotation and one vector per segment.
    pub fn append_source<'a>(
        &mut self,
        annotation_id: AnnotationId,
        geometries: impl IntoIterator<Item = &'a AnnotationGeometry>,
        color_srgb: [u8; 3],
        opacity: f32,
        draw_through_volume: bool,
        visible: bool,
        style: OverlayStyle,
    ) -> Result<(), SceneError> {
        if !opacity.is_finite() || !(0.0..=1.0).contains(&opacity) {
            return Err(SceneError::InvalidOpacity(opacity));
        }
        if !visible || opacity <= 0.0 {
            return Ok(());
        }
        let start = self.primitives.len();
        for geometry in geometries {
            if let Err(error) = geometry.validate() {
                self.primitives.truncate(start);
                return Err(error);
            }
            append_geometry_primitives(geometry, style, color_srgb, &mut self.primitives);
        }
        let end = self.primitives.len();
        if end != start {
            self.spans.push(AnnotationPrimitiveSpan {
                batch_id: 0,
                annotation_id,
                range: PrimitiveRange { start, end },
                opacity,
                draw_through_volume,
            });
        }
        Ok(())
    }

    /// Merge a previously cached revision projection. Primitive values are copied only while a
    /// new revision is bound; the resulting batch remains immutable and shared for every frame.
    pub fn append_batch(&mut self, batch: &AnnotationPrimitiveBatch) {
        let offset = self.primitives.len();
        self.primitives.extend_from_slice(batch.primitives());
        self.spans
            .extend(batch.spans().iter().map(|span| AnnotationPrimitiveSpan {
                range: PrimitiveRange {
                    start: span.range.start + offset,
                    end: span.range.end + offset,
                },
                ..*span
            }));
    }

    /// Rebind one immutable source span at revision-binding time, without reconstructing
    /// authored annotations or allocating one scene object per primitive.
    pub fn append_mapped_span(
        &mut self,
        batch: &AnnotationPrimitiveBatch,
        span: AnnotationPrimitiveSpan,
        annotation_id: AnnotationId,
        map: impl Fn(PhysicalVec3) -> PhysicalVec3,
        color_override: Option<[u8; 3]>,
        opacity_scale: f32,
    ) -> Result<(), AnnotationProjectionError> {
        if !opacity_scale.is_finite() || !(0.0..=1.0).contains(&opacity_scale) {
            return Err(AnnotationProjectionError::InvalidOpacity(opacity_scale));
        }
        let primitives = batch
            .primitives_for(span)
            .ok_or(AnnotationProjectionError::InvalidPrimitiveSpan)?;
        let start = self.primitives.len();
        let point = |p| {
            let q: PhysicalVec3 = map(p);
            if q.iter().all(|v| v.is_finite()) {
                Ok(q)
            } else {
                Err(AnnotationProjectionError::ProjectionUnavailable(q))
            }
        };
        for primitive in primitives {
            let mapped = (|| {
                Ok(match *primitive {
                    OverlayPrimitive::Point {
                        center,
                        radius,
                        color_srgb,
                    } => OverlayPrimitive::Point {
                        center: point(center)?,
                        radius,
                        color_srgb: color_override.unwrap_or(color_srgb),
                    },
                    OverlayPrimitive::Segment {
                        start,
                        end,
                        radius,
                        color_srgb,
                    } => OverlayPrimitive::Segment {
                        start: point(start)?,
                        end: point(end)?,
                        radius,
                        color_srgb: color_override.unwrap_or(color_srgb),
                    },
                    OverlayPrimitive::Triangle {
                        vertices: [a, b, c],
                        color_srgb,
                    } => OverlayPrimitive::Triangle {
                        vertices: [point(a)?, point(b)?, point(c)?],
                        color_srgb: color_override.unwrap_or(color_srgb),
                    },
                })
            })();
            match mapped {
                Ok(value) => self.primitives.push(value),
                Err(error) => {
                    self.primitives.truncate(start);
                    return Err(error);
                }
            }
        }
        if self.primitives.len() > start {
            self.spans.push(AnnotationPrimitiveSpan {
                batch_id: 0,
                annotation_id,
                range: PrimitiveRange {
                    start,
                    end: self.primitives.len(),
                },
                opacity: span.opacity * opacity_scale,
                draw_through_volume: span.draw_through_volume,
            });
        }
        Ok(())
    }

    pub fn finish(mut self) -> AnnotationPrimitiveBatch {
        let batch_id = NEXT_ANNOTATION_BATCH_ID.fetch_add(1, Ordering::Relaxed);
        for span in &mut self.spans {
            span.batch_id = batch_id;
        }
        AnnotationPrimitiveBatch {
            batch_id,
            primitives: self.primitives.into(),
            spans: self.spans.into(),
        }
    }
}

/// Expand a complete annotation revision into one cacheable flat batch.
pub fn annotation_primitive_batch(
    annotations: &[Annotation],
    style: OverlayStyle,
) -> Result<AnnotationPrimitiveBatch, SceneError> {
    let mut builder = AnnotationPrimitiveBatchBuilder::with_source_capacity(annotations.len());
    for annotation in annotations {
        builder.append_annotation(annotation, style)?;
    }
    Ok(builder.finish())
}

pub(crate) mod packet;
pub use packet::PortableAnnotationPrimitive;
pub use packet::PortableAnnotationPrimitiveKind;
pub use packet::ProjectedAnnotationVertex;

/// Camera-specific projection supplied by either the native or browser renderer. Keeping this
/// as a small trait prevents a backend matrix convention from leaking into persisted scene data.
pub trait AnnotationProjector {
    fn project(&self, position: PhysicalVec3) -> Option<ProjectedAnnotationVertex>;

    /// Convert a local physical sprite/capsule radius to physical frame pixels at `position`.
    /// This keeps anisotropic and perspective cameras from treating a world-unit radius as a
    /// CSS or framebuffer-pixel radius by accident.
    fn project_radius(&self, position: PhysicalVec3, radius: f32) -> Option<f32>;
}

/// Project expanded physical annotation geometry into the portable Palace/WGPU record layout.
/// Projection is all-or-nothing for invalid IDs and camera data. Finite off-target vertices are
/// retained so the GPU can clip a partially visible line or polygon instead of silently dropping
/// the whole editable annotation.
#[cfg(test)]
pub fn project_annotation_overlays<P: AnnotationProjector>(
    overlays: &[AnnotationOverlay],
    target: PhysicalExtent,
    projector: &P,
) -> Result<Vec<PortableAnnotationPrimitive>, AnnotationProjectionError> {
    let mut output = Vec::new();
    for overlay in overlays {
        project_overlay_primitive_slice(
            overlay.annotation_id,
            &overlay.primitives,
            target,
            projector,
            &mut output,
        )?;
    }
    Ok(output)
}

/// Project one source span directly into a renderer-owned packet buffer.
///
/// This is the frame-path API. It performs no allocation when `output` has sufficient capacity,
/// returns the exact appended range for source-specific styling, and rolls the append back if
/// projection fails. Keeping allocation ownership with the renderer lets it retain and reuse one
/// scratch buffer across frames instead of allocating once per annotation.
pub fn project_annotation_primitive_span_into<P: AnnotationProjector>(
    batch: &AnnotationPrimitiveBatch,
    span: AnnotationPrimitiveSpan,
    target: PhysicalExtent,
    projector: &P,
    output: &mut Vec<PortableAnnotationPrimitive>,
) -> Result<Range<usize>, AnnotationProjectionError> {
    let start = output.len();
    let result = project_overlay_primitive_slice(
        span.annotation_id(),
        batch
            .primitives_for(span)
            .ok_or(AnnotationProjectionError::InvalidPrimitiveSpan)?,
        target,
        projector,
        output,
    );
    match result {
        Ok(()) => Ok(start..output.len()),
        Err(error) => {
            output.truncate(start);
            Err(error)
        }
    }
}

fn project_overlay_primitive_slice<P: AnnotationProjector>(
    annotation_id: AnnotationId,
    primitives: &[OverlayPrimitive],
    target: PhysicalExtent,
    projector: &P,
    output: &mut Vec<PortableAnnotationPrimitive>,
) -> Result<(), AnnotationProjectionError> {
    let renderer_annotation_id = annotation_id
        .0
        .checked_add(1)
        .and_then(|id| u32::try_from(id).ok())
        .ok_or(AnnotationProjectionError::InvalidAnnotationId(
            annotation_id,
        ))?;
    for primitive in primitives {
        let (kind, color_srgb, radius, radius_position, positions) = match *primitive {
            OverlayPrimitive::Point {
                center,
                radius,
                color_srgb,
            } => (
                PortableAnnotationPrimitiveKind::Point,
                color_srgb,
                radius,
                center,
                [center; 3],
            ),
            OverlayPrimitive::Segment {
                start,
                end,
                radius,
                color_srgb,
            } => (
                PortableAnnotationPrimitiveKind::Segment,
                color_srgb,
                radius,
                scale(add(start, end), 0.5),
                [start, end, end],
            ),
            OverlayPrimitive::Triangle {
                vertices,
                color_srgb,
            } => (
                PortableAnnotationPrimitiveKind::Triangle,
                color_srgb,
                0.0,
                vertices[0],
                vertices,
            ),
        };
        if !radius.is_finite() || radius < 0.0 {
            return Err(AnnotationProjectionError::InvalidRadius(radius));
        }
        let radius = if radius == 0.0 {
            0.0
        } else {
            projector
                .project_radius(radius_position, radius)
                .filter(|value| value.is_finite() && *value >= 0.0)
                .ok_or(AnnotationProjectionError::InvalidRadius(radius))?
        };
        let vertices = positions.map(|position| {
            let projected = projector
                .project(position)
                .ok_or(AnnotationProjectionError::ProjectionUnavailable(position))?;
            validate_projected_vertex(projected, target)
        });
        let vertices = [vertices[0]?, vertices[1]?, vertices[2]?];
        output.push(PortableAnnotationPrimitive {
            kind,
            annotation_id: renderer_annotation_id,
            color_srgb,
            radius,
            vertices,
        });
    }
    Ok(())
}

fn validate_projected_vertex(
    vertex: ProjectedAnnotationVertex,
    _target: PhysicalExtent,
) -> Result<ProjectedAnnotationVertex, AnnotationProjectionError> {
    if !vertex.pixel.iter().all(|value| value.is_finite()) || !vertex.ray_distance.is_finite() {
        return Err(AnnotationProjectionError::NonFiniteVertex(vertex));
    }
    if vertex.ray_distance < 0.0 {
        return Err(AnnotationProjectionError::NegativeRayDistance(
            vertex.ray_distance,
        ));
    }
    Ok(vertex)
}

/// A normalized physical-space camera ray used for annotation picking. Its parameter `distance`
/// is deliberately the same world-space ray distance carried by
/// [`DepthAttachment::RayDistanceF32`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PickRay {
    pub origin: PhysicalVec3,
    pub direction: PhysicalVec3,
}

impl PickRay {
    pub fn new(origin: PhysicalVec3, direction: PhysicalVec3) -> Result<Self, PickError> {
        if origin
            .iter()
            .chain(direction.iter())
            .any(|value| !value.is_finite())
        {
            return Err(PickError::NonFiniteRay);
        }
        let length_squared = dot(direction, direction);
        if length_squared <= f64::EPSILON {
            return Err(PickError::ZeroDirection);
        }
        let length = length_squared.sqrt();
        Ok(Self {
            origin,
            direction: std::array::from_fn(|axis| direction[axis] / length),
        })
    }
}

/// One nearest annotation hit. `distance` is compared directly with the volume's first-opacity
/// ray distance, so a caller can pass that depth as `max_ray_distance` to avoid selecting an
/// occluded overlay.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AnnotationPick {
    pub annotation_id: AnnotationId,
    pub distance: f64,
}

/// Pick the nearest expanded annotation primitive on a camera ray.
///
/// Points are physical spheres, segments are physical capsules, and filled polygon packets use
/// a two-sided triangle intersection. Equal-distance hits resolve by stable annotation ID so
/// CPU and future GPU paths cannot flicker between candidates.
#[cfg(test)]
pub fn pick_annotation_overlays(
    overlays: &[AnnotationOverlay],
    ray: PickRay,
    max_ray_distance: f64,
) -> Result<Option<AnnotationPick>, PickError> {
    // `+∞` is the render contract's explicit no-volume-hit value and means annotations are not
    // depth-clipped. NaN and negative distances never have a useful occlusion meaning.
    if max_ray_distance.is_nan() || max_ray_distance < 0.0 {
        return Err(PickError::InvalidMaxRayDistance(max_ray_distance));
    }
    let mut nearest = None;
    for overlay in overlays {
        for primitive in &overlay.primitives {
            let distance = match *primitive {
                OverlayPrimitive::Point { center, radius, .. } => {
                    pick_point(ray, center, f64::from(radius))
                }
                OverlayPrimitive::Segment {
                    start, end, radius, ..
                } => pick_segment(ray, start, end, f64::from(radius)),
                OverlayPrimitive::Triangle { vertices, .. } => pick_triangle(ray, vertices),
            };
            let Some(distance) = distance.filter(|distance| *distance <= max_ray_distance) else {
                continue;
            };
            let candidate = AnnotationPick {
                annotation_id: overlay.annotation_id,
                distance,
            };
            if nearest.is_none_or(|current: AnnotationPick| {
                candidate.distance < current.distance
                    || (candidate.distance == current.distance
                        && candidate.annotation_id < current.annotation_id)
            }) {
                nearest = Some(candidate);
            }
        }
    }
    Ok(nearest)
}

/// Pick directly from the immutable revision batch used by renderers.
///
/// This performs no geometry construction or heap allocation on the interaction path. Picking
/// and drawing therefore share the same revision and source spans.
pub fn pick_annotation_primitive_batch(
    batch: &AnnotationPrimitiveBatch,
    ray: PickRay,
    max_ray_distance: f64,
) -> Result<Option<AnnotationPick>, PickError> {
    pick_annotation_primitive_batch_where(batch, ray, max_ray_distance, |_| true)
}

/// Pick selected source spans without rebuilding or copying immutable geometry.
pub fn pick_annotation_primitive_batch_where(
    batch: &AnnotationPrimitiveBatch,
    ray: PickRay,
    max_ray_distance: f64,
    include: impl Fn(AnnotationId) -> bool,
) -> Result<Option<AnnotationPick>, PickError> {
    if max_ray_distance.is_nan() || max_ray_distance < 0.0 {
        return Err(PickError::InvalidMaxRayDistance(max_ray_distance));
    }
    let mut nearest = None;
    for span in batch.spans() {
        if !include(span.annotation_id()) { continue; }
        let Some(primitives) = batch.primitives_for(*span) else {
            continue;
        };
        for primitive in primitives {
            let distance = match *primitive {
                OverlayPrimitive::Point { center, radius, .. } => {
                    pick_point(ray, center, f64::from(radius))
                }
                OverlayPrimitive::Segment {
                    start, end, radius, ..
                } => pick_segment(ray, start, end, f64::from(radius)),
                OverlayPrimitive::Triangle { vertices, .. } => pick_triangle(ray, vertices),
            };
            let Some(distance) = distance.filter(|distance| *distance <= max_ray_distance) else {
                continue;
            };
            let candidate = AnnotationPick {
                annotation_id: span.annotation_id(),
                distance,
            };
            if nearest.is_none_or(|current: AnnotationPick| {
                candidate.distance < current.distance
                    || (candidate.distance == current.distance
                        && candidate.annotation_id < current.annotation_id)
            }) {
                nearest = Some(candidate);
            }
        }
    }
    Ok(nearest)
}

/// As [`pick_annotation_overlays`], but accepts a validated renderer depth sample directly.
/// This is the preferred call site for a CPU fallback reading the S8 ray-distance attachment.
#[cfg(test)]
pub fn pick_annotation_overlays_at_depth(
    overlays: &[AnnotationOverlay],
    ray: PickRay,
    depth: RayDistance,
) -> Result<Option<AnnotationPick>, PickError> {
    pick_annotation_overlays(overlays, ray, f64::from(depth.value()))
}

fn pick_point(ray: PickRay, center: PhysicalVec3, radius: f64) -> Option<f64> {
    let offset = sub(center, ray.origin);
    let closest = dot(offset, ray.direction).max(0.0);
    let point_on_ray = add(ray.origin, scale(ray.direction, closest));
    (dot(sub(center, point_on_ray), sub(center, point_on_ray)) <= radius * radius)
        .then_some(closest)
}

fn pick_segment(ray: PickRay, start: PhysicalVec3, end: PhysicalVec3, radius: f64) -> Option<f64> {
    let segment = sub(end, start);
    let segment_length_squared = dot(segment, segment);
    if segment_length_squared <= f64::EPSILON {
        return pick_point(ray, start, radius);
    }
    let origin_to_start = sub(ray.origin, start);
    let ray_segment = dot(ray.direction, segment);
    let ray_origin = dot(ray.direction, origin_to_start);
    let segment_origin = dot(segment, origin_to_start);
    let denominator = segment_length_squared - ray_segment * ray_segment;
    let mut along_segment = if denominator.abs() > f64::EPSILON {
        ((ray_segment * ray_origin) - segment_origin) / denominator
    } else {
        0.0
    }
    .clamp(0.0, 1.0);
    let mut along_ray = dot(
        sub(add(start, scale(segment, along_segment)), ray.origin),
        ray.direction,
    )
    .max(0.0);
    along_segment = (dot(
        sub(add(ray.origin, scale(ray.direction, along_ray)), start),
        segment,
    ) / segment_length_squared)
        .clamp(0.0, 1.0);
    along_ray = dot(
        sub(add(start, scale(segment, along_segment)), ray.origin),
        ray.direction,
    )
    .max(0.0);
    let ray_point = add(ray.origin, scale(ray.direction, along_ray));
    let segment_point = add(start, scale(segment, along_segment));
    (dot(sub(ray_point, segment_point), sub(ray_point, segment_point)) <= radius * radius)
        .then_some(along_ray)
}

fn pick_triangle(ray: PickRay, vertices: [PhysicalVec3; 3]) -> Option<f64> {
    const EPSILON: f64 = 1e-9;
    let edge_one = sub(vertices[1], vertices[0]);
    let edge_two = sub(vertices[2], vertices[0]);
    let perpendicular = cross(ray.direction, edge_two);
    let determinant = dot(edge_one, perpendicular);
    if determinant.abs() <= EPSILON {
        return None;
    }
    let inverse = 1.0 / determinant;
    let origin_offset = sub(ray.origin, vertices[0]);
    let u = dot(origin_offset, perpendicular) * inverse;
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = cross(origin_offset, edge_one);
    let v = dot(ray.direction, q) * inverse;
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    let distance = dot(edge_two, q) * inverse;
    (distance >= 0.0).then_some(distance)
}

fn add(left: PhysicalVec3, right: PhysicalVec3) -> PhysicalVec3 {
    std::array::from_fn(|axis| left[axis] + right[axis])
}

fn scale(value: PhysicalVec3, factor: f64) -> PhysicalVec3 {
    std::array::from_fn(|axis| value[axis] * factor)
}

/// Physical radii for point sprites and camera-facing line capsules. The values are deliberately
/// physical rather than pixel widths, avoiding an anisotropy-dependent implicit conversion.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OverlayStyle {
    pub point_radius: f32,
    pub line_radius: f32,
}

impl OverlayStyle {
    pub fn new(point_radius: f32, line_radius: f32) -> Result<Self, OverlayError> {
        if !point_radius.is_finite() || point_radius <= 0.0 {
            return Err(OverlayError::InvalidPointRadius(point_radius));
        }
        if !line_radius.is_finite() || line_radius <= 0.0 {
            return Err(OverlayError::InvalidLineRadius(line_radius));
        }
        Ok(Self {
            point_radius,
            line_radius,
        })
    }
}

/// Convert persisted annotation geometry into renderer-neutral primitive intent. Coplanar
/// polygons additionally emit an ear-clipped triangle mesh; non-coplanar or degenerate polygons
/// keep their closed boundary only. That makes a bad import visible without inventing a false
/// filled surface.
#[cfg(test)]
pub fn annotation_overlay(annotation: &Annotation, style: OverlayStyle) -> AnnotationOverlay {
    let mut primitives = Vec::new();
    append_annotation_primitives(annotation, style, &mut primitives);
    AnnotationOverlay {
        annotation_id: annotation.id,
        primitives,
    }
}

#[cfg(test)]
fn append_annotation_primitives(
    annotation: &Annotation,
    style: OverlayStyle,
    primitives: &mut Vec<OverlayPrimitive>,
) {
    let color = annotation
        .color_override_srgb
        .unwrap_or(annotation.color_srgb);
    if annotation.visible && annotation.opacity() > 0.0 {
        append_geometry_primitives(&annotation.geometry, style, color, primitives);
    }
}

fn append_geometry_primitives(
    geometry: &AnnotationGeometry,
    style: OverlayStyle,
    color: [u8; 3],
    primitives: &mut Vec<OverlayPrimitive>,
) {
    match geometry {
        AnnotationGeometry::Point(center) => primitives.push(OverlayPrimitive::Point {
            center: *center,
            radius: style.point_radius,
            color_srgb: color,
        }),
        AnnotationGeometry::Polyline(points) => {
            append_segments(primitives, points, false, style.line_radius, color)
        }
        AnnotationGeometry::Polygon(points) => {
            append_filled_outline(primitives, points, style.line_radius, color);
        }
        AnnotationGeometry::TriangleMesh {
            vertices,
            triangles,
            wireframe,
        } => {
            // Public scene values can be constructed directly; malformed geometry must not panic in rendering.
            if geometry.validate().is_err() {
                return;
            }
            // No triangulation inference: topology is supplied by the mapped section.
            let mut edges = std::collections::BTreeSet::new();
            for face in triangles {
                if *wireframe {
                    for [a, b] in [[face[0], face[1]], [face[1], face[2]], [face[2], face[0]]] {
                        edges.insert((a.min(b), a.max(b)));
                    }
                } else {
                    primitives.push(OverlayPrimitive::Triangle {
                        vertices: face.map(|i| vertices[i as usize]),
                        color_srgb: color,
                    });
                }
            }
            for (a, b) in edges {
                primitives.push(OverlayPrimitive::Segment {
                    start: vertices[a as usize],
                    end: vertices[b as usize],
                    radius: style.line_radius,
                    color_srgb: color,
                });
            }
        }
        AnnotationGeometry::MeshAsset(_) | AnnotationGeometry::MeshAssets(_) => {
            // Large retained mesh resources have their own indexed packet. Expanding one here
            // would destroy its cache identity and make camera motion allocate per triangle.
        }
        AnnotationGeometry::Rectangle { center, half_axes } => {
            let points = rectangle_points(*center, *half_axes);
            append_filled_outline(primitives, &points, style.line_radius, color);
        }
        AnnotationGeometry::Ellipse { center, radii } => {
            let points = ellipse_points(*center, *radii, 32);
            append_filled_outline(primitives, &points, style.line_radius, color);
        }
    }
}

fn append_filled_outline(
    output: &mut Vec<OverlayPrimitive>,
    points: &[PhysicalVec3],
    line_radius: f32,
    color_srgb: [u8; 3],
) {
    append_segments(output, points, true, line_radius, color_srgb);
    output.extend(polygon_triangles(points, color_srgb));
}

fn rectangle_points(center: PhysicalVec3, half_axes: [PhysicalVec3; 2]) -> [PhysicalVec3; 4] {
    let [first, second] = half_axes;
    [
        sub(sub(center, first), second),
        add(sub(center, second), first),
        add(add(center, first), second),
        add(sub(center, first), second),
    ]
}

fn ellipse_points(
    center: PhysicalVec3,
    radii: [PhysicalVec3; 2],
    segments: usize,
) -> Vec<PhysicalVec3> {
    (0..segments)
        .map(|index| {
            let angle = std::f64::consts::TAU * index as f64 / segments as f64;
            add(
                center,
                add(scale(radii[0], angle.cos()), scale(radii[1], angle.sin())),
            )
        })
        .collect()
}

/// Triangulate a physical-space polygon after projecting its verified plane onto its most stable
/// coordinate plane. Ear clipping is intentionally used instead of a triangle fan because ROI
/// polygons may be concave. Invalid input returns no fill rather than guessing a surface.
fn polygon_triangles(points: &[PhysicalVec3], color_srgb: [u8; 3]) -> Vec<OverlayPrimitive> {
    const EPSILON: f64 = 1e-9;
    let Some(normal) = polygon_normal(points, EPSILON) else {
        return Vec::new();
    };
    let origin = points[0];
    if points
        .iter()
        .any(|&point| dot(sub(point, origin), normal).abs() > EPSILON)
    {
        return Vec::new();
    }
    let dropped_axis = normal
        .iter()
        .enumerate()
        .max_by(|(_, left), (_, right)| left.abs().total_cmp(&right.abs()))
        .map(|(axis, _)| axis)
        .expect("a nonzero normal has a dominant axis");
    let projected: Vec<[f64; 2]> = points
        .iter()
        .copied()
        .map(|point| project(point, dropped_axis))
        .collect();
    let signed_area = polygon_area(&projected);
    if signed_area.abs() <= EPSILON {
        return Vec::new();
    }
    let winding = signed_area.signum();
    let mut remaining: Vec<usize> = (0..points.len()).collect();
    let mut result = Vec::with_capacity(points.len().saturating_sub(2));
    while remaining.len() > 3 {
        let mut clipped = false;
        for position in 0..remaining.len() {
            let previous = remaining[(position + remaining.len() - 1) % remaining.len()];
            let current = remaining[position];
            let next = remaining[(position + 1) % remaining.len()];
            if winding * cross_2d(projected[previous], projected[current], projected[next])
                <= EPSILON
            {
                continue;
            }
            if remaining.iter().copied().any(|candidate| {
                candidate != previous
                    && candidate != current
                    && candidate != next
                    && point_in_triangle(
                        projected[candidate],
                        projected[previous],
                        projected[current],
                        projected[next],
                        winding,
                        EPSILON,
                    )
            }) {
                continue;
            }
            result.push(OverlayPrimitive::Triangle {
                vertices: [points[previous], points[current], points[next]],
                color_srgb,
            });
            remaining.remove(position);
            clipped = true;
            break;
        }
        if !clipped {
            return Vec::new();
        }
    }
    result.push(OverlayPrimitive::Triangle {
        vertices: [
            points[remaining[0]],
            points[remaining[1]],
            points[remaining[2]],
        ],
        color_srgb,
    });
    result
}

fn polygon_normal(points: &[PhysicalVec3], epsilon: f64) -> Option<PhysicalVec3> {
    let origin = *points.first()?;
    for middle in points.iter().skip(1) {
        for end in points.iter().skip(2) {
            let normal = cross(sub(*middle, origin), sub(*end, origin));
            if dot(normal, normal) > epsilon * epsilon {
                return Some(normal);
            }
        }
    }
    None
}

fn sub(left: PhysicalVec3, right: PhysicalVec3) -> PhysicalVec3 {
    std::array::from_fn(|axis| left[axis] - right[axis])
}

fn dot(left: PhysicalVec3, right: PhysicalVec3) -> f64 {
    left.iter()
        .zip(right)
        .map(|(left, right)| left * right)
        .sum()
}

fn cross(left: PhysicalVec3, right: PhysicalVec3) -> PhysicalVec3 {
    [
        left[1] * right[2] - left[2] * right[1],
        left[2] * right[0] - left[0] * right[2],
        left[0] * right[1] - left[1] * right[0],
    ]
}

fn project(point: PhysicalVec3, dropped_axis: usize) -> [f64; 2] {
    match dropped_axis {
        0 => [point[1], point[2]],
        1 => [point[0], point[2]],
        2 => [point[0], point[1]],
        _ => unreachable!("a three-dimensional normal has only three axes"),
    }
}

fn polygon_area(points: &[[f64; 2]]) -> f64 {
    points
        .iter()
        .zip(points.iter().cycle().skip(1))
        .take(points.len())
        .map(|(left, right)| left[0] * right[1] - left[1] * right[0])
        .sum::<f64>()
        * 0.5
}

fn cross_2d(origin: [f64; 2], middle: [f64; 2], end: [f64; 2]) -> f64 {
    (middle[0] - origin[0]) * (end[1] - origin[1]) - (middle[1] - origin[1]) * (end[0] - origin[0])
}

fn point_in_triangle(
    point: [f64; 2],
    first: [f64; 2],
    second: [f64; 2],
    third: [f64; 2],
    winding: f64,
    epsilon: f64,
) -> bool {
    winding * cross_2d(first, second, point) >= -epsilon
        && winding * cross_2d(second, third, point) >= -epsilon
        && winding * cross_2d(third, first, point) >= -epsilon
}

fn append_segments(
    output: &mut Vec<OverlayPrimitive>,
    points: &[PhysicalVec3],
    closed: bool,
    radius: f32,
    color_srgb: [u8; 3],
) {
    for pair in points.windows(2) {
        output.push(OverlayPrimitive::Segment {
            start: pair[0],
            end: pair[1],
            radius,
            color_srgb,
        });
    }
    if closed {
        if let (Some(&start), Some(&end)) = (points.first(), points.last()) {
            output.push(OverlayPrimitive::Segment {
                start: end,
                end: start,
                radius,
                color_srgb,
            });
        }
    }
}

#[cfg(test)]
mod batch_tests {
    use super::*;

    struct TestProjector {
        reject_positive_x: bool,
    }

    impl AnnotationProjector for TestProjector {
        fn project(&self, position: PhysicalVec3) -> Option<ProjectedAnnotationVertex> {
            if self.reject_positive_x && position[0] > 0.0 {
                return None;
            }
            Some(ProjectedAnnotationVertex {
                pixel: [position[0] as f32, position[1] as f32],
                ray_distance: position[2] as f32,
            })
        }

        fn project_radius(&self, _position: PhysicalVec3, radius: f32) -> Option<f32> {
            Some(radius)
        }
    }

    #[test]
    fn immutable_batch_flattens_sources_and_preserves_source_spans() {
        let annotations = [
            Annotation::new(
                AnnotationId(4),
                "network-a",
                AnnotationGeometry::Polyline(vec![[0., 0., 0.], [1., 0., 0.], [2., 1., 0.]]),
                [1, 2, 3],
            )
            .unwrap(),
            Annotation::new(
                AnnotationId(9),
                "point-b",
                AnnotationGeometry::Point([4., 5., 6.]),
                [7, 8, 9],
            )
            .unwrap(),
        ];
        let style = OverlayStyle::new(1.5, 0.5).unwrap();
        let batch = annotation_primitive_batch(&annotations, style).unwrap();
        assert_eq!(batch.spans().len(), 2);
        assert_eq!(batch.primitives().len(), 3);
        assert_eq!(batch.spans()[0].annotation_id(), AnnotationId(4));
        assert_eq!(batch.primitives_for(batch.spans()[0]).unwrap().len(), 2);
        assert_eq!(batch.spans()[1].annotation_id(), AnnotationId(9));
        assert_eq!(batch.primitives_for(batch.spans()[1]).unwrap().len(), 1);
        assert_eq!(
            batch.primitives_for(batch.spans()[0]).unwrap(),
            annotation_overlay(&annotations[0], style).primitives
        );
    }

    #[test]
    fn span_projection_appends_transactionally_into_renderer_owned_storage() {
        let annotation = Annotation::new(
            AnnotationId(4),
            "network-a",
            AnnotationGeometry::Polyline(vec![[0., 0., 1.], [1., 0., 1.], [2., 1., 1.]]),
            [1, 2, 3],
        )
        .unwrap();
        let batch = annotation_primitive_batch(&[annotation], OverlayStyle::new(1.5, 0.5).unwrap())
            .unwrap();
        let extent = PhysicalExtent::new(32, 32).unwrap();
        let sentinel = PortableAnnotationPrimitive {
            kind: PortableAnnotationPrimitiveKind::Point,
            annotation_id: 99,
            color_srgb: [9, 9, 9],
            radius: 1.0,
            vertices: [ProjectedAnnotationVertex {
                pixel: [0.0, 0.0],
                ray_distance: 0.0,
            }; 3],
        };
        let mut output = vec![sentinel];

        let failure = project_annotation_primitive_span_into(
            &batch,
            batch.spans()[0],
            extent,
            &TestProjector {
                reject_positive_x: true,
            },
            &mut output,
        );
        assert!(matches!(
            failure,
            Err(AnnotationProjectionError::ProjectionUnavailable(_))
        ));
        assert_eq!(output, [sentinel]);

        let appended = project_annotation_primitive_span_into(
            &batch,
            batch.spans()[0],
            extent,
            &TestProjector {
                reject_positive_x: false,
            },
            &mut output,
        )
        .unwrap();
        assert_eq!(appended, 1..3);
        assert_eq!(output[0], sentinel);
    }

    #[test]
    fn batch_builder_rejects_invalid_style_state_without_partial_append() {
        let geometry = AnnotationGeometry::Point([1.0, 2.0, 3.0]);
        let mut builder = AnnotationPrimitiveBatchBuilder::default();
        assert!(matches!(
            builder.append_source(
                AnnotationId(4),
                std::iter::once(&geometry),
                [1, 2, 3],
                f32::NAN,
                false,
                true,
                OverlayStyle::new(1.0, 1.0).unwrap(),
            ),
            Err(SceneError::InvalidOpacity(value)) if value.is_nan()
        ));
        let batch = builder.finish();
        assert!(batch.primitives().is_empty());
        assert!(batch.spans().is_empty());
    }

    #[test]
    fn spans_cannot_be_applied_to_a_different_batch() {
        let annotation = |id| {
            Annotation::new(
                AnnotationId(id),
                "point",
                AnnotationGeometry::Point([0.0, 0.0, 1.0]),
                [1, 2, 3],
            )
            .unwrap()
        };
        let style = OverlayStyle::new(1.0, 1.0).unwrap();
        let first = annotation_primitive_batch(&[annotation(1)], style).unwrap();
        let second = annotation_primitive_batch(&[annotation(2)], style).unwrap();
        let foreign = first.spans()[0];
        assert_eq!(second.primitives_for(foreign), None);
        assert_eq!(
            project_annotation_primitive_span_into(
                &second,
                foreign,
                PhysicalExtent::new(8, 8).unwrap(),
                &TestProjector {
                    reject_positive_x: false,
                },
                &mut Vec::new(),
            ),
            Err(AnnotationProjectionError::InvalidPrimitiveSpan)
        );
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum OverlayError {
    InvalidLineRadius(f32),
    InvalidPointRadius(f32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AnnotationProjectionError {
    InvalidOpacity(f32),
    InvalidPrimitiveSpan,
    InvalidAnnotationId(AnnotationId),
    InvalidRadius(f32),
    ProjectionUnavailable(PhysicalVec3),
    NonFiniteVertex(ProjectedAnnotationVertex),
    NegativeRayDistance(f32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PickError {
    InvalidMaxRayDistance(f64),
    NonFiniteRay,
    ZeroDirection,
}

impl fmt::Display for PickError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidMaxRayDistance(distance) => {
                write!(formatter, "invalid maximum ray distance: {distance}")
            }
            Self::NonFiniteRay => write!(formatter, "annotation pick ray must be finite"),
            Self::ZeroDirection => {
                write!(formatter, "annotation pick ray direction must be non-zero")
            }
        }
    }
}

impl std::error::Error for PickError {}

impl fmt::Display for OverlayError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLineRadius(radius) => {
                write!(
                    formatter,
                    "annotation line radius must be finite and positive, got {radius}"
                )
            }
            Self::InvalidPointRadius(radius) => {
                write!(
                    formatter,
                    "annotation point radius must be finite and positive, got {radius}"
                )
            }
        }
    }
}

impl std::error::Error for OverlayError {}

impl fmt::Display for AnnotationProjectionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidOpacity(value) => write!(formatter, "invalid annotation opacity {value}"),
            Self::InvalidPrimitiveSpan => {
                write!(
                    formatter,
                    "annotation primitive span belongs to another batch"
                )
            }
            Self::InvalidAnnotationId(id) => write!(
                formatter,
                "annotation ID {id:?} cannot fit portable GPU record"
            ),
            Self::InvalidRadius(radius) => {
                write!(formatter, "invalid projected annotation radius: {radius}")
            }
            Self::ProjectionUnavailable(position) => write!(
                formatter,
                "camera cannot project annotation position {position:?}"
            ),
            Self::NonFiniteVertex(vertex) => write!(
                formatter,
                "camera produced non-finite annotation vertex {vertex:?}"
            ),
            Self::NegativeRayDistance(distance) => write!(
                formatter,
                "camera produced negative annotation ray distance: {distance}"
            ),
        }
    }
}

impl std::error::Error for AnnotationProjectionError {}
