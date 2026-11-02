//! Display adapters for typed graphs; the stored topology remains authoritative.
use crate::AnnotationGeometry;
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
        .flat_map(|e| [e.source.as_str(), e.target.as_str()])
        .collect();
    for n in &graph.nodes {
        if graph.show_nodes || !used.contains(n.id.as_str()) {
            output.push(AnnotationGeometry::Point(to_physical(n.position)?));
        }
    }
    Ok(output)
}

#[cfg(test)]
mod tests;
