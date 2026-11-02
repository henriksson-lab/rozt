//! Topology-preserving graph annotations shared by vessel, neuron, and other network tools.
//! Positions are source level-zero XYZ voxel centres; radii have a separately named unit.
use super::landmarks::{LandmarkCoordinateSpace, LandmarkCoordinateSystem};
use crate::coordinates::axis::Axis3;
use crate::properties::PropertyBag;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

const MAX_TRACE_ALGORITHM_PAYLOAD_BYTES: usize = 1024 * 1024;

/// Immutable provenance emitted by a graph-producing or graph-refining algorithm.
///
/// Configuration and result stay structured JSON because producers have different scientific
/// parameters, but they are deliberately separate from user-editable scalar properties.  This
/// replaces the old convention of placing JSON strings such as `traceRequest` in `attributes`.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TraceAlgorithmRecord {
    pub producer: String,
    pub method: String,
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub configuration: serde_json::Value,
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub result: serde_json::Value,
}

impl TraceAlgorithmRecord {
    pub fn validate(&self) -> Result<(), String> {
        if !valid_id(&self.producer) || self.method.trim().is_empty() || self.method.len() > 1024 {
            return Err("trace algorithm provenance requires a bounded producer and method".into());
        }
        let bytes = serde_json::to_vec(&(&self.configuration, &self.result))
            .map_err(|error| format!("trace algorithm provenance is not JSON: {error}"))?;
        if bytes.len() > MAX_TRACE_ALGORITHM_PAYLOAD_BYTES {
            return Err("trace algorithm provenance exceeds 1 MiB".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TraceGraphNode {
    pub id: String,
    pub position: [f64; 3],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radius: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_type: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub attributes: BTreeMap<String, String>,
    /// Native authored properties. Legacy string attributes remain separate for lossless reads.
    #[serde(default, skip_serializing_if = "PropertyBag::is_empty")]
    pub properties: PropertyBag,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub provenance: Vec<TraceAlgorithmRecord>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TraceGraphEdge {
    pub id: String,
    pub source: String,
    pub target: String,
    /// Ordered complete path, including both endpoint nodes. Empty means a straight edge.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub points: Vec<[f64; 3]>,
    /// One radius (in radiusUnit) per path vertex, or absent when unknown. Never inferred from line width.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radii: Option<Vec<f64>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub attributes: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "PropertyBag::is_empty")]
    pub properties: PropertyBag,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub provenance: Vec<TraceAlgorithmRecord>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TraceGraphData {
    pub graph_id: String,
    pub coordinate_system: LandmarkCoordinateSystem,
    pub nodes: Vec<TraceGraphNode>,
    pub edges: Vec<TraceGraphEdge>,
    #[serde(default)]
    pub directed: bool,
    #[serde(default = "enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub show_nodes: bool,
    /// Draw as an inspection overlay even behind opaque volume samples.
    #[serde(default)]
    pub show_through_volume: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radius_unit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub attributes: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "PropertyBag::is_empty")]
    pub properties: PropertyBag,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub provenance: Vec<TraceAlgorithmRecord>,
}
fn enabled() -> bool {
    true
}
fn valid_id(id: &str) -> bool {
    !id.trim().is_empty() && id.len() <= 256
}
fn finite(p: &[f64; 3]) -> bool {
    p.iter().all(|x| x.is_finite())
}
fn radius(r: f64) -> bool {
    r.is_finite() && r > 0.0
}
impl TraceGraphData {
    pub fn validate(&self) -> Result<(), String> {
        let c = &self.coordinate_system;
        if !valid_id(&self.graph_id)
            || c.id.trim().is_empty()
            || c.dataset_id.trim().is_empty()
            || c.source_revision.trim().is_empty()
            || c.axes != [Axis3::X, Axis3::Y, Axis3::Z]
            || c.units.len() != 3
            || c.space != LandmarkCoordinateSpace::LevelZeroVoxelCenter
        {
            return Err("trace graphs require an identity and source-bound XYZ level-zero voxel-centre coordinates; convert physical inputs using their image calibration".into());
        }
        if self.nodes.is_empty() || self.nodes.len() > 100_000 || self.edges.len() > 200_000 {
            return Err(
                "trace graph must contain 1–100,000 nodes and at most 200,000 edges".into(),
            );
        }
        let mut nodes = BTreeMap::new();
        let mut has_radius = false;
        for n in &self.nodes {
            if !valid_id(&n.id)
                || !finite(&n.position)
                || nodes.insert(n.id.as_str(), n.position).is_some()
                || n.radius.is_some_and(|r| !radius(r))
            {
                return Err("trace graph node IDs must be unique/nonempty, positions finite, and known radii positive and finite".into());
            }
            has_radius |= n.radius.is_some();
            n.properties.validate().map_err(str::to_owned)?;
            for provenance in &n.provenance {
                provenance.validate()?;
            }
        }
        let mut ids = BTreeSet::new();
        let mut samples = self.nodes.len();
        for e in &self.edges {
            if !valid_id(&e.id) || !ids.insert(e.id.as_str()) {
                return Err("trace graph edge IDs must be unique and nonempty".into());
            }
            let (Some(a), Some(b)) = (nodes.get(e.source.as_str()), nodes.get(e.target.as_str()))
            else {
                return Err("trace graph edge refers to a missing node".into());
            };
            if !e.points.is_empty()
                && (e.points.len() < 2
                    || e.points.first() != Some(a)
                    || e.points.last() != Some(b)
                    || !e.points.iter().all(finite))
            {
                return Err(
                    "trace edge paths must be finite and include their source and target positions"
                        .into(),
                );
            }
            if e.source == e.target && e.points.len() < 3 {
                return Err("a self-loop requires an explicit closed polyline".into());
            }
            let count = e.points.len().max(2);
            samples = samples
                .checked_add(count)
                .ok_or("trace graph size overflow")?;
            if let Some(r) = &e.radii {
                has_radius = true;
                if r.len() != count || !r.iter().copied().all(radius) {
                    return Err(
                        "trace edge radii must be positive/finite and match its path vertex count"
                            .into(),
                    );
                }
            }
            e.properties.validate().map_err(str::to_owned)?;
            for provenance in &e.provenance {
                provenance.validate()?;
            }
        }
        if samples > 2_000_000 {
            return Err("trace graph exceeds 2,000,000 path samples".into());
        }
        if has_radius
            && self
                .radius_unit
                .as_ref()
                .is_none_or(|s| s.trim().is_empty())
        {
            return Err("known trace radii require an explicit radiusUnit".into());
        }
        self.properties.validate().map_err(str::to_owned)?;
        for provenance in &self.provenance {
            provenance.validate()?;
        }
        Ok(())
    }
    pub fn edge_polylines(&self) -> Result<Vec<Vec<[f64; 3]>>, String> {
        self.validate()?;
        let nodes: BTreeMap<_, _> = self
            .nodes
            .iter()
            .map(|n| (n.id.as_str(), n.position))
            .collect();
        Ok(self
            .edges
            .iter()
            .map(|e| {
                if e.points.is_empty() {
                    vec![nodes[e.source.as_str()], nodes[e.target.as_str()]]
                } else {
                    e.points.clone()
                }
            })
            .collect())
    }
    /// A display-only mapping. Stored source coordinates and physical radii remain unchanged.
    pub fn mapped_positions(&self, mut map: impl FnMut([f64; 3]) -> [f64; 3]) -> Self {
        let mut out = self.clone();
        for n in &mut out.nodes {
            n.position = map(n.position);
        }
        for e in &mut out.edges {
            for p in &mut e.points {
                *p = map(*p);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn graph() -> TraceGraphData {
        TraceGraphData {
            graph_id: "network".into(),
            coordinate_system: LandmarkCoordinateSystem {
                id: "source".into(),
                dataset_id: "sample".into(),
                source_revision: "rev1".into(),
                axes: vec![Axis3::X, Axis3::Y, Axis3::Z],
                units: vec![None; 3],
                space: LandmarkCoordinateSpace::LevelZeroVoxelCenter,
            },
            nodes: (0..4)
                .map(|i| TraceGraphNode {
                    id: i.to_string(),
                    position: [i as f64, 0., i as f64],
                    radius: None,
                    node_type: None,
                    attributes: BTreeMap::new(),
                    properties: PropertyBag::default(),
                    provenance: Vec::new(),
                })
                .collect(),
            edges: vec![TraceGraphEdge {
                id: "edge".into(),
                source: "0".into(),
                target: "1".into(),
                points: vec![],
                radii: None,
                attributes: BTreeMap::new(),
                properties: PropertyBag::default(),
                provenance: Vec::new(),
            }],
            directed: false,
            enabled: true,
            show_nodes: false,
            show_through_volume: false,
            radius_unit: None,
            description: None,
            attributes: BTreeMap::new(),
            properties: PropertyBag::default(),
            provenance: Vec::new(),
        }
    }
    #[test]
    fn graph_roundtrip_preserves_cycles_forks_isolated_nodes_and_optional_radii() {
        let mut g = graph();
        g.nodes[0].radius = Some(2.);
        g.radius_unit = Some("micrometer".into());
        g.edges.push(TraceGraphEdge {
            id: "fork".into(),
            source: "0".into(),
            target: "2".into(),
            points: vec![],
            radii: Some(vec![2., 1.]),
            attributes: BTreeMap::new(),
            properties: PropertyBag::default(),
            provenance: Vec::new(),
        });
        g.edges.push(TraceGraphEdge {
            id: "loop".into(),
            source: "0".into(),
            target: "0".into(),
            points: vec![[0., 0., 0.], [2., 1., 0.], [0., 0., 0.]],
            radii: None,
            attributes: BTreeMap::new(),
            properties: PropertyBag::default(),
            provenance: Vec::new(),
        });
        g.validate().unwrap();
        assert_eq!(
            serde_json::from_slice::<TraceGraphData>(&serde_json::to_vec(&g).unwrap()).unwrap(),
            g
        );
        assert_eq!(
            g.edge_polylines().unwrap()[0],
            vec![[0., 0., 0.], [1., 0., 1.]]
        );
    }
    #[test]
    fn legacy_graphs_are_embedded_and_explicit_overlay_roundtrips() {
        let mut value = serde_json::to_value(graph()).unwrap();
        value.as_object_mut().unwrap().remove("showThroughVolume");
        let legacy: TraceGraphData = serde_json::from_value(value).unwrap();
        assert!(!legacy.show_through_volume);
        let mut occluded = legacy.clone();
        occluded.show_through_volume = true;
        let decoded: TraceGraphData =
            serde_json::from_slice(&serde_json::to_vec(&occluded).unwrap()).unwrap();
        assert!(decoded.show_through_volume);
        assert_eq!(decoded.nodes, legacy.nodes);
        assert_eq!(decoded.edges, legacy.edges);
    }
    #[test]
    fn invalid_topology_profiles_and_coordinates_are_rejected() {
        let g = graph();
        let mut a = g.clone();
        a.nodes.push(a.nodes[0].clone());
        assert!(a.validate().is_err());
        let mut a = g.clone();
        a.edges[0].target = "missing".into();
        assert!(a.validate().is_err());
        let mut a = g.clone();
        a.nodes[0].position[0] = f64::NAN;
        assert!(a.validate().is_err());
        let mut a = g.clone();
        a.edges[0].points = vec![[1., 0., 0.], [1., 0., 1.]];
        assert!(a.validate().is_err());
        let mut a = g.clone();
        a.edges[0].radii = Some(vec![1.]);
        a.radius_unit = Some("micrometer".into());
        assert!(a.validate().is_err());
        let mut a = g.clone();
        a.nodes[0].radius = Some(1.);
        assert!(a.validate().is_err());
        let mut a = g.clone();
        a.coordinate_system.space = LandmarkCoordinateSpace::Physical;
        assert!(a.validate().is_err());
    }
    #[test]
    fn display_mapping_keeps_topology_and_physical_radii() {
        let g = graph();
        let m = g.mapped_positions(|p| [10. - p[1], p[0] + 3., p[2] * 2.]);
        m.validate().unwrap();
        assert_eq!(m.nodes[1].position, [10., 4., 2.]);
        assert_eq!(m.edges, g.edges);
        assert_eq!(g.nodes[1].position, [1., 0., 1.]);
    }
}
