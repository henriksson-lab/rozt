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
pub mod cube;
pub mod dataset_workspace;
pub mod job_projection;
pub mod label_presentation;
#[cfg(target_arch = "wasm32")]
mod label_map_compat {
    #[cfg(not(feature = "ui-label-identities"))]
    pub(crate) use newvolim_protocol::label_map::{
        DomainId, EntityKey, Generation, IdScope, IdentityGraph, IdentityGraphMetadata, ScopedId,
    };
    #[cfg(feature = "ui-label-identities")]
    pub(crate) use ngff_label_map_impl::{
        DomainId, EntityKey, Generation, IdScope, IdentityGraph, IdentityGraphMetadata, ScopedId,
    };
}
pub mod label_identity;
pub mod lifecycle;
pub mod measurement_gate;
pub mod navigation;
pub mod overlay_colors;
pub mod ownership;
pub mod plane_loading;
pub mod plane_mapping;
pub mod plate_domain;
pub mod request_store;
pub mod resource_cache;
pub mod scene_requests;
pub mod segmentation_state;
pub mod session_shell;
pub mod tracking_lineage;
pub mod tracking_state;
pub mod ui_capabilities;
pub mod vessel_workspace;
pub mod workspace_presentation;
pub mod workspace_route;

#[cfg(target_arch = "wasm32")]
mod app;

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen(start)]
pub fn mount() {
    std::panic::set_hook(Box::new(|info| {
        web_sys::console::error_1(&wasm_bindgen::JsValue::from_str(&info.to_string()));
    }));
    leptos::mount::mount_to_body(app::App);
}

pub(crate) mod transport;
