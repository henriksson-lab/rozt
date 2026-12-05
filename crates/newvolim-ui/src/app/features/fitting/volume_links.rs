//! Links in the 3D view, drawn by the renderer: the shown links are handed to the view's server session as an
//! on-top overlay (`PUT .../display/top-overlay`, world segments). The server projects them with each frame's own
//! camera, the projection annotations use, and composites them after the volume at ray distance zero, so they
//! sit on top and line up exactly during rotate, zoom, pan and progressive refinement, on the server (Palace)
//! and the browser (WebGPU) renderers alike. A changed overlay installs a new volume scene that carries its
//! revision.
//!
//! Picking projects the shown links' endpoints with the same server projection at click time.

use super::FittingState;
use crate::app::application::session::Session;
use crate::app::services::http_client::{post_route, put_route};
use crate::fitting_model as model;
use leptos::{prelude::*, task::spawn_local};
use newvolim_protocol::{TopOverlay, TopOverlaySegment};

/// Links that are picked in 3D within this many CSS pixels.
const PICK_PX: f64 = 6.0;
/// Endpoints per projection request (the server's bound).
const PROJECTION_BATCH: usize = 4000;

/// The overlay for the shown links: the selected link first (equal ray distances go to the earliest).
fn overlay_segments(state: FittingState) -> Vec<TopOverlaySegment> {
    let drawn = state.drawn.get();
    let shown: Vec<bool> = state.attached().with(|a| a.iter().map(|a| a.view.style.show_3d).collect());
    let mut segments: Vec<(bool, TopOverlaySegment)> = drawn
        .iter()
        .filter(|d| shown.get(d.fitting).copied().unwrap_or(false))
        .map(|d| {
            (
                d.selected,
                TopOverlaySegment {
                    a: d.a,
                    b: d.b,
                    rgba: d.rgba,
                    width: d.width.clamp(1.0, 16.0),
                    end_radius: (d.width * 1.1).clamp(2.0, 12.0),
                },
            )
        })
        .collect();
    segments.sort_by_key(|(selected, _)| !selected);
    segments.into_iter().map(|(_, s)| s).collect()
}

/// Keep the view session's on-top overlay equal to the shown links. One request in flight; the newest
/// state is sent when it returns.
pub(in crate::app) fn install(session: Session, state: FittingState) {
    let wanted = Memo::new(move |_| overlay_segments(state));
    // Widths are CSS pixels of the 3D view; its width is part of the overlay (frames of another
    // size scale them), so a relayout sends it again.
    let reference_width = Memo::new(move |_| {
        let _ = session.shell.layout_revision().get();
        session.resources.render().nodes().volume_pane().get().map_or(0, |pane| pane.client_width().max(0) as u32)
    });
    let in_flight = StoredValue::new(false);
    let sent = StoredValue::new((Vec::<TopOverlaySegment>::new(), 0_u32));
    let send = StoredValue::new_local(None::<std::rc::Rc<dyn Fn()>>);
    let send_fn: std::rc::Rc<dyn Fn()> = std::rc::Rc::new(move || {
        if in_flight.get_value() {
            return;
        }
        let Some(identity) = session.workspace_requests.identity() else { return };
        let segments = wanted.get_untracked();
        let width = reference_width.get_untracked();
        if sent.with_value(|sent| sent.0 == segments && (segments.is_empty() || sent.1 == width)) {
            return;
        }
        in_flight.set_value(true);
        let revision = state.top_overlay_revision.get_untracked().wrapping_add(1).max(1);
        let overlay = TopOverlay { revision, segments: segments.clone(), reference_width: width };
        spawn_local(async move {
            let result = async {
                let target = crate::transport::core::route_target::<newvolim_api_contracts::endpoints::DisplayTopOverlay>(
                    &identity.origin,
                    &newvolim_api_contracts::endpoints::DatasetPath { dataset: identity.route_name.clone() },
                    &newvolim_protocol::NoParameters {},
                )?;
                put_route(&target, &overlay).await.map_err(|e| e.to_string())
            }
            .await;
            let _ = in_flight.try_set_value(false);
            if !session.workspace_requests.accepts(&identity) {
                return;
            }
            match result {
                Ok(_) => {
                    let _ = sent.try_set_value((segments, width));
                    let _ = state.top_overlay_revision.try_set(revision);
                    session
                        .resources
                        .render()
                        .apply(crate::app::services::render_store::RenderCommand::VolumeRefreshRequested);
                }
                Err(error) => web_sys::console::warn_1(&format!("3D link overlay: {error}").into()),
            }
            // Anything that changed meanwhile goes out now.
            if let Some(Some(send)) = send.try_get_value() {
                send();
            }
        });
    });
    send.set_value(Some(send_fn));
    Effect::new(move |_| {
        wanted.track();
        reference_width.track();
        let _ = session.identity.dataset().get();
        if let Some(send) = send.get_value() {
            send();
        }
    });
    // A different dataset starts with an empty session overlay.
    Effect::new(move |previous: Option<Option<String>>| {
        let dataset = session.identity.dataset().get();
        if previous.is_some_and(|previous| previous != dataset) {
            sent.set_value((Vec::new(), 0));
            state.top_overlay_revision.set(0);
        }
        dataset
    });
}

/// Select the shown 3D link nearest `pixel` of a frame of `extent` pixels, projecting the links with the
/// server's camera for the current view. Resolves to whether a link was selected.
pub(in crate::app) async fn pick(session: Session, state: FittingState, pixel: [u32; 2], extent: [u32; 2]) -> bool {
    let drawn = state.drawn.get_untracked();
    let shown: Vec<bool> = state.attached().with_untracked(|a| a.iter().map(|a| a.view.style.show_3d).collect());
    let candidates: Vec<usize> = (0..drawn.len()).filter(|&i| shown.get(drawn[i].fitting).copied().unwrap_or(false)).collect();
    if candidates.is_empty() {
        return false;
    }
    let Some(identity) = session.workspace_requests.identity() else { return false };
    let css_width = session
        .resources
        .render()
        .nodes()
        .volume_pane()
        .get_untracked()
        .map_or(f64::from(extent[0]), |pane| f64::from(pane.client_width().max(1)));
    let radius = PICK_PX * f64::from(extent[0]) / css_width;
    let camera = session.resources.presentation().camera().get_untracked();
    let shape = session.resources.workspace().voxel_shape.get_untracked().unwrap_or([1; 3]);
    let layers = session.resources.workspace().layers.get_untracked();
    let query = newvolim_protocol::AnnotationSceneQuery {
        width: extent[0],
        height: extent[1],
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
    let Ok(target) = crate::transport::core::route_target::<newvolim_api_contracts::endpoints::AnnotationHandlesProject>(
        &identity.origin,
        &newvolim_api_contracts::endpoints::DatasetPath { dataset: identity.route_name.clone() },
        &query,
    ) else {
        return false;
    };
    let mut hits = Vec::new();
    for batch in candidates.chunks(PROJECTION_BATCH / 2) {
        let points: Vec<[f64; 3]> = batch.iter().flat_map(|&i| [drawn[i].a, drawn[i].b]).collect();
        let Ok(screen) = post_route(&target, &points).await else { return false };
        if screen.len() != points.len() {
            return false;
        }
        for (k, &i) in batch.iter().enumerate() {
            if let (Some(a), Some(b)) = (screen[2 * k], screen[2 * k + 1]) {
                hits.push(model::SegmentHit { drawn: i, from: [a[0], a[1]], to: [b[0], b[1]] });
            }
        }
    }
    if !session.workspace_requests.accepts(&identity) {
        return false;
    }
    let at = [f64::from(pixel[0]) + 0.5, f64::from(pixel[1]) + 0.5];
    match model::pick(&hits, at, radius).and_then(|i| drawn.get(i)).and_then(|d| state.link_ref(d)) {
        Some(link) => {
            state.select(Some(link));
            true
        }
        None => false,
    }
}
