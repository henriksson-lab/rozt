//! Generic graph-annotation operations.
//!
//! A graph annotation is topology plus spatial paths. Vessel traces are one producer of this
//! model, but none of the operations here assume vessels.

mod edit;
mod projection;

pub use edit::replace_edge_path;
pub use projection::physical_geometry;
