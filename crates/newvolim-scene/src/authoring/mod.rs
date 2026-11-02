//! Vector annotation authoring model, with QuPath-compatible interchange semantics.
//!
//! # Why this shape
//!
//! OME-Zarr specifies no vector annotation at all (`info_roi.md`), so the
//! question is whose model to borrow. `info_annotation_formats.md` works it
//! through; the answer is **QuPath's GeoJSON dialect**, because it is what the
//! tool we want to replace reads and writes, because its coordinate system is
//! already ours — full-resolution pixels, origin top-left, y down — and because
//! OME-XML's ROI model cannot express a polygon with a hole at all, its only
//! composition operator being `Union`.
//!
//! So [`Geometry`] is RFC 7946's geometry set, serialising as GeoJSON verbatim,
//! and [`Annotation`] carries QuPath's per-object properties beside it.
//!
//! # What we add, and why it is written down
//!
//! QuPath and OME-XML both say **one plane per shape**: a 3D region is several
//! shapes. This viewer allows a shape to span a *range* of z planes
//! ([`Annotation::z_extent`]), which is more expressive than either, because a
//! box drawn through a stack is the common case here and one row per plane is a
//! poor way to say it. That is a deviation, and the group attributes record it
//! so a reader is told rather than left to infer.

use newvolim_protocol::{AnnotationSemantic, LandmarkPosition, OrthogonalPlane};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

mod document;
pub use document::Annotation;
pub use document::AnnotationContent;
pub use document::AnnotationContentKind;
pub use document::AnnotationRole;

impl AnnotationContent<'_> {
    pub const fn kind(self) -> AnnotationContentKind {
        match self {
            Self::Geometry(_) => AnnotationContentKind::Geometry,
            Self::Landmark(_) => AnnotationContentKind::Landmark,
            Self::Graph(_) => AnnotationContentKind::Graph,
        }
    }
}

mod geometry;
pub use geometry::Geometry;
pub use geometry::Point;
pub use geometry::Ring;

fn is_xy_plane(plane: &OrthogonalPlane) -> bool {
    *plane == OrthogonalPlane::Xy
}

/// Stable class colour from the source viewer. Class order never changes its colour.
pub fn class_color(class: &str) -> [u8; 3] {
    let mut hash: u32 = 2_166_136_261;
    for byte in class.as_bytes() {
        hash ^= *byte as u32;
        hash = hash.wrapping_mul(16_777_619);
    }
    let h = ((hash >> 8) & 1023) as f32 / 1023.0;
    let s = 0.55 + ((hash >> 18) & 63) as f32 / 63.0 * 0.35;
    let v = 0.75 + ((hash >> 24) & 63) as f32 / 63.0 * 0.25;
    let i = (h * 6.0).floor();
    let f = h * 6.0 - i;
    let (p, q, t) = (v * (1.0 - s), v * (1.0 - f * s), v * (1.0 - (1.0 - f) * s));
    let rgb = match (i as i32).rem_euclid(6) {
        0 => [v, t, p],
        1 => [q, v, p],
        2 => [p, v, t],
        3 => [p, q, v],
        4 => [t, p, v],
        _ => [v, p, q],
    };
    rgb.map(|channel| (channel * 255.0).round() as u8)
}

mod geometry_operations;

mod geometry_helpers;
use geometry_helpers::closed;
use geometry_helpers::distance_to_segment;
use geometry_helpers::inside;
use geometry_helpers::ring_area;

mod plane;
pub use plane::Plane;

impl AnnotationRole {
    pub fn as_str(&self) -> &'static str {
        match self {
            AnnotationRole::Annotation => "annotation",
            AnnotationRole::Detection => "detection",
            AnnotationRole::Cell => "cell",
            AnnotationRole::Tile => "tile",
            AnnotationRole::TmaCore => "tmaCore",
            AnnotationRole::Root => "root",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value {
            "detection" => AnnotationRole::Detection,
            "cell" => AnnotationRole::Cell,
            "tile" => AnnotationRole::Tile,
            "tmaCore" => AnnotationRole::TmaCore,
            "root" => AnnotationRole::Root,
            _ => AnnotationRole::Annotation,
        }
    }
}

impl Default for Annotation {
    fn default() -> Self {
        Annotation {
            id: 0,
            geometry: Geometry::Point([0.0, 0.0]),
            orthogonal_plane: OrthogonalPlane::Xy,
            plane: Plane::default(),
            z_extent: 0,
            t_extent: 0,
            label: String::new(),
            class_color: None,
            name: None,
            color: None,
            object_type: AnnotationRole::Annotation,
            locked: false,
            is_ellipse: false,
            nucleus: None,
            missing: false,
            measurements: BTreeMap::new(),
            metadata: BTreeMap::new(),
            parent: None,
            uuid: None,
            stroke_width: None,
            dense_region: false,
            semantic: None,
        }
    }
}

mod slice_projection;

mod document_operations;

mod slice_geometry;
use slice_geometry::graph_slice_geometry;
use slice_geometry::polygon_cross_sections;
use slice_geometry::projected_line_cross_section;

/// The annotation under a click: the smallest one that contains the point.
///
/// Smallest-first is what makes a shape drawn inside another selectable — with
/// a topmost-first rule the outer one would swallow every click in its area.
/// A point or a line has zero area and therefore always wins over a region that
/// surrounds it, which is the behaviour you want when marking cells inside a
/// drawn boundary.
///
/// Shared between server and client rather than being an endpoint, because the
/// client holds every row and should not pay a round trip to learn what it
/// already knows — and two implementations of "which shape did they mean" would
/// disagree the first time either changed.
pub fn pick_annotation(
    annotations: &[Annotation],
    x: f64,
    y: f64,
    pad: f64,
) -> Option<&Annotation> {
    annotations
        .iter()
        .filter(|item| item.contains(x, y, pad))
        .min_by(|a, b| a.geometry.area().total_cmp(&b.geometry.area()))
}

/// The annotation a new shape belongs *inside*: the smallest one that contains
/// it and is bigger than it.
///
/// This is QuPath's rule. Its hierarchy is spatial rather than something you
/// assemble by hand — an object goes under the smallest annotation that covers
/// it — which is why drawing a cell inside a region makes it a child of that
/// region without anybody saying so.
///
/// "Contains" is tested on every vertex, not on a centroid: a shape that pokes
/// out of a region is not inside it, and a crescent's centroid is not even in
/// itself.
pub fn containing_parent(annotations: &[Annotation], child: &Annotation) -> Option<u64> {
    let area = child.geometry.area();
    let mut best: Option<&Annotation> = None;
    for candidate in annotations {
        if candidate.id == child.id || candidate.geometry.area() <= area {
            continue;
        }
        // Only something drawn on the same plane can contain it; a region on
        // slice 3 does not enclose a cell on slice 40.
        if !candidate.at_plane(child.plane.z, child.plane.t) {
            continue;
        }
        let mut inside = true;
        child.geometry.for_each_point(&mut |p| {
            inside &= candidate.geometry.contains(p[0], p[1], 0.0);
        });
        if !inside {
            continue;
        }
        if best.is_none_or(|current| candidate.geometry.area() < current.geometry.area()) {
            best = Some(candidate);
        }
    }
    best.map(|parent| parent.id)
}

/// Every annotation in nesting order: each parent immediately followed by its
/// children, with the depth each one sits at.
///
/// Depth-first so a list reads as a tree, and iterative so a file that claims a
/// cycle — which a hand-edited one can — does not recurse forever. Anything
/// whose parent is missing or circular comes back at the top level rather than
/// vanishing.
pub fn in_tree_order(annotations: &[Annotation]) -> Vec<(&Annotation, usize)> {
    let mut out: Vec<(&Annotation, usize)> = Vec::with_capacity(annotations.len());
    let mut placed = vec![false; annotations.len()];

    fn children(annotations: &[Annotation], parent: u64) -> Vec<usize> {
        annotations
            .iter()
            .enumerate()
            .filter(|(_, a)| a.parent == Some(parent))
            .map(|(index, _)| index)
            .collect()
    }

    let known: Vec<u64> = annotations.iter().map(|a| a.id).collect();
    // Roots: no parent, or a parent nothing in the set answers to.
    let mut stack: Vec<(usize, usize)> = annotations
        .iter()
        .enumerate()
        .filter(|(_, a)| a.parent.is_none_or(|p| !known.contains(&p)))
        .map(|(index, _)| (index, 0))
        .rev()
        .collect();

    while let Some((index, depth)) = stack.pop() {
        if placed[index] {
            continue;
        }
        placed[index] = true;
        out.push((&annotations[index], depth));
        for child in children(annotations, annotations[index].id)
            .into_iter()
            .rev()
        {
            if !placed[child] {
                stack.push((child, depth + 1));
            }
        }
    }
    // A cycle leaves rows unplaced; they belong in the list all the same.
    for (index, annotation) in annotations.iter().enumerate() {
        if !placed[index] {
            out.push((annotation, 0));
        }
    }
    out
}

#[cfg(test)]
mod tests;
