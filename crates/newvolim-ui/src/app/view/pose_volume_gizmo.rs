//! 3D view: translate the layer armed for pose editing with the source-axis gizmo (the one the
//! 3D box editor uses). The gizmo point (pivot, or the layer centre) and one step along each
//! world axis are projected with the server camera (the annotation handle projection route), so
//! the browser never reproduces the camera. Dragging an arrow moves the layer along that world
//! axis; the pose is sent at most every `SEND_MS` so the server frame follows, and the drag is
//! committed as one undo step on release.
use super::source_axis_gizmo::SourceAxisGizmo;
use crate::app::application::session::Session;
use crate::app::features::layer_pose::{armed_start_poses, volume_gizmo_state, volume_translate, PoseTool};
use leptos::prelude::*;
use leptos::task::spawn_local;
use newvolim_protocol::RigidPlacement;
use newvolim_scene::authoring::axis_gizmo::AxisDrag;

const SEND_MS: f64 = 250.0;

#[derive(Clone, Copy)]
struct PoseAxisDrag {
    start_point: [f64; 3],
    axis: AxisDrag,
    delta: [f64; 3],
    last_sent: f64,
}

#[component]
pub(in crate::app) fn PoseVolumeGizmo() -> impl IntoView {
    let session = expect_context::<Session>();
    let Some(tool) = use_context::<PoseTool>() else {
        return ().into_any();
    };
    let node = NodeRef::<leptos::html::Div>::new();
    // (world point, world step, projected [point, point + step * e_x, e_y, e_z])
    let projected = RwSignal::new(None::<([f64; 3], f64, [Option<[f64; 3]>; 4])>);
    let drag = StoredValue::new(None::<PoseAxisDrag>);
    // Start poses of every armed layer for the drag in progress.
    let starts = StoredValue::new(Vec::<(u64, RigidPlacement)>::new());
    let requests = crate::app::core::request_authority::RequestAuthority::<u64>::new();
    let generation = StoredValue::new(0u64);
    Effect::new(move || {
        let camera = session.resources.presentation().camera().get();
        let _ = session.resources.workspace().focus.get();
        let _ = session.resources.presentation().volume_focus().get();
        let _ = session.resources.presentation().volume_center_locked().get();
        let _ = session.shell.layout_revision().get();
        // Re-project once a 2D gizmo drag ends, not on every preview frame of it.
        if tool.active_mode().get().is_some() {
            return;
        }
        let state = volume_gizmo_state(session, tool);
        if drag.with_value(Option::is_some) {
            return;
        }
        let (Some(node), Some(identity), Some((layer, point))) =
            (node.get(), session.workspace_requests.identity(), state)
        else {
            requests.retire();
            projected.set(None);
            return;
        };
        // One step: a tenth of the layer's largest physical extent.
        let shape = layer.storage.as_ref().map(|s| s.level0_shape_zyx).unwrap_or([1; 3]);
        let extent = (0..3)
            .map(|d| shape[2 - d] as f64 * layer.transform.scale[d])
            .fold(0.0_f64, f64::max);
        let step = (extent * 0.1).max(1e-6);
        let mut points = vec![point];
        for axis in 0..3 {
            let mut q = point;
            q[axis] += step;
            points.push(q);
        }
        generation.update_value(|g| *g += 1);
        let Ok(ticket) = requests.issue(generation.get_value()) else {
            return;
        };
        let rect = node.get_bounding_client_rect();
        let width = rect.width().round().max(1.) as u32;
        let height = rect.height().round().max(1.) as u32;
        let shape = session.resources.workspace().voxel_shape.get_untracked().unwrap_or([1; 3]);
        let query = newvolim_protocol::AnnotationSceneQuery {
            width,
            height,
            orbit_x: 0,
            orbit_y: 0,
            zoom: camera.zoom,
            orientation: Some(newvolim_protocol::QueryValueV1(camera.orientation)),
            focus_xyz: Some(newvolim_protocol::QueryValueV1(
                crate::plane_mapping::normalized_focus_xyz(session.render_lifecycle.effective_focus(), shape),
            )),
            recipe: Some(newvolim_protocol::QueryValueV1(
                newvolim_protocol::TileDisplayRecipe::from_layers(
                    &session.resources.workspace().layers.get_untracked(),
                    &std::collections::HashMap::new(),
                ),
            )),
            annotation_visibility: None,
        };
        spawn_local(async move {
            let target = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::AnnotationHandlesProject,
            >(
                &identity.origin,
                &newvolim_api_contracts::endpoints::DatasetPath { dataset: identity.route_name.clone() },
                &query,
            );
            let result = match target {
                Ok(target) => crate::app::services::http_client::post_route_abortable(&target, &points, ticket.signal())
                    .await
                    .map_err(|e| e.to_string()),
                Err(e) => Err(e),
            };
            if !requests.accepts(&ticket) || !session.workspace_requests.accepts(&identity) {
                return;
            }
            match result {
                Ok(points) if points.len() == 4 => {
                    let points: Vec<Option<[f64; 3]>> = points;
                    projected.set(Some((point, step, std::array::from_fn(|i| points[i]))));
                }
                Ok(_) => projected.set(None),
                Err(e) => session.fail(format!("Pose gizmo: {e}")),
            }
        });
    });
    on_cleanup(move || requests.retire());
    let moved = move |ev: web_sys::PointerEvent| {
        let Some(mut d) = drag.get_value() else {
            return;
        };
        if ev.buttons() & 1 == 0 {
            // Release missed: finish this drag rather than continue it.
            drag.set_value(None);
            starts.with_value(|starts| volume_translate(session, starts, d.delta, true));
            return;
        }
        ev.prevent_default();
        ev.stop_propagation();
        let Some(p) = d.axis.position([ev.client_x() as f64, ev.client_y() as f64]) else {
            return;
        };
        d.delta = std::array::from_fn(|i| p[i] - d.start_point[i]);
        let now = js_sys::Date::now();
        let send = now - d.last_sent >= SEND_MS;
        if send {
            d.last_sent = now;
        }
        drag.set_value(Some(d));
        if send {
            starts.with_value(|starts| volume_translate(session, starts, d.delta, false));
        }
    };
    let up = move |ev: web_sys::PointerEvent| {
        if let Some(d) = drag.get_value() {
            ev.stop_propagation();
            drag.set_value(None);
            starts.with_value(|starts| volume_translate(session, starts, d.delta, true));
        }
    };
    view! {
        <div node_ref=node class="pose-volume-gizmo" style="position:absolute;inset:0;pointer-events:none;z-index:6"
            on:pointermove=moved on:pointerup=up
            on:pointercancel=move |ev: web_sys::PointerEvent| {
                ev.stop_propagation();
                if let Some(d) = drag.get_value() {
                    drag.set_value(None);
                    starts.with_value(|starts| volume_translate(session, starts, d.delta, true));
                }
            }>
            <svg width="100%" height="100%" style="overflow:visible;pointer-events:none">
                {move || projected.get().map(|(point, step, projections)| {
                    view! {
                        <SourceAxisGizmo point=point projected=projections source_steps=[step; 3]
                            on_begin=Callback::new(move |(ev, controller): (web_sys::PointerEvent, AxisDrag)| {
                                let Some((layer, _)) = volume_gizmo_state(session, tool) else { return };
                                if layer.layer_id == 0 {
                                    return;
                                }
                                if let Some(element) = ev
                                    .target()
                                    .and_then(|t| wasm_bindgen::JsCast::dyn_into::<web_sys::Element>(t).ok())
                                    .and_then(|e| e.closest(".pose-volume-gizmo").ok().flatten())
                                {
                                    let _ = element.set_pointer_capture(ev.pointer_id());
                                }
                                starts.set_value(armed_start_poses(session, tool));
                                drag.set_value(Some(PoseAxisDrag {
                                    start_point: point,
                                    axis: controller,
                                    delta: [0.0; 3],
                                    last_sent: js_sys::Date::now(),
                                }));
                            })/>
                    }
                })}
            </svg>
        </div>
    }
    .into_any()
}
