//! Display adapters for typed graphs; the stored topology remains authoritative.
use crate::{qupath::Geometry, AnnotationGeometry};
use newvolim_protocol::{OrthogonalPlane, TraceGraphData};
use std::collections::BTreeSet;

pub fn physical_geometry(
    graph: &TraceGraphData,
    mut to_physical: impl FnMut([f64; 3]) -> Result<[f64; 3], String>,
) -> Result<Vec<AnnotationGeometry>, String> {
    let mut output = Vec::new();
    let paths = graph.edge_polylines()?;
    if !graph.enabled {
        return Ok(output);
    }
    for path in paths {
        output.push(AnnotationGeometry::Polyline(
            path.into_iter()
                .map(&mut to_physical)
                .collect::<Result<_, _>>()?,
        ));
    }
    let used: BTreeSet<_> = graph
        .edges
        .iter()
        .flat_map(|e| [e.source.as_str(), e.target.as_str()])
        .collect();
    for n in &graph.nodes {
        if graph.show_nodes || !used.contains(n.id.as_str()) {
            output.push(AnnotationGeometry::Point(to_physical(n.position)?));
        }
    }
    Ok(output)
}

/// Clip every segment to the requested source-voxel slab. Do not project remote branches into it.
pub fn slice_geometry(
    graph: &TraceGraphData,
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
        .flat_map(|e| [e.source.as_str(), e.target.as_str()])
        .collect();
    for n in &graph.nodes {
        if (graph.show_nodes || !used.contains(n.id.as_str()))
            && (n.position[axis] - cut).abs() <= half
        {
            let uv = frame.xyz_to_plane(n.position).0;
            // A zero-length round-capped stroke is a point; it does not invent an edge.
            lines.push(vec![uv, uv]);
        }
    }
    (!lines.is_empty()).then_some(Geometry::MultiLineString(lines))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn graph() -> TraceGraphData {
        serde_json::from_value(serde_json::json!({
        "graphId":"trace", "coordinateSystem":{"id":"source","datasetId":"d","sourceRevision":"r","axes":["x","y","z"],"units":[null,null,null],"space":"levelZeroVoxelCenter"},
        "nodes":[{"id":"a","position":[0.,0.,0.]},{"id":"b","position":[10.,0.,10.]},{"id":"c","position":[2.,9.,5.]}],
        "edges":[{"id":"ab","source":"a","target":"b"}]
    })).unwrap()
    }
    #[test]
    fn clipping_does_not_project_a_whole_remote_branch_into_a_slice() {
        let g = graph();
        let Some(Geometry::MultiLineString(lines)) =
            slice_geometry(&g, OrthogonalPlane::Xy, 5., 0.5)
        else {
            panic!()
        };
        assert_eq!(lines[0], vec![[4.5, 0.], [5.5, 0.]]);
        assert_eq!(lines[1], vec![[2., 9.], [2., 9.]]);
        assert!(slice_geometry(&g, OrthogonalPlane::Xy, 20., 0.5).is_none());
        let Some(Geometry::MultiLineString(lines)) =
            slice_geometry(&g, OrthogonalPlane::Yz, 5., 0.5)
        else {
            panic!()
        };
        assert_eq!(lines[0], vec![[0., 4.5], [0., 5.5]]);
    }
    #[test]
    fn anisotropic_scene_mapping_and_geojson_roundtrip_keep_the_network() {
        let g = graph();
        let before = g.clone();
        let rendered = physical_geometry(&g, |p| {
            Ok([10. + p[0] * 2., 20. + p[1] * 3., 30. + p[2] * 7.])
        })
        .unwrap();
        assert_eq!(
            rendered[0],
            AnnotationGeometry::Polyline(vec![[10., 20., 30.], [30., 20., 100.]])
        );
        assert_eq!(rendered[1], AnnotationGeometry::Point([14., 47., 65.]));
        assert_eq!(g, before);
        let item = crate::qupath::Annotation {
            semantic: Some(newvolim_protocol::AnnotationSemantic::Graph(g.clone())),
            locked: true,
            ..Default::default()
        };
        let bytes = crate::qupath_geojson::write(&[item]).unwrap();
        let decoded = crate::qupath_geojson::parse(&bytes).unwrap();
        assert_eq!(
            decoded[0].semantic,
            Some(newvolim_protocol::AnnotationSemantic::Graph(g))
        );
    }
}
