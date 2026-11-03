//! Per-pane raw-plane request lifecycle and progressive scheduling.

use crate::app::services::http_client::retire_source_stream;
use crate::app::services::raw_plane_pipeline::{
    build_raw_plane_tiles, progressive_raw_plane_tiles, raw_plane_display_key,
    reproject_raw_plane_tiles, PlaneDisplayKey, RawPlaneState, RawPlaneTile, RawTextureKey,
    RawTextureValues,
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

/// Camera gestures update presentation immediately, but transport starts only after a short quiet
/// period. Pointer motion otherwise replaces three pane epochs at display refresh rate and turns
/// useful shared-cache work into cancellation churn.
const PLANE_FETCH_SETTLE_MS: u32 = 75;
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

impl RawPlaneIdentity {
    /// Only an identical semantic plane may remain under a progressive redraw. Camera focus and
    /// zoom are intentionally absent: their existing world-space tiles can be reprojected. Label
    /// and LUT presentation are also absent from content compatibility; labels are rebuilt and
    /// source tiles are restyled from the current recipe before reuse.
    fn accepts_fallback(&self, previous: &Self) -> bool {
        self.tab_id == previous.tab_id
            && self.origin == previous.origin
            && self.dataset == previous.dataset
            && self.publication == previous.publication
            && self.source_revision == previous.source_revision
            && self.plane == previous.plane
            && self.timepoint == previous.timepoint
            && self.cut == previous.cut
            && self
                .display_key
                .same_intensity_content(&previous.display_key)
    }
}

#[derive(Clone)]
struct PresentedRawPlane {
    identity: RawPlaneIdentity,
    tiles: Vec<RawPlaneTile>,
}

/// Presentation status is deliberately separate from the framebuffer. Loading and failures are
/// badges over the last semantically compatible image; they never replace or clear that image.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::app) enum RawPlaneLoadStatus {
    Loading,
    Updating,
    LoadingRetrying,
    UpdatingRetrying,
    Failed(String),
}

impl RawPlaneLoadStatus {
    pub(in crate::app) fn message(&self) -> &str {
        match self {
            Self::Loading => "Loading…",
            Self::Updating => "Updating…",
            Self::LoadingRetrying => "Loading — retrying…",
            Self::UpdatingRetrying => "Updating — retrying…",
            Self::Failed(message) => message,
        }
    }

    pub(in crate::app) const fn failed(&self) -> bool {
        matches!(self, Self::Failed(_))
    }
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
    status: RwSignal<Option<RawPlaneLoadStatus>>,
}

impl RawPlaneController {
    pub(in crate::app) fn new() -> Self {
        Self {
            pane_session: PaneRenderSession::new(),
            pinned: StoredValue::new_local(Vec::new()),
            last_presented: StoredValue::new_local(None),
            active_stream: StoredValue::new_local(None),
            status: RwSignal::new(None),
        }
    }

    pub(in crate::app) fn status(self) -> ReadSignal<Option<RawPlaneLoadStatus>> {
        self.status.read_only()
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
        let previous = self.last_presented.get_value();
        let mut progressive_fallback = None;
        if let Some(mut fallback) = previous
            .clone()
            .filter(|presented| identity.accepts_fallback(&presented.identity))
        {
            fallback
                .tiles
                .retain(|tile| matches!(tile.values, RawTextureValues::Source(_)));
            crate::app::services::raw_plane_pipeline::restyle_raw_plane_intensity_tiles(
                &state,
                &mut fallback.tiles,
            );
            reproject_raw_plane_tiles(&state, plane, cut, pane_size, &mut fallback.tiles);
            if let Err(message) =
                presentation.present(pane_size[0], pane_size[1], &fallback.tiles, false)
            {
                self.status.set(Some(RawPlaneLoadStatus::Failed(message)));
                return;
            }
            if !fallback.tiles.is_empty() {
                progressive_fallback = Some(fallback.tiles);
            }
            self.status.set(Some(RawPlaneLoadStatus::Updating));
        } else {
            // A different cut, timepoint, dataset publication, plane or display recipe is not a
            // legal fallback. Clear it explicitly so a fast annotation overlay cannot appear over
            // stale pixels while the new semantic plane is loading.
            if previous.is_some() {
                if let Err(message) = presentation.present(pane_size[0], pane_size[1], &[], false) {
                    self.status.set(Some(RawPlaneLoadStatus::Failed(message)));
                    return;
                }
            }
            self.status.set(Some(RawPlaneLoadStatus::Loading));
        }
        let has_fallback = progressive_fallback.is_some();
        let token = self.pane_session.request(identity.clone(), "webgl-plane");
        let cancellation = self.pane_session.begin();
        spawn_local(async move {
            let draw_cache = state.cache.clone();
            let resident = |key: &str| presentation.texture_resident(key);
            let retrying = || {
                if self.pane_session.accepts(token, &identity) {
                    self.status.set(Some(if has_fallback {
                        RawPlaneLoadStatus::UpdatingRetrying
                    } else {
                        RawPlaneLoadStatus::LoadingRetrying
                    }));
                }
            };
            match build_raw_plane_tiles(
                state.clone(),
                plane,
                cut,
                pane_size,
                &resident,
                false,
                None,
                &cancellation,
                &retrying,
            )
            .await
            {
                Ok((width, height, tiles, desired, complete))
                    if self.pane_session.accepts(token, &identity) && complete =>
                {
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
                Ok((_, _, _, _, true)) => return,
                Ok((width, height, tiles, _, false)) => {
                    let draw_tiles =
                        progressive_raw_plane_tiles(progressive_fallback.as_deref(), &tiles, false);
                    if !draw_tiles.is_empty() {
                        if let Err(message) = presentation.present(width, height, &draw_tiles, true)
                        {
                            self.fail(token, &identity, message);
                            return;
                        }
                        self.accept_progress(
                            token,
                            identity.clone(),
                            draw_tiles.clone(),
                            &draw_cache,
                        );
                        progressive_fallback = Some(draw_tiles);
                    }
                }
                Err(message) => {
                    if self.pane_session.accepts(token, &identity) {
                        self.fail(token, &identity, message);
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
                    &retrying,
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
                if complete || !draw_tiles.is_empty() {
                    self.status.set(None);
                }
                if complete {
                    self.accept_complete(token, identity, tiles, desired, &draw_cache);
                    return;
                }
                self.accept_progress(token, identity.clone(), draw_tiles.clone(), &draw_cache);
                progressive_fallback = Some(draw_tiles);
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
        self.status.set(None);
        self.pane_session.presenting(token, &identity);
    }

    fn accept_progress(
        self,
        token: crate::lifecycle::RequestToken,
        identity: RawPlaneIdentity,
        tiles: Vec<RawPlaneTile>,
        cache: &crate::plane_loading::RawChunkCache,
    ) {
        if !self.pane_session.accepts(token, &identity) {
            return;
        }
        let next_pins = tiles
            .iter()
            .filter_map(|tile| match &tile.key {
                RawTextureKey::Source { chunk, .. } => Some(cache.pin_key(chunk)),
                RawTextureKey::Label { .. } => None,
            })
            .collect();
        self.last_presented.set_value(Some(PresentedRawPlane {
            identity: identity.clone(),
            tiles,
        }));
        let _ = self.pinned.try_update_value(|current| *current = next_pins);
        self.status.set(None);
        self.pane_session.refining(token, &identity);
    }

    fn fail(
        self,
        token: crate::lifecycle::RequestToken,
        identity: &RawPlaneIdentity,
        message: String,
    ) {
        self.pane_session.fail(token, identity, message.clone());
        self.status.set(Some(RawPlaneLoadStatus::Failed(message)));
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
        self.status.set(None);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dataset_workspace::DatasetAuthority;
    use std::num::NonZeroU64;

    fn identity() -> RawPlaneIdentity {
        let publication = newvolim_protocol::PinnedDatasetVersion::new(
            NonZeroU64::new(3).expect("nonzero publication"),
        );
        RawPlaneIdentity {
            tab_id: DatasetTabId {
                authority: DatasetAuthority {
                    origin: "https://server.test".into(),
                    source_id: "teresa".into(),
                    dataset_id: newvolim_protocol::CanonicalDatasetId::new(
                        "2079_merged_registered".into(),
                    )
                    .unwrap(),
                    publication,
                    source_revision: "source-r3".into(),
                },
                tab_generation: NonZeroU64::new(1).unwrap(),
            },
            origin: "https://server.test".into(),
            dataset: "2079_merged_registered".into(),
            publication,
            source_revision: "source-r3".into(),
            plane: Plane::Xy,
            timepoint: 0,
            cut: 12,
            display_key: PlaneDisplayKey {
                channels: Vec::new(),
                labels: Vec::new(),
                label_content_revision: 4,
                label_presentation_revision: 5,
            },
        }
    }

    #[test]
    fn fallback_reprojects_only_the_same_semantic_plane() {
        let current = identity();
        // Focus and zoom do not occur in this identity, so camera-only changes retain tiles.
        assert!(current.accepts_fallback(&current.clone()));

        let mut different = current.clone();
        different.cut += 1;
        assert!(!current.accepts_fallback(&different));
        different = current.clone();
        different.timepoint += 1;
        assert!(!current.accepts_fallback(&different));
        different = current.clone();
        different.dataset = "other".into();
        assert!(!current.accepts_fallback(&different));
        different = current.clone();
        different.publication = newvolim_protocol::PinnedDatasetVersion::new(
            NonZeroU64::new(4).expect("nonzero publication"),
        );
        assert!(!current.accepts_fallback(&different));
        different = current.clone();
        different.plane = Plane::Xz;
        assert!(!current.accepts_fallback(&different));
        different = current.clone();
        different.display_key.label_presentation_revision += 1;
        assert!(
            current.accepts_fallback(&different),
            "label presentation changes must retain immutable intensity pixels"
        );
    }
}
