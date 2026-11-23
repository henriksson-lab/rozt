//! Knot handles in the 3D view. Knots are projected into the volume pane with the server camera
//! (the projection route the 3D box editor uses). Click selects (Shift adds, Ctrl or Cmd
//! toggles); dragging a knot moves the selection in the camera's view plane with the same solve,
//! proportional falloff and fold limit as the 2D panes. Every knot selected on a placed layer moves
//! its rigid placement instead. The server frame re-renders on release; the 2D panes follow live.

use crate::app::application::session::Session;
use crate::app::features::deformation::selection::{
    route, selected_for, selected_untracked, store_selection, Routing,
};
use crate::app::features::deformation::{
    apply_local, commit, commit_with_placement, editable_layer, push_snapshot, push_undo,
    DeformationEditor, Snapshot,
};
use crate::plane_warp::{displayed_position3, move_knots_fold_safe3, proportional_weights, KnotMotion3};
use leptos::{prelude::*, task::spawn_local};
use newvolim_protocol::{BSplineDisplacementV1, KnotIndex, LayerChannelSummary, RigidPlacement};
use std::collections::BTreeSet;

/// Server projection budget (points per request).
const MAX_POINTS: usize = 4096;
/// Pick radius around a projected knot, CSS pixels.
const PICK_RADIUS_PX: f64 = 7.0;

#[derive(Clone, Debug, PartialEq)]
struct Projected {
    instance: String,
    knots: Vec<(KnotIndex, [f64; 2])>,
    /// Screen pixels per world micrometre at the selection's centre (2 x 3), if projectable.
    jacobian: Option<[[f64; 3]; 2]>,
}

#[derive(Clone, Debug)]
struct Drag {
    pointer_id: i32,
    layer_id: u64,
    start_client: [f64; 2],
    jacobian: [[f64; 3]; 2],
    start: BSplineDisplacementV1,
    start_pose: RigidPlacement,
    rigid: bool,
    knots: Vec<(KnotIndex, f64)>,
    displayed: Vec<[f64; 3]>,
    pivot: [f64; 3],
    last_pose: RigidPlacement,
    moved: bool,
}

/// Layer physical coordinates of a field point (a two-axis field's knots sit at the middle of the
/// image along the missing axis).
fn physical(layer: &LayerChannelSummary, axes: &[usize], point: [f64; 3]) -> [f64; 3] {
    let mut out = [0.0; 3];
    if let Some(storage) = layer.storage.as_ref() {
        let transform = layer.source_transform;
        let count = [storage.level0_shape_zyx[2], storage.level0_shape_zyx[1], storage.level0_shape_zyx[0]];
        for (axis, value) in out.iter_mut().enumerate() {
            let low = transform.translation[axis] - 0.5 * transform.scale[axis];
            *value = low + 0.5 * count[axis] as f64 * transform.scale[axis];
        }
    }
    for (d, axis) in axes.iter().enumerate() {
        out[*axis] = point[d];
    }
    out
}

fn world(layer: &LayerChannelSummary, physical: [f64; 3]) -> [f64; 3] {
    let scale = layer.transform.scale;
    layer.transform.placement.transform_point(std::array::from_fn(|d| physical[d] + 0.5 * scale[d]))
}

/// Minimum-norm world displacement whose projection is the screen displacement `s`: a motion in
/// the view plane.
fn unproject(jacobian: [[f64; 3]; 2], s: [f64; 2]) -> Option<[f64; 3]> {
    let [a, b] = jacobian;
    let dot = |u: [f64; 3], v: [f64; 3]| u[0] * v[0] + u[1] * v[1] + u[2] * v[2];
    let (aa, ab, bb) = (dot(a, a), dot(a, b), dot(b, b));
    let det = aa * bb - ab * ab;
    if !det.is_finite() || det.abs() < 1e-18 {
        return None;
    }
    let y = [(bb * s[0] - ab * s[1]) / det, (aa * s[1] - ab * s[0]) / det];
    Some(std::array::from_fn(|c| a[c] * y[0] + b[c] * y[1]))
}

/// Knot handles of the edited layer over the 3D view.
#[component]
pub(in crate::app) fn DeformVolumeKnots() -> impl IntoView {
    let session = expect_context::<Session>();
    let Some(editor) = use_context::<DeformationEditor>() else {
        return ().into_any();
    };
    let node = NodeRef::<leptos::html::Div>::new();
    let projected = RwSignal::new(None::<Projected>);
    let drag = StoredValue::new(None::<Drag>);
    let requests = crate::app::core::request_authority::RequestAuthority::<u64>::new();
    let generation = StoredValue::new(0u64);
    Effect::new(move || {
        let camera = session.resources.presentation().camera().get();
        let _ = session.resources.workspace().focus.get();
        let _ = session.resources.presentation().volume_focus().get();
        let _ = session.resources.presentation().volume_center_locked().get();
        let _ = session.shell.layout_revision().get();
        let layers = session.resources.workspace().layers.get();
        let editing = editor.edit.get();
        let wanted = editor.target.get();
        let selection = editor.selection.get();
        let Some(node) = node.get() else {
            return;
        };
        // A 2D-pane gesture changes the field every frame; the 3D handles follow on release.
        if editor.gesture.with_value(Option::is_some) {
            return;
        }
        let layer = editable_layer(&layers, wanted.as_deref()).cloned();
        let (Some(layer), true) = (layer, editing) else {
            requests.retire();
            projected.set(None);
            return;
        };
        let Some(field) = layer.deformation.as_ref().map(|deformation| deformation.field.clone()) else {
            return;
        };
        let Ok(axes) = field.field_axes() else {
            return;
        };
        let Some(identity) = session.workspace_requests.identity() else {
            return;
        };
        let knots: Vec<KnotIndex> = field.knots().collect();
        if knots.len() + 4 > MAX_POINTS {
            projected.set(None);
            return;
        }
        let shown: Vec<[f64; 3]> = knots.iter().map(|knot| displayed_position3(&field, field.knot_position3(*knot))).collect();
        let mut points: Vec<[f64; 3]> = shown.iter().map(|p| world(&layer, physical(&layer, &axes, *p))).collect();
        // The selection's centre and one step along each world axis, for the view-plane drag.
        let selected: BTreeSet<KnotIndex> = selection
            .filter(|(owner, _)| *owner == layer.instance_id)
            .map(|(_, knots)| knots)
            .unwrap_or_default();
        let centre_of: Vec<[f64; 3]> =
            knots.iter().zip(&points).filter(|(knot, _)| selected.contains(*knot)).map(|(_, p)| *p).collect();
        let centre = if centre_of.is_empty() { None } else {
            Some(std::array::from_fn::<f64, 3, _>(|c| centre_of.iter().map(|p| p[c]).sum::<f64>() / centre_of.len() as f64))
        };
        let step = field.spacing_um.iter().take(field.dims()).fold(f64::INFINITY, |a, b| a.min(*b)) * 0.25;
        if let Some(centre) = centre {
            points.push(centre);
            for axis in 0..3 {
                let mut q = centre;
                q[axis] += step;
                points.push(q);
            }
        }
        let rect = node.get_bounding_client_rect();
        let (width, height) = (rect.width().round().max(1.0) as u32, rect.height().round().max(1.0) as u32);
        let shape = session.resources.workspace().voxel_shape.get_untracked().unwrap_or([1; 3]);
        let query = newvolim_protocol::AnnotationSceneQuery {
            width,
            height,
            orbit_x: 0,
            orbit_y: 0,
            zoom: camera.zoom,
            orientation: Some(newvolim_protocol::QueryValueV1(camera.orientation)),
            focus_xyz: Some(newvolim_protocol::QueryValueV1(crate::plane_mapping::normalized_focus_xyz(
                session.render_lifecycle.effective_focus(),
                shape,
            ))),
            recipe: Some(newvolim_protocol::QueryValueV1(newvolim_protocol::TileDisplayRecipe::from_layers(
                &layers,
                &std::collections::HashMap::new(),
            ))),
            annotation_visibility: None,
        };
        generation.update_value(|g| *g += 1);
        let Ok(ticket) = requests.issue(generation.get_value()) else {
            return;
        };
        let instance = layer.instance_id.clone();
        spawn_local(async move {
            let target = crate::transport::core::route_target::<newvolim_api_contracts::endpoints::AnnotationHandlesProject>(
                &identity.origin,
                &newvolim_api_contracts::endpoints::DatasetPath { dataset: identity.route_name.clone() },
                &query,
            );
            let result = match target {
                Ok(target) => crate::app::services::http_client::post_route_abortable(&target, &points, ticket.signal())
                    .await
                    .map_err(|error| error.to_string()),
                Err(error) => Err(error),
            };
            if !requests.accepts(&ticket) || !session.workspace_requests.accepts(&identity) {
                return;
            }
            let Ok(screen) = result else {
                return;
            };
            if screen.len() != points.len() {
                return;
            }
            let knots: Vec<(KnotIndex, [f64; 2])> = knots
                .iter()
                .zip(&screen)
                .filter_map(|(knot, p)| p.map(|p| (*knot, [p[0], p[1]])))
                .collect();
            let jacobian = centre.and_then(|_| {
                let base = screen[screen.len() - 4]?;
                let mut out = [[0.0; 3]; 2];
                for axis in 0..3 {
                    let q = screen[screen.len() - 3 + axis]?;
                    out[0][axis] = (q[0] - base[0]) / step;
                    out[1][axis] = (q[1] - base[1]) / step;
                }
                Some(out)
            });
            projected.set(Some(Projected { instance, knots, jacobian }));
        });
    });
    on_cleanup(move || requests.retire());

    let begin = move |ev: web_sys::PointerEvent| {
        if ev.button() != 0 || session.readonly() {
            return;
        }
        // Picking in code: the nearest projected knot within a few pixels of the pointer (the
        // handles are drawn on the GPU and receive no DOM events).
        let Some(element) = node.get_untracked() else {
            return;
        };
        let rect = element.get_bounding_client_rect();
        let at = [ev.client_x() as f64 - rect.left(), ev.client_y() as f64 - rect.top()];
        let knot = projected.with_untracked(|projected| {
            projected.as_ref().and_then(|projected| {
                projected
                    .knots
                    .iter()
                    .map(|(knot, p)| ((p[0] - at[0]).hypot(p[1] - at[1]), *knot))
                    .filter(|(distance, _)| *distance <= PICK_RADIUS_PX)
                    .min_by(|a, b| a.0.total_cmp(&b.0))
                    .map(|(_, knot)| knot)
            })
        });
        let Some(knot) = knot else {
            return;
        };
        ev.prevent_default();
        ev.stop_propagation();
        let layers = session.resources.workspace().layers.get_untracked();
        let wanted = editor.target.get_untracked();
        let Some(layer) = editable_layer(&layers, wanted.as_deref()).cloned() else {
            return;
        };
        let Some(field) = layer.deformation.as_ref().map(|deformation| deformation.field.clone()) else {
            return;
        };
        let instance = layer.instance_id.clone();
        let mut selected = selected_untracked(editor, &instance);
        if ev.shift_key() || ev.ctrl_key() || ev.meta_key() {
            if (ev.ctrl_key() || ev.meta_key()) && selected.contains(&knot) {
                selected.remove(&knot);
            } else {
                selected.insert(knot);
            }
            store_selection(editor, &instance, selected);
            return;
        }
        if !selected.contains(&knot) {
            selected = std::iter::once(knot).collect();
            store_selection(editor, &instance, selected.clone());
        }
        let selection: Vec<KnotIndex> = selected.iter().copied().collect();
        let knots = proportional_weights(&field, &selection, editor.falloff.get_untracked());
        let displayed: Vec<[f64; 3]> =
            knots.iter().map(|(knot, _)| displayed_position3(&field, field.knot_position3(*knot))).collect();
        let pivot = {
            let chosen: Vec<&[f64; 3]> =
                knots.iter().zip(&displayed).filter(|((k, _), _)| selected.contains(k)).map(|(_, p)| p).collect();
            std::array::from_fn(|c| chosen.iter().map(|p| p[c]).sum::<f64>() / chosen.len().max(1) as f64)
        };
        let start_pose = layer.canonical_placement();
        editor.limited.set(None);
        drag.set_value(Some(Drag {
            pointer_id: ev.pointer_id(),
            layer_id: layer.layer_id,
            start_client: [ev.client_x() as f64, ev.client_y() as f64],
            // Filled from the projection of the (new) selection's centre on the first move.
            jacobian: [[0.0; 3]; 2],
            rigid: route(&layer, &field, &selected) == Routing::Rigid,
            start: field,
            start_pose,
            knots,
            displayed,
            pivot,
            last_pose: start_pose,
            moved: false,
        }));
    };
    let moved = move |ev: web_sys::PointerEvent| {
        let Some(mut d) = drag.get_value() else {
            return;
        };
        if d.pointer_id != ev.pointer_id() {
            return;
        }
        ev.prevent_default();
        ev.stop_propagation();
        if !d.moved {
            // The projection of the selection's centre, from the latest projection request.
            let Some(jacobian) = projected.get_untracked().and_then(|p| p.jacobian) else {
                return;
            };
            d.jacobian = jacobian;
        }
        let s = [ev.client_x() as f64 - d.start_client[0], ev.client_y() as f64 - d.start_client[1]];
        let Some(world_delta) = unproject(d.jacobian, s) else {
            return;
        };
        let layers = session.resources.workspace().layers.get_untracked();
        let Some(layer) = layers.iter().find(|layer| layer.layer_id == d.layer_id) else {
            return;
        };
        if d.rigid {
            let pose = RigidPlacement::new([0.0, 0.0, 0.0, 1.0], world_delta).and_then(|delta| d.start_pose.then(delta));
            if let Ok(pose) = pose {
                d.last_pose = pose;
                d.moved = true;
                session.set_image_placement(d.layer_id, pose, false);
            }
        } else {
            let Ok(axes) = d.start.field_axes() else {
                return;
            };
            let local = layer.transform.placement.inverse_rotate(world_delta);
            let mut translate = [0.0; 3];
            for (slot, axis) in axes.iter().enumerate() {
                translate[slot] = local[*axis];
            }
            let motion = KnotMotion3 { translate, angle: 0.0, plane: (0, 1), pivot: d.pivot };
            let (field, fraction) = move_knots_fold_safe3(&d.start, &d.knots, &d.displayed, motion);
            let limited = (fraction < 1.0 - 1e-9).then_some(fraction);
            if editor.limited.get_untracked() != limited {
                editor.limited.set(limited);
            }
            d.moved = true;
            apply_local(session, editor, d.layer_id, field);
        }
        drag.set_value(Some(d));
    };
    let up = move |ev: web_sys::PointerEvent| {
        let Some(d) = drag.get_value() else {
            return;
        };
        if d.pointer_id != ev.pointer_id() {
            return;
        }
        ev.stop_propagation();
        drag.set_value(None);
        if !d.moved {
            return;
        }
        if d.rigid {
            push_snapshot(session, editor, d.layer_id, Snapshot { field: d.start.clone(), placement: d.start_pose });
            commit_with_placement(session, editor, d.layer_id, d.start, d.last_pose, "move layer");
            return;
        }
        let current = session
            .resources
            .workspace()
            .layers
            .get_untracked()
            .iter()
            .find(|layer| layer.layer_id == d.layer_id)
            .and_then(|layer| layer.deformation.as_ref())
            .map(|deformation| deformation.field.clone());
        if let Some(field) = current {
            push_undo(session, editor, d.layer_id, d.start);
            commit(session, editor, d.layer_id, Some(field), "move knots (3D)");
        }
    };
    let cancel = move |ev: web_sys::PointerEvent| {
        ev.stop_propagation();
        if let Some(d) = drag.get_value() {
            drag.set_value(None);
            if d.moved {
                if d.rigid {
                    session.set_image_placement(d.layer_id, d.start_pose, false);
                } else {
                    apply_local(session, editor, d.layer_id, d.start);
                }
            }
        }
    };
    // Pointer input: a capture-phase listener on the 3D pane takes presses on a knot (before the
    // pane orbits); drags follow window events.
    {
        let installed = StoredValue::new_local(None::<(web_sys::Element, wasm_bindgen::closure::Closure<dyn FnMut(web_sys::PointerEvent)>)>);
        Effect::new(move |_| {
            let Some(element) = node.get() else {
                return;
            };
            let Some(pane) = element.parent_element() else {
                return;
            };
            if installed.with_value(Option::is_some) {
                return;
            }
            let closure = wasm_bindgen::closure::Closure::<dyn FnMut(web_sys::PointerEvent)>::new(move |ev: web_sys::PointerEvent| {
                if editor.edit.get_untracked() {
                    begin(ev);
                }
            });
            let _ = pane.add_event_listener_with_callback_and_bool("pointerdown", wasm_bindgen::JsCast::unchecked_ref(closure.as_ref()), true);
            installed.set_value(Some((pane, closure)));
        });
        on_cleanup(move || {
            installed.update_value(|installed| {
                if let Some((pane, closure)) = installed.take() {
                    let _ = pane.remove_event_listener_with_callback_and_bool(
                        "pointerdown",
                        wasm_bindgen::JsCast::unchecked_ref(closure.as_ref()),
                        true,
                    );
                }
            });
        });
        let handles = [
            window_event_listener(leptos::ev::pointermove, moved),
            window_event_listener(leptos::ev::pointerup, up),
            window_event_listener(leptos::ev::pointercancel, cancel),
        ];
        on_cleanup(move || {
            for handle in handles {
                handle.remove();
            }
        });
    }
    // Drawing: one instanced GPU point layer, redrawn when the projection, selection or handle
    // size changes.
    let canvas = NodeRef::<leptos::html::Canvas>::new();
    let layer = StoredValue::new_local(None::<crate::app::view::plane_gl_overlay::ScreenOverlayLayer>);
    let drawn = RwSignal::new(0usize);
    Effect::new(move |_| {
        use crate::app::view::plane_overlay_scene::{
            OverlayPointPrimitive, OverlayPointShape, PlaneOverlayScene, HANDLE_SELECTED,
        };
        let projected = projected.get();
        let size = editor.knot_size.get().clamp(0.25, 4.0) as f32;
        let Some(canvas) = canvas.get() else {
            return;
        };
        let scale = web_sys::window().map_or(1.0, |window| window.device_pixel_ratio());
        let rect = canvas.get_bounding_client_rect();
        let backing = [(rect.width() * scale).round().max(1.0) as u32, (rect.height() * scale).round().max(1.0) as u32];
        if canvas.width() != backing[0] || canvas.height() != backing[1] {
            canvas.set_width(backing[0]);
            canvas.set_height(backing[1]);
        }
        let mut scene = PlaneOverlayScene {
            plane: newvolim_protocol::OrthogonalPlane::Xy,
            cut: 0,
            layer_names: Vec::new(),
            points: Vec::new(),
            segments: Vec::new(),
        };
        let hooks = web_sys::window().filter(|window| {
            js_sys::Reflect::get(window, &"__roztTestHooks".into()).ok().is_some_and(|value| value.is_truthy())
        });
        let mut hook_rows = Vec::new();
        if let Some(projected) = projected {
            let selected = selected_for(editor, &projected.instance);
            for (knot, p) in &projected.knots {
                let is_selected = selected.contains(knot);
                if hooks.is_some() {
                    hook_rows.push(serde_json::json!([knot[0], knot[1], knot[2], p[0], p[1], is_selected]));
                }
                scene.points.push(OverlayPointPrimitive {
                    position: [p[0] as f32, p[1] as f32],
                    radius_pixels: if is_selected { 4.5 } else { 2.5 } * size,
                    rgba: if is_selected { [255, 213, 74, 255] } else { [215, 215, 215, 150] },
                    shape: OverlayPointShape::Circle,
                    layer: None,
                    flags: if is_selected { HANDLE_SELECTED } else { 0 },
                });
            }
        }
        drawn.set(scene.points.len());
        if let Some(window) = hooks {
            if let Ok(value) = js_sys::JSON::parse(&serde_json::Value::Array(hook_rows).to_string()) {
                let _ = js_sys::Reflect::set(&window, &"__roztVolumeKnots".into(), &value);
            }
        }
        layer.update_value(|layer| {
            if layer.is_none() {
                match crate::app::view::plane_gl_overlay::ScreenOverlayLayer::new(&canvas) {
                    Ok(created) => *layer = Some(created),
                    Err(message) => web_sys::console::warn_1(&message.into()),
                }
            }
            if let Some(layer) = layer.as_mut() {
                if let Err(message) = layer.draw(&scene, backing, scale as f32) {
                    web_sys::console::warn_1(&message.into());
                }
            }
        });
    });
    view! {
        <div node_ref=node class="deformation-volume-knots" data-knot-count=move || drawn.get().to_string()
            style="position:absolute;inset:0;pointer-events:none;z-index:5">
            <canvas node_ref=canvas style="position:absolute;inset:0;width:100%;height:100%;pointer-events:none"></canvas>
        </div>
    }
    .into_any()
}
