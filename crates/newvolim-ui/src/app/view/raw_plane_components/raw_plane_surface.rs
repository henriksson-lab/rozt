//! Shared progressive raw-plane presentation used by every image workspace.
use super::{
    build_raw_plane_tiles, present_raw_plane_tiles, progressive_raw_plane_tiles,
    raw_plane_display_key, reproject_raw_plane_tiles, PlaneDisplayKey, RawPlaneState, RawPlaneTile,
};
use crate::api::OrthogonalPlane as Plane;
use crate::api::SourceChunkValues;
use crate::app::services::http_client::retire_source_stream;
use crate::app::services::render_store::PaneRenderSession;
use crate::app::view::browser_geometry::physical_size;
use crate::dataset_workspace::DatasetTabId;
use crate::plane_loading::RawChunkKey;
use crate::resource_cache::PinGuard;
use leptos::prelude::*;
use leptos::task::spawn_local;
use std::sync::Arc;

const PLANE_FETCH_SETTLE_MS: u32 = 12;
const RAW_FIRST_BATCH_CHUNKS: usize = 4;
const RAW_BULK_BATCH_CHUNKS: usize = 64;

#[derive(Clone, PartialEq, Eq)]
struct RawPlaneIdentity {
    tab_id: DatasetTabId,
    origin: String,
    dataset: String,
    publication: newvolim_protocol::PinnedDatasetVersion,
    source_revision: String,
    plane: Plane,
    timepoint: u32,
    cut: u32,
    display_key: PlaneDisplayKey,
}

#[derive(Clone)]
struct PresentedRawPlane {
    identity: RawPlaneIdentity,
    tiles: Vec<RawPlaneTile>,
}

#[component]
pub(in crate::app) fn RawPlaneSurface(
    plane: Plane,
    source: Signal<Option<(RawPlaneState, u32)>, LocalStorage>,
) -> impl IntoView {
    let canvas = NodeRef::<leptos::html::Canvas>::new();
    let pane_session = PaneRenderSession::<RawPlaneIdentity>::new();
    let pinned =
        StoredValue::new_local(Vec::<PinGuard<RawChunkKey, Arc<SourceChunkValues>>>::new());
    let last_presented = StoredValue::new_local(None::<PresentedRawPlane>);
    let active_stream = StoredValue::new_local(
        None::<(
            String,
            String,
            newvolim_protocol::RenderClientId,
            newvolim_protocol::RenderStreamId,
        )>,
    );
    let error = RwSignal::new(None::<String>);
    on_cleanup(move || {
        if let Some((origin, dataset, render_client, stream)) = active_stream.get_value() {
            spawn_local(async move {
                let _ = retire_source_stream(&origin, &dataset, render_client, stream, None).await;
            });
        }
        pane_session.cancel();
        pinned.update_value(Vec::clear);
    });
    Effect::new(move |_| {
        let Some((state, wanted_cut)) = source.get() else {
            if let Some((origin, dataset, render_client, stream)) = active_stream.get_value() {
                active_stream.set_value(None);
                spawn_local(async move {
                    let _ =
                        retire_source_stream(&origin, &dataset, render_client, stream, None).await;
                });
            }
            return;
        };
        let stream = (
            state.origin.clone(),
            state.dataset.clone(),
            state.render_client,
            state.render_stream,
        );
        if active_stream.get_value().as_ref() != Some(&stream) {
            if let Some((origin, dataset, render_client, old)) = active_stream.get_value() {
                spawn_local(async move {
                    let _ = retire_source_stream(&origin, &dataset, render_client, old, None).await;
                });
            }
            active_stream.set_value(Some(stream));
        }
        let Some(canvas_element) = canvas.get() else {
            return;
        };
        let identity = RawPlaneIdentity {
            tab_id: state.tab_id.clone(),
            origin: state.origin.clone(),
            dataset: state.dataset.clone(),
            publication: state.publication,
            source_revision: state.source_revision.clone(),
            plane,
            timepoint: state.timepoint,
            cut: wanted_cut,
            display_key: raw_plane_display_key(&state),
        };
        let (fallback_width, fallback_height) = physical_size(&canvas_element.clone().into());
        let mut progressive_fallback = None;
        if let Some(mut fallback) = last_presented
            .get_value()
            .filter(|presented| presented.identity == identity)
        {
            reproject_raw_plane_tiles(
                &state,
                plane,
                wanted_cut,
                [fallback_width, fallback_height],
                &mut fallback.tiles,
            );
            let _ = present_raw_plane_tiles(
                &canvas_element,
                fallback_width,
                fallback_height,
                &fallback.tiles,
                false,
            );
            progressive_fallback = Some(fallback.tiles);
        }
        let token = pane_session.request(identity.clone(), "webgl-plane");
        let cancellation = pane_session.begin();
        spawn_local(async move {
            let canvas_element: web_sys::HtmlCanvasElement = canvas_element.clone();
            let draw_cache = state.cache.clone();
            if let Ok((width, height, tiles, desired, complete)) = build_raw_plane_tiles(
                state.clone(),
                plane,
                wanted_cut,
                &canvas_element,
                false,
                None,
                &cancellation,
            )
            .await
            {
                if pane_session.accepts(token, &identity) && complete {
                    match present_raw_plane_tiles(&canvas_element, width, height, &tiles, true) {
                        Ok(_) => {
                            last_presented.set_value(Some(PresentedRawPlane {
                                identity: identity.clone(),
                                tiles,
                            }));
                            let next_pins = desired
                                .iter()
                                .map(|request| draw_cache.pin(request))
                                .collect();
                            let _ = pinned.try_update_value(|current| *current = next_pins);
                            error.set(None);
                            pane_session.presenting(token, &identity);
                        }
                        Err(message) => {
                            pane_session.fail(token, &identity, message.clone());
                            error.set(Some(message.to_string()));
                        }
                    }
                    return;
                }
            }
            if !pane_session.accepts(token, &identity) {
                return;
            }
            gloo_timers::future::TimeoutFuture::new(PLANE_FETCH_SETTLE_MS).await;
            if !pane_session.accepts(token, &identity) {
                return;
            }
            let mut batch_chunks = RAW_FIRST_BATCH_CHUNKS;
            loop {
                let result = build_raw_plane_tiles(
                    state.clone(),
                    plane,
                    wanted_cut,
                    &canvas_element,
                    true,
                    Some(batch_chunks),
                    &cancellation,
                )
                .await;
                if !pane_session.accepts(token, &identity) {
                    return;
                }
                let (width, height, tiles, desired, complete) = match result {
                    Ok(value) => value,
                    Err(message) => {
                        pane_session.fail(token, &identity, message.clone());
                        error.set(Some(message.to_string()));
                        return;
                    }
                };
                let draw_tiles =
                    progressive_raw_plane_tiles(progressive_fallback.as_deref(), &tiles, complete);
                if let Err(message) =
                    present_raw_plane_tiles(&canvas_element, width, height, &draw_tiles, true)
                {
                    pane_session.fail(token, &identity, message.clone());
                    error.set(Some(message.to_string()));
                    return;
                }
                error.set(None);
                if complete {
                    last_presented.set_value(Some(PresentedRawPlane {
                        identity: identity.clone(),
                        tiles,
                    }));
                    let next_pins = desired
                        .iter()
                        .map(|request| draw_cache.pin(request))
                        .collect();
                    let _ = pinned.try_update_value(|current| *current = next_pins);
                    pane_session.presenting(token, &identity);
                    return;
                }
                pane_session.refining(token, &identity);
                batch_chunks = RAW_BULK_BATCH_CHUNKS;
                gloo_timers::future::TimeoutFuture::new(0).await;
            }
        });
    });
    view! {
        <canvas class="raw-plane-canvas" node_ref=canvas></canvas>
        {move || error.get().map(|message| view! {
            <div class="pane-empty raw-plane-error">{message}</div>
        })}
    }
}
