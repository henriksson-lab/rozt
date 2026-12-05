//! Drawing link sets: one instanced GPU segment/point layer per 2D pane (the pane renderer's `Links` overlay
//! channel, in pane voxel coordinates, so pan and zoom cost nothing) and one over the 3D view (a transparent WebGL
//! canvas in CSS pixels, projected with the server camera recovered from four projected points).
//! Picking is done in code from the segments of the last drawn scene (see the unified selection).

use crate::app::features::fitting::FittingState;
use crate::fitting_model as model;
use crate::app::application::session::Session;
use crate::app::view::plane_overlay_scene::{
    OverlayChannel, OverlayPointPrimitive, OverlayPointShape, OverlaySegmentPrimitive, PlaneOverlayScene, OVERLAY_DASHED,
};
use leptos::{prelude::*, task::spawn_local};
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

/// Links over the 3D view.
#[component]
pub(in crate::app) fn FittingVolumeLinks() -> impl IntoView {
    let session = expect_context::<Session>();
    let Some(state) = FittingState::get() else {
        return ().into_any();
    };
    let node = NodeRef::<leptos::html::Div>::new();
    let projector = RwSignal::new(None::<(model::Projector, [f64; 2])>);
    let requests = crate::app::core::request_authority::RequestAuthority::<u64>::new();
    let generation = StoredValue::new(0u64);
    let any_links = Memo::new(move |_| state.attached().with(|a| a.iter().any(|a| a.view.style.show_3d && a.doc.is_some())));
    // Recover the camera whenever it, the layout or the scene changes.
    Effect::new(move |_| {
        let camera = session.resources.presentation().camera().get();
        let _ = session.resources.workspace().focus.get();
        let _ = session.resources.presentation().volume_focus().get();
        let _ = session.resources.presentation().volume_center_locked().get();
        let _ = session.shell.layout_revision().get();
        let layers = session.resources.workspace().layers.get();
        if !any_links.get() {
            requests.retire();
            projector.set(None);
            return;
        }
        let Some(element) = node.get() else { return };
        let Some(identity) = session.workspace_requests.identity() else { return };
        let Some(reference) = layers.iter().find(|l| l.instance_id == "primary" || l.layer_id == 0).or_else(|| layers.first()) else {
            return;
        };
        let origin = crate::app::features::layer_pose::layer_centre(reference);
        let step = model::layer_box(reference)
            .map(|(_, size)| size.iter().fold(0.0_f64, |a, b| a.max(*b)) * 0.25)
            .filter(|s| *s > 0.0)
            .unwrap_or(1.0);
        let points = [origin, [origin[0] + step, origin[1], origin[2]], [origin[0], origin[1] + step, origin[2]], [origin[0], origin[1], origin[2] + step]];
        let rect = element.get_bounding_client_rect();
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
        let Ok(ticket) = requests.issue(generation.get_value()) else { return };
        spawn_local(async move {
            let target = crate::transport::core::route_target::<newvolim_api_contracts::endpoints::AnnotationHandlesProject>(
                &identity.origin,
                &newvolim_api_contracts::endpoints::DatasetPath { dataset: identity.route_name.clone() },
                &query,
            );
            let result = match target {
                Ok(target) => crate::app::services::http_client::post_route_abortable(&target, &points.to_vec(), ticket.signal())
                    .await
                    .map_err(|error| error.to_string()),
                Err(error) => Err(error),
            };
            if !requests.accepts(&ticket) || !session.workspace_requests.accepts(&identity) {
                return;
            }
            let Ok(screen) = result else { return };
            let screen: [Option<[f64; 3]>; 4] = std::array::from_fn(|i| screen.get(i).copied().flatten());
            let size = [f64::from(width), f64::from(height)];
            projector.set(model::Projector::fit(points, screen, size).map(|p| (p, size)));
        });
    });
    on_cleanup(move || requests.retire());
    let canvas = NodeRef::<leptos::html::Canvas>::new();
    let layer = StoredValue::new_local(None::<crate::app::view::plane_gl_overlay::ScreenOverlayLayer>);
    let drawn_count = RwSignal::new(0usize);
    Effect::new(move |_| {
        let drawn = state.drawn.get();
        let shown: Vec<bool> = state.attached().with(|a| a.iter().map(|a| a.view.style.show_3d).collect());
        let projector = projector.get();
        let Some(canvas) = canvas.get() else { return };
        let scale = web_sys::window().map_or(1.0, |window| window.device_pixel_ratio());
        let rect = canvas.get_bounding_client_rect();
        let backing = [(rect.width() * scale).round().max(1.0) as u32, (rect.height() * scale).round().max(1.0) as u32];
        if canvas.width() != backing[0] || canvas.height() != backing[1] {
            canvas.set_width(backing[0]);
            canvas.set_height(backing[1]);
        }
        let (scene, hits) = match projector {
            Some((projector, size)) => {
                let indices: Vec<usize> =
                    (0..drawn.len()).filter(|&i| shown.get(drawn[i].fitting).copied().unwrap_or(false)).collect();
                let subset: Vec<model::DrawnLink> = indices.iter().map(|&i| drawn[i]).collect();
                let mut scene = model::volume_scene(&subset, &projector);
                for hit in &mut scene.hits {
                    hit.drawn = indices[hit.drawn];
                }
                let hits = std::mem::take(&mut scene.hits);
                (overlay_scene(&scene, Plane::Xy, 0), Some((size, hits)))
            }
            None => (overlay_scene(&model::LinkScene::default(), Plane::Xy, 0), None),
        };
        drawn_count.set(scene.segments.len());
        state.store_volume_hits(hits);
        layer.update_value(|layer| {
            if layer.is_none() && !scene.is_empty() {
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
        <div node_ref=node class="fitting-volume-links" data-link-count=move || drawn_count.get().to_string()
            style="position:absolute;inset:0;pointer-events:none;z-index:4">
            <canvas node_ref=canvas style="position:absolute;inset:0;width:100%;height:100%;pointer-events:none"></canvas>
        </div>
    }
    .into_any()
}
