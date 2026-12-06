//! Canvas adapter for the shared progressive raw-plane controller.

use super::plane_gl_renderer::{PlaneGlSurface, PlaneGlWorkspace};
use crate::app::application::session::raw_plane_controller::{
    RawPlaneCommand, RawPlaneController, RawPlanePresentationPort,
};
use crate::app::services::browser_geometry::physical_size;
use crate::app::services::raw_plane_pipeline::RawPlaneState;
use crate::workspace_presentation::PaneId;
use leptos::prelude::*;
use newvolim_protocol::OrthogonalPlane as Plane;
use std::rc::Rc;

#[component]
pub(in crate::app) fn RawPlaneSurface(
    plane: Plane,
    source: Signal<Option<(RawPlaneState, u32)>, LocalStorage>,
    #[prop(optional)] pane_id: Option<PaneId>,
) -> impl IntoView {
    let anchor = NodeRef::<leptos::html::Div>::new();
    let workspace = expect_context::<StoredValue<PlaneGlWorkspace, LocalStorage>>().get_value();
    let controller = RawPlaneController::new();
    let renderer = StoredValue::<Option<Rc<PlaneGlSurface>>, LocalStorage>::new_local(None);
    let status = controller.status();
    on_cleanup(move || {
        controller.dispatch(RawPlaneCommand::Retire);
        renderer.set_value(None);
    });
    // Canvas presentation is itself rendering work. A normal `Effect` runs in a deferred task;
    // under continuous pointer input that added roughly 40 ms between an accepted camera and the
    // WebGL call. Retain a render effect so its first/subsequent reconciliation stays on the UI
    // rendering path. The StoredValue owns it for exactly the component lifetime.
    let _render_effect = StoredValue::new_local(RenderEffect::new(move |_| {
        let Some((state, cut)) = source.get() else {
            controller.dispatch(RawPlaneCommand::Suspend);
            return;
        };
        let Some(anchor_element) = anchor.get() else {
            return;
        };
        // Leptos already deduplicates reactive writes before running this effect. Scheduling a
        // second requestAnimationFrame here added a whole display interval to every camera update
        // and capped otherwise-cheap cached motion near 25 Hz. Cache/transport work is debounced
        // by RawPlaneController; presentation should happen in this first reactive turn.
        // Backing extent is a layout/DPR property, never an interaction-quality state. Resizing a
        // WebGL canvas reallocates its drawing buffer and can perturb level selection. Camera
        // motion must only change camera state; the retained renderer migration makes that path
        // cheap without changing this extent.
        // A pane collapsed to no area (the workspace is relaid out, e.g. during a window resize or
        // while a tab is restored) has no meaningful pyramid level or viewport: keep its current
        // scene instead of planning — and fetching — the coarsest level for a 1×1 pane. The next
        // layout revision re-runs this effect with the real extent.
        if anchor_element.client_width() <= 0 || anchor_element.client_height() <= 0 {
            return;
        }
        let (width, height) = physical_size(&anchor_element.clone().into());
        let retained = renderer.get_value().unwrap_or_else(|| {
            let retained = Rc::new(PlaneGlSurface::new(
                workspace.clone(),
                pane_id,
                plane,
                anchor_element.into(),
            ));
            renderer.set_value(Some(retained.clone()));
            retained
        });
        let present_renderer = retained.clone();
        let camera_renderer = retained.clone();
        let resident_renderer = retained;
        let presentation = RawPlanePresentationPort::new(
            move |width, height, tiles, semantic, upload| {
                present_renderer.install_scene(width, height, tiles, semantic, upload)
            },
            move |width, height, frame| camera_renderer.camera(width, height, frame),
            move |key| resident_renderer.has_texture(key),
        );
        controller.dispatch(RawPlaneCommand::Render {
            state,
            plane,
            cut,
            pane_size: [width, height],
            presentation,
        });
    }));
    view! {
        <div class="raw-plane-anchor" data-plane=plane.label() node_ref=anchor></div>
        {move || status.get().map(|current| view! {
            <div
                class="raw-plane-status"
                class:raw-plane-error=current.failed()
            >{current.message().to_owned()}</div>
        })}
    }
}
