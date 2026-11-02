// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use super::*;

/// Clip a semantic graph to one source-voxel slab without projecting remote branches into it.
/// This returns QuPath geometry, so it belongs with the annotation projection authority rather
/// than making the typed graph adapter depend back on this module.
pub(super) fn graph_slice_geometry(
    graph: &newvolim_protocol::TraceGraphData,
    plane: OrthogonalPlane,
    cut: f64,
    slab: f64,
) -> Option<Geometry> {
    if !graph.enabled || !cut.is_finite() || !slab.is_finite() {
        return None;
    }
    let frame = plane.frame();
    let axis = frame.axis_indices().2;
    let half = slab.max(0.0);
    let mut lines = Vec::new();
    for path in graph.edge_polylines().ok()? {
        for pair in path.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            let delta = b[axis] - a[axis];
            let (mut lo, mut hi) = (0.0_f64, 1.0_f64);
            if delta.abs() < f64::EPSILON {
                if (a[axis] - cut).abs() > half {
                    continue;
                }
            } else {
                let x = (cut - half - a[axis]) / delta;
                let y = (cut + half - a[axis]) / delta;
                lo = lo.max(x.min(y));
                hi = hi.min(x.max(y));
                if lo > hi {
                    continue;
                }
            }
            let point = |t: f64| {
                frame
                    .xyz_to_plane(std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t))
                    .0
            };
            lines.push(vec![point(lo), point(hi)]);
        }
    }
    let used: BTreeSet<_> = graph
        .edges
        .iter()
        .flat_map(|edge| [edge.source.as_str(), edge.target.as_str()])
        .collect();
    for node in &graph.nodes {
        if (graph.show_nodes || !used.contains(node.id.as_str()))
            && (node.position[axis] - cut).abs() <= half
        {
            let uv = frame.xyz_to_plane(node.position).0;
            lines.push(vec![uv, uv]);
        }
    }
    (!lines.is_empty()).then_some(Geometry::MultiLineString(lines))
}

fn segment_crossing(a: Point, b: Point, axis: usize, cut: f64) -> Option<f64> {
    let da = a[axis] - cut;
    let db = b[axis] - cut;
    if (da <= 0.0 && db > 0.0) || (db <= 0.0 && da > 0.0) {
        let ratio = (cut - a[axis]) / (b[axis] - a[axis]);
        Some(a[1 - axis] + ratio * (b[1 - axis] - a[1 - axis]))
    } else {
        None
    }
}

fn cross_section_points(points: &[Point], axis: usize, cut: f64) -> Vec<f64> {
    points
        .windows(2)
        .filter_map(|segment| segment_crossing(segment[0], segment[1], axis, cut))
        .collect()
}

pub(super) fn projected_line_cross_section(
    points: &[Point],
    axis: usize,
    cut: f64,
    depth: [f64; 2],
    project: &impl Fn(f64, f64) -> Point,
) -> Option<Geometry> {
    let mut lines = cross_section_points(points, axis, cut)
        .into_iter()
        .map(|common| vec![project(common, depth[0]), project(common, depth[1])])
        .collect::<Vec<_>>();
    if lines.is_empty() {
        None
    } else if lines.len() == 1 && depth[0] == depth[1] {
        Some(Geometry::Point(lines[0][0]))
    } else if lines.len() == 1 {
        Some(Geometry::LineString(lines.remove(0)))
    } else {
        Some(Geometry::MultiLineString(lines))
    }
}

pub(super) fn polygon_cross_sections(rings: &[Ring], axis: usize, cut: f64) -> Vec<[f64; 2]> {
    let mut crossings = rings
        .iter()
        .flat_map(|ring| {
            let mut closed = ring.clone();
            if closed.first() != closed.last() {
                if let Some(first) = closed.first().copied() {
                    closed.push(first);
                }
            }
            cross_section_points(&closed, axis, cut)
        })
        .collect::<Vec<_>>();
    crossings.sort_by(f64::total_cmp);
    crossings
        .chunks_exact(2)
        .map(|pair| [pair[0], pair[1]])
        .collect()
}
