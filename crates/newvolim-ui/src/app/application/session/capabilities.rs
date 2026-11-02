//! Typed feature actions composed by the browser session.
//!
//! Analysis and plate workflows are addressed explicitly through their action owners. The small
//! Disabled SAM and tracking builds install explicit no-op methods on `Session` behind mutually
//! exclusive compile-time gates. This avoids a `Deref` proxy that could silently turn the session
//! composition root into a broad capability service locator.

use crate::app::application::session::requests::SessionRequestAuthority;
use crate::app::application::session::shell_controller::SessionShellController;
use crate::app::core::route_store::{RouteCommand, RouteStore};
use crate::app::services::analysis_store::AnalysisDomainStore;
use crate::app::services::plate_store::PlateDomainStore;
use crate::segmentation_state::PromptEdit as SamPromptEdit;
use crate::tracking_state::{SeriesMode, TrackScope};
use crate::workspace_route::{update_workspace_url, WorkspacePage};
use leptos::prelude::ReadSignal;
use newvolim_protocol::{ObjectColumn, OrthogonalPlane as Plane, ReviewOperation};
use newvolim_protocol::{ObjectOverlayRequest, TrailOverlay};
use newvolim_protocol::{SamWorkAreaChannel, SamWorkAreaImageRecipe};
use std::collections::HashSet;

mod analysis;
mod plates;

#[derive(Clone, Copy)]
pub(in crate::app) struct AnalysisController {
    route: RouteStore,
    store: AnalysisDomainStore,
    origin: ReadSignal<String>,
    requests: SessionRequestAuthority,
    shell: SessionShellController,
}

#[derive(Clone, Copy)]
pub(in crate::app) struct PlateController {
    route: RouteStore,
    store: PlateDomainStore,
    origin: ReadSignal<String>,
    requests: SessionRequestAuthority,
    install_plates: leptos::prelude::Callback<Vec<newvolim_protocol::PlateListEntry>>,
}

#[derive(Clone, Copy)]
pub(in crate::app) struct AnalysisActions {
    analysis: AnalysisController,
}

impl AnalysisActions {
    pub(in crate::app) fn new(
        route: RouteStore,
        store: AnalysisDomainStore,
        origin: ReadSignal<String>,
        requests: SessionRequestAuthority,
        shell: SessionShellController,
    ) -> Self {
        Self {
            analysis: AnalysisController {
                route,
                store,
                origin,
                requests,
                shell,
            },
        }
    }
}

#[derive(Clone, Copy)]
pub(in crate::app) struct PlateActions {
    plates: PlateController,
}

impl PlateActions {
    pub(in crate::app) fn new(
        route: RouteStore,
        store: PlateDomainStore,
        origin: ReadSignal<String>,
        requests: SessionRequestAuthority,
        install_plates: leptos::prelude::Callback<Vec<newvolim_protocol::PlateListEntry>>,
    ) -> Self {
        Self {
            plates: PlateController {
                route,
                store,
                origin,
                requests,
                install_plates,
            },
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(in crate::app) struct SamCapability;

#[derive(Clone, Copy, Default)]
pub(in crate::app) struct TrackingCapability;

impl super::Session {
    #[cfg(not(any(feature = "ui-ribbon-sam", feature = "ui-overlay-sam")))]
    pub(in crate::app) fn edit_sam_prompts(self, _: SamPromptEdit) {
        let _ = self.sam_capability;
    }
    #[cfg(not(any(feature = "ui-ribbon-sam", feature = "ui-overlay-sam")))]
    pub(in crate::app) fn undo_sam_prompt(self) {
        let _ = self.sam_capability;
    }
    #[cfg(not(any(feature = "ui-ribbon-sam", feature = "ui-overlay-sam")))]
    pub(in crate::app) fn redo_sam_prompt(self) {
        let _ = self.sam_capability;
    }
    #[cfg(not(any(feature = "ui-ribbon-sam", feature = "ui-overlay-sam")))]
    pub(in crate::app) fn clear_sam_prompts(self) {
        let _ = self.sam_capability;
    }
    #[cfg(not(any(feature = "ui-ribbon-sam", feature = "ui-overlay-sam")))]
    pub(in crate::app) fn delete_sam_point(self, _: usize) {
        let _ = self.sam_capability;
    }
    #[cfg(not(any(feature = "ui-ribbon-sam", feature = "ui-overlay-sam")))]
    pub(in crate::app) fn discard_sam_mask_session(self) {
        let _ = self.sam_capability;
    }
    #[cfg(not(any(feature = "ui-ribbon-sam", feature = "ui-overlay-sam")))]
    pub(in crate::app) fn finish_sam_polygon(self) {
        let _ = self.sam_capability;
    }
    #[cfg(not(any(feature = "ui-ribbon-sam", feature = "ui-overlay-sam")))]
    pub(in crate::app) fn request_sam_preview(self) {
        let _ = self.sam_capability;
    }
    #[cfg(not(any(feature = "ui-ribbon-sam", feature = "ui-overlay-sam")))]
    pub(in crate::app) fn start_sam_propagation(self) {
        let _ = self.sam_capability;
    }
    #[cfg(not(any(feature = "ui-ribbon-sam", feature = "ui-overlay-sam")))]
    pub(in crate::app) fn correct_sam_propagation(self) {
        let _ = self.sam_capability;
    }
    #[cfg(not(any(feature = "ui-ribbon-sam", feature = "ui-overlay-sam")))]
    pub(in crate::app) fn cancel_sam_propagation(self) {
        let _ = self.sam_capability;
    }
    #[cfg(not(any(feature = "ui-ribbon-sam", feature = "ui-overlay-sam")))]
    pub(in crate::app) fn commit_sam_propagation(self) {
        let _ = self.sam_capability;
    }
    #[cfg(not(any(feature = "ui-ribbon-sam", feature = "ui-overlay-sam")))]
    pub(in crate::app) fn accept_sam_preview(self) {
        let _ = self.sam_capability;
    }
    #[cfg(not(any(feature = "ui-ribbon-sam", feature = "ui-overlay-sam")))]
    pub(in crate::app) fn refresh_sam_work_areas(self) {
        let _ = self.sam_capability;
    }
    #[cfg(not(any(feature = "ui-ribbon-sam", feature = "ui-overlay-sam")))]
    pub(in crate::app) fn create_sam_training_snapshot(self) {
        let _ = self.sam_capability;
    }
    #[cfg(not(any(feature = "ui-ribbon-sam", feature = "ui-overlay-sam")))]
    pub(in crate::app) fn select_sam_work_area(self, _: Option<String>) {
        let _ = self.sam_capability;
    }
    #[cfg(not(any(feature = "ui-ribbon-sam", feature = "ui-overlay-sam")))]
    pub(in crate::app) fn create_sam_work_area(self, _: Plane, _: [[f64; 2]; 2]) {
        let _ = self.sam_capability;
    }
    #[cfg(not(any(feature = "ui-ribbon-sam", feature = "ui-overlay-sam")))]
    pub(in crate::app) fn delete_sam_work_area_by_id(self, _: String) {
        let _ = self.sam_capability;
    }
    #[cfg(not(any(feature = "ui-ribbon-sam", feature = "ui-overlay-sam")))]
    pub(in crate::app) fn queue_sam_work_area_save(self) {
        let _ = self.sam_capability;
    }
    #[cfg(not(any(feature = "ui-ribbon-sam", feature = "ui-overlay-sam")))]
    pub(in crate::app) fn set_sam_annotation_type(self, _: u32) {
        let _ = self.sam_capability;
    }
    #[cfg(not(any(feature = "ui-ribbon-sam", feature = "ui-overlay-sam")))]
    pub(in crate::app) fn new_sam_annotation_type(self) {
        let _ = self.sam_capability;
    }
    #[cfg(not(any(feature = "ui-ribbon-sam", feature = "ui-overlay-sam")))]
    pub(in crate::app) fn rename_sam_annotation_type(self) {
        let _ = self.sam_capability;
    }
    #[cfg(not(any(feature = "ui-ribbon-sam", feature = "ui-overlay-sam")))]
    pub(in crate::app) fn save_sam_work_area(self) {
        let _ = self.sam_capability;
    }
    #[cfg(not(any(feature = "ui-ribbon-sam", feature = "ui-overlay-sam")))]
    pub(in crate::app) fn sam_image_recipe(self) -> SamWorkAreaImageRecipe {
        SamWorkAreaImageRecipe {
            revision: 0,
            channels: Vec::<SamWorkAreaChannel>::new(),
        }
    }

    #[cfg(not(any(
        feature = "ui-ribbon-tracking",
        feature = "ui-pane-gating",
        feature = "ui-pane-tracking",
        feature = "ui-overlay-tracking"
    )))]
    pub(in crate::app) fn select_track_from_label(self, _: &str, _: u64) {
        let _ = self.tracking_capability;
    }
    #[cfg(not(any(
        feature = "ui-ribbon-tracking",
        feature = "ui-pane-gating",
        feature = "ui-pane-tracking",
        feature = "ui-overlay-tracking"
    )))]
    pub(in crate::app) fn select_track_from_object(self, _: &str, _: &serde_json::Value) {
        let _ = self.tracking_capability;
    }
    #[cfg(not(any(
        feature = "ui-ribbon-tracking",
        feature = "ui-pane-gating",
        feature = "ui-pane-tracking",
        feature = "ui-overlay-tracking"
    )))]
    pub(in crate::app) fn select_track_by_detection(self, _: String, _: u64) {
        let _ = self.tracking_capability;
    }
    #[cfg(not(any(
        feature = "ui-ribbon-tracking",
        feature = "ui-pane-gating",
        feature = "ui-pane-tracking",
        feature = "ui-overlay-tracking"
    )))]
    pub(in crate::app) fn select_track(self, _: String, _: u64) {
        let _ = self.tracking_capability;
    }
    #[cfg(not(any(
        feature = "ui-ribbon-tracking",
        feature = "ui-pane-gating",
        feature = "ui-pane-tracking",
        feature = "ui-overlay-tracking"
    )))]
    pub(in crate::app) fn clear_track(self) {
        let _ = self.tracking_capability;
    }
    #[cfg(not(any(
        feature = "ui-ribbon-tracking",
        feature = "ui-pane-gating",
        feature = "ui-pane-tracking",
        feature = "ui-overlay-tracking"
    )))]
    pub(in crate::app) fn highlight_track_label(self) {
        let _ = self.tracking_capability;
    }
    #[cfg(not(any(
        feature = "ui-ribbon-tracking",
        feature = "ui-pane-gating",
        feature = "ui-pane-tracking",
        feature = "ui-overlay-tracking"
    )))]
    pub(in crate::app) fn on_tracking_timepoint(self) {
        let _ = self.tracking_capability;
    }
    #[cfg(not(any(
        feature = "ui-ribbon-tracking",
        feature = "ui-pane-gating",
        feature = "ui-pane-tracking",
        feature = "ui-overlay-tracking"
    )))]
    pub(in crate::app) fn step_track(self, _: i32) {
        let _ = self.tracking_capability;
    }
    #[cfg(not(any(
        feature = "ui-ribbon-tracking",
        feature = "ui-pane-gating",
        feature = "ui-pane-tracking",
        feature = "ui-overlay-tracking"
    )))]
    pub(in crate::app) fn jump_lineage(self, _: bool) {
        let _ = self.tracking_capability;
    }
    #[cfg(not(any(
        feature = "ui-ribbon-tracking",
        feature = "ui-pane-gating",
        feature = "ui-pane-tracking",
        feature = "ui-overlay-tracking"
    )))]
    pub(in crate::app) fn reload_trails(self) {
        let _ = self.tracking_capability;
    }
    #[cfg(not(any(
        feature = "ui-ribbon-tracking",
        feature = "ui-pane-gating",
        feature = "ui-pane-tracking",
        feature = "ui-overlay-tracking"
    )))]
    pub(in crate::app) fn trail_overlay(self, _: &str, _: f32) -> Option<TrailOverlay> {
        None
    }
    #[cfg(not(any(
        feature = "ui-ribbon-tracking",
        feature = "ui-pane-gating",
        feature = "ui-pane-tracking",
        feature = "ui-overlay-tracking"
    )))]
    pub(in crate::app) fn load_trails(self, _: Plane, _: [f64; 6]) {
        let _ = self.tracking_capability;
    }
    #[cfg(not(any(
        feature = "ui-ribbon-tracking",
        feature = "ui-pane-gating",
        feature = "ui-pane-tracking",
        feature = "ui-overlay-tracking"
    )))]
    pub(in crate::app) fn load_series(self) {
        let _ = self.tracking_capability;
    }
    #[cfg(not(any(
        feature = "ui-ribbon-tracking",
        feature = "ui-pane-gating",
        feature = "ui-pane-tracking",
        feature = "ui-overlay-tracking"
    )))]
    pub(in crate::app) fn review_whole_track(self, _: String, _: u64, _: ReviewOperation) {
        let _ = self.tracking_capability;
    }
    #[cfg(not(any(
        feature = "ui-ribbon-tracking",
        feature = "ui-pane-gating",
        feature = "ui-pane-tracking",
        feature = "ui-overlay-tracking"
    )))]
    pub(in crate::app) fn set_gate_frame_scope(self, _: bool) {
        let _ = self.tracking_capability;
    }
    #[cfg(not(any(
        feature = "ui-ribbon-tracking",
        feature = "ui-pane-gating",
        feature = "ui-pane-tracking",
        feature = "ui-overlay-tracking"
    )))]
    pub(in crate::app) fn add_track_gate(self, _: String, _: String, _: f64, _: f64) {
        let _ = self.tracking_capability;
    }
    #[cfg(not(any(
        feature = "ui-ribbon-tracking",
        feature = "ui-pane-gating",
        feature = "ui-pane-tracking",
        feature = "ui-overlay-tracking"
    )))]
    pub(in crate::app) fn select_lineage(self, _: String, _: u64) {
        let _ = self.tracking_capability;
    }
    #[cfg(not(any(
        feature = "ui-ribbon-tracking",
        feature = "ui-pane-gating",
        feature = "ui-pane-tracking",
        feature = "ui-overlay-tracking"
    )))]
    pub(in crate::app) fn set_tracking_scope(self, _: TrackScope) {
        let _ = self.tracking_capability;
    }
    #[cfg(not(any(
        feature = "ui-ribbon-tracking",
        feature = "ui-pane-gating",
        feature = "ui-pane-tracking",
        feature = "ui-overlay-tracking"
    )))]
    pub(in crate::app) fn change_series_mode(self, _: SeriesMode) {
        let _ = self.tracking_capability;
    }
    #[cfg(not(any(
        feature = "ui-ribbon-tracking",
        feature = "ui-pane-gating",
        feature = "ui-pane-tracking",
        feature = "ui-overlay-tracking"
    )))]
    pub(in crate::app) fn change_series_column(self, _: String) {
        let _ = self.tracking_capability;
    }
    #[cfg(not(any(
        feature = "ui-ribbon-tracking",
        feature = "ui-pane-gating",
        feature = "ui-pane-tracking",
        feature = "ui-overlay-tracking"
    )))]
    pub(in crate::app) fn set_tracking_drift_compensation(self, _: bool) {
        let _ = self.tracking_capability;
    }
    #[cfg(not(any(
        feature = "ui-ribbon-tracking",
        feature = "ui-pane-gating",
        feature = "ui-pane-tracking",
        feature = "ui-overlay-tracking"
    )))]
    pub(in crate::app) fn set_tracking_paths(self, _: bool) {
        let _ = self.tracking_capability;
    }
    #[cfg(not(any(
        feature = "ui-ribbon-tracking",
        feature = "ui-pane-gating",
        feature = "ui-pane-tracking",
        feature = "ui-overlay-tracking"
    )))]
    pub(in crate::app) fn reveal_tracking_objects(self) {
        let _ = self.tracking_capability;
    }
    #[cfg(not(any(
        feature = "ui-ribbon-tracking",
        feature = "ui-pane-gating",
        feature = "ui-pane-tracking",
        feature = "ui-overlay-tracking"
    )))]
    pub(in crate::app) fn set_tracking_isolation(self, _: bool) {
        let _ = self.tracking_capability;
    }
    #[cfg(not(any(
        feature = "ui-ribbon-tracking",
        feature = "ui-pane-gating",
        feature = "ui-pane-tracking",
        feature = "ui-overlay-tracking"
    )))]
    pub(in crate::app) fn sync_tracking_isolation(self) {
        let _ = self.tracking_capability;
    }
    #[cfg(not(any(
        feature = "ui-ribbon-tracking",
        feature = "ui-pane-gating",
        feature = "ui-pane-tracking",
        feature = "ui-overlay-tracking"
    )))]
    pub(in crate::app) fn tracking_point_filter(
        self,
        _: &str,
        _: &[ObjectColumn],
    ) -> Option<(usize, HashSet<u64>)> {
        None
    }
    #[cfg(not(any(
        feature = "ui-ribbon-tracking",
        feature = "ui-pane-gating",
        feature = "ui-pane-tracking",
        feature = "ui-overlay-tracking"
    )))]
    pub(in crate::app) fn restrict_tracking_overlay(
        self,
        request: ObjectOverlayRequest,
    ) -> Vec<ObjectOverlayRequest> {
        vec![request]
    }
}
