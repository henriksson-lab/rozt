//! Structural ownership invariants for the WASM composition root.

#[cfg(test)]
mod tests {
    use crate::rust_semantic::RustFacts;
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

    #[test]
    fn session_does_not_reown_domain_or_render_runtime_state() {
        let facts = RustFacts::parse(include_str!("app/application/session/mod.rs"));
        let field_count = facts.struct_field_count("Session");
        assert!(
            field_count <= 50,
            "Session grew beyond its reviewed composition-root field budget: {field_count}"
        );
        for owner in ["analysis", "resources", "workspace_requests"] {
            assert!(
                facts.struct_has_field("Session", owner),
                "missing domain owner {owner}"
            );
        }
        for (field, coordinator) in [
            ("connection", "ConnectionCoordinator"),
            ("dataset_activation", "DatasetActivationCoordinator"),
            ("navigation", "WorkspaceNavigationCoordinator"),
            ("feature_effects", "FeatureEffectCoordinator"),
        ] {
            assert!(
                facts.struct_field_type_contains("Session", field, coordinator),
                "Session must compose the lifecycle authority {coordinator}"
            );
        }
        assert!(
            !facts.struct_field_type_contains("Session", "requests", "SessionRequestAuthority"),
            "Session must not retain raw lifecycle generation authority"
        );

        for forbidden in [
            "layers",
            "focus",
            "crosshair",
            "timepoint",
            "annotation_tool",
            "annotation_draft",
            "selected_annotation",
            "object_layers",
            "measurement_tables",
            "gate_editor",
            "proofread",
            "segmentation_models",
            "sam_work_area",
            "sam_prompts",
            "sam_preview",
            "movies",
            "bookmarks",
            "analysis_embedding",
            "selected_collection",
        ] {
            assert!(
                !facts.struct_has_public_field("Session", forbidden),
                "Session publicly reintroduced store-owned state: {forbidden}"
            );
        }
        for forbidden in [
            "analysis_store",
            "analysis_pending_selection",
            "volume_lifecycle",
            "browser_request",
            "sam_work_areas_generation",
            "sam_mask_tiles",
            "sam_propagation_generation",
            "annotation_layers",
            "annotation_instance",
            "annotation_visibility",
            "annotation_loading",
            "annotation_styles",
            "feature_loading",
            "feature_generation",
            "object_query_generations",
            "object_marker_cache",
            "line_profile",
            "gate_generation",
            "label_layers",
            "hovered_labels",
            "segmentations",
            "tracking",
            "selected_track",
            "trail_settings",
            "trail_generation",
            "placement_undo",
            "instance_overlay_states",
            "socket",
            "socket_generation",
            "next_request",
            "volume_request_start",
            "volume_input_started_ms",
            "volume_last_presented_ms",
            "volume_frame_admission",
            "volume_superseded_frames",
            "volume_interactive_scale",
            "volume_interaction_telemetry",
            "volume_interaction_profiles",
            "volume_wire_scene",
            "next_volume_scene_revision",
            "volume_presented_key",
            "volume_cached_frame",
            "volume_decode_order",
            "volume_preview",
            "volume_preview_generation",
            "volume_interactive_raf_pending",
            "channel_inflight",
            "channel_dirty",
            "channel_tile_dirty",
            "settings_inflight",
            "settings_dirty",
            "chunk_cache",
            "raw_chunk_cache",
            "label_tile_cache",
            "source_plan_cache",
            "volume_canvas",
            "volume_server_canvas",
            "volume_pane",
            "ortho_panes",
        ] {
            assert!(
                !facts.struct_has_field("Session", forbidden),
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
            let facts = RustFacts::parse(&source);
            assert!(
                !facts.uses_path(&["crate", "app", "view"]),
                "application code imported a presentation module"
            );
        }
    }

    #[test]
    fn workspace_navigation_and_annotation_gestures_have_private_writers() {
        let workspace = RustFacts::parse(include_str!("app/services/dataset_workspace.rs"));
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
                workspace.public_struct_field_type_contains(
                    "DatasetWorkspace",
                    field,
                    "ReadSignal"
                ),
                "workspace field {field} must expose a read projection"
            );
            assert!(
                !workspace.public_struct_field_type_contains("DatasetWorkspace", field, "RwSignal"),
                "workspace field {field} exposed a bypassable writer"
            );
        }

        let annotations = RustFacts::parse(include_str!("app/services/annotation_store.rs"));
        for field in ["tool", "selected", "draft", "draft_plane"] {
            assert!(
                annotations.public_struct_field_type_contains(
                    "AnnotationDomainStore",
                    field,
                    "ReadSignal"
                ),
                "annotation field {field} must expose a read projection"
            );
            assert!(
                !annotations.public_struct_field_type_contains(
                    "AnnotationDomainStore",
                    field,
                    "RwSignal"
                ),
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
            let facts = RustFacts::parse(source);
            for prefix in ["replace_", "edit_", "set_", "update_", "toggle_", "record_"] {
                assert!(
                    !facts.has_exported_method_prefix(prefix),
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
            let facts = RustFacts::parse(source);
            for closure_trait in ["Fn", "FnMut", "FnOnce"] {
                assert!(
                    !facts.contains_type(closure_trait),
                    "domain command carried an arbitrary {closure_trait} mutation closure"
                );
            }
            for writable in ["RwSignal", "StoredValue"] {
                assert!(
                    !facts.has_exported_field_type(writable),
                    "domain store exposed writable type {writable}"
                );
            }
        }

        let segmentation = RustFacts::parse(include_str!("app/services/segmentation_store.rs"));
        for closure_trait in ["Fn", "FnMut", "FnOnce"] {
            assert!(
                !segmentation.contains_type(closure_trait),
                "SegmentationCommand must not carry arbitrary {closure_trait} mutation closures"
            );
        }
        for prefix in ["Replace", "Edit"] {
            assert!(
                !segmentation.enum_has_variant_prefix("SegmentationCommand", prefix),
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
            let facts = RustFacts::parse(source);
            assert!(
                !facts.imports_module_facade(&["super"])
                    && !facts.imports_module_facade(&["crate", "app"]),
                "production UI module imported the crate::app parent facade instead of its inward owner"
            );
            for (owner, field, method) in [
                ("session", "origin_entry", "set"),
                ("session", "layout_tick", "update"),
                ("session", "status", "set"),
                ("session", "error", "set"),
                ("session", "notice", "set"),
                ("session", "panel_open", "update"),
                ("session", "busy", "set"),
                ("self", "origin_entry", "set"),
                ("self", "layout_tick", "update"),
                ("self", "layout_tick", "set"),
                ("self", "status", "set"),
                ("self", "status", "update"),
                ("self", "error", "set"),
                ("self", "error", "update"),
                ("self", "notice", "set"),
                ("self", "notice", "update"),
                ("self", "panel_open", "update"),
                ("self", "panel_open", "set"),
                ("self", "busy", "set"),
                ("self", "busy", "update"),
            ] {
                assert!(
                    !facts.has_receiver_method_call(&[owner, field], method),
                    "view or feature bypassed SessionUiCommand with {owner}.{field}.{method}"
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
            .all(|source| { !RustFacts::parse(source).imports_module_facade(&["crate", "app"]) }));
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
            "Deform",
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
        let requests = RustFacts::parse(include_str!(
            "app/application/session/lifecycle/requests.rs"
        ));
        assert!(requests.struct_has_field("SessionRequestAuthority", "catalog"));
        assert!(requests.struct_field_type_contains(
            "SessionRequestAuthority",
            "catalog",
            "LatestRequestAuthority"
        ));
        assert!(!requests.struct_has_public_field("SessionRequestAuthority", "catalog"));
        assert!(requests.has_impl_method("SessionRequestAuthority", "begin_catalog"));
        let catalog = RustFacts::parse(include_str!("app/view/catalog_components.rs"));
        assert!(
            !catalog.references_identifier("catalog_refresh_generation"),
            "catalog view bypassed its request authority via catalog_refresh_generation"
        );
        assert!(
            !catalog.references_receiver_path(&["catalog_refresh", "0"]),
            "catalog view bypassed its request authority via catalog_refresh.0"
        );
        for method in ["set_value", "update_value"] {
            assert!(
                !catalog.has_receiver_method_call(&["catalog_refresh"], method),
                "catalog view bypassed its request authority via catalog_refresh.{method}"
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
            let facts = RustFacts::parse(&source);
            for writable in ["RwSignal", "StoredValue"] {
                assert!(
                    !facts.has_exported_field_type(writable),
                    "UI adapter exposed writable field type {writable}"
                );
            }
        }

        let job_form_state = include_str!("app/features/jobs/form_state.rs");
        assert!(!job_form_state.contains("pub(in crate::app)"));
        assert!(!job_form_state.contains("pub(crate)"));
    }

    #[test]
    fn persisted_optional_panes_do_not_trigger_uncompiled_work() {
        let scene = include_str!("app/application/session/rendering/scene.rs");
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
        let lifecycle = include_str!("app/application/session/lifecycle/lifecycle.rs");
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
        let annotations =
            include_str!("app/application/session/annotation/annotation_mutation_controller.rs");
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
            "#[cfg(feature = \"ui-page-analysis\")]\n#[path = \"analysis/analysis_inspector_controller.rs\"]\npub(in crate::app) mod analysis_inspector_controller;"
        ));
        assert!(session.contains(
            "#[cfg(feature = \"ui-page-plates\")]\n#[path = \"analysis/plate_statistics_controller.rs\"]\npub(in crate::app) mod plate_statistics_controller;"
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
            "#[cfg(feature = \"ui-pane-tracking\")]\n#[path = \"tracking/tracking_panel_controller.rs\"]\npub(in crate::app) mod tracking_panel_controller;"
        ));

        assert!(session.contains("mod layer_loader;"));
        let layer_loader = include_str!("app/application/session/annotation/layer_loader.rs");
        assert!(layer_loader.contains("fn refresh_layers"));
        assert!(!sam.contains("fn refresh_layers"));
    }

    #[test]
    fn pane_gate_and_vessel_domain_owners_are_leptos_free() {
        let app = RustFacts::parse(include_str!("app.rs"));
        for (old_owner, is_enum) in [
            ("GatePlotSpec", true),
            ("GateEditorState", false),
            ("MeasurementLut", true),
            ("ObjectDisplayMode", true),
            ("PaneLayout", true),
            ("PaneContent", true),
        ] {
            assert!(
                if is_enum {
                    !app.has_enum(old_owner)
                } else {
                    !app.has_struct(old_owner)
                },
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
            let facts = RustFacts::parse(source);
            assert!(
                !facts.references_identifier("leptos"),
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
        assert!(include_str!("app/application/session/tracking/tracking.rs")
            .contains("use crate::tracking_state::"));
        assert!(!std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/app/features/tracking/state.rs")
            .exists());

        let jobs = RustFacts::parse(include_str!("app/application/session/jobs/jobs.rs"));
        let controller = RustFacts::parse(include_str!(
            "app/application/session/jobs/job_controller.rs"
        ));
        assert!(controller.has_struct("JobController"));
        assert!(controller.has_method_call("advance_socket_generation"));
        assert!(controller.has_method_call("selected_request_matches"));
        assert!(!jobs.has_function_call("spawn_local"));
        assert!(!jobs.has_function_call("route_target"));
        assert!(!controller.has_attribute("component"));
        assert!(!controller.has_macro_invocation("view"));
        assert!(
            include_str!("app/features/jobs/mod.rs").contains("#[cfg(feature = \"ui-page-jobs\")]")
        );
    }

    #[test]
    fn image_group_transport_and_presentation_have_separate_owners() {
        let controller =
            RustFacts::parse(include_str!("app/application/image_group_controller.rs"));
        assert!(controller.has_struct("ImageGroupController"));
        assert!(controller.contains_type("RequestAuthority"));
        assert!(controller.has_function_call("get_route_abortable"));
        assert!(!controller.has_attribute("component"));
        assert!(!controller.has_macro_invocation("view"));

        let view = RustFacts::parse(include_str!("app/view/image_group_controls.rs"));
        assert!(view.has_function("ImageGroupControls"));
        assert!(!view.has_function_call("route_target"));
        assert!(!view.has_function_call("get_route"));
        assert!(!view.has_function_call("spawn_local"));

        let core = RustFacts::parse(include_str!("app/core/mod.rs"));
        assert!(!core.references_identifier("image_group"));
    }

    #[test]
    fn dataset_domain_controllers_capture_authority_bound_tab_contexts() {
        let cases = [
            (
                include_str!("app/application/session/annotation/annotation_controller.rs"),
                "AnnotationContextAuthority",
            ),
            (
                include_str!("app/application/session/segmentation/label_inspection_controller.rs"),
                "LabelContextAuthority",
            ),
            (
                include_str!("app/application/session/analysis/measurement_request_controller.rs"),
                "MeasurementContextAuthority",
            ),
            (
                include_str!("app/application/session/analysis/object_query_controller.rs"),
                "MeasurementContextAuthority",
            ),
            (
                include_str!("app/application/session/rendering/render_lifecycle.rs"),
                "RenderContextAuthority",
            ),
            (
                include_str!("app/application/session/tracking/tracking_request_controller.rs"),
                "TrackingContextAuthority",
            ),
        ];
        for (source, authority) in cases {
            let facts = RustFacts::parse(source);
            assert!(
                facts.contains_type(authority),
                "controller lacks {authority}"
            );
            assert!(
                facts.has_method_call("capture"),
                "controller never captures {authority}"
            );
            assert!(
                !facts.contains_type("SessionResources"),
                "domain controller retained the session service locator"
            );
        }

        for source in [
            include_str!("app/application/session/annotation/annotation_mutation_controller.rs"),
            include_str!("app/application/session/feature_manifest_controller.rs"),
            include_str!("app/application/session/analysis/gating.rs"),
            include_str!("app/application/session/annotation/instance_overlays.rs"),
            include_str!("app/application/session/jobs/job_controller.rs"),
            include_str!("app/application/session/movie/movie_playback_controller.rs"),
            include_str!("app/application/session/movie/movie_request_controller.rs"),
            include_str!("app/application/session/analysis/object_interaction_controller.rs"),
            include_str!("app/application/session/segmentation/proofread_controller.rs"),
            include_str!("app/application/session/lifecycle/requests.rs"),
            include_str!("app/application/session/annotation/review_controller.rs"),
            include_str!("app/application/session/segmentation/segment_map_controller.rs"),
            include_str!("app/application/session/segmentation/segmentation_trash_controller.rs"),
            include_str!("app/application/session/render/settings_controller.rs"),
        ] {
            let facts = RustFacts::parse(source);
            assert!(
                !facts.contains_type("SessionResources"),
                "controller retained the session service locator"
            );
        }

        let resources = RustFacts::parse(include_str!(
            "app/application/session/lifecycle/resources.rs"
        ));
        for context in [
            "AnnotationContext",
            "LabelContext",
            "MeasurementContext",
            "RenderContext",
            "TrackingContext",
        ] {
            assert!(
                resources.has_struct(context),
                "missing context owner {context}"
            );
        }
        let tabs = RustFacts::parse(include_str!("app/services/dataset_tab_session.rs"));
        assert!(tabs.has_struct("DatasetTabBinding"));
        assert!(tabs.struct_field_type_contains("DatasetTabBinding", "owner", "DatasetTabOwner"));
        assert!(tabs.has_impl_method("DatasetTabRegistry", "current_binding"));
        assert!(tabs.has_impl_method("DatasetTabRegistry", "active_binding"));
        assert!(tabs.has_method_call("clone"));
    }

    #[test]
    fn browser_renderer_fallback_uses_typed_problem_kinds() {
        let failure = RustFacts::parse(include_str!(
            "app/application/session/render/browser_failure.rs"
        ));
        assert!(failure.has_enum("BrowserRenderFailureKind"));
        assert!(failure.has_impl_method("BrowserRenderFailure", "from_route"));
        assert!(failure.has_method_call("is_unrenderable"));

        let coordinator = RustFacts::parse(include_str!("app/application/session/render/mod.rs"));
        assert!(coordinator.references_identifier("BrowserRenderFailureKind"));
        assert!(!coordinator.has_function_call("is_unrenderable_message"));
        assert!(!coordinator.has_function_call("unrenderable_text"));

        let lifecycle = RustFacts::parse(include_str!("lifecycle.rs"));
        assert!(!lifecycle.has_function("is_unrenderable_message"));
        let render_store = RustFacts::parse(include_str!("app/services/render_store.rs"));
        assert!(!render_store.has_function("unrenderable_text"));
    }
}
