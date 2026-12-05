//! The newvolim web interface.
//!
//! A CSR Leptos page in the style of `omezarr_viewers-rs`: a full-bleed viewer (the 2×2 slice
//! grid with an orientation box, or one pane alone), floating tool strips, and a sidebar of
//! per-layer cards. It talks to `newvolim-server` only — the datasets list, the frame socket
//! for volume and orthogonal frames, the channel and layer routes — and can render the volume
//! itself on WebGPU from the server's scene packet (`scene-webgpu.js`).
//!
//! `transport` and `cube` are pure and compile natively, so their tests run with the workspace;
//! everything that touches the DOM is `wasm32`-only.

pub mod annotation_domain;

pub mod catalog;
pub mod catalog_choices;
pub mod channel_groups;
pub(crate) mod client_cache_budget;
pub mod cube;
pub mod dataset_workspace;
// Used by the browser app (and most of it by the Fitting ribbon only).
#[cfg_attr(any(not(target_arch = "wasm32"), not(feature = "ui-ribbon-fitting")), allow(dead_code))]
pub(crate) mod fitting_model;
pub mod job_form_adapters;
mod job_form_capability;
pub mod job_projection;
pub mod label_presentation;
#[cfg(target_arch = "wasm32")]
mod label_map_compat {
    pub(crate) use newvolim_protocol::label_map::{
        DomainId, EntityKey, Generation, IdScope, IdentityGraphMetadata, ScopedId,
    };

    #[cfg(feature = "ui-label-identities")]
    pub(crate) fn has_path(metadata: &IdentityGraphMetadata, target: &DomainId) -> bool {
        use ngff_label_map_impl::IdentityGraph;

        // This adapter is intentionally local to the algorithm boundary. UI state and every API
        // contract continue to use protocol-owned DTOs regardless of the selected feature set.
        let Ok(value) = serde_json::to_value(metadata) else {
            return false;
        };
        let Ok(engine_metadata) = serde_json::from_value(value) else {
            return false;
        };
        let Ok(graph) = IdentityGraph::new(engine_metadata) else {
            return false;
        };
        let Ok(target) = ngff_label_map_impl::DomainId::new(target.as_str()) else {
            return false;
        };
        let source = graph.metadata().default_display_domain.clone();
        graph.path(&source, &target).is_ok()
    }

    #[cfg(not(feature = "ui-label-identities"))]
    pub(crate) fn has_path(_: &IdentityGraphMetadata, _: &DomainId) -> bool {
        false
    }
}
pub mod label_identity;
pub mod latest_request;
pub mod lifecycle;
pub mod measurement_gate;
pub mod navigation;
pub mod overlay_colors;
pub mod ownership;
pub mod plane_loading;
pub mod plane_mapping;
pub mod plane_renderer_model;
mod plane_reslice;
mod plane_warp;
pub mod plate_domain;
mod proofread_failure;
pub mod property_ui;
pub mod request_store;
pub mod resource_cache;
pub mod scene_requests;
pub mod segmentation_state;
pub mod search_status_model;
pub mod session_shell;
pub(crate) mod slice_pane_model;
mod source_batching;
pub mod tracking_lineage;
pub mod tracking_state;
pub mod ui_capabilities;
pub mod undo_order;
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) mod pose_pivots;
pub mod vessel_workspace;
mod volume_presentation;
pub mod workspace_presentation;
pub mod workspace_route;

#[cfg(test)]
#[path = "../../../test-support/rust_semantic.rs"]
mod rust_semantic;

#[cfg(target_arch = "wasm32")]
mod app;
#[cfg(target_arch = "wasm32")]
mod source_decode_worker;

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen(start)]
pub fn mount() {
    // The same generated module is imported by the dedicated decode worker.  A worker has no
    // Window/Document and must expose compute exports without attempting to mount Leptos.
    if web_sys::window().is_none() {
        return;
    }
    std::panic::set_hook(Box::new(|info| {
        web_sys::console::error_1(&wasm_bindgen::JsValue::from_str(&info.to_string()));
    }));
    leptos::mount::mount_to_body(app::App);
}

pub(crate) mod transport;

mod restore_readiness;
