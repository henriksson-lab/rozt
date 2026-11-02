//! WASM application composition root.
//!
//! This module owns only the UI module graph and mounted component. Internal consumers import
//! models, services, policies, and adapters from their canonical owners.

mod application;
mod core;
mod features;
mod services;
mod tool_icon;
mod view;

pub use view::app_component::App;

// Transitional qualified names still used by session/view call sites. These are crate-private
// and should disappear as those call sites move to their canonical owners.
pub(in crate::app) use crate::dataset_workspace::DatasetTabId;
pub(in crate::app) use crate::measurement_gate::GatePlotSpec;
pub(in crate::app) use crate::workspace_presentation::PaneId;
pub(in crate::app) use application::session::SessionUiCommand;
pub(in crate::app) use core::route_store::RouteCommand;
pub(in crate::app) use core::workspace_request::WorkspaceRequestIdentity;
pub(in crate::app) use features::measurements::object_ui_state::SelectedObjectRecord;
pub(in crate::app) use services::analysis_store::AnalysisCommand;
pub(in crate::app) use services::catalog_view_store::CatalogViewCommand;
pub(in crate::app) use services::dataset_tab_session::DatasetRuntimeCommand;
pub(in crate::app) use services::dataset_workspace::DatasetWorkspace;
pub(in crate::app) use services::measurement_store::{
    GateTransition, MeasurementCommand, ProfileTransition, ProofreadTransition,
};
pub(in crate::app) use services::placement_store::{PlacementCommand, PlacementDomainStore};
pub(in crate::app) use services::plate_store::PlateCommand;
pub(in crate::app) use services::presentation_store::PresentationCommand;
pub(in crate::app) use services::render_store::{RenderCommand, RenderStore};
pub(in crate::app) use services::segmentation_store::SegmentationCommand;

#[cfg(test)]
mod composition_regression_tests {
    use super::core::render_policy::should_present_server_volume_frame;
    use super::features::analysis::display_state::preserve_analysis_display;
    use super::view::raw_plane_components::implicitly_inspects_lineage;
    use crate::api::{LayerChannelSummary, OrthogonalPlane};
    use crate::plane_loading::SourcePlanKey;
    use crate::ui_capabilities::{PaneCapability, ToolCapability};
    use newvolim_protocol::{ChannelSummary, FrameProgress};
    use std::collections::HashMap;

    #[test]
    fn xy_lineage_pan_tool_reserves_clicks_for_cell_inspection() {
        assert!(implicitly_inspects_lineage(
            PaneCapability::TwoDLineage,
            OrthogonalPlane::Xy,
            ToolCapability::Pan,
            false
        ));
        assert!(!implicitly_inspects_lineage(
            PaneCapability::TwoDLineage,
            OrthogonalPlane::Xz,
            ToolCapability::Pan,
            false
        ));
        assert!(!implicitly_inspects_lineage(
            PaneCapability::TwoDLineage,
            OrthogonalPlane::Xy,
            ToolCapability::Rectangle,
            false
        ));
        assert!(!implicitly_inspects_lineage(
            PaneCapability::TwoDLineage,
            OrthogonalPlane::Xy,
            ToolCapability::Pan,
            true
        ));
    }

    #[test]
    fn interactive_previews_remain_visible_after_renderer_service_rate_is_exceeded() {
        assert!(should_present_server_volume_frame(
            FrameProgress::Preview,
            false
        ));
        assert!(should_present_server_volume_frame(
            FrameProgress::Refining,
            true
        ));
        assert!(!should_present_server_volume_frame(
            FrameProgress::Refining,
            false
        ));
        assert!(should_present_server_volume_frame(
            FrameProgress::Final,
            false
        ));
    }

    fn channel(
        index: usize,
        label: Option<&str>,
        color: [u8; 3],
        window: [f64; 2],
    ) -> ChannelSummary {
        ChannelSummary {
            source_index: index,
            label: label.map(str::to_owned),
            enabled: true,
            color_srgb: color,
            window_start: window[0],
            window_end: window[1],
            opacity: 1.0,
            inverted: false,
        }
    }

    fn layer(channels: Vec<ChannelSummary>) -> LayerChannelSummary {
        LayerChannelSummary {
            layer_id: 0,
            instance_id: "image-0".into(),
            dataset_id: "image".into(),
            publication: newvolim_protocol::PinnedDatasetVersion::try_from(
                newvolim_protocol::DatasetVersion(1),
            )
            .unwrap(),
            source_revision: "revision".into(),
            source_path: "/image".into(),
            name: "image".into(),
            visible: true,
            transform: newvolim_protocol::LayerTransformValue::IDENTITY,
            source_transform: newvolim_protocol::LayerTransformValue::IDENTITY,
            channels,
            storage: None,
        }
    }

    #[test]
    fn preserved_analysis_display_matches_names_and_leaves_new_channels_at_defaults() {
        let previous = vec![layer(vec![
            channel(0, Some("DAPI"), [0, 0, 255], [10.0, 100.0]),
            channel(1, Some("GFP"), [0, 255, 0], [20.0, 200.0]),
        ])];
        let previous_windows = HashMap::from([((0, 0), [12.0, 90.0]), ((0, 1), [25.0, 180.0])]);
        let next = vec![layer(vec![
            channel(0, Some("GFP"), [255, 255, 255], [0.0, 1.0]),
            channel(1, Some("DAPI"), [255, 255, 255], [0.0, 1.0]),
            channel(2, Some("new"), [255, 0, 0], [2.0, 8.0]),
        ])];
        let (merged, windows) = preserve_analysis_display(&previous, &previous_windows, next);
        assert_eq!(merged[0].channels[0].color_srgb, [0, 255, 0]);
        assert_eq!(windows[&(0, 0)], [25.0, 180.0]);
        assert_eq!(merged[0].channels[1].color_srgb, [0, 0, 255]);
        assert_eq!(windows[&(0, 1)], [12.0, 90.0]);
        assert_eq!(merged[0].channels[2].color_srgb, [255, 0, 0]);
        assert_eq!(windows[&(0, 2)], [2.0, 8.0]);
    }

    #[test]
    fn source_plan_identity_includes_server_and_canonical_placement() {
        let base = layer(vec![channel(0, Some("DAPI"), [0, 0, 255], [0.0, 255.0])]);
        let first = SourcePlanKey::new("https://one", "image", "r1", 0, vec![0], &[base.clone()]);
        let different_server =
            SourcePlanKey::new("https://two", "image", "r1", 0, vec![0], &[base.clone()]);
        let mut moved = base;
        moved.transform.translation[0] = 12.5;
        let different_placement =
            SourcePlanKey::new("https://one", "image", "r1", 0, vec![0], &[moved]);
        assert_ne!(first, different_server);
        assert_ne!(first, different_placement);
    }
}
