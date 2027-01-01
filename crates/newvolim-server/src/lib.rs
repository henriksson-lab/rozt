#![recursion_limit = "256"]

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
#[cfg(feature = "job-sam")]
mod checkpoint_digest_cache;
mod cli;
mod clock;
mod collections;
mod dataset;
mod dataset_identity;
mod dataset_revision;
mod dataset_version_store;
mod deformation_store;
mod durable_dir;
mod features;
mod filesystem_capability;
mod fittings;
mod http;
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
#[cfg(feature = "job-sam")]
mod sam;
mod sam_image_recipe;
mod sam_mask_store;
#[cfg(feature = "job-sam")]
mod sam_worker;
mod scalar_predicates;
mod scene_projection;
mod search_status;
mod server_services;
mod session_store;
mod upload_store;
mod versioned_document;
mod vessel_tracing;
mod views;

pub use bootstrap::{run, run_embedded};

#[cfg(test)]
#[path = "../../../test-support/rust_semantic.rs"]
mod rust_semantic;

#[cfg(test)]
mod tests;
