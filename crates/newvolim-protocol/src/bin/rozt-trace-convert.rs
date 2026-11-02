//! Offline, explicit-calibration adapters; no image resampling or tracing.
use newvolim_protocol::{
    AnnotationSemantic, Axis3, LandmarkCoordinateSpace, LandmarkCoordinateSystem, TraceGraphData,
    TraceGraphEdge, TraceGraphNode,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::BTreeMap, fs, path::Path};
#[derive(Deserialize)]
struct Frame {
    shape_xyz: [usize; 3],
    spacing_mm: [f64; 3],
    origin_mm: [f64; 3],
}
impl Frame {
    fn validate(&self) -> Result<(), String> {
        if self.shape_xyz.contains(&0)
            || !self.spacing_mm.iter().all(|x| x.is_finite() && *x > 0.)
            || !self.origin_mm.iter().all(|x| x.is_finite())
        {
            return Err("invalid source frame".into());
        }
        Ok(())
    }
    fn voxel(&self, p: [f64; 3]) -> [f64; 3] {
        std::array::from_fn(|i| (p[i] - self.origin_mm[i]) / self.spacing_mm[i])
    }
}
fn parse(
    format: &str,
    text: &str,
    frame: &Frame,
    cs: LandmarkCoordinateSystem,
    id: String,
) -> Result<TraceGraphData, String> {
    frame.validate()?;
    let mut g = TraceGraphData {
        graph_id: id,
        coordinate_system: cs,
        nodes: vec![],
        edges: vec![],
        directed: false,
        enabled: true,
        show_nodes: false,
        show_through_volume: false,
        radius_unit: Some("millimeter".into()),
        description: None,
        attributes: BTreeMap::from([("inputFormat".into(), format.into())]),
        properties: Default::default(),
        provenance: Vec::new(),
    };
    if format == "native-mm" {
        let v: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
        g.directed = v.get("directed").and_then(Value::as_bool).unwrap_or(false);
        if let Some(f) = v.get("frame") {
            let f: Frame = serde_json::from_value(f.clone()).map_err(|e| e.to_string())?;
            if f.shape_xyz != frame.shape_xyz
                || f.spacing_mm != frame.spacing_mm
                || f.origin_mm != frame.origin_mm
            {
                return Err("input graph frame differs from requested source calibration".into());
            }
        }
        for n in v["nodes"].as_array().ok_or("missing nodes")? {
            let pos: [f64; 3] =
                serde_json::from_value(n["position_mm"].clone()).map_err(|e| e.to_string())?;
            let radius = if n["radius_found"] == false {
                None
            } else {
                n["radius_mm"].as_f64().filter(|r| *r > 0.)
            };
            g.nodes.push(TraceGraphNode {
                id: n["id"]
                    .as_u64()
                    .ok_or("node id must be an unsigned integer")?
                    .to_string(),
                position: frame.voxel(pos),
                radius,
                node_type: n["kind"].as_str().map(str::to_owned),
                attributes: BTreeMap::new(),
                properties: Default::default(),
                provenance: Vec::new(),
            });
        }
        let positions: BTreeMap<_, _> =
            g.nodes.iter().map(|n| (n.id.clone(), n.position)).collect();
        for (i, e) in v["edges"]
            .as_array()
            .ok_or("missing edges")?
            .iter()
            .enumerate()
        {
            let source = e["source"]
                .as_u64()
                .ok_or("invalid edge source")?
                .to_string();
            let target = e["target"]
                .as_u64()
                .ok_or("invalid edge target")?
                .to_string();
            let points: Vec<[f64; 3]> = if e["polyline_mm"].is_array() {
                serde_json::from_value::<Vec<[f64; 3]>>(e["polyline_mm"].clone())
                    .map_err(|e| e.to_string())?
                    .into_iter()
                    .map(|p| frame.voxel(p))
                    .collect()
            } else {
                vec![]
            };
            // Do not repair mismatched endpoints: rejection identifies a corrupt import.
            if !positions.contains_key(&source) || !positions.contains_key(&target) {
                return Err("dangling input edge".into());
            }
            let radii = e
                .get("radii_mm")
                .and_then(Value::as_array)
                .and_then(|r| r.iter().map(Value::as_f64).collect::<Option<Vec<_>>>())
                .filter(|r| !r.is_empty() && r.iter().all(|x| *x > 0.));
            g.edges.push(TraceGraphEdge {
                id: e
                    .get("id")
                    .and_then(Value::as_u64)
                    .map(|x| x.to_string())
                    .unwrap_or_else(|| i.to_string()),
                source,
                target,
                points,
                radii,
                attributes: BTreeMap::new(),
                properties: Default::default(),
                provenance: Vec::new(),
            });
        }
        if let Some(flag) = v.get("input_GT_derived_oracle") {
            g.attributes
                .insert("inputGTDerivedOracle".into(), flag.to_string());
        }
        g.description=Some("Imported physical-XYZ trace network; biological identity is supplied by the producer; line width is a display style.".into());
    } else if ["swc-voxel", "swc-um", "swc-mm"].contains(&format) {
        g.directed = true;
        if format == "swc-voxel" {
            g.radius_unit = Some("voxel".into())
        }
        let factor = if format == "swc-um" { 0.001 } else { 1. };
        let mut parents = Vec::new();
        for (line_no, line) in text.lines().enumerate() {
            let cols: Vec<_> = line
                .split('#')
                .next()
                .unwrap_or("")
                .split_whitespace()
                .collect();
            if cols.is_empty() {
                continue;
            }
            if cols.len() < 7 {
                return Err(format!("SWC line{} needs seven columns", line_no + 1));
            }
            let id = cols[0].parse::<i64>().map_err(|e| e.to_string())?;
            let parent = cols[6].parse::<i64>().map_err(|e| e.to_string())?;
            let kind = cols[1].parse::<i32>().map_err(|e| e.to_string())?;
            if id < 0 || parent < -1 {
                return Err("invalid SWC identifier".into());
            }
            let mut p = [0.; 3];
            for i in 0..3 {
                p[i] = cols[i + 2].parse::<f64>().map_err(|e| e.to_string())? * factor
            }
            let r = cols[5].parse::<f64>().map_err(|e| e.to_string())? * factor;
            if !r.is_finite() || r < 0. {
                return Err("invalid SWC radius".into());
            }
            if format != "swc-voxel" {
                p = frame.voxel(p)
            }
            g.nodes.push(TraceGraphNode {
                id: id.to_string(),
                position: p,
                radius: (r > 0.).then_some(r),
                node_type: Some(format!("swc:{kind}")),
                attributes: BTreeMap::new(),
                properties: Default::default(),
                provenance: Vec::new(),
            });
            parents.push((id, parent));
        }
        for (id, parent) in parents {
            if parent != -1 {
                g.edges.push(TraceGraphEdge {
                    id: format!("{parent}->{id}"),
                    source: parent.to_string(),
                    target: id.to_string(),
                    points: vec![],
                    radii: None,
                    attributes: BTreeMap::new(),
                    properties: Default::default(),
                    provenance: Vec::new(),
                });
            }
        }
        g.description=Some("Imported SWC morphology; original node IDs, parent connectivity and SWC types preserved.".into());
    } else {
        return Err("format must be native-mm, swc-voxel, swc-um or swc-mm".into());
    }
    if !g.nodes.iter().any(|n| n.radius.is_some()) && !g.edges.iter().any(|e| e.radii.is_some()) {
        g.radius_unit = None;
    }
    g.validate()?;
    Ok(g)
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let a: Vec<_> = std::env::args().skip(1).collect();
    if a.len() != 7 {
        return Err("Usage: rozt-trace-convert native-mm|swc-voxel|swc-um|swc-mm INPUT FRAME_JSON DATASET SOURCE_REVISION GRAPH_ID NEW_OUTPUT_GEOJSON".into());
    }
    if Path::new(&a[6]).exists() {
        return Err("refuse to overwrite output".into());
    }
    let frame: Frame = serde_json::from_slice(&fs::read(&a[2])?)?;
    let cs = LandmarkCoordinateSystem {
        id: format!("dataset:{}:level-zero-voxel-centres", a[3]),
        dataset_id: a[3].clone(),
        source_revision: a[4].clone(),
        axes: vec![Axis3::X, Axis3::Y, Axis3::Z],
        units: vec![None; 3],
        space: LandmarkCoordinateSpace::LevelZeroVoxelCenter,
    };
    let graph = parse(&a[0], &fs::read_to_string(&a[1])?, &frame, cs, a[5].clone())?;
    let lines: Vec<Vec<[f64; 2]>> = graph
        .edge_polylines()?
        .into_iter()
        .map(|p| p.into_iter().map(|p| [p[0], p[1]]).collect())
        .collect();
    let semantic = AnnotationSemantic::Graph(graph);
    let geo = json!({"type":"FeatureCollection","roztAnnotationSchema":3,"features":[{"type":"Feature","geometry":if lines.is_empty(){json!({"type":"Point","coordinates":[0.,0.]})}else{json!({"type":"MultiLineString","coordinates":lines})},"properties":{"objectType":"annotation","name":a[5],"classification":{"name":"Trace network","color":[0,230,255]},"color":[0,230,255],"isLocked":true,"roztSemantic":semantic}}]});
    fs::write(&a[6], serde_json::to_vec_pretty(&geo)?)?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    fn cs() -> LandmarkCoordinateSystem {
        LandmarkCoordinateSystem {
            id: "i".into(),
            dataset_id: "d".into(),
            source_revision: "r".into(),
            axes: vec![Axis3::X, Axis3::Y, Axis3::Z],
            units: vec![None; 3],
            space: LandmarkCoordinateSpace::LevelZeroVoxelCenter,
        }
    }
    #[test]
    fn native_neuron_or_vessel_paths_keep_direction_ids_and_physical_radii() {
        let f = Frame {
            shape_xyz: [8; 3],
            spacing_mm: [0.002, 0.003, 0.007],
            origin_mm: [0.01, 0.02, 0.03],
        };
        let text = r#"{"directed":true,"nodes":[{"id":0,"position_mm":[0.01,0.02,0.03],"radius_mm":0.002,"radius_found":true,"kind":"root"},{"id":1,"position_mm":[0.012,0.023,0.037],"radius_mm":0.001,"radius_found":true,"kind":"end"}],"edges":[{"id":7,"source":0,"target":1,"polyline_mm":[[0.01,0.02,0.03],[0.011,0.021,0.033],[0.012,0.023,0.037]],"radii_mm":[0.002,0.0015,0.001]}]}"#;
        let g = parse("native-mm", text, &f, cs(), "trace".into()).unwrap();
        assert!(g.directed);
        assert_eq!(g.edges[0].id, "7");
        assert_eq!(g.edges[0].source, "0");
        assert_eq!(g.edges[0].target, "1");
        assert_eq!(g.edges[0].points.len(), 3);
        assert_eq!(g.edges[0].points[0], g.nodes[0].position);
        assert_eq!(g.edges[0].points[2], g.nodes[1].position);
        assert_eq!(
            g.edges[0].radii.as_ref().unwrap(),
            &vec![0.002, 0.0015, 0.001]
        );
        assert_eq!(g.radius_unit.as_deref(), Some("millimeter"));
    }

    #[test]
    fn swc_fork_forest_and_physical_radii_keep_calibration() {
        let f = Frame {
            shape_xyz: [10; 3],
            spacing_mm: [0.002, 0.003, 0.007],
            origin_mm: [0.01, 0.02, 0.03],
        };
        let g = parse(
            "swc-um",
            "1 1 10 20 30 2 -1\n2 3 12 23 37 1 1\n3 3 14 20 30 0 1\n9 2 10 20 30 1 -1",
            &f,
            cs(),
            "n".into(),
        )
        .unwrap();
        assert_eq!(g.nodes.len(), 4);
        assert_eq!(g.edges.len(), 2);
        for x in g.nodes[1].position {
            assert!((x - 1.).abs() < 1e-12)
        }
        assert_eq!(g.nodes[0].radius, Some(0.002));
        assert_eq!(g.nodes[2].radius, None);
        assert_eq!(g.radius_unit.as_deref(), Some("millimeter"));
        assert!(g.directed);
    }
    #[test]
    fn bad_swc_dangling_and_duplicate_ids_fail() {
        let f = Frame {
            shape_xyz: [10; 3],
            spacing_mm: [1.; 3],
            origin_mm: [0.; 3],
        };
        assert!(parse("swc-voxel", "1 3 0 0 0 1 4", &f, cs(), "g".into()).is_err());
        assert!(parse(
            "swc-voxel",
            "1 3 0 0 0 1 -1\n1 3 1 1 1 1 -1",
            &f,
            cs(),
            "g".into()
        )
        .is_err());
    }
}
