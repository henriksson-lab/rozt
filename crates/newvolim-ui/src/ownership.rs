//! Structural ownership invariants for the WASM composition root.

#[cfg(test)]
mod tests {
    use std::path::Path;

    fn rust_sources_below(path: &Path, sources: &mut Vec<String>) {
        for entry in std::fs::read_dir(path).expect("read UI source directory") {
            let path = entry.expect("read UI source entry").path();
            if path.is_dir() {
                rust_sources_below(&path, sources);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                sources.push(std::fs::read_to_string(path).expect("read UI source"));
            }
        }
    }

    fn session_declaration() -> &'static str {
        let source = include_str!("app/application/session/mod.rs");
        let (_, tail) = source
            .split_once("pub(in crate::app) struct Session {")
            .expect("Session declaration");
        let (declaration, _) = tail.split_once("\n}\n").expect("Session body");
        declaration
    }

    #[test]
    fn session_does_not_reown_domain_or_render_runtime_state() {
        let declaration = session_declaration();
        let field_count = declaration
            .lines()
            .filter(|line| {
                let line = line
                    .trim_start()
                    .strip_prefix("pub ")
                    .unwrap_or(line.trim_start());
                line.split_once(':').is_some_and(|(name, _)| {
                    !name.is_empty()
                        && name
                            .chars()
                            .all(|character| character == '_' || character.is_ascii_alphanumeric())
                })
            })
            .count();
        assert!(
            field_count <= 50,
            "Session grew beyond its reviewed composition-root field budget: {field_count}"
        );
        for owner in ["analysis:", "resources:", "workspace_requests:"] {
            assert!(declaration.contains(owner), "missing domain owner {owner}");
        }
        for coordinator in [
            "connection: ConnectionCoordinator",
            "dataset_activation: DatasetActivationCoordinator",
            "navigation: WorkspaceNavigationCoordinator",
            "feature_effects: FeatureEffectCoordinator",
        ] {
            assert!(
                declaration.contains(coordinator),
                "Session must compose the lifecycle authority {coordinator}"
            );
        }
        assert!(
            !declaration.contains("requests: SessionRequestAuthority"),
            "Session must not retain raw lifecycle generation authority"
        );

        for forbidden in [
            "pub layers:",
            "pub focus:",
            "pub crosshair:",
            "pub timepoint:",
            "pub annotation_tool:",
            "pub annotation_draft:",
            "pub selected_annotation:",
            "pub object_layers:",
            "pub measurement_tables:",
            "pub gate_editor:",
            "pub proofread:",
            "pub segmentation_models:",
            "pub sam_work_area:",
            "pub sam_prompts:",
            "pub sam_preview:",
            "pub movies:",
            "pub bookmarks:",
            "pub analysis_embedding:",
            "pub selected_collection:",
            "analysis_store:",
            "analysis_pending_selection:",
            "volume_lifecycle:",
            "browser_request:",
            "sam_work_areas_generation:",
            "sam_mask_tiles:",
            "sam_propagation_generation:",
            "annotation_layers:",
            "annotation_instance:",
            "annotation_visibility:",
            "annotation_loading:",
            "annotation_styles:",
            "feature_loading:",
            "feature_generation:",
            "object_query_generations:",
            "object_marker_cache:",
            "line_profile:",
            "gate_generation:",
            "label_layers:",
            "hovered_labels:",
            "segmentations:",
            "tracking:",
            "selected_track:",
            "trail_settings:",
            "trail_generation:",
            "placement_undo:",
            "instance_overlay_states:",
            "socket:",
            "socket_generation:",
            "next_request:",
            "volume_request_start:",
            "volume_input_started_ms:",
            "volume_last_presented_ms:",
            "volume_last_presented_request:",
            "volume_superseded_frames:",
            "volume_interactive_scale:",
            "volume_interaction_telemetry:",
            "volume_interaction_profiles:",
            "volume_wire_scene:",
            "next_volume_scene_revision:",
            "volume_presented_key:",
            "volume_cached_frame:",
            "volume_decode_generation:",
            "volume_preview:",
            "volume_preview_generation:",
            "volume_interactive_raf_pending:",
            "channel_inflight:",
            "channel_dirty:",
            "channel_tile_dirty:",
            "settings_inflight:",
            "settings_dirty:",
            "chunk_cache:",
            "raw_chunk_cache:",
            "label_tile_cache:",
            "source_plan_cache:",
            "volume_canvas:",
            "volume_server_canvas:",
            "volume_pane:",
            "ortho_panes:",
        ] {
            assert!(
                !declaration.contains(forbidden),
                "Session reintroduced store-owned state: {forbidden}"
            );
        }
    }

    #[test]
    fn application_layer_never_depends_on_view_modules() {
        let mut sources = Vec::new();
        rust_sources_below(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("src/app/application"),
            &mut sources,
        );
        for source in sources {
            assert!(
                !source.contains("crate::app::view::"),
                "application code imported a presentation module"
            );
        }
    }

    #[test]
    fn workspace_navigation_and_annotation_gestures_have_private_writers() {
        let workspace = include_str!("app/services/dataset_workspace.rs");
        for field in [
            "identity",
            "layers",
            "source_revision",
            "voxel_shape",
            "voxel_spacing",
            "spatial_units",
            "timepoint",
            "timepoint_count",
            "crosshair",
            "focus",
            "zoom_2d",
            "pyramid_shapes_xyz",
            "slice_windows",
            "volume_channel_exclusions",
            "volume_channel_isosurfaces",
        ] {
            assert!(
                workspace.contains(&format!("pub {field}: ReadSignal")),
                "workspace field {field} must expose a read projection"
            );
            assert!(
                !workspace.contains(&format!("pub {field}: RwSignal")),
                "workspace field {field} exposed a bypassable writer"
            );
        }

        let annotations = include_str!("app/services/annotation_store.rs");
        for field in ["tool", "selected", "draft", "draft_plane"] {
            assert!(
                annotations.contains(&format!("pub {field}: ReadSignal")),
                "annotation field {field} must expose a read projection"
            );
            assert!(
                !annotations.contains(&format!("pub {field}: RwSignal")),
                "annotation field {field} exposed a bypassable writer"
            );
        }
    }

    #[test]
    fn domain_stores_expose_commands_not_field_shaped_writers() {
        for source in [
            include_str!("app/services/dataset_workspace.rs"),
            include_str!("app/services/annotation_store.rs"),
            include_str!("app/services/measurement_store.rs"),
            include_str!("app/services/segmentation_store.rs"),
            include_str!("app/services/render_store.rs"),
            include_str!("app/services/presentation_store.rs"),
            include_str!("app/services/placement_store.rs"),
            include_str!("app/services/dataset_tab_session.rs"),
            include_str!("app/services/job_store.rs"),
        ] {
            for prefix in ["replace_", "edit_", "set_", "update_", "toggle_", "record_"] {
                assert!(
                    !source.contains(&format!("pub(super) fn {prefix}"))
                        && !source.contains(&format!("pub(in crate::app) fn {prefix}"))
                        && !source.contains(&format!("pub fn {prefix}")),
                    "domain store exported blanket mutation API {prefix}"
                );
            }
        }

        let render_store = include_str!("app/services/render_store.rs")
            .split_once("pub(in crate::app) struct PaneRenderSession")
            .unwrap()
            .0;
        for source in [
            render_store,
            include_str!("app/services/dataset_workspace.rs"),
            include_str!("app/services/annotation_store.rs"),
            include_str!("app/services/presentation_store.rs"),
            include_str!("app/services/placement_store.rs"),
            include_str!("app/services/dataset_tab_session.rs"),
            include_str!("app/services/job_store.rs"),
        ] {
            let closure_payload = ["Box<dyn ", "Fn", "Once"].concat();
            assert!(
                !source.contains(&closure_payload),
                "domain command carried an arbitrary mutation closure"
            );
            for line in source.lines().map(str::trim) {
                assert!(
                    !(line.starts_with("pub ") || line.starts_with("pub(super) "))
                        || (!line.contains(": RwSignal<") && !line.contains(": StoredValue<")),
                    "domain store exposed a writable field: {line}"
                );
            }
        }

        let segmentation = include_str!("app/services/segmentation_store.rs");
        let closure_payload = ["Box<dyn ", "Fn", "Once"].concat();
        assert!(
            !segmentation.contains(&closure_payload),
            "SegmentationCommand must not carry arbitrary mutation closures"
        );
        for prefix in ["Replace", "Edit"] {
            let field_shaped_command = ["SegmentationCommand::", prefix].concat();
            assert!(
                !segmentation.contains(&field_shaped_command),
                "SegmentationCommand reintroduced field-shaped {prefix} commands"
            );
        }
    }

    #[test]
    fn ui_modules_use_explicit_interfaces_and_session_commands() {
        let app = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/app");
        let mut sources = Vec::new();
        rust_sources_below(&app.join("view"), &mut sources);
        rust_sources_below(&app.join("features"), &mut sources);

        for source in &sources {
            let imports_parent_facade = source.lines().any(|line| {
                let line = line.trim();
                let Some(path) = line.strip_prefix("use crate::app::") else {
                    return false;
                };
                path == "*;"
                    || path.starts_with('{')
                    || (!path.contains("::") && path.ends_with(';'))
            });
            assert!(
                !source.contains("use super::*") && !imports_parent_facade,
                "production UI module imported the crate::app parent facade instead of its inward owner"
            );
            for writer in [
                "session.origin_entry.set(",
                "session.layout_tick.update(",
                "session.status.set(",
                "session.error.set(",
                "session.notice.set(",
                "session.panel_open.update(",
                "session.busy.set(",
                "self.origin_entry.set(",
                "self.layout_tick.update(",
                "self.layout_tick.set(",
                "self.status.set(",
                "self.status.update(",
                "self.error.set(",
                "self.error.update(",
                "self.notice.set(",
                "self.notice.update(",
                "self.panel_open.update(",
                "self.panel_open.set(",
                "self.busy.set(",
                "self.busy.update(",
            ] {
                assert!(
                    !source.contains(writer),
                    "view or feature bypassed SessionUiCommand with {writer}"
                );
            }
        }

        let features = std::fs::read_to_string(app.join("features/mod.rs"))
            .expect("read feature composition module");
        assert!(
            !features.contains("#[path ="),
            "feature modules must use their real nested filesystem ownership"
        );

        assert!(sources
            .iter()
            .all(|source| !source.contains("use crate::app::{")));
    }

    #[test]
    fn page_and_ribbon_dispatch_use_parity_checked_adapter_registries() {
        let pages = include_str!("app/view/app_component.rs");
        assert!(pages.contains("static WORKSPACE_PAGE_ADAPTERS"));
        assert!(!pages.contains("match spec.capability"));
        for page in ["Datasets", "Plates", "Analysis", "Jobs", "Dataset"] {
            assert!(
                pages.contains(&format!("page: WorkspacePage::{page}")),
                "page adapter registry omitted {page}"
            );
        }

        let ribbon = include_str!("app/view/ribbon.rs");
        assert!(ribbon.contains("static RIBBON_ADAPTERS"));
        assert!(!ribbon.contains("match spec.capability"));
        for tab in [
            "View",
            "Annotate",
            "Landmarks",
            "VesselTrace",
            "Sam",
            "Tracking",
            "Proofread",
        ] {
            assert!(
                ribbon.contains(&format!("tab: RibbonTab::{tab}")),
                "ribbon adapter registry omitted {tab}"
            );
        }
    }

    #[test]
    fn catalogue_request_epoch_is_owned_not_a_public_signal() {
        let requests = include_str!("app/application/session/requests.rs");
        assert!(requests.contains("catalog: StoredValue<u64"));
        assert!(requests.contains("fn begin_catalog"));
        assert!(!requests.contains("pub catalog:"));
        let catalog = include_str!("app/view/catalog_components.rs");
        for bypass in [
            "catalog_refresh.0",
            "catalog_refresh.set_value",
            "catalog_refresh.update_value",
            "catalog_refresh_generation",
        ] {
            assert!(
                !catalog.contains(bypass),
                "catalog view bypassed its request authority via {bypass}"
            );
        }
    }

    #[test]
    fn complete_ui_files_do_not_expose_raw_store_writers() {
        let app = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/app");
        let mut sources = Vec::new();
        rust_sources_below(&app.join("view"), &mut sources);
        let features = app.join("features");
        for entry in std::fs::read_dir(&features).expect("read feature directory") {
            let path = entry.expect("read feature entry").path();
            if path.is_dir() {
                for child in std::fs::read_dir(path).expect("read feature family") {
                    let child = child.expect("read feature family entry").path();
                    // Job form drafts are the typed state owner, not presentation adapters. Their
                    // writers stay confined to the sibling job form composition module.
                    if child
                        .file_name()
                        .is_some_and(|name| name == "form_state.rs")
                    {
                        continue;
                    }
                    if child.is_dir() {
                        rust_sources_below(&child, &mut sources);
                    } else if child.extension().is_some_and(|extension| extension == "rs") {
                        sources.push(std::fs::read_to_string(child).expect("read feature source"));
                    }
                }
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                sources.push(std::fs::read_to_string(path).expect("read feature source"));
            }
        }
        for source in sources {
            for line in source.lines().map(str::trim) {
                let exported = line.starts_with("pub ")
                    || line.starts_with("pub(")
                    || line.starts_with("pub(crate)")
                    || line.starts_with("pub(super)");
                assert!(
                    !exported
                        || line.contains(" fn ")
                        || (!line.contains(": RwSignal<") && !line.contains(": StoredValue<")),
                    "UI adapter exposed a raw writer: {line}"
                );
            }
        }

        let job_form_state = include_str!("app/features/jobs/form_state.rs");
        assert!(!job_form_state.contains("pub(in crate::app)"));
        assert!(!job_form_state.contains("pub(crate)"));
    }

    #[test]
    fn persisted_optional_panes_do_not_trigger_uncompiled_work() {
        let scene = include_str!("app/application/session/scene.rs");
        let profile_restore = scene
            .find("Some(AnalysisView::LineProfile")
            .expect("line profile snapshot adapter");
        let profile_request = scene[profile_restore..]
            .find("self.request_line_profile")
            .map(|offset| profile_restore + offset)
            .expect("line profile request");
        let profile_gate = scene[profile_restore..profile_request]
            .rfind("PaneCapability::TwoDProfile")
            .expect("compiled line profile gate");
        assert!(profile_gate > 0);

        let gate_restore = scene
            .find("Some(AnalysisView::Gate")
            .expect("gate snapshot adapter");
        assert!(scene[gate_restore..].contains("PaneCapability::TwoDGate"));

        let workspace = include_str!("app/view/workspace_components.rs");
        assert!(workspace.contains("#[cfg(feature = \"ui-pane-profile\")]"));
        assert!(workspace.contains("<LineProfilePanel/>"));
    }

    #[test]
    fn unavailable_pane_projection_survives_two_d_layout_constraining() {
        let lifecycle = include_str!("app/application/session/lifecycle.rs");
        let constrain = lifecycle
            .find("fn constrain_layout_to_shape")
            .expect("2D layout constraint");
        let replacement = lifecycle[constrain..]
            .find("let replacement = match")
            .expect("2D preset replacement");
        assert!(lifecycle[constrain..constrain + replacement].contains("unavailable_pane()"));
    }

    #[test]
    fn job_form_selection_is_typed_at_rest() {
        let store = include_str!("app/services/job_store.rs");
        assert!(store.contains("new_kind: RwSignal<Option<JobFormCapability>>"));
        assert!(!store.contains("new_kind: RwSignal<String>"));
        assert!(store.contains("fn select_form(self, kind: JobFormCapability)"));
    }

    #[test]
    fn optional_overlay_sessions_apply_compiled_projection_before_loading() {
        let annotations = include_str!("app/application/session/annotation_mutation_controller.rs");
        assert!(annotations.contains("OverlayCapability::Annotations"));
        assert!(annotations.contains("OverlayCapability::Landmarks"));
        assert!(annotations.contains("layers.retain"));

        let measurements = include_str!("app/application/session/feature_manifest_controller.rs");
        for capability in ["Labels", "Measurements", "Tracking"] {
            assert!(
                measurements.contains(&format!("OverlayCapability::{capability}")),
                "missing compiled projection for {capability}"
            );
        }
        let sam = include_str!("app/application/session/sam/sam_adapter.rs");
        assert!(sam.contains("OverlayCapability::SamObjects"));
    }

    #[test]
    fn shared_raw_plane_surface_is_owned_by_the_rendering_module() {
        let analysis = include_str!("app/features/analysis/components.rs");
        assert!(!analysis.contains("fn RawPlaneSurface"));

        let rendering = include_str!("app/view/raw_plane_surface.rs");
        assert!(rendering.contains("fn RawPlaneSurface"));

        let feature = include_str!("app/features/analysis/mod.rs");
        assert!(feature.contains("#[cfg(feature = \"ui-page-analysis\")]"));
        assert!(feature.contains("mod components"));
    }

    #[test]
    fn jobs_presentation_is_cfg_gated_and_does_not_own_shared_support() {
        let feature = include_str!("app/features/jobs/mod.rs");
        assert!(feature.contains("#[cfg(feature = \"ui-page-jobs\")]"));
        assert!(feature.contains("mod components"));

        let presentation = include_str!("app/features/jobs/components.rs");
        for shared in [
            "fn job_dataset_inputs",
            "fn dataset_tab_identity",
            "fn saved_catalog_source",
            "fn format_job_timestamp",
            "fn job_state_name",
            "fn close_job_diagnostic_sections",
        ] {
            assert!(
                !presentation.contains(shared),
                "jobs presentation still owns {shared}"
            );
        }

        assert!(include_str!("app/core/job_support.rs").contains("fn job_dataset_inputs"));
        assert!(include_str!("app/core/catalog_persistence.rs").contains("fn dataset_tab_identity"));
    }

    #[test]
    fn optional_workspace_implementations_are_elided_not_stubbed_in_place() {
        let manifest = include_str!("../Cargo.toml");
        assert!(manifest
            .contains("ui-ribbon-tracking = [\"ui-label-identities\", \"ui-overlay-tracking\"]"));
        assert!(manifest
            .contains("ui-ribbon-labels = [\"ui-label-identities\", \"ui-overlay-labels\"]"));
        assert!(manifest.contains("ui-overlay-labels = [\"ui-label-edit\"]"));

        let session = include_str!("app/application/session/mod.rs");
        assert!(session.contains(
            "#[cfg(feature = \"ui-page-analysis\")]\npub(in crate::app) mod analysis_inspector_controller;"
        ));
        assert!(session.contains(
            "#[cfg(feature = \"ui-page-plates\")]\npub(in crate::app) mod plate_statistics_controller;"
        ));

        let analysis = include_str!("app/features/analysis/mod.rs");
        assert!(!analysis.contains("session"));
        assert!(!analysis.contains("unavailable"));

        let plates = include_str!("app/features/plates/mod.rs");
        assert!(!plates.contains("session"));
        assert!(!plates.contains("unavailable"));

        let annotations = include_str!("app/features/annotations/mod.rs");
        assert!(annotations.contains(
            "#[cfg(feature = \"ui-ribbon-vessel\")]\npub(in crate::app) mod vessel_tracing;"
        ));

        let gating = include_str!("app/features/measurements/gating_view.rs");
        assert!(gating.contains(
            "#[cfg(feature = \"ui-pane-gating\")]\n#[component]\npub(in crate::app) fn GatePanel"
        ));

        let sam = include_str!("app/application/session/sam/mod.rs");
        assert!(sam.contains(
            "#[cfg(any(feature = \"ui-ribbon-sam\", feature = \"ui-overlay-sam\"))]\nmod sam_adapter;"
        ));

        let tracking = include_str!("app/features/tracking/mod.rs");
        assert!(tracking.contains("pub(in crate::app) mod view;"));
        assert!(!tracking.contains("controller"));
        assert!(!tracking.contains("unavailable"));
        assert!(session.contains(
            "#[cfg(feature = \"ui-pane-tracking\")]\npub(in crate::app) mod tracking_panel_controller;"
        ));

        assert!(session.contains("mod layer_loader;"));
        let layer_loader = include_str!("app/application/session/layer_loader.rs");
        assert!(layer_loader.contains("fn refresh_layers"));
        assert!(!sam.contains("fn refresh_layers"));
    }

    #[test]
    fn pane_gate_and_vessel_domain_owners_are_leptos_free() {
        let app = include_str!("app.rs");
        for old_owner in [
            "pub enum GatePlotSpec",
            "pub struct GateEditorState",
            "pub enum MeasurementLut",
            "pub enum ObjectDisplayMode",
            "pub enum PaneLayout",
            "pub enum PaneContent",
        ] {
            assert!(
                !app.contains(old_owner),
                "app facade still owns {old_owner}"
            );
        }
        for source in [
            include_str!("job_projection.rs"),
            include_str!("label_presentation.rs"),
            include_str!("measurement_gate.rs"),
            include_str!("segmentation_state.rs"),
            include_str!("tracking_lineage.rs"),
            include_str!("tracking_state.rs"),
            include_str!("workspace_presentation.rs"),
            include_str!("vessel_workspace.rs"),
        ] {
            assert!(
                !source.contains("leptos"),
                "headless owner gained a Leptos dependency"
            );
        }
    }

    #[test]
    fn sam_tracking_and_jobs_keep_domain_owners_outside_leptos_adapters() {
        let segmentation = include_str!("app/services/segmentation_store.rs");
        assert!(segmentation.contains("PromptHistory"));
        assert!(segmentation.contains("CorrectionHistory"));
        assert!(segmentation.contains("record_propagation_mask"));

        let tracking = include_str!("app/features/tracking/mod.rs");
        assert!(!tracking.contains("tracking_state as state"));
        assert!(include_str!("app/application/session/tracking.rs")
            .contains("use crate::tracking_state::"));
        assert!(!std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/app/features/tracking/state.rs")
            .exists());

        let jobs = include_str!("app/application/session/jobs.rs");
        let controller = include_str!("app/application/session/job_controller.rs");
        assert!(controller.contains("Independent background-job request"));
        assert!(controller.contains("struct JobController"));
        assert!(controller.contains("advance_socket_generation"));
        assert!(controller.contains("selected_request_matches"));
        assert!(!jobs.contains("spawn_local"));
        assert!(!jobs.contains("route_target"));
        assert!(!controller.contains("#[component]"));
        assert!(!controller.contains("view!"));
        assert!(
            include_str!("app/features/jobs/mod.rs").contains("#[cfg(feature = \"ui-page-jobs\")]")
        );
    }

    #[test]
    fn image_group_transport_and_presentation_have_separate_owners() {
        let controller = include_str!("app/application/image_group_controller.rs");
        assert!(controller.contains("struct ImageGroupController"));
        assert!(controller.contains("RequestAuthority"));
        assert!(controller.contains("get_route_abortable"));
        assert!(!controller.contains("#[component]"));
        assert!(!controller.contains("view!"));

        let view = include_str!("app/view/image_group_controls.rs");
        assert!(view.contains("fn ImageGroupControls"));
        assert!(!view.contains("route_target"));
        assert!(!view.contains("get_route"));
        assert!(!view.contains("spawn_local"));

        let core = include_str!("app/core/mod.rs");
        assert!(!core.contains("image_group"));
    }

    #[test]
    fn dataset_domain_controllers_capture_authority_bound_tab_contexts() {
        let cases = [
            (
                include_str!("app/application/session/annotation_controller.rs"),
                "AnnotationContextAuthority",
            ),
            (
                include_str!("app/application/session/label_inspection_controller.rs"),
                "LabelContextAuthority",
            ),
            (
                include_str!("app/application/session/measurement_request_controller.rs"),
                "MeasurementContextAuthority",
            ),
            (
                include_str!("app/application/session/object_query_controller.rs"),
                "MeasurementContextAuthority",
            ),
            (
                include_str!("app/application/session/render_lifecycle.rs"),
                "RenderContextAuthority",
            ),
            (
                include_str!("app/application/session/tracking_request_controller.rs"),
                "TrackingContextAuthority",
            ),
        ];
        for (source, authority) in cases {
            assert!(source.contains(authority), "controller lacks {authority}");
            assert!(
                source.contains(".capture()"),
                "controller never captures {authority}"
            );
            assert!(
                !source.contains("SessionResources"),
                "domain controller retained the session service locator"
            );
        }

        for source in [
            include_str!("app/application/session/annotation_mutation_controller.rs"),
            include_str!("app/application/session/feature_manifest_controller.rs"),
            include_str!("app/application/session/gating.rs"),
            include_str!("app/application/session/instance_overlays.rs"),
            include_str!("app/application/session/job_controller.rs"),
            include_str!("app/application/session/movie_playback_controller.rs"),
            include_str!("app/application/session/movie_request_controller.rs"),
            include_str!("app/application/session/object_interaction_controller.rs"),
            include_str!("app/application/session/proofread_controller.rs"),
            include_str!("app/application/session/requests.rs"),
            include_str!("app/application/session/review_controller.rs"),
            include_str!("app/application/session/segment_map_controller.rs"),
            include_str!("app/application/session/segmentation_trash_controller.rs"),
            include_str!("app/application/session/render/settings_controller.rs"),
        ] {
            assert!(
                !source.contains("SessionResources"),
                "controller retained the session service locator"
            );
        }

        let resources = include_str!("app/application/session/resources.rs");
        assert!(resources.contains("struct AnnotationContext"));
        assert!(resources.contains("struct LabelContext"));
        assert!(resources.contains("struct MeasurementContext"));
        assert!(resources.contains("struct RenderContext"));
        assert!(resources.contains("struct TrackingContext"));
        assert!(resources.contains("let binding = tabs.current_binding()"));

        let tabs = include_str!("app/services/dataset_tab_session.rs");
        assert!(tabs.contains("struct DatasetTabBinding"));
        assert!(tabs.contains("owner: Rc<DatasetTabOwner>"));
        assert!(tabs.contains("fn active_binding"));
        assert!(tabs.contains("owner: self.staging.clone()"));
    }
}
