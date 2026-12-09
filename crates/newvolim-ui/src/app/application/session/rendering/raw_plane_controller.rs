//! Per-pane raw-plane request lifecycle and progressive scheduling.
//! Part of the rendering feature boundary.

use crate::app::services::http_client::retire_source_stream;
use crate::app::services::plane_viewport::PlaneViewport;
use crate::app::services::raw_plane_pipeline::{
    build_raw_plane_tiles, progressive_raw_plane_tiles, raw_plane_camera_frame,
    raw_plane_display_key, reproject_raw_plane_tiles, restyle_raw_plane_label_tiles,
    PlaneDisplayKey, RawPlaneBuild, RawPlaneSceneTag, RawPlaneState, RawPlaneTile, RawTextureKey,
    RawTextureValues,
};
use crate::app::services::render_store::PaneRenderSession;
use crate::dataset_workspace::DatasetTabId;
use crate::plane_loading::RawChunkKey;
use crate::plane_mapping::plane_tile_level_hysteretic;
use crate::plane_renderer_model::SemanticFrontBuilding;
use crate::resource_cache::PinGuard;
use leptos::prelude::*;
use leptos::task::spawn_local;
use newvolim_protocol::{OrthogonalPlane as Plane, SourceChunkValues};
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

/// Camera gestures update presentation immediately, but transport starts only after a short quiet
/// period. Pointer motion otherwise replaces three pane epochs at display refresh rate and turns
/// useful shared-cache work into cancellation churn.
const PLANE_FETCH_SETTLE_MS: u32 = 75;

/// Resolves on the next `requestAnimationFrame` callback (immediately without a window).
async fn next_animation_frame() {
    let promise = js_sys::Promise::new(&mut |resolve, _reject| {
        let resolved = web_sys::window().is_some_and(|window| {
            window
                .request_animation_frame(&resolve)
                .is_ok()
        });
        if !resolved {
            let _ = resolve.call0(&wasm_bindgen::JsValue::NULL);
        }
    });
    let _ = wasm_bindgen_futures::JsFuture::from(promise).await;
}
const RAW_FIRST_BATCH_CHUNKS: usize = 4;
const RAW_BULK_BATCH_CHUNKS: usize = 256;
/// Fetch passes without new tiles after which a pane stops acquiring (see the fetch loop).
const RAW_MAX_STALLED_PASSES: u32 = 8;
/// Wait before retrying a stalled pane.
const RAW_STALL_BACKOFF_MS: u32 = 1500;
/// A semantic replacement remains off-screen until most requested intensity resources are ready.
/// This prevents a new cut/level from replacing a useful front scene with a sparse black frame.
const SEMANTIC_SCENE_SWAP_COVERAGE: f64 = 0.70;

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
    level: usize,
    pane_size: [u32; 2],
    batch_generation: u64,
    render_client: newvolim_protocol::RenderClientId,
    interaction_active: bool,
    display_key: PlaneDisplayKey,
}

impl RawPlaneIdentity {
    fn scene_tag(&self) -> RawPlaneSceneTag {
        RawPlaneSceneTag {
            dataset_id: self.tab_id.authority.dataset_id.to_string(),
            publication: self.publication.get(),
            source_revision: self.source_revision.clone(),
            plane: self.plane.label().to_ascii_lowercase(),
            timepoint: self.timepoint,
            cut: self.cut,
            level: self.level,
        }
    }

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

    /// The next cut of a slice scrub over `inflight`: only the cut differs (same plane, source,
    /// display content, level and viewport).
    fn continues_scrub_of(&self, inflight: &Self) -> bool {
        !self.same_cut(inflight)
            && self.accepts_visual_fallback(inflight)
            && self.level == inflight.level
            && self.pane_size == inflight.pane_size
            && self.zoom == inflight.zoom
            && self.focus_in_plane == inflight.focus_in_plane
            && self.batch_generation == inflight.batch_generation
            && self.render_client == inflight.render_client
            && self.interaction_active == inflight.interaction_active
    }

    fn accepts_label_fallback(&self, previous: &Self) -> bool {
        self.same_cut(previous) && self.display_key.same_label_content(&previous.display_key)
    }
}

/// Acquisition semantics only. Camera, backing extent, LUTs, and label presentation do not make
/// intensity pixels a different plane; cut/time/source/level or source geometry do. Keeping this
/// separate from `RawPlaneIdentity` prevents camera-only requests from becoming fake semantic
/// replacements in the front/building reducer.
#[derive(Clone)]
struct RawPlaneSemantic(RawPlaneIdentity);

impl PartialEq for RawPlaneSemantic {
    fn eq(&self, other: &Self) -> bool {
        let left = &self.0;
        let right = &other.0;
        left.tab_id == right.tab_id
            && left.origin == right.origin
            && left.dataset == right.dataset
            && left.publication == right.publication
            && left.source_revision == right.source_revision
            && left.plane == right.plane
            && left.timepoint == right.timepoint
            && left.cut == right.cut
            && left.level == right.level
            && left.display_key.same_intensity_content(&right.display_key)
    }
}

impl Eq for RawPlaneSemantic {}

#[derive(Clone)]
struct PresentedRawPlane {
    identity: RawPlaneIdentity,
    /// Shared so a camera-only change does not deep-copy every retained tile. Tiles retained
    /// through camera-only (pan) updates keep the screen frames of the camera they were last
    /// presented with; they are reprojected before any path that presents them as a scene.
    tiles: Rc<Vec<RawPlaneTile>>,
    /// True only when every intensity and visible-label resource for `identity` was admitted.
    /// Geometric intensity coverage alone must not suppress unfinished label refinement.
    complete: bool,
    /// Coverage index of `tiles`, built on first use and shared with clones of this scene
    /// (replaced whenever the tiles change).
    coverage: Rc<std::cell::OnceCell<CoverageIndex>>,
}

fn raw_plane_coverage(
    exact_tiles: &[RawPlaneTile],
    desired: &[crate::plane_loading::RawChunkRequest],
    pane_size: [u32; 2],
) -> f64 {
    if desired.is_empty() {
        return if exact_tiles.is_empty() { 0.0 } else { 1.0 };
    }
    let available = exact_tiles
        .iter()
        .filter(|tile| matches!(tile.key, RawTextureKey::Source { .. }))
        .map(|tile| &tile.key)
        .collect::<HashSet<_>>()
        .len()
        .min(desired.len());
    let count_coverage = coverage_fraction(available, desired.len());

    // Chunk count alone can admit a scene whose missing chunk is the one under the focus, which
    // looks like a black flash despite nominal 70% coverage. Require the pane centre to be covered
    // for every desired source pass. Completion still admits legitimate edge/outside-image views.
    let desired_passes = desired
        .iter()
        .map(|request| (request.source.source.clone(), request.source.source_index))
        .collect::<HashSet<_>>();
    let centre = [pane_size[0] as f32 * 0.5, pane_size[1] as f32 * 0.5];
    let covered_passes = exact_tiles
        .iter()
        .filter_map(|tile| {
            if !frame_contains_screen_point(tile.screen_frame, centre) {
                return None;
            }
            let RawTextureKey::Source { chunk, .. } = &tile.key else {
                return None;
            };
            Some((chunk.source_identity().clone(), chunk.source_index()))
        })
        .collect::<HashSet<_>>();
    if desired_passes.is_subset(&covered_passes) {
        count_coverage
    } else {
        0.0
    }
}

fn frame_contains_screen_point(frame: [f32; 6], point: [f32; 2]) -> bool {
    let dx = point[0] - frame[0];
    let dy = point[1] - frame[1];
    let determinant = frame[2] * frame[5] - frame[3] * frame[4];
    if determinant.abs() <= f32::EPSILON {
        return false;
    }
    let u = (dx * frame[5] - dy * frame[4]) / determinant;
    let v = (frame[2] * dy - frame[3] * dx) / determinant;
    (-1.0e-4..=1.0001).contains(&u) && (-1.0e-4..=1.0001).contains(&v)
}

/// Whether immutable source tiles already cover the visible image rectangle in the new viewport.
/// Pane corners are deliberately not the authority: a fitted image is commonly letterboxed, and
/// requiring tiles in that empty area made every tiny camera gesture rebuild a tile plan.
fn retained_tiles_cover_viewport(tiles: &[RawPlaneTile], viewport: PlaneViewport) -> bool {
    CoverageIndex::new(tiles).covers(viewport)
}

/// Per-source-pass tile rectangles of one retained scene, built once per tile set: a camera move
/// only re-tests the new viewport instead of re-collecting (and cloning) every tile's source
/// identity on each pointer move.
#[derive(Debug)]
struct CoverageIndex {
    derived_or_comparison: bool,
    passes: Vec<Vec<[f64; 4]>>,
}

impl CoverageIndex {
    fn new(tiles: &[RawPlaneTile]) -> Self {
        let mut pass_index = std::collections::HashMap::new();
        let mut passes: Vec<Vec<[f64; 4]>> = Vec::new();
        let mut derived = false;
        for tile in tiles {
            let RawTextureKey::Source { chunk, .. } = &tile.key else {
                continue;
            };
            derived |= matches!(
                chunk,
                crate::plane_loading::PlaneSampleId::Reslice(_)
                    | crate::plane_loading::PlaneSampleId::Warp(_)
            );
            let index = *pass_index
                .entry((chunk.source_identity().clone(), chunk.source_index()))
                .or_insert_with(|| {
                    passes.push(Vec::new());
                    passes.len() - 1
                });
            passes[index].push(world_frame_bounds(tile.world_frame));
        }
        Self { derived_or_comparison: passes.len() > 1 || derived, passes }
    }

    fn covers(&self, viewport: PlaneViewport) -> bool {
        if self.passes.is_empty() {
            return false;
        }
        let visible = if self.derived_or_comparison {
            viewport.unclipped_bounds()
        } else {
            viewport.visible_bounds()
        };
        if visible[2] <= visible[0] || visible[3] <= visible[1] {
            return true;
        }
        self.passes.iter().all(|rectangles| rectangles_cover(rectangles, visible))
    }
}

fn world_frame_bounds(frame: [f64; 6]) -> [f64; 4] {
    let corners = [
        [frame[0], frame[1]],
        [frame[0] + frame[2], frame[1] + frame[3]],
        [frame[0] + frame[4], frame[1] + frame[5]],
        [
            frame[0] + frame[2] + frame[4],
            frame[1] + frame[3] + frame[5],
        ],
    ];
    corners.iter().fold(
        [
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ],
        |mut bounds, point| {
            bounds[0] = bounds[0].min(point[0]);
            bounds[1] = bounds[1].min(point[1]);
            bounds[2] = bounds[2].max(point[0]);
            bounds[3] = bounds[3].max(point[1]);
            bounds
        },
    )
}

/// Exact union coverage for axis-aligned plane-tile rectangles. Plane chunks are axis-aligned in
/// level-zero voxel coordinates; checking every y slab catches gaps that a point-sampling
/// heuristic can miss.
fn rectangles_cover(rectangles: &[[f64; 4]], target: [f64; 4]) -> bool {
    const EPSILON: f64 = 1.0e-6;
    let mut y_edges = vec![target[1], target[3]];
    for rectangle in rectangles {
        let lo = rectangle[1].max(target[1]);
        let hi = rectangle[3].min(target[3]);
        if hi > lo {
            y_edges.extend([lo, hi]);
        }
    }
    y_edges.sort_by(f64::total_cmp);
    y_edges.dedup_by(|left, right| (*left - *right).abs() <= EPSILON);
    y_edges.windows(2).all(|slab| {
        let [slab_lo, slab_hi] = [slab[0], slab[1]];
        if slab_hi - slab_lo <= EPSILON {
            return true;
        }
        let mut intervals = rectangles
            .iter()
            .filter(|rectangle| {
                rectangle[1] <= slab_lo + EPSILON && rectangle[3] >= slab_hi - EPSILON
            })
            .filter_map(|rectangle| {
                let lo = rectangle[0].max(target[0]);
                let hi = rectangle[2].min(target[2]);
                (hi > lo).then_some([lo, hi])
            })
            .collect::<Vec<_>>();
        intervals.sort_by(|left, right| left[0].total_cmp(&right[0]));
        let mut covered_to = target[0];
        for interval in intervals {
            if interval[0] > covered_to + EPSILON {
                return false;
            }
            covered_to = covered_to.max(interval[1]);
            if covered_to >= target[2] - EPSILON {
                return true;
            }
        }
        false
    })
}

fn coverage_fraction(available: usize, desired: usize) -> f64 {
    if desired == 0 {
        f64::from(available > 0)
    } else {
        available.min(desired) as f64 / desired as f64
    }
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
    present: Rc<dyn Fn(u32, u32, &[RawPlaneTile], &RawPlaneSceneTag, bool) -> Result<(), String>>,
    camera: Rc<dyn Fn(u32, u32, [f32; 6]) -> Result<bool, String>>,
    texture_resident: Rc<dyn Fn(&RawTextureKey) -> bool>,
}

impl RawPlanePresentationPort {
    pub(in crate::app) fn new(
        present: impl Fn(u32, u32, &[RawPlaneTile], &RawPlaneSceneTag, bool) -> Result<(), String>
            + 'static,
        camera: impl Fn(u32, u32, [f32; 6]) -> Result<bool, String> + 'static,
        texture_resident: impl Fn(&RawTextureKey) -> bool + 'static,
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
        semantic: &RawPlaneSceneTag,
        upload: bool,
    ) -> Result<(), String> {
        (self.present)(width, height, tiles, semantic, upload)
    }

    fn texture_resident(&self, key: &RawTextureKey) -> bool {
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

#[derive(Clone)]
struct ActiveSourceStream {
    request: (
        String,
        String,
        newvolim_protocol::RenderClientId,
        newvolim_protocol::RenderStreamId,
        u64,
    ),
    generation: u64,
}

#[derive(Clone, Copy)]
pub(in crate::app) struct RawPlaneController {
    pane_session: PaneRenderSession<RawPlaneIdentity>,
    pinned: StoredValue<Vec<PinGuard<RawChunkKey, Arc<SourceChunkValues>>>, LocalStorage>,
    /// Tiles of complete overview scenes (zoom at or below fit), kept pinned after the view moves
    /// on, oldest first, within `OVERVIEW_PIN_SHARE` of the decoded-tile budget. The overview of
    /// every layer at each visited cut then survives cache pressure from detailed views, so
    /// zooming back out never goes blank or refetches.
    overview_pins: StoredValue<OverviewPins, LocalStorage>,
    /// Exact source tiles only. A progressive composition may also contain a visual fallback
    /// from another viewport or cut, but that fallback must never be relabelled as exact data for
    /// the new request. Keeping this authority separate prevents a later request from treating a
    /// placeholder as cache truth.
    last_exact: StoredValue<Option<PresentedRawPlane>, LocalStorage>,
    /// Last meaningful input, independent of broad reactive container notifications. `PerPlane`
    /// and shared-focus signals wake every pane when one member changes; this identity prevents
    /// unchanged panes from turning that notification into cache scans and transport epochs.
    last_input: StoredValue<Option<RawPlaneIdentity>, LocalStorage>,
    semantic_scene: StoredValue<SemanticFrontBuilding<RawPlaneSemantic>, LocalStorage>,
    active_stream: StoredValue<Option<ActiveSourceStream>, LocalStorage>,
    /// A new-cut acquisition in flight. A newer cut of the same plane does not cancel it: it
    /// finishes (fetching what it lacks) and presents ("latest completed wins"), then the newest
    /// pending cut starts. Cancelling instead meant that scrubbing a slider, with one input per
    /// frame, never completed a build until the scrub stopped. An acquisition that stalls
    /// (its working set does not fit the caches) hands over to the pending cut instead.
    scrub_inflight: StoredValue<Option<RawPlaneIdentity>, LocalStorage>,
    scrub_pending: StoredValue<Option<PendingRawPlaneRender>, LocalStorage>,
    status: RwSignal<Option<RawPlaneLoadStatus>>,
}

/// Overview tiles stay pinned in the decoded-tile cache up to this fraction of its budget.
const OVERVIEW_PIN_SHARE: usize = 4;

/// Pinned overview tiles, oldest first, bounded by bytes.
#[derive(Default)]
struct OverviewPins {
    order: std::collections::VecDeque<(RawChunkKey, usize)>,
    guards: std::collections::HashMap<RawChunkKey, PinGuard<RawChunkKey, Arc<SourceChunkValues>>>,
    bytes: usize,
}

impl OverviewPins {
    fn insert(
        &mut self,
        key: &RawChunkKey,
        bytes: usize,
        pin: impl FnOnce() -> PinGuard<RawChunkKey, Arc<SourceChunkValues>>,
        budget: usize,
    ) {
        if self.guards.contains_key(key) || bytes > budget {
            return;
        }
        while self.bytes + bytes > budget {
            let Some((oldest, size)) = self.order.pop_front() else { break };
            self.guards.remove(&oldest);
            self.bytes -= size;
        }
        self.guards.insert(key.clone(), pin());
        self.order.push_back((key.clone(), bytes));
        self.bytes += bytes;
    }
}

/// The newest cut that arrived while a scrub acquisition was in flight.
struct PendingRawPlaneRender {
    state: RawPlaneState,
    plane: Plane,
    cut: u32,
    pane_size: [u32; 2],
    presentation: RawPlanePresentationPort,
}

/// Clears the in-flight scrub marker however its acquisition task ends.
struct ScrubInflightGuard {
    controller: RawPlaneController,
    identity: RawPlaneIdentity,
}

impl Drop for ScrubInflightGuard {
    fn drop(&mut self) {
        let _ = self.controller.scrub_inflight.try_update_value(|inflight| {
            if inflight.as_ref() == Some(&self.identity) {
                *inflight = None;
            }
        });
    }
}

impl RawPlaneController {
    pub(in crate::app) fn new() -> Self {
        Self {
            pane_session: PaneRenderSession::new(),
            pinned: StoredValue::new_local(Vec::new()),
            overview_pins: StoredValue::new_local(OverviewPins::default()),
            last_exact: StoredValue::new_local(None),
            last_input: StoredValue::new_local(None),
            semantic_scene: StoredValue::new_local(SemanticFrontBuilding::default()),
            active_stream: StoredValue::new_local(None),
            scrub_inflight: StoredValue::new_local(None),
            scrub_pending: StoredValue::new_local(None),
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
        let transport_generation = match self.activate_stream(&state) {
            Ok(generation) => generation,
            Err(message) => {
                self.status.set(Some(RawPlaneLoadStatus::Failed(message)));
                return;
            }
        };
        let (h_axis, v_axis, _) = plane.axes();
        let previous = self.last_exact.get_value();
        let previous_level = previous.as_ref().and_then(|presented| {
            (presented.identity.tab_id == state.tab_id
                && presented.identity.source_revision == state.source_revision
                && presented.identity.plane == plane)
                .then_some(presented.identity.level)
        });
        let level = plane_tile_level_hysteretic(
            plane,
            state.shape_xyz,
            &state.pyramid_shapes_xyz,
            pane_size,
            state.zoom,
            state.spacing_xyz,
            previous_level,
        );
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
            level,
            pane_size,
            batch_generation: state.batch_generation,
            render_client: state.render_client,
            interaction_active: state.interaction_active,
            display_key: raw_plane_display_key(&state),
        };
        if self.last_input.get_value().as_ref() == Some(&identity) {
            return;
        }
        if self.scrub_inflight.with_value(|inflight| {
            inflight
                .as_ref()
                .is_some_and(|inflight| identity.continues_scrub_of(inflight))
        }) {
            // Do not cancel the in-flight cut; it presents first and then starts this one.
            self.last_input.set_value(Some(identity));
            self.scrub_pending.set_value(Some(PendingRawPlaneRender {
                state,
                plane,
                cut,
                pane_size,
                presentation,
            }));
            return;
        }
        self.scrub_pending.set_value(None);
        let desired_scene_tag = identity.scene_tag();
        self.last_input.set_value(Some(identity.clone()));
        let semantic = RawPlaneSemantic(identity.clone());
        let same_cut_fallback = previous.as_ref().is_some_and(|presented| {
            identity.accepts_visual_fallback(&presented.identity)
                && identity.same_cut(&presented.identity)
        });
        let mut holding_front = self.desire_semantic_scene(semantic.clone());
        let mut progressive_shared: Option<Rc<Vec<RawPlaneTile>>> = None;
        if let Some(mut fallback) = previous
            .clone()
            .filter(|presented| identity.accepts_visual_fallback(&presented.identity))
        {
            // A compatible front may be reprojected immediately, including across pyramid
            // levels, but only an exact semantic match proves that refinement is already done.
            // Conflating those two facts made a coarse front suppress the finer-level request
            // after zooming: it covered the pane geometrically, so the controller returned even
            // though `identity.level` had changed.
            let fallback_is_desired_semantic =
                RawPlaneSemantic(fallback.identity.clone()) == semantic;
            let fallback_is_exact_viewport = fallback_is_desired_semantic
                && identity.focus_in_plane == fallback.identity.focus_in_plane
                && identity.zoom == fallback.identity.zoom
                && identity.pane_size == fallback.identity.pane_size;
            let fallback_scene_tag = fallback.identity.scene_tag();
            let labels_remain_valid = identity.accepts_label_fallback(&fallback.identity);
            let retained_camera = identity.same_cut(&fallback.identity)
                && identity.display_key == fallback.identity.display_key;
            // A pure camera move (same cut, same display key) only changes the camera uniform of
            // the retained GPU scene: the tiles are neither copied, restyled nor reprojected.
            // Everything else gets its own copy of the tiles.
            if !labels_remain_valid
                && fallback
                    .tiles
                    .iter()
                    .any(|tile| !matches!(tile.values, RawTextureValues::Source(_)))
            {
                Rc::make_mut(&mut fallback.tiles)
                    .retain(|tile| matches!(tile.values, RawTextureValues::Source(_)));
            }
            if identity.display_key != fallback.identity.display_key {
                let tiles = Rc::make_mut(&mut fallback.tiles);
                crate::app::services::raw_plane_pipeline::restyle_raw_plane_intensity_tiles(
                    &state, tiles,
                );
                restyle_raw_plane_label_tiles(&state, tiles);
            }
            // Camera-only changes keep the same semantic slice, so its world-space tiles can be
            // reprojected exactly. When another linked pane changes this pane's cut, retain the
            // old pixels only as an explicitly stale placeholder until the first exact tile is
            // ready; never manufacture geometry for a slice those pixels did not come from.
            if identity.same_cut(&fallback.identity) && !retained_camera {
                reproject_raw_plane_tiles(
                    &state,
                    plane,
                    cut,
                    pane_size,
                    Rc::make_mut(&mut fallback.tiles).as_mut_slice(),
                );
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
                                &fallback_scene_tag,
                                true,
                            )
                        }
                    })
            } else {
                presentation.present(
                    pane_size[0],
                    pane_size[1],
                    &fallback.tiles,
                    &fallback_scene_tag,
                    false,
                )
            };
            if let Err(message) = presented {
                self.fail_semantic_scene(&semantic);
                self.status.set(Some(RawPlaneLoadStatus::Failed(message)));
                return;
            }
            // Camera and display-only edits are both complete when the exact semantic resources
            // already cover the visible image. A LUT edit may reinstall per-tile uniforms, but it
            // must not rebuild the source plan or refetch/upload immutable scientific values.
            // Label content is a separate immutable resource domain: showing a new label cannot
            // be declared complete merely because intensity tiles cover the viewport.
            let retained_covers_pane = fallback_is_desired_semantic
                && labels_remain_valid
                && fallback.complete
                && !fallback.tiles.is_empty()
                && (fallback_is_exact_viewport
                    // During a pointer gesture no acquisition starts anyway (see below); test
                    // coverage once the gesture settles instead of on every move.
                    || !state.interaction_active && PlaneViewport::new(
                        plane,
                        cut,
                        pane_size.map(f64::from),
                        state.shape_xyz,
                        state.spacing_xyz,
                        state.focus,
                        state.zoom,
                    )
                    .is_some_and(|viewport| {
                        fallback
                            .coverage
                            .get_or_init(|| CoverageIndex::new(&fallback.tiles))
                            .covers(viewport)
                    }));
            // Coarse/fine resources from the same slice are compatible progressive coverage.
            // Pixels from a different cut are only a stale admitted front; putting them inside
            // the new scene would create a mixed-cut framebuffer and then falsely tag it as the
            // requested cut.
            if !fallback.tiles.is_empty() && same_cut_fallback {
                progressive_shared = Some(fallback.tiles.clone());
            }
            if fallback_is_desired_semantic {
                self.presented_semantic_scene(&semantic);
                holding_front = false;
            }
            if retained_covers_pane {
                // The retained front already is the desired scene, so no acquisition is needed —
                // and none may still be running: an older request (e.g. one planned while the pane
                // was momentarily collapsed, at the coarsest level) would otherwise complete later,
                // replace this front and become `last_exact`, while `last_input` already equals
                // the desired identity and no further render starts. The pane then kept the stale
                // picture until the next relayout.
                self.pane_session.cancel();
                self.last_exact.set_value(Some(PresentedRawPlane {
                    identity,
                    tiles: fallback.tiles,
                    complete: true,
                    coverage: fallback.coverage,
                }));
                self.status.set(None);
                return;
            }
            self.status.set(Some(RawPlaneLoadStatus::Updating));
        } else {
            // A different cut/time/source cannot contribute pixels to the new semantic scene, but
            // it remains the admitted front while the replacement builds. It is never mixed into
            // the replacement and the loading badge makes its temporary staleness explicit.
            self.status.set(Some(if holding_front {
                RawPlaneLoadStatus::Updating
            } else {
                RawPlaneLoadStatus::Loading
            }));
        }
        let has_fallback = progressive_shared.is_some();
        let has_visible_front = has_fallback || holding_front;
        if state.interaction_active && has_visible_front {
            // The retained scene accepted the current camera above. Pointer motion is not an
            // acquisition command: waiting for pointer-up avoids planning/fetching resources that
            // are stale before they arrive, while presentation continues at display cadence.
            self.status.set(None);
            return;
        }
        // Acquisition composes the retained tiles into new scenes: give it its own reprojected
        // copy (retained pan updates skipped the per-move reprojection).
        let mut progressive_fallback = progressive_shared.map(|tiles| {
            let mut tiles = Rc::unwrap_or_clone(tiles);
            reproject_raw_plane_tiles(&state, plane, cut, pane_size, &mut tiles);
            tiles
        });
        let semantic_swap_coverage = if same_cut_fallback {
            SEMANTIC_SCENE_SWAP_COVERAGE
        } else {
            1.0
        };
        let token = self.pane_session.request(identity.clone(), "webgl-plane");
        let cancellation = self.pane_session.begin();
        let new_cut = !(has_fallback && same_cut_fallback);
        let scrub_guard = new_cut.then(|| {
            self.scrub_inflight.set_value(Some(identity.clone()));
            ScrubInflightGuard {
                controller: self,
                identity: identity.clone(),
            }
        });
        spawn_local(async move {
            let mut scrub_guard = scrub_guard;
            // Ends this cut's scrub phase; when a newer cut waited for it, start that one and
            // report true (this task then stops: its cut is no longer the latest).
            let mut hand_off = move || {
                if scrub_guard.take().is_none() {
                    return false;
                }
                let Some(next) = self.scrub_pending.try_update_value(Option::take).flatten() else {
                    return false;
                };
                self.last_input.set_value(None);
                self.render(
                    next.state,
                    next.plane,
                    next.cut,
                    next.pane_size,
                    next.presentation,
                );
                true
            };
            let draw_cache = state.cache.clone();
            let resident = |key: &RawTextureKey| presentation.texture_resident(key);
            let retrying = || {
                if self.pane_session.accepts(token, &identity) {
                    self.status.set(Some(if has_visible_front {
                        RawPlaneLoadStatus::UpdatingRetrying
                    } else {
                        RawPlaneLoadStatus::LoadingRetrying
                    }));
                }
            };
            if has_fallback && same_cut_fallback {
                // Keep continuous pointer input presentation-only. Cache reconciliation still
                // walks the complete source plan and allocates tile descriptors, so beginning it
                // after a shorter, separate delay made fast pans contend with WebGL presentation
                // even when every needed byte was resident. One quiet-period boundary now owns
                // all acquisition work.
                gloo_timers::future::TimeoutFuture::new(PLANE_FETCH_SETTLE_MS).await;
                if !self.pane_session.accepts(token, &identity) {
                    return;
                }
            } else {
                // A new cut (e.g. scrubbing a slice slider) plans at most once per animation
                // frame: input events arriving within one frame supersede this request before
                // any planning starts.
                next_animation_frame().await;
                if !self.pane_session.accepts(token, &identity) {
                    hand_off();
                    return;
                }
            }
            match build_raw_plane_tiles(
                state.clone(),
                plane,
                cut,
                pane_size,
                identity.level,
                &resident,
                false,
                None,
                transport_generation,
                &cancellation,
                &retrying,
            )
            .await
            {
                Ok(RawPlaneBuild { width, height, tiles, desired, complete: true, .. })
                    if self.pane_session.accepts(token, &identity) =>
                {
                    match presentation.present(width, height, &tiles, &desired_scene_tag, true) {
                        Ok(_) => {
                            self.presented_semantic_scene(&semantic);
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
                    hand_off();
                    return;
                }
                Ok(RawPlaneBuild { complete: true, .. }) => {
                    hand_off();
                    return;
                }
                Ok(RawPlaneBuild { width, height, tiles, desired, .. }) => {
                    let draw_tiles =
                        progressive_raw_plane_tiles(progressive_fallback.as_deref(), &tiles, false);
                    let replacement_admitted =
                        raw_plane_coverage(&tiles, &desired, pane_size) >= semantic_swap_coverage;
                    let can_swap = self.can_present_semantic_scene(&semantic, replacement_admitted);
                    if can_swap && !draw_tiles.is_empty() {
                        if let Err(message) = presentation.present(
                            width,
                            height,
                            &draw_tiles,
                            &desired_scene_tag,
                            true,
                        ) {
                            self.fail(token, &identity, message);
                            hand_off();
                            return;
                        }
                        self.accept_progress(
                            token,
                            identity.clone(),
                            tiles,
                            &draw_tiles,
                            &draw_cache,
                        );
                        self.presented_semantic_scene(&semantic);
                        progressive_fallback = Some(draw_tiles);
                        holding_front = false;
                    }
                }
                Err(message) => {
                    if self.pane_session.accepts(token, &identity) {
                        self.fail(token, &identity, message);
                    }
                    hand_off();
                    return;
                }
            }
            if !self.pane_session.accepts(token, &identity) {
                hand_off();
                return;
            }
            if !(has_fallback && same_cut_fallback) {
                gloo_timers::future::TimeoutFuture::new(PLANE_FETCH_SETTLE_MS).await;
            }
            if !self.pane_session.accepts(token, &identity) {
                hand_off();
                return;
            }
            let mut batch_chunks = RAW_FIRST_BATCH_CHUNKS;
            // A pane whose working set competes for the decoded cache (e.g. many displaced
            // instances in several panes) can stall: after passes that add nothing, back off
            // before retrying instead of re-planning and re-fetching continuously.
            let mut best_tiles = 0usize;
            let mut fewest_missing = u64::MAX;
            let mut stalled_passes = 0u32;
            loop {
                let result = build_raw_plane_tiles(
                    state.clone(),
                    plane,
                    cut,
                    pane_size,
                    identity.level,
                    &resident,
                    true,
                    Some(batch_chunks),
                    transport_generation,
                    &cancellation,
                    &retrying,
                )
                .await;
                if !self.pane_session.accepts(token, &identity) {
                    hand_off();
                    return;
                }
                let RawPlaneBuild { width, height, tiles, desired, complete, pending } = match result {
                    Ok(value) => value,
                    Err(message) => {
                        self.fail(token, &identity, message);
                        hand_off();
                        return;
                    }
                };
                // A newer scrub cut is waiting: hand over once this acquisition stops making
                // progress (its working set does not fit), rather than retrying indefinitely.
                // Warped boxes and rotated-layer tiles still waiting for blocks: loading those adds
                // no drawn tile until a layer is complete, but is progress.
                let missing = pending;
                let progressed = tiles.len() > best_tiles || missing < fewest_missing;
                if progressed {
                    best_tiles = best_tiles.max(tiles.len());
                    fewest_missing = fewest_missing.min(missing);
                    stalled_passes = 0;
                } else {
                    stalled_passes += 1;
                }
                if !complete
                    && stalled_passes >= RAW_MAX_STALLED_PASSES
                    && self.scrub_pending.with_value(Option::is_some)
                {
                    hand_off();
                    return;
                }
                let draw_tiles =
                    progressive_raw_plane_tiles(progressive_fallback.as_deref(), &tiles, complete);
                if holding_front
                    && !complete
                    && !self.can_present_semantic_scene(
                        &semantic,
                        raw_plane_coverage(&tiles, &desired, pane_size) >= semantic_swap_coverage,
                    )
                {
                    batch_chunks = RAW_BULK_BATCH_CHUNKS;
                    gloo_timers::future::TimeoutFuture::new(0).await;
                    continue;
                }
                if let Err(message) =
                    presentation.present(width, height, &draw_tiles, &desired_scene_tag, true)
                {
                    self.fail(token, &identity, message);
                    hand_off();
                    return;
                }
                self.presented_semantic_scene(&semantic);
                holding_front = false;
                if complete || !draw_tiles.is_empty() {
                    self.status.set(None);
                }
                if complete {
                    self.accept_complete(token, identity, tiles, desired, &draw_cache);
                    hand_off();
                    return;
                }
                self.accept_progress(token, identity.clone(), tiles, &draw_tiles, &draw_cache);
                progressive_fallback = Some(draw_tiles);
                if stalled_passes >= RAW_MAX_STALLED_PASSES {
                    // Back off instead of spinning: another pane may hold the shared cache (many
                    // displaced instances); retry while this request is still current.
                    stalled_passes = 0;
                    fewest_missing = u64::MAX;
                    gloo_timers::future::TimeoutFuture::new(RAW_STALL_BACKOFF_MS).await;
                    if !self.pane_session.accepts(token, &identity) {
                        hand_off();
                        return;
                    }
                }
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
        _desired: Vec<crate::plane_loading::RawChunkRequest>,
        cache: &crate::plane_loading::RawChunkCache,
    ) {
        self.last_exact.set_value(Some(PresentedRawPlane {
            identity: identity.clone(),
            tiles: Rc::new(tiles),
            complete: true,
            coverage: Default::default(),
        }));
        let next_pins = self.last_exact.with_value(|scene| {
            scene
                .as_ref()
                .map(|scene| {
                    scene
                        .tiles
                        .iter()
                        .filter_map(|tile| match &tile.key {
                            RawTextureKey::Source { chunk, .. } => Some(cache.pin_key(chunk)),
                            RawTextureKey::Label { .. } => None,
                        })
                        .collect()
                })
                .unwrap_or_default()
        });
        let _ = self.pinned.try_update_value(|current| *current = next_pins);
        if f64::from_bits(identity.zoom) <= 1.0 + 1e-9 {
            let budget = crate::client_cache_budget::initial_client_cache_budgets().decoded_bytes
                / OVERVIEW_PIN_SHARE;
            self.last_exact.with_value(|scene| {
                let Some(scene) = scene.as_ref() else { return };
                let _ = self.overview_pins.try_update_value(|pins| {
                    for tile in scene.tiles.iter() {
                        if let (RawTextureKey::Source { chunk, .. }, RawTextureValues::Source(values)) =
                            (&tile.key, &tile.values)
                        {
                            pins.insert(chunk, values.byte_len(), || cache.pin_key(chunk), budget);
                        }
                    }
                });
            });
        }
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
                tiles: Rc::new(exact_tiles),
                complete: false,
                coverage: Default::default(),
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
        self.fail_semantic_scene(&RawPlaneSemantic(identity.clone()));
        self.status.set(Some(RawPlaneLoadStatus::Failed(message)));
    }

    fn desire_semantic_scene(self, semantic: RawPlaneSemantic) -> bool {
        let mut state = self.semantic_scene.get_value();
        let holding = state.desire(semantic);
        self.semantic_scene.set_value(state);
        holding
    }

    fn can_present_semantic_scene(
        self,
        semantic: &RawPlaneSemantic,
        replacement_admitted: bool,
    ) -> bool {
        self.semantic_scene
            .get_value()
            .can_present(semantic, replacement_admitted)
    }

    fn presented_semantic_scene(self, semantic: &RawPlaneSemantic) {
        let mut state = self.semantic_scene.get_value();
        state.presented(semantic);
        self.semantic_scene.set_value(state);
    }

    fn fail_semantic_scene(self, semantic: &RawPlaneSemantic) {
        let mut state = self.semantic_scene.get_value();
        state.failed(semantic);
        self.semantic_scene.set_value(state);
    }

    fn activate_stream(self, state: &RawPlaneState) -> Result<u64, String> {
        let request = (
            state.origin.clone(),
            state.dataset.clone(),
            state.render_client,
            state.render_stream,
            state.batch_generation,
        );
        if let Some(active) = self.active_stream.get_value() {
            if active.request == request {
                return Ok(active.generation);
            }
        }
        self.retire_active_stream();
        let generation = crate::plane_loading::issue_source_generation(state.batch_generation)?;
        self.active_stream.set_value(Some(ActiveSourceStream {
            request,
            generation,
        }));
        Ok(generation)
    }

    fn suspend(self) {
        self.scrub_pending.set_value(None);
        self.scrub_inflight.set_value(None);
        self.retire_active_stream();
        self.pane_session.cancel();
        self.last_input.set_value(None);
        self.status.set(None);
    }

    fn retire(self) {
        self.suspend();
        self.pinned.update_value(Vec::clear);
        self.overview_pins.update_value(|pins| *pins = OverviewPins::default());
        self.last_exact.set_value(None);
        self.semantic_scene
            .update_value(SemanticFrontBuilding::clear);
    }

    fn retire_active_stream(self) {
        if let Some(active) = self.active_stream.get_value() {
            self.active_stream.set_value(None);
            let (origin, dataset, render_client, stream, _) = active.request;
            spawn_local(async move {
                let _ = retire_source_stream(
                    &origin,
                    &dataset,
                    render_client,
                    stream,
                    Some(active.generation),
                )
                .await;
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dataset_workspace::DatasetAuthority;
    use crate::plane_loading::{PlaneFragmentId, StoredBlockSourceId};
    use std::num::NonZeroU64;
    use std::sync::Arc;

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
            level: 0,
            pane_size: [512, 512],
            batch_generation: 1,
            render_client: newvolim_protocol::RenderClientId::new(1),
            interaction_active: false,
            display_key: PlaneDisplayKey {
                channels: Vec::new(),
                labels: Vec::new(),
                label_content_revision: 4,
                label_presentation_revision: 5,
                warp_magnitude: 0,
            },
        }
    }

    fn source_tile(frame: [f32; 6], source_index: u32) -> RawPlaneTile {
        let identity = identity();
        let authority = identity.tab_id.authority.clone();
        RawPlaneTile {
            layer_id: 1,
            key: RawTextureKey::Source {
                chunk: PlaneFragmentId {
                    authority: authority.clone(),
                    source: StoredBlockSourceId {
                        source: newvolim_protocol::SourceIdentity {
                            dataset_id: authority.dataset_id,
                            publication: authority.publication,
                            source_revision: authority.source_revision,
                            layer_instance: "primary".into(),
                            timepoint: 0,
                        },
                        level: 0,
                        source_index,
                        scalar_encoding: 8,
                        chunk_index: 0,
                    },
                    plane: Plane::Xy as u8,
                    source_cut: 12,
                    crop_uv: None,
                    slab: None,
                }
                .into(),
                local_cut: 0,
            },
            values: RawTextureValues::Source(Arc::new(SourceChunkValues::U8(Arc::from(vec![
                0_u8;
                4
            ])))),
            width: 2,
            height: 2,
            world_frame: frame.map(f64::from),
            screen_frame: frame,
            window: [0.0, 255.0],
            color: [1.0; 3],
            opacity: 1.0,
            inverted: false,
            uv_rect: [0.0, 0.0, 1.0, 1.0],
            outline: false,
            label_presentation: None,
            warp: None,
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
        assert!(current.accepts_label_fallback(&current));
        assert!(
            current.accepts_label_fallback(&different),
            "presentation-only changes retain and restyle immutable label IDs"
        );
        different = current.clone();
        different.cut += 1;
        assert!(!current.accepts_label_fallback(&different));
    }

    #[test]
    fn semantic_scene_swap_uses_bounded_current_coverage() {
        assert_eq!(coverage_fraction(0, 10), 0.0);
        assert_eq!(coverage_fraction(7, 10), SEMANTIC_SCENE_SWAP_COVERAGE);
        assert_eq!(coverage_fraction(20, 10), 1.0);
        assert_eq!(coverage_fraction(1, 0), 1.0);
        assert!(frame_contains_screen_point(
            [10.0, 20.0, 100.0, 0.0, 0.0, 80.0],
            [60.0, 60.0]
        ));
        assert!(!frame_contains_screen_point(
            [10.0, 20.0, 100.0, 0.0, 0.0, 80.0],
            [160.0, 60.0]
        ));
    }

    #[test]
    fn warm_camera_reuses_only_when_every_source_pass_covers_visible_image() {
        let viewport = PlaneViewport::new(
            Plane::Xy,
            0,
            [512.0, 512.0],
            [512, 512, 1],
            [1.0; 3],
            [256.0, 256.0, 0.0],
            1.0,
        )
        .unwrap();
        let covering = [0.0, 0.0, 512.0, 0.0, 0.0, 512.0];
        assert!(retained_tiles_cover_viewport(
            &[source_tile(covering, 0)],
            viewport
        ));
        assert!(retained_tiles_cover_viewport(
            &[source_tile(covering, 0), source_tile(covering, 1)],
            viewport
        ));

        let left_half = [0.0, 0.0, 256.0, 0.0, 0.0, 512.0];
        assert!(!retained_tiles_cover_viewport(
            &[source_tile(left_half, 0)],
            viewport
        ));
        assert!(!retained_tiles_cover_viewport(
            &[source_tile(covering, 0), source_tile(left_half, 1)],
            viewport
        ));
        assert!(!retained_tiles_cover_viewport(&[], viewport));

        let top_left = [0.0, 0.0, 256.0, 0.0, 0.0, 256.0];
        let top_right = [256.0, 0.0, 256.0, 0.0, 0.0, 256.0];
        let bottom = [0.0, 256.0, 512.0, 0.0, 0.0, 256.0];
        assert!(retained_tiles_cover_viewport(
            &[
                source_tile(top_left, 0),
                source_tile(top_right, 0),
                source_tile(bottom, 0),
            ],
            viewport
        ));

        let letterboxed = PlaneViewport::new(
            Plane::Xy,
            0,
            [512.0, 512.0],
            [512, 256, 1],
            [1.0; 3],
            [256.0, 128.0, 0.0],
            1.0,
        )
        .unwrap();
        let image = [0.0, 0.0, 512.0, 0.0, 0.0, 256.0];
        assert!(retained_tiles_cover_viewport(
            &[source_tile(image, 0)],
            letterboxed
        ));
    }
}
