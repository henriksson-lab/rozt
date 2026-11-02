//! Canonical scalar properties and immutable provenance for generic graph annotations.
//!
//! Topology, geometry, radii, coordinate identity and algorithm records are not properties. The
//! adapter retains legacy string attributes losslessly, but only non-operational attributes are
//! projected into the editable property vocabulary.

use std::collections::{BTreeMap, BTreeSet};

use newvolim_protocol::properties::ports::{
    PropertySchemaSource, PropertySubjectAdapter, PropertySubjectResolver,
};
use newvolim_protocol::{
    PropertyAssignment, PropertyBag, PropertyBagEntry, PropertyDefinition, PropertyKey,
    PropertyPatch, PropertyPatchOperation, PropertyScope, PropertySubject, PropertySubjectKind,
    PropertyValue, PropertyValueKind, TraceAlgorithmRecord, TraceGraphData,
};

const GRAPH_LEGACY_NAMESPACE: &str = "legacy-graph";
const NODE_LEGACY_NAMESPACE: &str = "legacy-node";
const EDGE_LEGACY_NAMESPACE: &str = "legacy-edge";

const OPERATIONAL_ATTRIBUTES: &[&str] = &[
    "backgroundThreshold",
    "changedEdgeIds",
    "darkLumen",
    "method",
    "requiredPointMatches",
    "roiOriginXYZ",
    "roiShapeXYZ",
    "sourceChannel",
    "sourceTimepoint",
    "traceMethod",
    "traceRequest",
    "traceSearchTruncated",
];

#[derive(Clone, Copy)]
pub enum TraceGraphPropertySubject<'a> {
    Graph(&'a TraceGraphData),
    Node { graph_id: &'a str, node_id: &'a str },
    Edge { graph_id: &'a str, edge_id: &'a str },
}

impl PropertySubjectAdapter for TraceGraphPropertySubject<'_> {
    fn property_subject(&self) -> PropertySubject {
        match self {
            Self::Graph(graph) => PropertySubject::TraceGraph {
                graph_id: graph.graph_id.clone(),
            },
            Self::Node { graph_id, node_id } => PropertySubject::GraphNode {
                graph_id: (*graph_id).to_owned(),
                node_id: (*node_id).to_owned(),
            },
            Self::Edge { graph_id, edge_id } => PropertySubject::GraphEdge {
                graph_id: (*graph_id).to_owned(),
                edge_id: (*edge_id).to_owned(),
            },
        }
    }
}

fn encode_legacy_key(namespace: &str, key: &str) -> Result<PropertyKey, String> {
    let mut encoded = String::with_capacity(key.len().saturating_mul(2).saturating_add(2));
    encoded.push('k');
    for byte in key.as_bytes() {
        use std::fmt::Write as _;
        write!(&mut encoded, "{byte:02x}").expect("writing to String cannot fail");
    }
    PropertyKey::new(format!("{namespace}:{encoded}")).map_err(str::to_owned)
}

fn decode_legacy_key(key: &PropertyKey, namespace: &str) -> Option<Result<String, String>> {
    let (actual, encoded) = key.as_str().split_once(':')?;
    if actual != namespace {
        return None;
    }
    let encoded = encoded.strip_prefix('k')?;
    if encoded.len() % 2 != 0 {
        return Some(Err("encoded graph property key has odd length".into()));
    }
    let bytes = (0..encoded.len())
        .step_by(2)
        .map(|offset| u8::from_str_radix(&encoded[offset..offset + 2], 16))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| "encoded graph property key is not hexadecimal".to_owned());
    Some(bytes.and_then(|bytes| {
        String::from_utf8(bytes).map_err(|_| "encoded graph property key is not UTF-8".to_owned())
    }))
}

fn assignments(
    properties: &PropertyBag,
    attributes: &BTreeMap<String, String>,
    namespace: &str,
) -> Result<Vec<PropertyAssignment>, String> {
    properties.validate().map_err(str::to_owned)?;
    let mut values = Vec::with_capacity(properties.len() + attributes.len());
    for (key, entry) in properties.iter() {
        if key.as_str().starts_with("legacy-graph:")
            || key.as_str().starts_with("legacy-node:")
            || key.as_str().starts_with("legacy-edge:")
        {
            return Err("native graph properties cannot use reserved legacy namespaces".into());
        }
        values.push(PropertyAssignment {
            key: key.clone(),
            value: entry.value.clone(),
            provenance: entry.provenance.clone(),
        });
    }
    for (key, value) in attributes {
        if OPERATIONAL_ATTRIBUTES.contains(&key.as_str()) {
            continue;
        }
        values.push(PropertyAssignment {
            key: encode_legacy_key(namespace, key)?,
            value: PropertyValue::Text(value.clone()),
            provenance: None,
        });
    }
    values.sort_by(|left, right| left.key.cmp(&right.key));
    Ok(values)
}

pub fn graph_property_assignments(
    graph: &TraceGraphData,
    subject: &PropertySubject,
) -> Result<Vec<PropertyAssignment>, String> {
    match subject {
        PropertySubject::TraceGraph { graph_id } if graph_id == &graph.graph_id => {
            assignments(&graph.properties, &graph.attributes, GRAPH_LEGACY_NAMESPACE)
        }
        PropertySubject::GraphNode { graph_id, node_id } if graph_id == &graph.graph_id => {
            let node = graph
                .nodes
                .iter()
                .find(|node| &node.id == node_id)
                .ok_or("graph property node does not exist")?;
            assignments(&node.properties, &node.attributes, NODE_LEGACY_NAMESPACE)
        }
        PropertySubject::GraphEdge { graph_id, edge_id } if graph_id == &graph.graph_id => {
            let edge = graph
                .edges
                .iter()
                .find(|edge| &edge.id == edge_id)
                .ok_or("graph property edge does not exist")?;
            assignments(&edge.properties, &edge.attributes, EDGE_LEGACY_NAMESPACE)
        }
        _ => Err("property subject does not identify this trace graph".into()),
    }
}

/// Typed records for new graphs plus a read-only projection of legacy operational attributes.
pub fn graph_algorithm_provenance(
    graph: &TraceGraphData,
) -> Result<Vec<TraceAlgorithmRecord>, String> {
    let mut records = graph.provenance.clone();
    if graph
        .attributes
        .keys()
        .any(|key| OPERATIONAL_ATTRIBUTES.contains(&key.as_str()))
    {
        let configuration = graph
            .attributes
            .get("traceRequest")
            .map(|value| serde_json::from_str(value))
            .transpose()
            .map_err(|error| format!("legacy traceRequest is invalid JSON: {error}"))?
            .unwrap_or_else(|| {
                serde_json::json!({
                    "sourceChannel": graph.attributes.get("sourceChannel"),
                    "sourceTimepoint": graph.attributes.get("sourceTimepoint"),
                    "darkLumen": graph.attributes.get("darkLumen"),
                    "backgroundThreshold": graph.attributes.get("backgroundThreshold"),
                    "roiOriginXYZ": graph.attributes.get("roiOriginXYZ"),
                    "roiShapeXYZ": graph.attributes.get("roiShapeXYZ"),
                })
            });
        let parse_json = |key: &str| -> Result<serde_json::Value, String> {
            graph
                .attributes
                .get(key)
                .map(|value| serde_json::from_str(value).map_err(|error| error.to_string()))
                .transpose()
                .map(|value| value.unwrap_or(serde_json::Value::Null))
        };
        let record = TraceAlgorithmRecord {
            producer: "legacy:blockflow-vessel-trace".into(),
            method: graph
                .attributes
                .get("method")
                .cloned()
                .unwrap_or_else(|| "legacy trace graph operation".into()),
            configuration,
            result: serde_json::json!({
                "changedEdgeIds": parse_json("changedEdgeIds")?,
                "requiredPointMatches": parse_json("requiredPointMatches")?,
                "traceSearchTruncated": graph.attributes.get("traceSearchTruncated"),
            }),
        };
        record.validate()?;
        records.push(record);
    }
    for record in &records {
        record.validate()?;
    }
    Ok(records)
}

fn edit_target<'a>(
    graph: &'a mut TraceGraphData,
    subject: &PropertySubject,
) -> Result<
    (
        &'a mut PropertyBag,
        &'a mut BTreeMap<String, String>,
        &'static str,
    ),
    String,
> {
    match subject {
        PropertySubject::TraceGraph { graph_id } if graph_id == &graph.graph_id => Ok((
            &mut graph.properties,
            &mut graph.attributes,
            GRAPH_LEGACY_NAMESPACE,
        )),
        PropertySubject::GraphNode { graph_id, node_id } if graph_id == &graph.graph_id => {
            let node = graph
                .nodes
                .iter_mut()
                .find(|node| &node.id == node_id)
                .ok_or("graph property node does not exist")?;
            Ok((
                &mut node.properties,
                &mut node.attributes,
                NODE_LEGACY_NAMESPACE,
            ))
        }
        PropertySubject::GraphEdge { graph_id, edge_id } if graph_id == &graph.graph_id => {
            let edge = graph
                .edges
                .iter_mut()
                .find(|edge| &edge.id == edge_id)
                .ok_or("graph property edge does not exist")?;
            Ok((
                &mut edge.properties,
                &mut edge.attributes,
                EDGE_LEGACY_NAMESPACE,
            ))
        }
        _ => Err("property subject does not identify this trace graph".into()),
    }
}

/// Transactionally apply scalar edits. A store owns revision/CAS and persistence around this pure
/// domain operation.
pub fn apply_property_patch(
    graph: &mut TraceGraphData,
    patch: &PropertyPatch,
) -> Result<bool, String> {
    patch.validate().map_err(str::to_owned)?;
    let mut next = graph.clone();
    let (properties, attributes, namespace) = edit_target(&mut next, &patch.subject)?;
    let mut changed = false;
    for operation in &patch.operations {
        match operation {
            PropertyPatchOperation::Set { assignment } => {
                if let Some(decoded) = decode_legacy_key(&assignment.key, namespace) {
                    let key = decoded?;
                    if OPERATIONAL_ATTRIBUTES.contains(&key.as_str()) {
                        return Err(
                            "algorithm provenance is immutable and not an editable property".into(),
                        );
                    }
                    let PropertyValue::Text(value) = &assignment.value else {
                        return Err("legacy graph attributes accept text values only".into());
                    };
                    if assignment.provenance.is_some() {
                        return Err(
                            "legacy graph attributes cannot retain provenance; use a native key"
                                .into(),
                        );
                    }
                    changed |= attributes.insert(key, value.clone()).as_ref() != Some(value);
                } else {
                    if assignment.key.as_str().starts_with("legacy-") {
                        return Err("legacy graph property key is malformed or belongs to another subject kind".into());
                    }
                    let entry = PropertyBagEntry {
                        value: assignment.value.clone(),
                        provenance: assignment.provenance.clone(),
                    };
                    changed |= properties
                        .insert(assignment.key.clone(), entry.clone())
                        .map_err(str::to_owned)?
                        .as_ref()
                        != Some(&entry);
                }
            }
            PropertyPatchOperation::Remove { key } => {
                if let Some(decoded) = decode_legacy_key(key, namespace) {
                    let key = decoded?;
                    if OPERATIONAL_ATTRIBUTES.contains(&key.as_str()) {
                        return Err(
                            "algorithm provenance is immutable and not an editable property".into(),
                        );
                    }
                    changed |= attributes.remove(&key).is_some();
                } else {
                    if key.as_str().starts_with("legacy-") {
                        return Err("legacy graph property key is malformed or belongs to another subject kind".into());
                    }
                    changed |= properties.remove(key).is_some();
                }
            }
        }
    }
    if changed {
        next.validate()?;
        *graph = next;
    }
    Ok(changed)
}

pub struct TraceGraphPropertySet<'a> {
    graph: &'a TraceGraphData,
}

impl<'a> TraceGraphPropertySet<'a> {
    pub fn new(graph: &'a TraceGraphData) -> Self {
        Self { graph }
    }

    fn subjects(&self, kind: PropertySubjectKind) -> Vec<PropertySubject> {
        match kind {
            PropertySubjectKind::TraceGraph => vec![PropertySubject::TraceGraph {
                graph_id: self.graph.graph_id.clone(),
            }],
            PropertySubjectKind::GraphNode => self
                .graph
                .nodes
                .iter()
                .map(|node| PropertySubject::GraphNode {
                    graph_id: self.graph.graph_id.clone(),
                    node_id: node.id.clone(),
                })
                .collect(),
            PropertySubjectKind::GraphEdge => self
                .graph
                .edges
                .iter()
                .map(|edge| PropertySubject::GraphEdge {
                    graph_id: self.graph.graph_id.clone(),
                    edge_id: edge.id.clone(),
                })
                .collect(),
            _ => Vec::new(),
        }
    }
}

impl PropertySubjectResolver for TraceGraphPropertySet<'_> {
    type Error = String;

    fn validate_property_subject(
        &self,
        scope: &PropertyScope,
        subject: &PropertySubject,
    ) -> Result<(), Self::Error> {
        scope.validate().map_err(str::to_owned)?;
        graph_property_assignments(self.graph, subject).map(|_| ())
    }
}

impl PropertySchemaSource for TraceGraphPropertySet<'_> {
    type Error = String;

    fn property_definitions(
        &self,
        scope: &PropertyScope,
        kind: PropertySubjectKind,
    ) -> Result<Vec<PropertyDefinition>, Self::Error> {
        scope.validate().map_err(str::to_owned)?;
        let mut definitions = BTreeMap::<PropertyKey, (PropertyValueKind, BTreeSet<String>)>::new();
        for subject in self.subjects(kind) {
            for assignment in graph_property_assignments(self.graph, &subject)? {
                let entry = definitions
                    .entry(assignment.key)
                    .or_insert_with(|| (assignment.value.kind(), BTreeSet::new()));
                if entry.0 != assignment.value.kind() {
                    return Err("graph property has inconsistent value kinds".into());
                }
                if let PropertyValue::Category(value) = assignment.value {
                    entry.1.insert(value);
                }
            }
        }
        definitions
            .into_iter()
            .map(|(key, (value_kind, categories))| {
                let definition = PropertyDefinition {
                    display_name: key.as_str().to_owned(),
                    key,
                    value_kind,
                    description: None,
                    unit: None,
                    categories: categories.into_iter().collect(),
                    gateable: value_kind != PropertyValueKind::Text,
                    indexed: false,
                    colorable: value_kind != PropertyValueKind::Text,
                    allowed_subjects: vec![kind],
                };
                definition.validate().map_err(str::to_owned)?;
                Ok(definition)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use newvolim_protocol::{
        Axis3, DatasetId, LandmarkCoordinateSpace, LandmarkCoordinateSystem, PropertySourceId,
        TraceGraphEdge, TraceGraphNode,
    };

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
            nodes: vec![TraceGraphNode {
                id: "n1".into(),
                position: [0.; 3],
                radius: None,
                node_type: None,
                attributes: BTreeMap::from([("Reviewer Name".into(), "Ada".into())]),
                properties: PropertyBag::default(),
                provenance: Vec::new(),
            }],
            edges: vec![TraceGraphEdge {
                id: "e1".into(),
                source: "n1".into(),
                target: "n1".into(),
                points: vec![[0., 0., 0.], [1., 0., 0.], [0., 0., 0.]],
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
            attributes: BTreeMap::from([("traceRequest".into(), "{\"channel\":2}".into())]),
            properties: PropertyBag::default(),
            provenance: Vec::new(),
        }
    }

    fn scope() -> PropertyScope {
        PropertyScope {
            dataset_id: DatasetId("sample".into()),
            publication: None,
            source_id: PropertySourceId::new("graph:network").unwrap(),
            source_revision: "rev1".into(),
        }
    }

    #[test]
    fn legacy_attributes_roundtrip_but_operational_state_is_not_editable_property_data() {
        let graph = graph();
        let wire = serde_json::to_vec(&graph).unwrap();
        let decoded: TraceGraphData = serde_json::from_slice(&wire).unwrap();
        assert_eq!(decoded.attributes, graph.attributes);
        let graph_values = graph_property_assignments(
            &graph,
            &PropertySubject::TraceGraph {
                graph_id: "network".into(),
            },
        )
        .unwrap();
        assert!(graph_values.is_empty());
        let node_values = graph_property_assignments(
            &graph,
            &PropertySubject::GraphNode {
                graph_id: "network".into(),
                node_id: "n1".into(),
            },
        )
        .unwrap();
        assert_eq!(node_values[0].value, PropertyValue::Text("Ada".into()));
        let provenance = graph_algorithm_provenance(&graph).unwrap();
        assert_eq!(provenance[0].configuration["channel"], 2);
    }

    #[test]
    fn graph_property_patch_is_transactional_and_subject_scoped() {
        let mut graph = graph();
        let subject = PropertySubject::GraphNode {
            graph_id: "network".into(),
            node_id: "n1".into(),
        };
        let patch = PropertyPatch {
            scope: scope(),
            subject: subject.clone(),
            operations: vec![PropertyPatchOperation::Set {
                assignment: PropertyAssignment {
                    key: PropertyKey::new("user:class").unwrap(),
                    value: PropertyValue::Category("branch".into()),
                    provenance: None,
                },
            }],
        };
        assert!(apply_property_patch(&mut graph, &patch).unwrap());
        assert_eq!(
            graph_property_assignments(&graph, &subject).unwrap().len(),
            2
        );
        let before = graph.clone();
        let bad = PropertyPatch {
            scope: scope(),
            subject,
            operations: vec![PropertyPatchOperation::Set {
                assignment: PropertyAssignment {
                    key: PropertyKey::new("legacy-node:k74726163654d6574686f64").unwrap(),
                    value: PropertyValue::Text("tamper".into()),
                    provenance: None,
                },
            }],
        };
        assert!(apply_property_patch(&mut graph, &bad).is_err());
        assert_eq!(graph, before);
    }

    #[test]
    fn property_subjects_and_schema_are_graph_local() {
        let graph = graph();
        let set = TraceGraphPropertySet::new(&graph);
        let subject = TraceGraphPropertySubject::Node {
            graph_id: &graph.graph_id,
            node_id: "n1",
        }
        .property_subject();
        set.validate_property_subject(&scope(), &subject).unwrap();
        let definitions = set
            .property_definitions(&scope(), PropertySubjectKind::GraphNode)
            .unwrap();
        assert_eq!(definitions.len(), 1);
        assert_eq!(definitions[0].value_kind, PropertyValueKind::Text);
    }
}
