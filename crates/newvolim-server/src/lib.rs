//! ROZT server composition root.
//!
//! Application, storage, rendering, and HTTP behavior live in their canonical child owners.
//! This root declares the crate topology and exposes only the stable process entry point and the
//! intentionally public jobs plug-in surface.

mod access_policy;
mod annotation_snapshot_store;
mod annotation_store;
mod app_state;
mod auth_store;
mod batch_backend;
mod bootstrap;
mod catalog;
mod checkpoint_digest_cache;
mod cli;
mod clock;
mod collection_routes;
mod collection_store;
#[cfg(test)]
mod config;
mod dataset;
mod dataset_identity;
mod dataset_revision;
mod dataset_version_store;
mod features;
mod filesystem_capability;
mod http;
mod image_group;
mod image_placement;
mod inspect_job;
pub mod jobs;
mod model_catalog;
mod movie_job;
mod movie_store;
mod physical_object_store;
mod plates;
mod pyramid_job;
mod render;
mod sam;
mod sam_mask_store;
mod sam_worker;
mod scene_projection;
mod scientific_session_registry;
mod server_services;
mod session_store;
mod tracking;
mod upload_store;
mod vessel_tracing;
mod view_routes;
mod view_store;

pub use bootstrap::run;

#[cfg(test)]
mod tests;
