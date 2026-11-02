use super::{landmarks::LandmarkData, trace_graph::TraceGraphData};
use serde::{Deserialize, Serialize};

/// Typed semantic extension on a compatibility annotation geometry.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    content = "data",
    rename_all = "camelCase",
    deny_unknown_fields
)]
pub enum AnnotationSemantic {
    Landmark(LandmarkData),
    /// A connected or disconnected spatial graph, with explicit topology.
    Graph(TraceGraphData),
}
