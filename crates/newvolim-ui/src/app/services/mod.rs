//! Headless state machines and authority-bound application services.
//!
//! The modules below are the real logical owners. The temporary parent import is intentionally
//! confined to this boundary while their APIs are narrowed; components never declare these files
//! as siblings of the composition root.

pub(in crate::app) use super::*;

pub(in crate::app) mod analysis_store;
pub(in crate::app) mod annotation_store;
pub(in crate::app) mod catalog_view_store;
pub(in crate::app) mod dataset_resource_pool;
pub(in crate::app) mod dataset_tab_session;
pub(in crate::app) mod dataset_workspace;
pub(in crate::app) mod feature_store;
pub(in crate::app) mod http_client;
pub(in crate::app) mod job_store;
pub(in crate::app) mod measurement_store;
pub(in crate::app) mod placement_store;
pub(in crate::app) mod plane_cache;
pub(in crate::app) mod plane_viewport;
pub(in crate::app) mod plate_store;
pub(in crate::app) mod presentation_store;
pub(in crate::app) mod render_store;
pub(in crate::app) mod scene_mutation;
pub(in crate::app) mod segmentation_store;
pub(in crate::app) mod session;
pub(in crate::app) mod session_lifecycle;
pub(in crate::app) mod session_render;
pub(in crate::app) mod session_scene;

pub(in crate::app) use job_store::{JobStore, PendingJobSubmission};
