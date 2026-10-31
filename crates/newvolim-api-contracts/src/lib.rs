//! Shared HTTP route authority above ROZT's scientific domain crates.
//!
//! This crate is deliberately above `newvolim-protocol`, scene, residency and portable rendering
//! in the dependency graph. Route contracts can therefore name their real wire DTOs without
//! forcing those lower-level crates into dependency cycles.

mod endpoint;

pub use endpoint::*;
