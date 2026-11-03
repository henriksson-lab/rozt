//! Canvas adapter for the shared progressive raw-plane controller.

use super::raw_plane_components::{present_raw_plane_tiles, texture_resident};
use crate::app::application::session::raw_plane_controller::{
    RawPlaneCommand, RawPlaneController, RawPlanePresentationPort,
};
use crate::app::services::browser_geometry::{css_display_size, physical_size};
use crate::app::services::raw_plane_pipeline::RawPlaneState;
use leptos::task::spawn_local;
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
    let render_generation = StoredValue::new_local(0_u64);
    let last_camera = StoredValue::new_local(None::<([u64; 3], u64, u32)>);
    on_cleanup(move || {
        render_generation.update_value(|value| *value = value.wrapping_add(1));
        controller.dispatch(RawPlaneCommand::Retire);
    });
    // Canvas presentation is itself rendering work. A normal `Effect` runs in a deferred task;
    // under continuous pointer input that added roughly 40 ms between an accepted camera and the
    // WebGL call. Retain a render effect so its first/subsequent reconciliation stays on the UI
    // rendering path. The StoredValue owns it for exactly the component lifetime.
    let _render_effect = StoredValue::new_local(RenderEffect::new(move |_| {
        let generation = render_generation.get_value().wrapping_add(1);
        render_generation.set_value(generation);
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
        let full_size = physical_size(&canvas_element.clone().into());
        let camera = (state.focus.map(f64::to_bits), state.zoom.to_bits(), cut);
        let camera_moved = last_camera
            .get_value()
            .is_some_and(|previous| previous != camera);
        last_camera.set_value(Some(camera));
        // A Retina-sized backing buffer can contain four times as many pixels as the pane and
        // made otherwise cached motion present near 10 FPS. During continuous camera input draw
        // the already-resident textures at CSS-pixel resolution; after a short quiet period the
        // exact same controller refines once at native device resolution. Scientific coordinates,
        // cache identity and source values are unchanged by this presentation-quality choice.
        let interactive_size = css_display_size(&canvas_element.clone().into());
        let (width, height) = if camera_moved {
            interactive_size
        } else {
            full_size
        };
        let present_canvas = canvas_element.clone();
        let resident_canvas = canvas_element;
        let presentation = RawPlanePresentationPort::new(
            move |width, height, tiles, upload| {
                present_raw_plane_tiles(&present_canvas, width, height, tiles, upload)
            },
            move |key| texture_resident(&resident_canvas, key),
        );
        controller.dispatch(RawPlaneCommand::Render {
            state: state.clone(),
            plane,
            cut,
            pane_size: [width, height],
            presentation,
        });
        if camera_moved && interactive_size != full_size {
            let settle_canvas = canvas;
            spawn_local(async move {
                gloo_timers::future::TimeoutFuture::new(120).await;
                if render_generation.get_value() != generation {
                    return;
                }
                let Some(canvas_element) = settle_canvas.get() else {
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
        }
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
