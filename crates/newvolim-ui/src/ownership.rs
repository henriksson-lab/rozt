//! Structural ownership invariants for the WASM composition root.

#[cfg(test)]
mod tests {
    fn session_declaration() -> &'static str {
        let source = include_str!("app.rs");
        let (_, tail) = source
            .split_once("pub struct Session {")
            .expect("Session declaration");
        let (declaration, _) = tail
            .split_once("\n}\n\nimpl Session")
            .expect("Session body");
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
        for owner in [
            "workspace:",
            "annotations:",
            "render:",
            "analysis:",
            "segmentation:",
            "measurements:",
            "features:",
            "placement:",
            "presentation:",
        ] {
            assert!(declaration.contains(owner), "missing domain owner {owner}");
        }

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
}
