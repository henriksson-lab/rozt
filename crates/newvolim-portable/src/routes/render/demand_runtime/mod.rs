//! Demand-scene lifecycle: prepare immutable geometry, assemble residency, then execute feedback.

pub(in crate::routes) mod assemble;
pub(in crate::routes) mod execute;
pub(in crate::routes) mod prepare;
