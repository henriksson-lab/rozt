//! OME-NGFF metadata and coordinate-transform primitives.
//!
//! Transform composition is deliberately independent of stores and rendering. A level's array
//! coordinates can therefore be mapped into a named physical coordinate system before a camera,
//! picker, or renderer sees them.

mod metadata;
pub use metadata::*;

mod asset;
pub use asset::*;

mod source;
pub use source::*;

mod array;
pub use array::*;

mod affine_transform;
pub use affine_transform::AffineTransform;

mod transform_graph;
pub use transform_graph::*;

mod timeline;
pub use timeline::*;

mod pyramid;
pub use pyramid::*;

mod transform_error;
pub use transform_error::*;

#[cfg(test)]
mod tests;
