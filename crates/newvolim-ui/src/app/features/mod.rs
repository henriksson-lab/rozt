//! Cohesive user-facing capabilities built on shared services.
//!
//! Capability implementations are logical children of this module. Stable descriptors remain in
//! the DOM-independent registry; these modules are presentation/application adapters only.

pub(in crate::app) use super::*;

#[path = "analysis/components.rs"]
pub(in crate::app) mod analysis_components;
#[path = "annotations/editors.rs"]
pub(in crate::app) mod annotation_editors;
#[path = "measurements/gating_view.rs"]
pub(in crate::app) mod gating_volume_components;
#[path = "annotations/instance_annotations.rs"]
pub(in crate::app) mod instance_annotations;
#[path = "annotations/instance_overlays.rs"]
pub(in crate::app) mod instance_overlays;
#[path = "jobs/components.rs"]
pub(in crate::app) mod job_components;
#[path = "labels/ui_state.rs"]
pub(in crate::app) mod label_ui_state;
#[path = "measurements/ui_state.rs"]
pub(in crate::app) mod measurement_ui_state;
#[path = "measurements/object_ui_state.rs"]
pub(in crate::app) mod object_ui_state;
#[path = "annotations/placement.rs"]
pub(in crate::app) mod placement;
#[path = "plates/components.rs"]
pub(in crate::app) mod plate_components;
#[path = "labels/proofread.rs"]
pub(in crate::app) mod proofread;
#[path = "analysis/session.rs"]
pub(in crate::app) mod session_analysis;
#[path = "annotations/session.rs"]
pub(in crate::app) mod session_annotations;
#[path = "movies/session.rs"]
pub(in crate::app) mod session_bookmarks_movies;
#[path = "jobs/session.rs"]
pub(in crate::app) mod session_jobs;
#[path = "measurements/session.rs"]
pub(in crate::app) mod session_measurements;
#[path = "plates/session.rs"]
pub(in crate::app) mod session_plate;
#[path = "sam/areas.rs"]
pub(in crate::app) mod session_sam_areas;
#[path = "sam/preview.rs"]
pub(in crate::app) mod session_sam_preview;
#[path = "tracking/view.rs"]
pub(in crate::app) mod tracking_view;
#[path = "annotations/vessel_tracing.rs"]
pub(in crate::app) mod vessel_tracing;

pub(in crate::app) use crate::ui_capabilities::{
    capability, compiled_capabilities, JobFormCapability, UiCapability, UiCapabilityClass,
};
