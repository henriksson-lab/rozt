//! Drawing link sets in the 2D panes: one instanced GPU segment/point layer per pane (the pane renderer's `Links`
//! overlay channel, in pane voxel coordinates, so pan and zoom cost nothing). The 3D view draws links through the
//! renderer itself (see `volume_links`). Picking is done in code from the segments of the last drawn scene.

use crate::app::features::fitting::FittingState;
use crate::fitting_model as model;
use crate::app::application::session::Session;
use crate::app::view::plane_overlay_scene::{
    OverlayChannel, OverlayPointPrimitive, OverlayPointShape, OverlaySegmentPrimitive, PlaneOverlayScene, OVERLAY_DASHED,
};
use leptos::prelude::*;
use newvolim_protocol::OrthogonalPlane as Plane;

/// GPU primitives of a link scene.
fn overlay_scene(scene: &model::LinkScene, plane: Plane, cut: u32) -> PlaneOverlayScene {
    PlaneOverlayScene {
        plane,
        cut,
        layer_names: Vec::new(),
        segments: scene
            .segments
            .iter()
            .map(|s| OverlaySegmentPrimitive {
                from: [s.from[0] as f32, s.from[1] as f32],
                to: [s.to[0] as f32, s.to[1] as f32],
                width_pixels: s.width,
                rgba: s.rgba,
                flags: if s.dashed { OVERLAY_DASHED } else { 0 },
            })
            .collect(),
        points: scene
            .markers
            .iter()
            .map(|m| OverlayPointPrimitive {
                position: [m.at[0] as f32, m.at[1] as f32],
                radius_pixels: m.radius,
                rgba: m.rgba,
                shape: if m.exit { OverlayPointShape::Diamond } else { OverlayPointShape::Circle },
                layer: None,
                flags: 0,
            })
            .collect(),
    }
}

/// The links of one orthogonal pane, drawn by the pane renderer. Rebuilt when links, placements, the cut or the
/// pane's slab change.
pub(in crate::app) fn link_overlay(
    session: Session,
    plane: Plane,
    pane_id: crate::workspace_presentation::PaneId,
    workspace: crate::app::view::plane_gl_renderer::PlaneGlWorkspace,
    viewport: impl Fn() -> Option<crate::app::services::plane_viewport::PlaneViewport> + Send + Sync + 'static,
) -> impl IntoView {
    let Some(state) = FittingState::get() else {
        return ().into_any();
    };
    let viewport = std::sync::Arc::new(viewport);
    let cut = {
        let viewport = viewport.clone();
        Memo::new(move |_| viewport().map(|viewport| viewport.cut))
    };
    let slab = Memo::new(move |_| session.resources.presentation().pane_slot(pane_id.0).slab.extent_before_after());
    let reference = Memo::new(move |_| {
        session.resources.workspace().layers.with(|layers| {
            layers
                .iter()
                .find(|layer| layer.instance_id == "primary" || layer.layer_id == 0)
                .or_else(|| layers.first())
                .map(|layer| layer.transform)
        })
    });
    let scene = Memo::new(move |_| {
        let drawn = state.drawn.get();
        let (Some(cut), Some(reference)) = (cut.get(), reference.get()) else {
            return None;
        };
        if drawn.is_empty() {
            state.store_pane_hits(u64::from(pane_id.0), plane, cut, Vec::new());
            return None;
        }
        let scene = model::plane_scene(&drawn, reference, plane, cut, slab.get());
        state.store_pane_hits(u64::from(pane_id.0), plane, cut, scene.hits.clone());
        Some(overlay_scene(&scene, plane, cut))
    });
    let workspace = StoredValue::<_, LocalStorage>::new_local(workspace);
    Effect::new(move |_| {
        let next = scene.get();
        workspace.with_value(|workspace| workspace.set_overlay_channel(pane_id, OverlayChannel::Links, next));
    });
    on_cleanup(move || workspace.with_value(|workspace| workspace.set_overlay_channel(pane_id, OverlayChannel::Links, None)));
    let count = Memo::new(move |_| scene.with(|scene| scene.as_ref().map_or(0, |scene| scene.segments.len())));
    // Test hook (only when a test asks for it): screen midpoints of the drawn segments, relative to the pane.
    Effect::new(move |_| {
        scene.track();
        let Some(window) = web_sys::window() else { return };
        let enabled = js_sys::Reflect::get(&window, &"__roztTestHooks".into()).ok().is_some_and(|v| v.is_truthy());
        if !enabled {
            return;
        }
        let Some(viewport) = viewport() else { return };
        let hits = state.pane_hits(u64::from(pane_id.0));
        let rows: Vec<serde_json::Value> = hits
            .iter()
            .take(64)
            .map(|h| {
                let p = viewport.voxel_to_screen([0.5 * (h.from[0] + h.to[0]), 0.5 * (h.from[1] + h.to[1])]);
                serde_json::json!([p[0], p[1], h.drawn])
            })
            .collect();
        let hooks = js_sys::Reflect::get(&window, &"__roztLinkHits".into()).ok().filter(|v| v.is_object()).unwrap_or_else(|| {
            let object: wasm_bindgen::JsValue = js_sys::Object::new().into();
            let _ = js_sys::Reflect::set(&window, &"__roztLinkHits".into(), &object);
            object
        });
        if let Ok(value) = js_sys::JSON::parse(&serde_json::Value::Array(rows).to_string()) {
            let _ = js_sys::Reflect::set(&hooks, &plane.label().into(), &value);
        }
    });
    view! { <span class="fitting-pane-links" hidden data-plane=plane.label() data-link-count=move || count.get().to_string()></span> }
        .into_any()
}

