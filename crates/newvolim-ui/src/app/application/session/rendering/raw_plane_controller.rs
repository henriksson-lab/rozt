//! Per-pane raw-plane request lifecycle and progressive scheduling.
//! Part of the rendering feature boundary.

use crate::app::services::http_client::retire_source_stream;
use crate::app::services::raw_plane_pipeline::{
    build_raw_plane_tiles, progressive_raw_plane_tiles, raw_plane_display_key,
    raw_plane_camera_frame, reproject_raw_plane_tiles, PlaneDisplayKey, RawPlaneState, RawPlaneTile,
    RawTextureKey, RawTextureValues,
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
/// Give the browser one paint with the resident image before walking source plans and cache keys.
/// A superseding gesture cancels this work, so continuous motion remains a presentation-only
/// path instead of rebuilding every tile descriptor six times per linked 2x2 frame.
const PLANE_CACHE_RECONCILE_MS: u32 = 20;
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
    focus_in_plane: [u64; 2],
    zoom: u64,
    pane_size: [u32; 2],
    batch_generation: u64,
    render_client: newvolim_protocol::RenderClientId,
    display_key: PlaneDisplayKey,
}

impl RawPlaneIdentity {
    /// Only an identical semantic plane may remain under a progressive redraw. Camera focus and
    /// zoom are intentionally absent: their existing world-space tiles can be reprojected. Label
    /// and LUT presentation are also absent from content compatibility; labels are rebuilt and
    /// source tiles are restyled from the current recipe before reuse.
    fn accepts_visual_fallback(&self, previous: &Self) -> bool {
        self.tab_id == previous.tab_id
            && self.origin == previous.origin
            && self.dataset == previous.dataset
            && self.publication == previous.publication
            && self.source_revision == previous.source_revision
            && self.plane == previous.plane
            && self.timepoint == previous.timepoint
            && self
                .display_key
                .same_intensity_content(&previous.display_key)
    }

    fn same_cut(&self, previous: &Self) -> bool {
        self.cut == previous.cut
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
    camera: Rc<dyn Fn(u32, u32, [f32; 6]) -> Result<bool, String>>,
    texture_resident: Rc<dyn Fn(&str) -> bool>,
}

impl RawPlanePresentationPort {
    pub(in crate::app) fn new(
        present: impl Fn(u32, u32, &[RawPlaneTile], bool) -> Result<(), String> + 'static,
        camera: impl Fn(u32, u32, [f32; 6]) -> Result<bool, String> + 'static,
        texture_resident: impl Fn(&str) -> bool + 'static,
    ) -> Self {
        Self {
            present: Rc::new(present),
            camera: Rc::new(camera),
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

    fn camera(&self, width: u32, height: u32, frame: [f32; 6]) -> Result<bool, String> {
        (self.camera)(width, height, frame)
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
    /// Exact source tiles only. A progressive composition may also contain a visual fallback
    /// from another viewport or cut, but that fallback must never be relabelled as exact data for
    /// the new request. Keeping this authority separate prevents a later request from treating a
    /// placeholder as cache truth.
    last_exact: StoredValue<Option<PresentedRawPlane>, LocalStorage>,
    /// Last meaningful input, independent of broad reactive container notifications. `PerPlane`
    /// and shared-focus signals wake every pane when one member changes; this identity prevents
    /// unchanged panes from turning that notification into cache scans and transport epochs.
    last_input: StoredValue<Option<RawPlaneIdentity>, LocalStorage>,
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
            last_exact: StoredValue::new_local(None),
            last_input: StoredValue::new_local(None),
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
        let (h_axis, v_axis, _) = plane.axes();
        let identity = RawPlaneIdentity {
            tab_id: state.tab_id.clone(),
            origin: state.origin.clone(),
            dataset: state.dataset.clone(),
            publication: state.publication,
            source_revision: state.source_revision.clone(),
            plane,
            timepoint: state.timepoint,
            cut,
            focus_in_plane: [state.focus[h_axis].to_bits(), state.focus[v_axis].to_bits()],
            zoom: state.zoom.to_bits(),
            pane_size,
            batch_generation: state.batch_generation,
            render_client: state.render_client,
            display_key: raw_plane_display_key(&state),
        };
        if self.last_input.get_value().as_ref() == Some(&identity) {
            return;
        }
        self.last_input.set_value(Some(identity.clone()));
        let previous = self.last_exact.get_value();
        let same_cut_fallback = previous.as_ref().is_some_and(|presented| {
            identity.accepts_visual_fallback(&presented.identity)
                && identity.same_cut(&presented.identity)
        });
        let mut progressive_fallback = None;
        if let Some(mut fallback) = previous
            .clone()
            .filter(|presented| identity.accepts_visual_fallback(&presented.identity))
        {
            let retained_camera = identity.same_cut(&fallback.identity)
                && identity.display_key == fallback.identity.display_key;
            fallback
                .tiles
                .retain(|tile| matches!(tile.values, RawTextureValues::Source(_)));
            crate::app::services::raw_plane_pipeline::restyle_raw_plane_intensity_tiles(
                &state,
                &mut fallback.tiles,
            );
            // Camera-only changes keep the same semantic slice, so its world-space tiles can be
            // reprojected exactly. When another linked pane changes this pane's cut, retain the
            // old pixels only as an explicitly stale placeholder until the first exact tile is
            // ready; never manufacture geometry for a slice those pixels did not come from.
            if identity.same_cut(&fallback.identity) {
                reproject_raw_plane_tiles(&state, plane, cut, pane_size, &mut fallback.tiles);
            }
            let presented = if retained_camera {
                raw_plane_camera_frame(&state, plane, cut, pane_size)
                    .ok_or_else(|| "invalid retained plane camera".to_owned())
                    .and_then(|frame| presentation.camera(pane_size[0], pane_size[1], frame))
                    .and_then(|retained| {
                        if retained {
                            Ok(())
                        } else {
                            // Context restoration has no retained scene yet; rebuild it from the
                            // authoritative decoded CPU values instead of exposing a blank pane.
                            presentation.present(
                                pane_size[0],
                                pane_size[1],
                                &fallback.tiles,
                                true,
                            )
                        }
                    })
            } else {
                presentation.present(pane_size[0], pane_size[1], &fallback.tiles, false)
            };
            if let Err(message) = presented {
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
            if has_fallback && same_cut_fallback {
                gloo_timers::future::TimeoutFuture::new(PLANE_CACHE_RECONCILE_MS).await;
                if !self.pane_session.accepts(token, &identity) {
                    return;
                }
            }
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
                            tiles,
                            &draw_tiles,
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
            gloo_timers::future::TimeoutFuture::new(
                PLANE_FETCH_SETTLE_MS.saturating_sub(if has_fallback && same_cut_fallback {
                    PLANE_CACHE_RECONCILE_MS
                } else {
                    0
                }),
            )
            .await;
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
                self.accept_progress(token, identity.clone(), tiles, &draw_tiles, &draw_cache);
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
        self.last_exact.set_value(Some(PresentedRawPlane {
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
        exact_tiles: Vec<RawPlaneTile>,
        presented_tiles: &[RawPlaneTile],
        cache: &crate::plane_loading::RawChunkCache,
    ) {
        if !self.pane_session.accepts(token, &identity) {
            return;
        }
        // Only exact current-request tiles become the next reusable authority. The on-screen
        // composition can additionally contain stale/coarse fallback coverage and is pinned for
        // presentation without being promoted to exact state.
        if !exact_tiles.is_empty() {
            self.last_exact.set_value(Some(PresentedRawPlane {
                identity: identity.clone(),
                tiles: exact_tiles,
            }));
        }
        let next_pins = presented_tiles
            .iter()
            .filter_map(|tile| match &tile.key {
                RawTextureKey::Source { chunk, .. } => Some(cache.pin_key(chunk)),
                RawTextureKey::Label { .. } => None,
            })
            .collect();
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
        self.last_input.set_value(None);
        self.status.set(None);
    }

    fn retire(self) {
        self.suspend();
        self.pinned.update_value(Vec::clear);
        self.last_exact.set_value(None);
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
            focus_in_plane: [0.0_f64.to_bits(), 0.0_f64.to_bits()],
            zoom: 1.0_f64.to_bits(),
            pane_size: [512, 512],
            batch_generation: 1,
            render_client: newvolim_protocol::RenderClientId::new(1),
            display_key: PlaneDisplayKey {
                channels: Vec::new(),
                labels: Vec::new(),
                label_content_revision: 4,
                label_presentation_revision: 5,
            },
        }
    }

    #[test]
    fn visual_fallback_requires_the_same_source_but_may_cover_a_new_cut() {
        let current = identity();
        // Focus and zoom do not occur in this identity, so camera-only changes retain tiles.
        assert!(current.accepts_visual_fallback(&current.clone()));
        assert!(current.same_cut(&current));

        let mut different = current.clone();
        different.cut += 1;
        assert!(current.accepts_visual_fallback(&different));
        assert!(!current.same_cut(&different));
        different = current.clone();
        different.timepoint += 1;
        assert!(!current.accepts_visual_fallback(&different));
        different = current.clone();
        different.dataset = "other".into();
        assert!(!current.accepts_visual_fallback(&different));
        different = current.clone();
        different.publication = newvolim_protocol::PinnedDatasetVersion::new(
            NonZeroU64::new(4).expect("nonzero publication"),
        );
        assert!(!current.accepts_visual_fallback(&different));
        different = current.clone();
        different.plane = Plane::Xz;
        assert!(!current.accepts_visual_fallback(&different));
        different = current.clone();
        different.display_key.label_presentation_revision += 1;
        assert!(
            current.accepts_visual_fallback(&different),
            "label presentation changes must retain immutable intensity pixels"
        );
    }
}
