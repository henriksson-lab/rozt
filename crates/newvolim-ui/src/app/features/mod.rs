//! Statically compiled feature adapters, grouped by scientific capability.

pub(in crate::app) mod analysis;
pub(in crate::app) mod deformation;
pub(in crate::app) mod fitting;
#[cfg(feature = "ui-ribbon-deform")]
pub(in crate::app) mod deform_ribbon;
pub(in crate::app) mod annotations;
pub(in crate::app) mod jobs;
pub(in crate::app) mod layer_pose;
pub(in crate::app) mod labels;
pub(in crate::app) mod measurements;
pub(in crate::app) mod plane_gizmo;
pub(in crate::app) mod selection;
pub(in crate::app) mod plates;
#[cfg(feature = "ui-page-search")]
pub(in crate::app) mod search_status;
pub(in crate::app) mod tracking;
pub(in crate::app) mod undo_history;
