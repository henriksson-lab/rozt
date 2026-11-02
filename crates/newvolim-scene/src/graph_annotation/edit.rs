//! Validated edits of generic graph annotations.

use newvolim_protocol::{TraceAlgorithmRecord, TraceGraphData};

/// Return a validated copy with one edge path replaced.
///
/// The caller separately checks source revision, annotation/layer selection, lock state, and its
/// stale-edit snapshot before commit. Unrelated node/edge payloads and IDs are preserved. Fitted
/// edge radii become unknown because old radius samples do not describe the new curve.
pub fn replace_edge_path(
    graph: &TraceGraphData,
    edge_id: &str,
    points: Vec<[f64; 3]>,
) -> Result<TraceGraphData, String> {
    graph.validate()?;
    let old = graph
        .edges
        .iter()
        .find(|edge| edge.id == edge_id)
        .ok_or("edge not found")?;
    let source = graph
        .nodes
        .iter()
        .find(|node| node.id == old.source)
        .ok_or("source node absent")?;
    let target = graph
        .nodes
        .iter()
        .find(|node| node.id == old.target)
        .ok_or("target node absent")?;
    if points.len() < 2
        || points.first() != Some(&source.position)
        || points.last() != Some(&target.position)
    {
        return Err("replacement endpoints must exactly match existing shared nodes".into());
    }
    let mut updated = graph.clone();
    let edge = updated
        .edges
        .iter_mut()
        .find(|edge| edge.id == edge_id)
        .expect("validated edge identity remains present in clone");
    edge.points = points;
    edge.radii = None;
    edge.provenance.push(TraceAlgorithmRecord {
        producer: "blockflow:vessel-trace".into(),
        method: "fixed shared endpoints; fitted radius unknown".into(),
        configuration: serde_json::Value::Null,
        result: serde_json::json!({"radiusKnown": false}),
    });
    updated.validate()?;
    Ok(updated)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacement_preserves_branch_payloads_and_rejects_endpoint_drift() {
        let graph: TraceGraphData = serde_json::from_value(serde_json::json!({"graphId":"g","coordinateSystem":{"id":"c","datasetId":"d","sourceRevision":"r","axes":["x","y","z"],"units":[null,null,null],"space":"levelZeroVoxelCenter"},"nodes":[{"id":"a","position":[0.,0.,0.]},{"id":"b","position":[2.,0.,0.]},{"id":"c","position":[2.,2.,0.]}],"edges":[{"id":"fit","source":"a","target":"b","points":[[0.,0.,0.],[2.,0.,0.]],"radii":[1.,1.]},{"id":"keep","source":"b","target":"c","attributes":{"identity":"preserve"}}],"radiusUnit":"um"})).unwrap();
        let changed = replace_edge_path(
            &graph,
            "fit",
            vec![[0., 0., 0.], [1., 0.2, 0.], [2., 0., 0.]],
        )
        .unwrap();
        assert_eq!(graph.nodes, changed.nodes);
        assert_eq!(graph.edges[1], changed.edges[1]);
        assert_eq!(changed.edges[0].radii, None);
        assert!(replace_edge_path(&graph, "fit", vec![[0., 0., 0.], [2.001, 0., 0.]]).is_err());
        assert_eq!(graph.edges[0].points.len(), 2);
    }
}
