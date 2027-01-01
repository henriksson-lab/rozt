//! Rendering route implementation, grouped by the artifact each module owns.

pub mod demand;
pub mod demand_runtime;
pub mod error;
pub mod geometry;
pub mod model;
pub mod overlays;
pub mod palace;
pub mod payload;
pub mod picking;
pub(super) mod plan;
pub mod projection;
pub mod projector;
pub mod rays;
pub mod slices;
pub mod transfer;

pub(crate) mod profile;
