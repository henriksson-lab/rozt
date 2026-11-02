//! Feature-off tracking transport seam for shared measurement/render plumbing.

use crate::api::OrthogonalPlane as Plane;
use crate::api::{ObjectColumn, ReviewOperation};
use crate::app::services::session::Session;
use crate::tracking_state::{SeriesMode, TrackScope};
use newvolim_protocol::{ObjectOverlayRequest, TrailOverlay};
use std::collections::HashSet;

impl Session {
    pub(in crate::app) fn select_track_from_label(self, _: &str, _: u64) {}
    pub(in crate::app) fn select_track_from_object(self, _: &str, _: &serde_json::Value) {}
    pub(in crate::app) fn select_track_by_detection(self, _: String, _: u64) {}
    pub(in crate::app) fn select_track(self, _: String, _: u64) {}
    pub(in crate::app) fn clear_track(self) {}
    pub(in crate::app) fn highlight_track_label(self) {}
    pub(in crate::app) fn on_tracking_timepoint(self) {}
    pub(in crate::app) fn step_track(self, _: i32) {}
    pub(in crate::app) fn jump_lineage(self, _: bool) {}
    pub(in crate::app) fn reload_trails(self) {}
    pub(in crate::app) fn trail_overlay(self, _: &str, _: f32) -> Option<TrailOverlay> {
        None
    }
    pub(in crate::app) fn load_trails(self, _: Plane, _: [f64; 6]) {}
    pub(in crate::app) fn load_series(self) {}
    pub(in crate::app) fn review_whole_track(self, _: String, _: u64, _: ReviewOperation) {}
    pub(in crate::app) fn set_gate_frame_scope(self, _: bool) {}
    pub(in crate::app) fn add_track_gate(self, _: String, _: String, _: f64, _: f64) {}
    pub(in crate::app) fn select_lineage(self, _: String, _: u64) {}
    pub(in crate::app) fn set_tracking_scope(self, _: TrackScope) {}
    pub(in crate::app) fn change_series_mode(self, _: SeriesMode) {}
    pub(in crate::app) fn change_series_column(self, _: String) {}
    pub(in crate::app) fn set_tracking_drift_compensation(self, _: bool) {}
    pub(in crate::app) fn set_tracking_paths(self, _: bool) {}
    pub(in crate::app) fn reveal_tracking_objects(self) {}
    pub(in crate::app) fn set_tracking_isolation(self, _: bool) {}
    pub(in crate::app) fn sync_tracking_isolation(self) {}
    pub(in crate::app) fn tracking_point_filter(
        self,
        _: &str,
        _: &[ObjectColumn],
    ) -> Option<(usize, HashSet<u64>)> {
        None
    }
    pub(in crate::app) fn restrict_tracking_overlay(
        self,
        request: ObjectOverlayRequest,
    ) -> Vec<ObjectOverlayRequest> {
        vec![request]
    }
}
