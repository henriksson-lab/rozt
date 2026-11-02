//! Tracking commands exposed as an explicit optional UI capability.

use super::super::Session;
use crate::tracking_state::{SeriesMode, TrackScope};
use newvolim_protocol::{
    ObjectColumn, ObjectOverlayRequest, OrthogonalPlane as Plane, ReviewOperation, TrailOverlay,
};
use std::collections::HashSet;

#[derive(Clone, Copy)]
pub(in crate::app) enum TrackingActions {
    #[cfg(any(
        feature = "ui-ribbon-tracking",
        feature = "ui-pane-gating",
        feature = "ui-pane-tracking",
        feature = "ui-overlay-tracking"
    ))]
    Enabled(Session),
    Unavailable,
}

impl Session {
    pub(in crate::app) fn tracking_actions(self) -> TrackingActions {
        #[cfg(any(
            feature = "ui-ribbon-tracking",
            feature = "ui-pane-gating",
            feature = "ui-pane-tracking",
            feature = "ui-overlay-tracking"
        ))]
        {
            TrackingActions::Enabled(self)
        }
        #[cfg(not(any(
            feature = "ui-ribbon-tracking",
            feature = "ui-pane-gating",
            feature = "ui-pane-tracking",
            feature = "ui-overlay-tracking"
        )))]
        {
            TrackingActions::Unavailable
        }
    }
}

macro_rules! tracking_command {
    ($name:ident($($argument:ident: $argument_type:ty),* $(,)?)) => {
        pub(in crate::app) fn $name(self, $($argument: $argument_type),*) {
            match self {
                #[cfg(any(
                    feature = "ui-ribbon-tracking",
                    feature = "ui-pane-gating",
                    feature = "ui-pane-tracking",
                    feature = "ui-overlay-tracking"
                ))]
                Self::Enabled(session) => session.$name($($argument),*),
                Self::Unavailable => {
                    let _ = ($($argument,)*);
                }
            }
        }
    };
}

impl TrackingActions {
    pub(in crate::app) const fn is_available(self) -> bool {
        match self {
            #[cfg(any(
                feature = "ui-ribbon-tracking",
                feature = "ui-pane-gating",
                feature = "ui-pane-tracking",
                feature = "ui-overlay-tracking"
            ))]
            Self::Enabled(_) => true,
            Self::Unavailable => false,
        }
    }

    tracking_command!(select_track_from_label(label: &str, id: u64));
    tracking_command!(select_track_from_object(objects: &str, row: &serde_json::Value));
    tracking_command!(select_track_by_detection(objects: String, id: u64));
    tracking_command!(select_track(objects: String, track: u64));
    tracking_command!(clear_track());
    tracking_command!(highlight_track_label());
    tracking_command!(on_tracking_timepoint());
    tracking_command!(step_track(direction: i32));
    tracking_command!(jump_lineage(down: bool));
    tracking_command!(reload_trails());
    tracking_command!(load_trails(plane: Plane, bounds: [f64; 6]));
    tracking_command!(load_series());
    tracking_command!(review_whole_track(objects: String, track: u64, operation: ReviewOperation));
    tracking_command!(set_gate_frame_scope(current_frame: bool));
    tracking_command!(add_track_gate(column: String, stat: String, min: f64, max: f64));
    tracking_command!(select_lineage(objects: String, root: u64));
    tracking_command!(set_tracking_scope(scope: TrackScope));
    tracking_command!(change_series_mode(mode: SeriesMode));
    tracking_command!(change_series_column(column: String));
    tracking_command!(set_tracking_drift_compensation(enabled: bool));
    tracking_command!(set_tracking_paths(enabled: bool));
    tracking_command!(reveal_tracking_objects());
    tracking_command!(set_tracking_isolation(enabled: bool));
    tracking_command!(sync_tracking_isolation());

    pub(in crate::app) fn trail_overlay(
        self,
        objects: &str,
        pixel_ratio: f32,
    ) -> Option<TrailOverlay> {
        match self {
            #[cfg(any(
                feature = "ui-ribbon-tracking",
                feature = "ui-pane-gating",
                feature = "ui-pane-tracking",
                feature = "ui-overlay-tracking"
            ))]
            Self::Enabled(session) => session.trail_overlay(objects, pixel_ratio),
            Self::Unavailable => None,
        }
    }

    pub(in crate::app) fn point_filter(
        self,
        objects: &str,
        columns: &[ObjectColumn],
    ) -> Option<(usize, HashSet<u64>)> {
        match self {
            #[cfg(any(
                feature = "ui-ribbon-tracking",
                feature = "ui-pane-gating",
                feature = "ui-pane-tracking",
                feature = "ui-overlay-tracking"
            ))]
            Self::Enabled(session) => session.tracking_point_filter(objects, columns),
            Self::Unavailable => None,
        }
    }

    pub(in crate::app) fn restrict_overlay(
        self,
        request: ObjectOverlayRequest,
    ) -> Vec<ObjectOverlayRequest> {
        match self {
            #[cfg(any(
                feature = "ui-ribbon-tracking",
                feature = "ui-pane-gating",
                feature = "ui-pane-tracking",
                feature = "ui-overlay-tracking"
            ))]
            Self::Enabled(session) => session.restrict_tracking_overlay(request),
            Self::Unavailable => vec![request],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::TrackingActions;

    #[test]
    fn unavailable_capability_is_explicit() {
        assert!(!TrackingActions::Unavailable.is_available());
    }
}
