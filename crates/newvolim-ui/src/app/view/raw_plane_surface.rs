//! Canvas adapter for the shared progressive raw-plane controller.

use super::raw_plane_components::{
    present_raw_plane_camera, present_raw_plane_tiles, texture_resident,
};
use crate::app::application::session::raw_plane_controller::{
    RawPlaneCommand, RawPlaneController, RawPlanePresentationPort,
};
use crate::app::services::browser_geometry::physical_size;
use crate::app::services::raw_plane_pipeline::RawPlaneState;
use leptos::prelude::*;
use newvolim_protocol::OrthogonalPlane as Plane;

#[component]
pub(in crate::app) fn RawPlaneSurface(
    plane: Plane,
    source: Signal<Option<(RawPlaneState, u32)>, LocalStorage>,
) -> impl IntoView {
    let canvas = NodeRef::<leptos::html::Canvas>::new();
    let controller = RawPlaneController::new();
    let status = controller.status();
    on_cleanup(move || controller.dispatch(RawPlaneCommand::Retire));
    // Canvas presentation is itself rendering work. A normal `Effect` runs in a deferred task;
    // under continuous pointer input that added roughly 40 ms between an accepted camera and the
    // WebGL call. Retain a render effect so its first/subsequent reconciliation stays on the UI
    // rendering path. The StoredValue owns it for exactly the component lifetime.
    let _render_effect = StoredValue::new_local(RenderEffect::new(move |_| {
        let Some((state, cut)) = source.get() else {
            controller.dispatch(RawPlaneCommand::Suspend);
            return;
        };
        let Some(canvas_element) = canvas.get() else {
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
        let (width, height) = physical_size(&canvas_element.clone().into());
        let present_canvas = canvas_element.clone();
        let camera_canvas = canvas_element.clone();
        let resident_canvas = canvas_element;
        let presentation = RawPlanePresentationPort::new(
            move |width, height, tiles, upload| {
                present_raw_plane_tiles(&present_canvas, width, height, tiles, upload)
            },
            move |width, height, frame| {
                present_raw_plane_camera(&camera_canvas, width, height, frame)
            },
            move |key| texture_resident(&resident_canvas, key),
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
        <canvas class="raw-plane-canvas" node_ref=canvas></canvas>
        {move || status.get().map(|current| view! {
            <div
                class="raw-plane-status"
                class:raw-plane-error=current.failed()
            >{current.message().to_owned()}</div>
        })}
    }
}
