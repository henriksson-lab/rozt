//! Generic graph-annotation operations.
//!
//! A graph annotation is topology plus spatial paths. Vessel traces are one producer of this
//! model, but none of the operations here assume vessels.

mod edit;
mod projection;
mod properties;

pub use edit::replace_edge_path;
pub use projection::physical_geometry;
pub use properties::{
    apply_property_patch, graph_algorithm_provenance, graph_property_assignments,
    TraceGraphPropertySet, TraceGraphPropertySubject,
};
