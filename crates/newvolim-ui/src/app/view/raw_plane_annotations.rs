use super::browser_geometry::physical_size;
use super::raw_plane_components::{AnnotationDrag, AnnotationHandle};
use crate::api;
use crate::api::source_chunks_from_le_bytes;
use crate::api::OrthogonalPlane as Plane;
use crate::api::{
    chunks_from_le_bytes, plane_tile_level, raw_plane_channel_enabled, LabelSummary,
    LayerChannelSummary, SceneChunksRequest, SourceChunkValues, SourcePlaneChunksRequest,
    TileDisplayRecipe,
};
use crate::app::application::session::Session;
use crate::app::http_client::{get_route_bytes, post_route, post_route_bytes};
use crate::app::services::http_client::js_error;
use crate::app::services::plane_cache::RawLabelTileKey;
use crate::app::services::plane_cache::{RawLabelTileCache, RawSourcePlanCache};
use crate::app::services::plane_viewport::PlaneViewport;
use crate::dataset_workspace::DatasetTabId;
use crate::lifecycle::CancellationToken;
use crate::plane_loading::{
    PlaneRetryState, RawChunkCache, RawChunkKey, RawChunkRequest, SourcePlanKey,
};
use crate::plane_mapping::PlaneLayerMapping;
use crate::ui_capabilities::{PaneCapability as PanePreset, ToolCapability as AnnotationTool};
use crate::workspace_presentation::PaneId;
use futures::StreamExt;
use leptos::prelude::*;
use newvolim_scene::qupath::{Annotation, Geometry};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

pub(in crate::app) fn annotation_z_fade(item: &Annotation, z: i32, slab: f64) -> f64 {
    let end = item.plane.z as i64 + item.z_extent as i64;
    let distance = if (z as i64) < item.plane.z as i64 {
        item.plane.z as i64 - z as i64
    } else if z as i64 > end {
        z as i64 - end
    } else {
        0
    };
    if slab > 0.0 {
        (1.0 - distance as f64 / slab).clamp(0.0, 1.0)
    } else {
        1.0
    }
}

/// The lineage layout treats the normal Pan tool as a click-or-pan gesture: a stationary click
/// inspects the cell beneath it, while crossing the existing drag threshold pans the XY view.
/// Explicit drawing/editing tools keep ownership of their clicks, and Space remains an
/// unconditional temporary pan modifier.
pub(in crate::app) fn implicitly_inspects_lineage(
    preset: PanePreset,
    plane: Plane,
    tool: AnnotationTool,
    temporary_pan: bool,
) -> bool {
    preset == PanePreset::TwoDLineage
        && plane == Plane::Xy
        && tool == AnnotationTool::Pan
        && !temporary_pan
}

pub(in crate::app) fn selected_handle(
    annotation: &Annotation,
    at: [f64; 2],
    pad: f64,
) -> AnnotationHandle {
    if annotation.is_ellipse || is_rectangle_annotation(annotation) {
        if let Some([x0, y0, x1, y1]) = annotation.bounds() {
            for (corner, opposite) in [
                ([x0, y0], [x1, y1]),
                ([x1, y0], [x0, y1]),
                ([x1, y1], [x0, y0]),
                ([x0, y1], [x1, y0]),
            ] {
                if (corner[0] - at[0]).hypot(corner[1] - at[1]) <= pad {
                    return AnnotationHandle::Corner(opposite);
                }
            }
        }
    } else {
        for (path_index, path) in annotation.geometry.outlines().iter().enumerate() {
            for (vertex_index, point) in path.iter().enumerate() {
                if (point[0] - at[0]).hypot(point[1] - at[1]) <= pad {
                    return AnnotationHandle::Vertex(path_index, vertex_index);
                }
            }
        }
    }
    AnnotationHandle::Body
}

pub(in crate::app) fn closest_annotation_edge(
    annotation: &Annotation,
    at: [f64; 2],
    pad: f64,
) -> Option<(usize, usize)> {
    let mut closest = None;
    let mut best = pad * pad;
    for (path_index, path) in annotation.geometry.outlines().iter().enumerate() {
        for (edge_index, pair) in path.windows(2).enumerate() {
            let (a, b) = (pair[0], pair[1]);
            let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
            let length = dx * dx + dy * dy;
            if length <= 0.0 {
                continue;
            }
            let t = (((at[0] - a[0]) * dx + (at[1] - a[1]) * dy) / length).clamp(0.0, 1.0);
            let distance = (at[0] - a[0] - t * dx).powi(2) + (at[1] - a[1] - t * dy).powi(2);
            if distance < best {
                best = distance;
                closest = Some((path_index, edge_index));
            }
        }
    }
    closest
}

pub(in crate::app) fn is_rectangle_annotation(annotation: &Annotation) -> bool {
    match &annotation.geometry {
        Geometry::Polygon(rings) if rings.len() == 1 && rings[0].len() == 5 => {
            let p = &rings[0];
            p[0] == p[4]
                && p[0][1] == p[1][1]
                && p[1][0] == p[2][0]
                && p[2][1] == p[3][1]
                && p[3][0] == p[0][0]
        }
        _ => false,
    }
}

pub(in crate::app) fn move_annotation_drag(drag: &AnnotationDrag, at: [f64; 2]) -> Annotation {
    let mut next = drag.original.clone();
    let dx = at[0] - drag.start[0];
    let dy = at[1] - drag.start[1];
    match drag.handle {
        AnnotationHandle::Body => next.geometry.translate(dx, dy),
        AnnotationHandle::Vertex(path, vertex) => {
            next.geometry.move_vertex(path, vertex, dx, dy);
        }
        AnnotationHandle::Corner(opposite) => {
            let sx = if (drag.start[0] - opposite[0]).abs() > 1e-6 {
                (at[0] - opposite[0]) / (drag.start[0] - opposite[0])
            } else {
                1.0
            };
            let sy = if (drag.start[1] - opposite[1]).abs() > 1e-6 {
                (at[1] - opposite[1]) / (drag.start[1] - opposite[1])
            } else {
                1.0
            };
            next.geometry
                .scale_about(opposite[0], opposite[1], sx.max(0.01), sy.max(0.01));
        }
    }
    next
}
