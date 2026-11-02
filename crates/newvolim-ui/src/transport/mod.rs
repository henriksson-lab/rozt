//! Browser transport adapters and typed route construction.
//!
//! Wire DTOs live in `newvolim-protocol`; this module owns only browser-side endpoint and
//! transport behavior.

pub(crate) mod annotations;
pub(crate) mod auth_catalog;
pub(crate) mod collections;
pub(crate) mod core;
pub(crate) mod jobs;
pub(crate) mod render;
pub(crate) mod retry;
pub(crate) mod tracking;
pub(crate) mod views;

#[cfg(test)]
mod tests;
