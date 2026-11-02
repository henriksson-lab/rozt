//! Per-pane raw-plane request lifecycle and progressive scheduling.

use crate::app::services::http_client::retire_source_stream;
use crate::app::services::raw_plane_pipeline::{
    build_raw_plane_tiles, progressive_raw_plane_tiles, raw_plane_display_key,
    reproject_raw_plane_tiles, PlaneDisplayKey, RawPlaneState, RawPlaneTile,
};
use crate::app::services::render_store::PaneRenderSession;
use crate::dataset_workspace::DatasetTabId;
use crate::plane_loading::RawChunkKey;
use crate::resource_cache::PinGuard;
use leptos::prelude::*;
use leptos::task::spawn_local;
use newvolim_protocol::{OrthogonalPlane as Plane, SourceChunkValues};
use std::rc::Rc;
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

#[derive(Clone)]
pub(in crate::app) struct RawPlanePresentationPort {
    present: Rc<dyn Fn(u32, u32, &[RawPlaneTile], bool) -> Result<(), String>>,
    texture_resident: Rc<dyn Fn(&str) -> bool>,
}

impl RawPlanePresentationPort {
    pub(in crate::app) fn new(
        present: impl Fn(u32, u32, &[RawPlaneTile], bool) -> Result<(), String> + 'static,
        texture_resident: impl Fn(&str) -> bool + 'static,
    ) -> Self {
        Self {
            present: Rc::new(present),
            texture_resident: Rc::new(texture_resident),
        }
    }

    fn present(
        &self,
        width: u32,
        height: u32,
        tiles: &[RawPlaneTile],
        upload: bool,
    ) -> Result<(), String> {
        (self.present)(width, height, tiles, upload)
    }

    fn texture_resident(&self, key: &str) -> bool {
        (self.texture_resident)(key)
    }
}

pub(in crate::app) enum RawPlaneCommand {
    Render {
        state: RawPlaneState,
        plane: Plane,
        cut: u32,
        pane_size: [u32; 2],
        presentation: RawPlanePresentationPort,
    },
    Suspend,
    Retire,
}

#[derive(Clone, Copy)]
pub(in crate::app) struct RawPlaneController {
    pane_session: PaneRenderSession<RawPlaneIdentity>,
    pinned: StoredValue<Vec<PinGuard<RawChunkKey, Arc<SourceChunkValues>>>, LocalStorage>,
    last_presented: StoredValue<Option<PresentedRawPlane>, LocalStorage>,
    active_stream: StoredValue<
        Option<(
            String,
            String,
            newvolim_protocol::RenderClientId,
            newvolim_protocol::RenderStreamId,
        )>,
        LocalStorage,
    >,
    error: RwSignal<Option<String>>,
}

impl RawPlaneController {
    pub(in crate::app) fn new() -> Self {
        Self {
            pane_session: PaneRenderSession::new(),
            pinned: StoredValue::new_local(Vec::new()),
            last_presented: StoredValue::new_local(None),
            active_stream: StoredValue::new_local(None),
            error: RwSignal::new(None),
        }
    }

    pub(in crate::app) fn error(self) -> ReadSignal<Option<String>> {
        self.error.read_only()
    }

    pub(in crate::app) fn dispatch(self, command: RawPlaneCommand) {
        match command {
            RawPlaneCommand::Render {
                state,
                plane,
                cut,
                pane_size,
                presentation,
            } => self.render(state, plane, cut, pane_size, presentation),
            RawPlaneCommand::Suspend => self.suspend(),
            RawPlaneCommand::Retire => self.retire(),
        }
    }

    fn render(
        self,
        state: RawPlaneState,
        plane: Plane,
        cut: u32,
        pane_size: [u32; 2],
        presentation: RawPlanePresentationPort,
    ) {
        self.activate_stream(&state);
        let identity = RawPlaneIdentity {
            tab_id: state.tab_id.clone(),
            origin: state.origin.clone(),
            dataset: state.dataset.clone(),
            publication: state.publication,
            source_revision: state.source_revision.clone(),
            plane,
            timepoint: state.timepoint,
            cut,
            display_key: raw_plane_display_key(&state),
        };
        let mut progressive_fallback = None;
        if let Some(mut fallback) = self
            .last_presented
            .get_value()
            .filter(|presented| presented.identity == identity)
        {
            reproject_raw_plane_tiles(&state, plane, cut, pane_size, &mut fallback.tiles);
            let _ = presentation.present(pane_size[0], pane_size[1], &fallback.tiles, false);
            progressive_fallback = Some(fallback.tiles);
        }
        let token = self.pane_session.request(identity.clone(), "webgl-plane");
        let cancellation = self.pane_session.begin();
        spawn_local(async move {
            let draw_cache = state.cache.clone();
            let resident = |key: &str| presentation.texture_resident(key);
            if let Ok((width, height, tiles, desired, complete)) = build_raw_plane_tiles(
                state.clone(),
                plane,
                cut,
                pane_size,
                &resident,
                false,
                None,
                &cancellation,
            )
            .await
            {
                if self.pane_session.accepts(token, &identity) && complete {
                    match presentation.present(width, height, &tiles, true) {
                        Ok(_) => {
                            self.accept_complete(
                                token,
                                identity.clone(),
                                tiles,
                                desired,
                                &draw_cache,
                            );
                        }
                        Err(message) => self.fail(token, &identity, message),
                    }
                    return;
                }
            }
            if !self.pane_session.accepts(token, &identity) {
                return;
            }
            gloo_timers::future::TimeoutFuture::new(PLANE_FETCH_SETTLE_MS).await;
            if !self.pane_session.accepts(token, &identity) {
                return;
            }
            let mut batch_chunks = RAW_FIRST_BATCH_CHUNKS;
            loop {
                let result = build_raw_plane_tiles(
                    state.clone(),
                    plane,
                    cut,
                    pane_size,
                    &resident,
                    true,
                    Some(batch_chunks),
                    &cancellation,
                )
                .await;
                if !self.pane_session.accepts(token, &identity) {
                    return;
                }
                let (width, height, tiles, desired, complete) = match result {
                    Ok(value) => value,
                    Err(message) => {
                        self.fail(token, &identity, message);
                        return;
                    }
                };
                let draw_tiles =
                    progressive_raw_plane_tiles(progressive_fallback.as_deref(), &tiles, complete);
                if let Err(message) = presentation.present(width, height, &draw_tiles, true) {
                    self.fail(token, &identity, message);
                    return;
                }
                self.error.set(None);
                if complete {
                    self.accept_complete(token, identity, tiles, desired, &draw_cache);
                    return;
                }
                self.pane_session.refining(token, &identity);
                batch_chunks = RAW_BULK_BATCH_CHUNKS;
                gloo_timers::future::TimeoutFuture::new(0).await;
            }
        });
    }

    fn accept_complete(
        self,
        token: crate::lifecycle::RequestToken,
        identity: RawPlaneIdentity,
        tiles: Vec<RawPlaneTile>,
        desired: Vec<crate::plane_loading::RawChunkRequest>,
        cache: &crate::plane_loading::RawChunkCache,
    ) {
        self.last_presented.set_value(Some(PresentedRawPlane {
            identity: identity.clone(),
            tiles,
        }));
        let next_pins = desired.iter().map(|request| cache.pin(request)).collect();
        let _ = self.pinned.try_update_value(|current| *current = next_pins);
        self.error.set(None);
        self.pane_session.presenting(token, &identity);
    }

    fn fail(
        self,
        token: crate::lifecycle::RequestToken,
        identity: &RawPlaneIdentity,
        message: String,
    ) {
        self.pane_session.fail(token, identity, message.clone());
        self.error.set(Some(message));
    }

    fn activate_stream(self, state: &RawPlaneState) {
        let stream = (
            state.origin.clone(),
            state.dataset.clone(),
            state.render_client,
            state.render_stream,
        );
        if self.active_stream.get_value().as_ref() != Some(&stream) {
            self.retire_active_stream();
            self.active_stream.set_value(Some(stream));
        }
    }

    fn suspend(self) {
        self.retire_active_stream();
        self.pane_session.cancel();
    }

    fn retire(self) {
        self.suspend();
        self.pinned.update_value(Vec::clear);
        self.last_presented.set_value(None);
    }

    fn retire_active_stream(self) {
        if let Some((origin, dataset, render_client, stream)) = self.active_stream.get_value() {
            self.active_stream.set_value(None);
            spawn_local(async move {
                let _ = retire_source_stream(&origin, &dataset, render_client, stream, None).await;
            });
        }
    }
}
