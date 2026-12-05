//! User-session application orchestration.

pub(in crate::app) mod image_group_controller;
#[cfg(feature = "ui-page-jobs")]
pub(in crate::app) mod jobs;
#[cfg(feature = "ui-page-search")]
pub(in crate::app) mod search_status;
pub(in crate::app) mod session;
