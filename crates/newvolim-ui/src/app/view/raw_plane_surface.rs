//! Canvas adapter for the shared progressive raw-plane controller.

use super::raw_plane_components::{present_raw_plane_tiles, texture_resident};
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
    Effect::new(move |_| {
        let Some((state, cut)) = source.get() else {
            controller.dispatch(RawPlaneCommand::Suspend);
            return;
        };
        let Some(canvas_element) = canvas.get() else {
            return;
        };
        let (width, height) = physical_size(&canvas_element.clone().into());
        let present_canvas = canvas_element.clone();
        let resident_canvas = canvas_element;
        let presentation = RawPlanePresentationPort::new(
            move |width, height, tiles, upload| {
                present_raw_plane_tiles(&present_canvas, width, height, tiles, upload)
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
    });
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
