//! Shared identity, navigation, and camera primitives.

pub(in crate::app) mod camera;
pub(in crate::app) mod catalog_persistence;
pub(in crate::app) mod image_group;
pub(in crate::app) mod job_support;
pub(in crate::app) mod render_identity;
pub(in crate::app) mod request_authority;
pub(in crate::app) mod route_store;

pub use camera::Camera;
