//! Tracking browser transport and optional views. Policy/state lives in native `tracking_state`
//! and revisioned lineage mutation lives in `tracking_lineage`.

#[cfg(any(
    feature = "ui-ribbon-tracking",
    feature = "ui-pane-gating",
    feature = "ui-pane-tracking",
    feature = "ui-overlay-tracking"
))]
pub(in crate::app) mod controller;
#[cfg(not(any(
    feature = "ui-ribbon-tracking",
    feature = "ui-pane-gating",
    feature = "ui-pane-tracking",
    feature = "ui-overlay-tracking"
)))]
mod controller_unavailable;
pub(in crate::app) use crate::tracking_state as state;
#[cfg(any(
    feature = "ui-ribbon-tracking",
    feature = "ui-pane-gating",
    feature = "ui-pane-tracking",
    feature = "ui-overlay-tracking"
))]
pub(in crate::app) mod view;
