//! Projection of stored graph topology into backend-neutral scene geometry.

use crate::render_annotation_geometry::AnnotationGeometry;
use newvolim_protocol::TraceGraphData;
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
        .flat_map(|edge| [edge.source.as_str(), edge.target.as_str()])
        .collect();
    for node in &graph.nodes {
        if graph.show_nodes || !used.contains(node.id.as_str()) {
            output.push(AnnotationGeometry::Point(to_physical(node.position)?));
        }
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph() -> TraceGraphData {
        serde_json::from_value(serde_json::json!({
            "graphId":"trace", "coordinateSystem":{"id":"source","datasetId":"d","sourceRevision":"r","axes":["x","y","z"],"units":[null,null,null],"space":"levelZeroVoxelCenter"},
            "nodes":[{"id":"a","position":[0.,0.,0.]},{"id":"b","position":[10.,0.,10.]},{"id":"c","position":[2.,9.,5.]}],
            "edges":[{"id":"ab","source":"a","target":"b"}]
        }))
        .unwrap()
    }

    #[test]
    fn anisotropic_scene_mapping_keeps_the_graph_authority_unchanged() {
        let graph = graph();
        let before = graph.clone();
        let rendered = physical_geometry(&graph, |point| {
            Ok([
                10. + point[0] * 2.,
                20. + point[1] * 3.,
                30. + point[2] * 7.,
            ])
        })
        .unwrap();
        assert_eq!(
            rendered[0],
            AnnotationGeometry::Polyline(vec![[10., 20., 30.], [30., 20., 100.]])
        );
        assert_eq!(rendered[1], AnnotationGeometry::Point([14., 47., 65.]));
        assert_eq!(graph, before);
    }
}
