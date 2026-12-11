//! Shared raw-plane planning, cache, and transport pipeline.
mod model;
mod reslice;
mod warp;

use model::{PlaneChannelDisplayKey, PlaneLabelDisplayKey};
pub(in crate::app) use warp::{magnitude_tint, set_magnitude_tint};
pub(in crate::app) use model::{
    PlaneDisplayKey, RawLabelLayer, RawLabelPresentation, RawLabelPresentationKey, RawPlaneContent,
    RawPlaneSceneTag, RawPlaneState, RawPlaneTile, RawTextureKey, RawTextureValues, RawWarpField,
    RawWarpLevel, RawWarpSpec,
};

use crate::app::core::plane_support::label_supports_plane;
use crate::app::services::http_client::{
    get_content_route_array_buffer, get_route_bytes, post_route, post_route_array_buffer,
};
use crate::app::services::plane_viewport::PlaneViewport;
use crate::app::services::source_decode_worker::{
    decode_in_worker, worker_decode_enabled, SourceDecodeAuthority, WORKER_MIN_WIRE_BYTES,
};
use crate::lifecycle::CancellationToken;
use crate::plane_loading::{
    plan_content_batches, plane_transport_crops, ContentGroupKey, DecodedResource, RawChunkCache,
    RawChunkKey, RawChunkRequest, SourcePlanKey,
};
use crate::plane_loading::{RawLabelTileCache, RawLabelTileKey, RawSourcePlanCache};
use crate::plane_mapping::{pyramid_level_matching_reference, PlaneLayerMapping};
use crate::transport::render::raw_plane_channel_enabled;
use crate::transport::retry::TransportRetryState;
use futures::StreamExt;
use newvolim_cache::{FetchFailure, FetchFailureKind, FetchOutcome};
use newvolim_protocol::decode_source_chunks_binary as source_chunks_from_le_bytes;
use newvolim_protocol::OrthogonalPlane as Plane;
use newvolim_protocol::{SourcePlaneChunksRequest, TileDisplayRecipe};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::rc::Rc;
use std::sync::Arc;

const MAX_DECODE_TELEMETRY_SAMPLES: usize = 240;
const WORKER_DECODE_THRESHOLD_MS: f64 = 4.0;

#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::app) struct RawPlaneTransportDiagnostics {
    plan_builds: u64,
    tile_descriptor_allocations: u64,
    replies: u64,
    wire_bytes: u64,
    browser_to_wasm_copy_bytes: u64,
    scalar_copy_bytes: u64,
    decoded_chunks: u64,
    decode_over_4ms: u64,
    worker_decodes: u64,
    worker_wire_bytes: u64,
    max_worker_wall_ms: f64,
    worker_wall_ms: VecDeque<f64>,
    max_decode_ms: f64,
    decode_ms: VecDeque<f64>,
    /// B-spline warp planning: builds, planned boxes, emitted tiles, incomplete builds, last
    /// planning wall time and the last error, if any.
    warp_builds: u64,
    warp_layers: u64,
    warp_boxes: u64,
    warp_tiles: u64,
    warp_incomplete: u64,
    warp_plan_ms: f64,
    /// Last warp pass: boxes from the decoded cache, cropped from fetched chunks, missing;
    /// chunk fetches needed and requested.
    pub(super) warp_pass: [u64; 5],
    warp_last_error: Option<String>,
    /// `instance:visible:deformed` of the layers the last warp build saw.
    warp_seen_layers: Vec<String>,
    /// Oblique (tilted-layer) reslice passes: the last pass's visible tiles across its layers and
    /// the tiles it kept, and the visible tiles dropped by the per-pane guard over all passes
    /// (0 unless many layers overlap pathologically; browser tests assert it).
    pub(super) reslice_pass: [u64; 2],
    pub(super) reslice_dropped_tiles: u64,
}

impl Default for RawPlaneTransportDiagnostics {
    fn default() -> Self {
        Self {
            plan_builds: 0,
            tile_descriptor_allocations: 0,
            replies: 0,
            wire_bytes: 0,
            browser_to_wasm_copy_bytes: 0,
            scalar_copy_bytes: 0,
            decoded_chunks: 0,
            decode_over_4ms: 0,
            worker_decodes: 0,
            worker_wire_bytes: 0,
            max_worker_wall_ms: 0.0,
            worker_wall_ms: VecDeque::new(),
            max_decode_ms: 0.0,
            decode_ms: VecDeque::new(),
            warp_builds: 0,
            warp_layers: 0,
            warp_boxes: 0,
            warp_tiles: 0,
            warp_incomplete: 0,
            warp_plan_ms: 0.0,
            warp_pass: [0; 5],
            warp_last_error: None,
            warp_seen_layers: Vec::new(),
            reslice_pass: [0; 2],
            reslice_dropped_tiles: 0,
        }
    }
}

impl RawPlaneTransportDiagnostics {
    fn record_warp(
        &mut self,
        layers: usize,
        boxes: usize,
        tiles: usize,
        complete: bool,
        plan_ms: f64,
        error: Option<String>,
    ) {
        self.warp_builds = self.warp_builds.saturating_add(1);
        self.warp_layers = layers as u64;
        self.warp_boxes = boxes as u64;
        self.warp_tiles = tiles as u64;
        self.warp_incomplete += u64::from(!complete);
        self.warp_plan_ms = plan_ms;
        if error.is_some() {
            self.warp_last_error = error;
        }
    }

    fn record_plan(&mut self) {
        self.plan_builds = self.plan_builds.saturating_add(1);
    }

    fn record_tile_descriptors(&mut self, count: usize) {
        self.tile_descriptor_allocations = self
            .tile_descriptor_allocations
            .saturating_add(count as u64);
    }

    fn record_decode(
        &mut self,
        wire_bytes: usize,
        decoded_bytes: usize,
        decoded_chunks: usize,
        elapsed_ms: f64,
        worker: bool,
    ) {
        self.replies = self.replies.saturating_add(1);
        self.wire_bytes = self.wire_bytes.saturating_add(wire_bytes as u64);
        // The synchronous path copies the wire ArrayBuffer into Wasm before RZC1 makes aligned
        // scalar vectors. The worker path transfers the wire buffer and copies only the final
        // typed scalar arrays into UI-thread Wasm memory.
        let ui_thread_copy = if worker { decoded_bytes } else { wire_bytes };
        self.browser_to_wasm_copy_bytes = self
            .browser_to_wasm_copy_bytes
            .saturating_add(ui_thread_copy as u64);
        self.scalar_copy_bytes = self.scalar_copy_bytes.saturating_add(decoded_bytes as u64);
        self.decoded_chunks = self.decoded_chunks.saturating_add(decoded_chunks as u64);
        if worker {
            self.worker_decodes = self.worker_decodes.saturating_add(1);
            self.worker_wire_bytes = self.worker_wire_bytes.saturating_add(wire_bytes as u64);
            self.max_worker_wall_ms = self.max_worker_wall_ms.max(elapsed_ms);
            self.worker_wall_ms.push_back(elapsed_ms);
            if self.worker_wall_ms.len() > MAX_DECODE_TELEMETRY_SAMPLES {
                self.worker_wall_ms.pop_front();
            }
        } else {
            if elapsed_ms > WORKER_DECODE_THRESHOLD_MS {
                self.decode_over_4ms = self.decode_over_4ms.saturating_add(1);
            }
            self.max_decode_ms = self.max_decode_ms.max(elapsed_ms);
            self.decode_ms.push_back(elapsed_ms);
            if self.decode_ms.len() > MAX_DECODE_TELEMETRY_SAMPLES {
                self.decode_ms.pop_front();
            }
        }
    }
}

thread_local! {
    static TRANSPORT_DIAGNOSTICS: RefCell<RawPlaneTransportDiagnostics> =
        RefCell::new(RawPlaneTransportDiagnostics::default());
    static DECODE_AUTHORITY_NONCE: Cell<u64> = const { Cell::new(1) };
}

fn next_decode_authority_nonce() -> u64 {
    DECODE_AUTHORITY_NONCE.with(|nonce| {
        let current = nonce.get();
        nonce.set(current.wrapping_add(1).max(1));
        current
    })
}

/// Warped boxes the latest warp pass could not draw yet (progress signal for fetch loops).
fn last_warp_missing() -> u64 {
    TRANSPORT_DIAGNOSTICS.with(|diagnostics| diagnostics.borrow().warp_pass[2])
}

pub(in crate::app) fn raw_plane_transport_diagnostics() -> RawPlaneTransportDiagnostics {
    TRANSPORT_DIAGNOSTICS.with(|diagnostics| diagnostics.borrow().clone())
}

fn record_source_decode(
    wire_bytes: usize,
    chunks: &[newvolim_protocol::SourceChunkValues],
    elapsed_ms: f64,
    worker: bool,
) {
    let decoded_bytes = chunks
        .iter()
        .map(newvolim_protocol::SourceChunkValues::byte_len)
        .sum::<usize>();
    TRANSPORT_DIAGNOSTICS.with(|diagnostics| {
        diagnostics.borrow_mut().record_decode(
            wire_bytes,
            decoded_bytes,
            chunks.len(),
            elapsed_ms,
            worker,
        );
    });
}

fn decode_clock_ms() -> f64 {
    #[cfg(target_arch = "wasm32")]
    {
        return web_sys::window()
            .and_then(|window| window.performance())
            .map_or(0.0, |performance| performance.now());
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        use std::sync::OnceLock;
        use std::time::Instant;
        static STARTED: OnceLock<Instant> = OnceLock::new();
        STARTED.get_or_init(Instant::now).elapsed().as_secs_f64() * 1_000.0
    }
}

/// Shared centre-first policy for intensity chunks and label tiles. Payload planning/decoding
/// remains format-specific; batching and concurrency do not.
#[derive(Clone, Copy)]
struct ProgressivePlaneFetchPolicy {
    concurrency: usize,
}

const MAX_FULL_CHUNK_OVERFETCH: u64 = 4;

impl ProgressivePlaneFetchPolicy {
    const SHARED: Self = Self { concurrency: 8 };
    fn count(self, available: usize, limit: Option<usize>) -> usize {
        limit.unwrap_or(available).min(available)
    }
}

/// One slice pane as a 2-D camera: the slice image is placed so the session's focus sits at
/// the pane's centre at the pane's zoom; drag pans (moving the focus, hence the other panes'
/// cuts). Wheel zoom defaults to that shared centre and can optionally anchor at the pointer.
/// The crosshair is implicit — the centre — and not drawn.
pub(in crate::app) fn raw_plane_display_key(state: &RawPlaneState) -> PlaneDisplayKey {
    let channels = state
        .layers
        .iter()
        .flat_map(|layer| {
            let placement = layer.canonical_placement();
            layer.channels.iter().map(move |channel| {
                let window = state
                    .windows
                    .get(&(layer.layer_id, channel.source_index))
                    .copied()
                    .unwrap_or([channel.window_start, channel.window_end]);
                PlaneChannelDisplayKey {
                    layer_id: layer.layer_id,
                    instance_id: layer.instance_id.clone(),
                    dataset_id: layer.dataset_id.clone(),
                    publication: layer.publication,
                    source_revision: layer.source_revision.clone(),
                    source_index: channel.source_index,
                    visible: layer.visible,
                    enabled: channel.enabled,
                    color: channel.color_srgb,
                    window: window.map(f64::to_bits),
                    opacity: channel.opacity.to_bits(),
                    inverted: channel.inverted,
                    rotation: placement.rotation_xyzw.map(f64::to_bits),
                    translation: placement.translation_xyz.map(f64::to_bits),
                    deformation_revision: layer
                        .deformation
                        .as_ref()
                        .map(|deformation| deformation.revision),
                    deformation_bound: layer.deformation.as_ref().and_then(|deformation| {
                        let margin = crate::plane_warp::planning_margin_for(
                            (&layer.instance_id, &layer.dataset_id, deformation.revision),
                            &deformation.field,
                        )?;
                        let axis = |d: usize| margin.axes[d].map_or(u64::MAX, |axis| axis as u64);
                        Some([
                            axis(0),
                            axis(1),
                            axis(2),
                            margin.micrometres[0].to_bits(),
                            margin.micrometres[1].to_bits(),
                            margin.micrometres[2].to_bits(),
                        ])
                    }),
                }
            })
        })
        .collect();
    let labels = state
        .labels
        .iter()
        .map(|layer| {
            let mut selected = layer.selected.iter().copied().collect::<Vec<_>>();
            selected.sort_unstable();
            let mut hovered = layer.hovered.iter().copied().collect::<Vec<_>>();
            hovered.sort_unstable();
            PlaneLabelDisplayKey {
                name: layer.summary.name.clone(),
                content_revision: layer.summary.content_revision.clone(),
                shape_xyz: layer.summary.shape_xyz,
                levels: layer.summary.levels.clone(),
                opacity: layer.opacity.to_bits(),
                outline: layer.outline,
                isolate: layer.isolate,
                selected,
                hovered,
                color_domain: layer.color_domain.clone(),
                identity_generation: layer
                    .identity_generation
                    .as_ref()
                    .map(|generation| {
                        generation
                            .0
                            .iter()
                            .map(|part| (part.relation.clone(), part.revision))
                            .collect()
                    })
                    .unwrap_or_default(),
            }
        })
        .collect::<Vec<_>>();
    PlaneDisplayKey {
        channels,
        labels,
        label_content_revision: state.label_content_revision,
        label_presentation_revision: state.label_presentation_revision,
        warp_magnitude: magnitude_tint().to_bits(),
    }
}

/// Until every preferred-level source chunk is ready, retain the previous complete intensity
/// image underneath the native tiles that have arrived. Labels are emitted only from the current
/// build so their alpha is never applied twice.
pub(in crate::app) fn progressive_raw_plane_tiles(
    fallback: Option<&[RawPlaneTile]>,
    preferred: &[RawPlaneTile],
    complete: bool,
) -> Vec<RawPlaneTile> {
    if complete || fallback.is_none() {
        return preferred.to_vec();
    }
    let mut intensity = fallback
        .unwrap()
        .iter()
        .filter(|tile| !matches!(tile.values, RawTextureValues::Label(_)))
        .cloned()
        .collect::<Vec<_>>();
    let mut labels = Vec::new();
    // Keyed lookup: a linear scan per tile was quadratic in the tile count (~40 s of a
    // 23-instance view load).
    let mut positions = HashMap::with_capacity(intensity.len());
    for (index, tile) in intensity.iter().enumerate() {
        positions.entry(tile.key.clone()).or_insert(index);
    }
    for tile in preferred {
        if matches!(tile.values, RawTextureValues::Label(_)) {
            labels.push(tile.clone());
        } else if let Some(&index) = positions.get(&tile.key) {
            // Exact cache identities represent the same scalar footprint. Replacing instead of
            // appending prevents opacity/LUT blending the same source values twice.
            intensity[index] = tile.clone();
        } else {
            positions.insert(tile.key.clone(), intensity.len());
            intensity.push(tile.clone());
        }
    }
    // A smaller level number is finer. Draw coarse coverage first so it can fill holes, then
    // retain the finest resident data on top while the preferred target is incomplete. Equal
    // levels keep their stable fallback/preferred order.
    intensity.sort_by(|left, right| {
        let level = |tile: &RawPlaneTile| match &tile.key {
            RawTextureKey::Source { chunk, .. } => chunk.level(),
            RawTextureKey::Label { .. } => 0,
        };
        level(right).cmp(&level(left))
    });
    let mut output = intensity;
    output.extend(labels);
    output
}

/// Reapply the current browser-side LUT to reusable intensity tiles. Geometry and immutable
/// source values stay untouched; labels have a parallel presentation-only restyle path below.
pub(in crate::app) fn restyle_raw_plane_intensity_tiles(
    state: &RawPlaneState,
    tiles: &mut [RawPlaneTile],
) {
    // One field resource per layer per pass (a pass restyles every warped tile; rebuilding the
    // control-grid array per tile dominated knot drags with many boxes).
    let mut fields: std::collections::HashMap<u64, Option<Arc<RawWarpField>>> = Default::default();
    for tile in tiles {
        let RawTextureKey::Source { chunk, .. } = &tile.key else {
            continue;
        };
        let Some(layer) = state.layers.iter().find(|layer| {
            layer.dataset_id == chunk.source_identity().dataset_id.as_str()
                && layer.publication == chunk.source_identity().publication
                && layer.source_revision == chunk.source_identity().source_revision
                && layer.instance_id == chunk.source_identity().layer_instance
        }) else {
            continue;
        };
        let Some(channel) = layer
            .channels
            .iter()
            .find(|channel| channel.source_index == chunk.source_index())
        else {
            continue;
        };
        let window = state
            .windows
            .get(&(layer.layer_id, channel.source_index))
            .copied()
            .unwrap_or([channel.window_start, channel.window_end]);
        tile.window = [window[0] as f32, window[1] as f32];
        tile.color = channel.color_srgb.map(|value| f32::from(value) / 255.0);
        tile.opacity = channel.opacity;
        tile.inverted = channel.inverted;
        if let Some(spec) = tile.warp.as_mut() {
            // Planned boxes stay valid within the quantised bound (part of content identity);
            // a knot edit or tint change only swaps these presentation inputs.
            let key = warp::field_key(layer);
            let current = spec.field.as_ref().map(|value| value.key.split('|').next().unwrap_or_default().to_owned());
            let field = if current == key {
                spec.field.clone()
            } else {
                let full = fields.entry(layer.layer_id).or_insert_with(|| warp::field_resource(layer)).clone();
                warp::field_for_pane(full, spec.phys_origin, spec.phys_h, spec.phys_v)
            };
            let magnitude_um = magnitude_tint();
            if spec.field.as_ref().map(|value| &value.key) != field.as_ref().map(|value| &value.key)
                || spec.magnitude_um != magnitude_um
            {
                let mut next = spec.as_ref().clone();
                next.field = field;
                next.magnitude_um = magnitude_um;
                *spec = Arc::new(next);
            }
        }
    }
}

fn raw_label_presentation(state: &RawPlaneState, layer: &RawLabelLayer) -> RawLabelPresentation {
    let mut selected = layer.selected.iter().copied().collect::<Vec<_>>();
    selected.sort_unstable();
    let mut hovered = layer.hovered.iter().copied().collect::<Vec<_>>();
    hovered.sort_unstable();
    RawLabelPresentation {
        key: RawLabelPresentationKey {
            tab_id: state.tab_id.clone(),
            label: layer.summary.name.clone(),
            revision: state.label_presentation_revision,
        },
        selected: selected.into(),
        hovered: hovered.into(),
        isolate: layer.isolate,
    }
}

/// Replace only mutable label style/identity lookup state. The immutable tile key and ID words
/// remain untouched, so selection, hover, isolation, opacity and outline cannot trigger uploads.
pub(in crate::app) fn restyle_raw_plane_label_tiles(
    state: &RawPlaneState,
    tiles: &mut [RawPlaneTile],
) {
    for tile in tiles {
        let RawTextureKey::Label { tile: key } = &tile.key else {
            continue;
        };
        let Some(layer) = state
            .labels
            .iter()
            .find(|layer| layer.summary.name == key.label)
        else {
            continue;
        };
        tile.opacity = layer.opacity;
        tile.outline = layer.outline;
        tile.label_presentation = Some(raw_label_presentation(state, layer));
    }
}

pub(in crate::app) fn reproject_raw_plane_tiles(
    state: &RawPlaneState,
    plane: Plane,
    cut: u32,
    pane_size: [u32; 2],
    tiles: &mut [RawPlaneTile],
) {
    let Some(viewport) = PlaneViewport::new(
        plane,
        cut,
        pane_size.map(f64::from),
        state.shape_xyz,
        state.spacing_xyz,
        state.focus,
        state.zoom,
    ) else {
        return;
    };
    for tile in tiles {
        tile.screen_frame = viewport.project_frame(tile.world_frame);
    }
}

/// Affine mapping from reference-plane voxel coordinates to backing-buffer pixels. Retained GPU
/// scenes keep immutable world-space tile frames; warm camera motion sends only this transform.
pub(in crate::app) fn raw_plane_camera_frame(
    state: &RawPlaneState,
    plane: Plane,
    cut: u32,
    pane_size: [u32; 2],
) -> Option<[f32; 6]> {
    PlaneViewport::new(
        plane,
        cut,
        pane_size.map(f64::from),
        state.shape_xyz,
        state.spacing_xyz,
        state.focus,
        state.zoom,
    )
    .map(|viewport| viewport.project_frame([0.0, 0.0, 1.0, 0.0, 0.0, 1.0]))
}

pub(in crate::app) async fn build_raw_plane_tiles(
    state: RawPlaneState,
    plane: Plane,
    cut: u32,
    pane_size: [u32; 2],
    level: usize,
    texture_resident: &dyn Fn(&RawTextureKey) -> bool,
    fetch_missing: bool,
    fetch_limit: Option<usize>,
    transport_generation: u64,
    cancellation: &CancellationToken,
    on_retry: &dyn Fn(),
) -> Result<RawPlaneBuild, String> {
    TRANSPORT_DIAGNOSTICS.with(|diagnostics| diagnostics.borrow_mut().record_plan());
    cancellation.check()?;
    if let Some(owner) = state.owner_token.as_ref() {
        owner.check()?;
    }
    let dataset = state.dataset.clone();
    let shape0 = state.shape_xyz;
    if state.pyramid_shapes_xyz.is_empty() {
        return Err("image pyramid metadata is not loaded".into());
    }
    let [width, height] = pane_size;
    if width == 0 || height == 0 {
        return Err("image pane has no drawable extent".into());
    }
    let layers = state.layers.clone();
    let visible = layers
        .iter()
        .filter(|layer| layer.visible)
        .collect::<Vec<_>>();
    if visible.is_empty() {
        return Ok(RawPlaneBuild {
            width,
            height,
            tiles: Vec::new(),
            desired: Vec::new(),
            complete: true,
            pending: 0,
        });
    }
    let levels = visible
        .iter()
        .map(|layer| {
            level.min(
                layer
                    .storage
                    .as_ref()
                    .map_or(level, |value| value.levels.saturating_sub(1) as usize),
            ) as u32
        })
        .collect::<Vec<_>>();
    let authorities = crate::transport::render::layer_source_authorities(&layers, state.timepoint)?;
    let plan_key = SourcePlanKey::new(
        &state.origin,
        &dataset,
        &state.source_revision,
        state.timepoint,
        levels.clone(),
        &layers,
    );
    // End the RefCell borrow before a cache miss awaits the network. The three plane effects
    // start together; retaining the match scrutinee's temporary borrow across this `await` makes
    // the other panes panic even though JavaScript executes them on one thread.
    let plan = loop {
        if let Some(plan) = state.source_plan_cache.get(&plan_key) {
            break plan;
        }
        if let Some(claim) = state.source_plan_cache.claim(plan_key.clone()) {
            let recipe = TileDisplayRecipe::from_layers(&layers, &state.windows);
            let target = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::PortableSourcePlan,
            >(
                &state.origin,
                &newvolim_api_contracts::endpoints::DatasetPath {
                    dataset: dataset.clone(),
                },
                &newvolim_protocol::NoParameters {},
            )?;
            let body =
                newvolim_protocol::ScenePlanRequest::new(newvolim_protocol::ScenePlanParameters {
                    authorities: authorities.clone(),
                    recipe: Some(recipe),
                    width,
                    height,
                    timepoint: Some(state.timepoint),
                    orbit_x: 0,
                    orbit_y: 0,
                    zoom: 1.0,
                    orientation: None,
                    focus_xyz: None,
                    levels: Some(levels.clone()),
                    excluded_channels: None,
                    isosurfaces: None,
                })?;
            let mut retry = TransportRetryState::with_jitter_seed(
                state.timepoint ^ (width.rotate_left(7)) ^ height.rotate_left(13),
            );
            let fetched: newvolim_residency::SourcePlan = loop {
                match post_route(&target, &body).await {
                    Ok(fetched) => break fetched,
                    Err(error) => {
                        let failure = error.fetch_failure();
                        if let Some(delay) = error.retry_delay(&mut retry) {
                            on_retry();
                            gloo_timers::future::TimeoutFuture::new(delay).await;
                            cancellation.check()?;
                            continue;
                        }
                        let failure = if failure.kind == FetchFailureKind::Retryable {
                            FetchFailure::permanent(format!(
                                "{} after {} bounded attempts",
                                failure.message,
                                retry.attempts() + 1
                            ))
                        } else {
                            failure
                        };
                        let message = failure.message.clone();
                        claim.fail(failure);
                        return Err(message);
                    }
                }
            };
            let returned = fetched
                .layers
                .iter()
                .map(|layer| newvolim_protocol::LayerSourceAuthority {
                    layer_id: layer.layer_id,
                    source: layer.source.clone(),
                })
                .collect::<Vec<_>>();
            if returned != authorities {
                let message = "source plan authority differs from the requested layer set";
                claim.fail(FetchFailure::permanent(message));
                return Err(message.into());
            }
            let fetched = Arc::new(fetched);
            // The source plan is immutable under `plan_key`. A pane reconciliation may supersede
            // this particular subscriber while the HTTP request is in flight, but throwing the
            // successful result away makes every replacement pane issue the identical request.
            // Publish to the shared cache first; only then honour subscriber cancellation before
            // using the plan. The authority comparison above prevents a stale/mismatched response
            // from ever entering the cache.
            claim.complete(fetched.clone());
            cancellation.check()?;
            break fetched;
        }
        match state.source_plan_cache.wait(plan_key.clone()).await {
            FetchOutcome::Ready => {}
            FetchOutcome::Failed(failure)
                if matches!(
                    failure.kind,
                    FetchFailureKind::Retryable | FetchFailureKind::Cancelled
                ) =>
            {
                cancellation.check()?;
                on_retry();
            }
            FetchOutcome::Failed(failure) => return Err(failure.message),
        }
    };
    let (h_axis, v_axis, cut_axis) = plane.axes();
    let focus = state.focus;
    let viewport = PlaneViewport::new(
        plane,
        cut,
        [f64::from(width), f64::from(height)],
        shape0,
        state.spacing_xyz,
        focus,
        state.zoom,
    )
    .ok_or("invalid plane viewport")?;
    let world_bounds = viewport.unclipped_bounds();
    let cache = state.cache.clone();
    let reference_transform = layers
        .iter()
        .find(|layer| layer.instance_id == "primary" || layer.layer_id == 0)
        .or_else(|| layers.first())
        .map(|layer| layer.transform)
        .ok_or("source plan has no reference image")?;
    let mut mappings = HashMap::new();
    let mut oblique = std::collections::HashSet::<u64>::new();
    for layer in &plan.layers {
        let Some(display_layer) = layers.iter().find(|value| value.layer_id == layer.layer_id)
        else {
            continue;
        };
        if warp::is_warped(display_layer) {
            // Drawn by the GPU warp path below for any pane orientation.
            continue;
        }
        let mapping = PlaneLayerMapping::new(reference_transform, layer.voxel_to_world)
            .ok_or_else(|| format!("image {} has a singular calibration", display_layer.name))?;
        let mapped = mapping.source_plane_bounds(plane, world_bounds, f64::from(cut) + 0.5);
        let (source_bounds, source_cut) = match mapped {
            Ok(mapped) => mapped,
            Err(_) => {
                // This layer's placement tilts it through the plane: only it is resliced (below);
                // every other layer keeps the ordinary thin-plane path.
                oblique.insert(layer.layer_id);
                continue;
            }
        };
        mappings.insert(layer.layer_id, (mapping, source_bounds, source_cut));
    }
    let mut desired = Vec::<RawChunkRequest>::new();
    let mut needed = Vec::<RawChunkRequest>::new();
    for layer in &plan.layers {
        let Some((mapping, mapped_bounds, mapped_cut)) = mappings.get(&layer.layer_id).copied()
        else {
            continue;
        };
        let dims = layer.dimensions_xyz;
        let chunks = layer.chunk_shape_xyz;
        if mapped_cut < 0.0 || mapped_cut >= f64::from(dims[cut_axis]) {
            continue;
        }
        let source_cut = mapped_cut.floor() as u32;
        // The pane's thick slab, as slices of this layer's level before/after its cut. The
        // reference slab edges are mapped through the layer placement, so scale differs freely.
        let slab = (!state.slab.is_single()).then(|| {
            let (before, after) = state.slab.extent_before_after();
            let edge = |reference_cut: f64| {
                let mut point = focus;
                point[cut_axis] = reference_cut;
                mapping.reference_to_source(point)[cut_axis]
            };
            let low = edge(f64::from(cut) + 0.5 - f64::from(before));
            let high = edge(f64::from(cut) + 0.5 + f64::from(after));
            let (low, high) = (low.min(high), low.max(high));
            let centre = f64::from(source_cut) + 0.5;
            newvolim_protocol::SourceSlabRange {
                reduction: state.slab.reduction,
                before: (centre - low).round().clamp(0.0, f64::from(newvolim_protocol::MAX_PLANE_SLAB_SLICES / 2)) as u32,
                after: (high - centre).round().clamp(0.0, f64::from(newvolim_protocol::MAX_PLANE_SLAB_SLICES / 2)) as u32,
            }
        }).filter(|slab| !slab.is_single());
        // Chunks along the cut axis that the slab reaches; occupancy must consider all of them.
        let slab_chunk_range = {
            let low = source_cut.saturating_sub(slab.map_or(0, |slab| slab.before));
            let high = source_cut
                .saturating_add(slab.map_or(0, |slab| slab.after))
                .min(dims[cut_axis].saturating_sub(1));
            (low / chunks[cut_axis], high / chunks[cut_axis])
        };
        let source_bounds = [
            mapped_bounds[0].floor().clamp(0.0, f64::from(dims[h_axis])) as u32,
            mapped_bounds[1].floor().clamp(0.0, f64::from(dims[v_axis])) as u32,
            mapped_bounds[2].ceil().clamp(0.0, f64::from(dims[h_axis])) as u32,
            mapped_bounds[3].ceil().clamp(0.0, f64::from(dims[v_axis])) as u32,
        ];
        if source_bounds[2] <= source_bounds[0] || source_bounds[3] <= source_bounds[1] {
            continue;
        }
        let mut minimum = [0_u32; 3];
        let mut maximum = [0_u32; 3];
        minimum[h_axis] = source_bounds[0] / chunks[h_axis];
        minimum[v_axis] = source_bounds[1] / chunks[v_axis];
        minimum[cut_axis] = source_cut / chunks[cut_axis];
        maximum[h_axis] = source_bounds[2].saturating_sub(1) / chunks[h_axis];
        maximum[v_axis] = source_bounds[3].saturating_sub(1) / chunks[v_axis];
        maximum[cut_axis] = minimum[cut_axis];
        // Cull instances with no stored chunk in the visible slab before enumerating chunks.
        let (mut slab_minimum, mut slab_maximum) = (minimum, maximum);
        slab_minimum[cut_axis] = slab_chunk_range.0;
        slab_maximum[cut_axis] = slab_chunk_range.1;
        if layer.occupancy.as_ref().is_some_and(|occupancy| {
            layer.channels.iter().all(|channel| {
                !occupancy.may_intersect(channel.source_index, slab_minimum, slab_maximum)
            })
        }) {
            continue;
        }
        let counts = std::array::from_fn::<_, 3, _>(|axis| dims[axis].div_ceil(chunks[axis]));
        let visible_area = u64::from(source_bounds[2] - source_bounds[0])
            * u64::from(source_bounds[3] - source_bounds[1]);
        let chunk_plane_area = u64::from(chunks[h_axis]) * u64::from(chunks[v_axis]);
        let use_subtiles = chunk_plane_area > visible_area.saturating_mul(MAX_FULL_CHUNK_OVERFETCH)
            && (chunks[h_axis] > crate::plane_loading::HIGH_ZOOM_SUBTILE_EDGE
                || chunks[v_axis] > crate::plane_loading::HIGH_ZOOM_SUBTILE_EDGE);
        for z in minimum[2]..=maximum[2] {
            for y in minimum[1]..=maximum[1] {
                for x in minimum[0]..=maximum[0] {
                    let xyz = [x, y, z];
                    let chunk_index = x + counts[0] * (y + counts[1] * z);
                    let chunk_origin_h = xyz[h_axis] * chunks[h_axis];
                    let chunk_origin_v = xyz[v_axis] * chunks[v_axis];
                    let chunk_extent_h =
                        chunks[h_axis].min(dims[h_axis].saturating_sub(chunk_origin_h));
                    let chunk_extent_v =
                        chunks[v_axis].min(dims[v_axis].saturating_sub(chunk_origin_v));
                    let crops = plane_transport_crops(
                        [chunk_origin_h, chunk_origin_v],
                        [chunk_extent_h, chunk_extent_v],
                        source_bounds,
                        use_subtiles,
                    );
                    for crop_uv in crops {
                        let [region_u, region_v, region_width, region_height] =
                            crop_uv.unwrap_or([0, 0, chunk_extent_h, chunk_extent_v]);
                        for channel in &layer.channels {
                            if !raw_plane_channel_enabled(
                                &layers,
                                layer.layer_id,
                                channel.source_index,
                            ) {
                                continue;
                            }
                            // Chunks absent on disk are zero fill: nothing to fetch or draw.
                            if layer.occupancy.as_ref().is_some_and(|occupancy| {
                                (slab_chunk_range.0..=slab_chunk_range.1).all(|depth| {
                                    let mut probe = xyz;
                                    probe[cut_axis] = depth;
                                    !occupancy.may_hold_data(channel.source_index, probe)
                                })
                            }) {
                                continue;
                            }
                            let request = RawChunkRequest {
                                source: newvolim_residency::ChunkRequest {
                                    layer_id: layer.layer_id,
                                    source: layer.source.clone(),
                                    level: layer.level,
                                    source_index: channel.source_index,
                                    scalar_encoding: layer.scalar_encoding,
                                    ordinal: channel.ordinal,
                                    chunk_index,
                                    chunk_xyz: newvolim_protocol::Xyz::from(xyz),
                                },
                                chunk_origin_xyz: std::array::from_fn(|axis| {
                                    xyz[axis] * chunks[axis]
                                }),
                                chunk_extent_xyz: std::array::from_fn(|axis| {
                                    chunks[axis]
                                        .min(dims[axis].saturating_sub(xyz[axis] * chunks[axis]))
                                }),
                                plane,
                                source_cut,
                                crop_uv,
                                slab,
                                array_timepoint: layer.array_timepoint,
                                priority: {
                                    let center_h = f64::from(chunk_origin_h + region_u)
                                        + f64::from(region_width) * 0.5;
                                    let center_v = f64::from(chunk_origin_v + region_v)
                                        + f64::from(region_height) * 0.5;
                                    let source_focus = mapping.reference_to_source(focus);
                                    let focus_h = source_focus[h_axis];
                                    let focus_v = source_focus[v_axis];
                                    ((center_h - focus_h) / f64::from(chunks[h_axis].max(1)))
                                        .powi(2)
                                        + ((center_v - focus_v) / f64::from(chunks[v_axis].max(1)))
                                            .powi(2)
                                },
                            };
                            desired.push(request.clone());
                            if !cache.contains(&request) {
                                needed.push(request);
                            }
                        }
                    }
                }
            }
        }
    }
    needed.sort_by(|left, right| left.priority.total_cmp(&right.priority));
    if fetch_missing {
        let count = ProgressivePlaneFetchPolicy::SHARED.count(needed.len(), fetch_limit);
        fetch_source_chunk_requests(
            &state.origin,
            &dataset,
            &cache,
            &needed[..count],
            transport_generation,
            state.render_client,
            state.render_stream,
            cancellation,
            on_retry,
        )
        .await?;
    }
    let windows = &state.windows;
    let mut output = Vec::new();
    for layer in &plan.layers {
        let Some(display_layer) = layers.iter().find(|value| value.layer_id == layer.layer_id)
        else {
            continue;
        };
        let dims = layer.dimensions_xyz;
        let chunks = layer.chunk_shape_xyz;
        let Some((mapping, _, mapped_cut)) = mappings.get(&layer.layer_id).copied() else {
            continue;
        };
        if mapped_cut < 0.0 || mapped_cut >= f64::from(dims[cut_axis]) {
            continue;
        }
        let source_cut = mapped_cut.floor() as u32;
        for channel in &layer.channels {
            let Some(display) = display_layer
                .channels
                .iter()
                .find(|value| value.source_index as u32 == channel.source_index && value.enabled)
            else {
                continue;
            };
            for request in desired.iter().filter(|request| {
                request.source.layer_id == layer.layer_id
                    && request.source.source_index == channel.source_index
                    && request.source.level == layer.level
            }) {
                let xyz = request.source.chunk_xyz;
                let mut origin = std::array::from_fn::<_, 3, _>(|axis| xyz.0[axis] * chunks[axis]);
                let mut extent = std::array::from_fn::<_, 3, _>(|axis| {
                    chunks[axis].min(dims[axis].saturating_sub(origin[axis]))
                });
                if let Some([u, v, region_width, region_height]) = request.crop_uv {
                    origin[h_axis] += u;
                    origin[v_axis] += v;
                    extent[h_axis] = region_width;
                    extent[v_axis] = region_height;
                }
                let source_point = |u: f64, v: f64| {
                    let mut point = [0.0; 3];
                    point[h_axis] = u;
                    point[v_axis] = v;
                    point[cut_axis] = f64::from(source_cut) + 0.5;
                    mapping.source_to_reference(point)
                };
                let p0 = source_point(f64::from(origin[h_axis]), f64::from(origin[v_axis]));
                let pu = source_point(
                    f64::from(origin[h_axis] + extent[h_axis]),
                    f64::from(origin[v_axis]),
                );
                let pv = source_point(
                    f64::from(origin[h_axis]),
                    f64::from(origin[v_axis] + extent[v_axis]),
                );
                let world_frame = [
                    p0[h_axis],
                    p0[v_axis],
                    pu[h_axis] - p0[h_axis],
                    pu[v_axis] - p0[v_axis],
                    pv[h_axis] - p0[h_axis],
                    pv[v_axis] - p0[v_axis],
                ];
                let screen_frame = viewport.project_frame(world_frame).map(f64::from);
                let screen_points = [
                    [screen_frame[0], screen_frame[1]],
                    [
                        screen_frame[0] + screen_frame[2],
                        screen_frame[1] + screen_frame[3],
                    ],
                    [
                        screen_frame[0] + screen_frame[4],
                        screen_frame[1] + screen_frame[5],
                    ],
                    [
                        screen_frame[0] + screen_frame[2] + screen_frame[4],
                        screen_frame[1] + screen_frame[3] + screen_frame[5],
                    ],
                ];
                let outside = screen_points.iter().all(|point| point[0] <= 0.0)
                    || screen_points.iter().all(|point| point[1] <= 0.0)
                    || screen_points
                        .iter()
                        .all(|point| point[0] >= f64::from(width))
                    || screen_points
                        .iter()
                        .all(|point| point[1] >= f64::from(height));
                if outside {
                    continue;
                }
                let Some(DecodedResource::PlaneFragment {
                    id: fragment_id,
                    values: source_values,
                }) = cache.get_resource(&request)
                else {
                    continue;
                };
                let chunk_index = request.source.chunk_index;
                let local_cut = source_cut - origin[cut_axis];
                let expected = extent[h_axis] as usize * extent[v_axis] as usize;
                if source_values.len() != expected {
                    return Err(format!(
                        "decoded plane chunk {chunk_index} has {} values, expected {expected}",
                        source_values.len()
                    ));
                }
                let values = RawTextureValues::Source(source_values);
                let window = windows
                    .get(&(layer.layer_id, display.source_index))
                    .copied()
                    .unwrap_or([display.window_start, display.window_end]);
                output.push(RawPlaneTile {
                    layer_id: layer.layer_id,
                    key: RawTextureKey::Source {
                        chunk: fragment_id.into(),
                        local_cut,
                    },
                    values,
                    width: extent[h_axis],
                    height: extent[v_axis],
                    world_frame,
                    screen_frame: screen_frame.map(|value| value as f32),
                    window: [window[0] as f32, window[1] as f32],
                    color: display.color_srgb.map(|value| f32::from(value) / 255.0),
                    opacity: display.opacity,
                    inverted: display.inverted,
                    uv_rect: [0.0, 0.0, 1.0, 1.0],
                    outline: false,
                    label_presentation: None,
                    warp: None,
                });
            }
        }
    }
    let mut oblique_complete = true;
    let mut oblique_missing = 0;
    if !oblique.is_empty() {
        let (tiles, complete, missing) = reslice::build(
            &state,
            &plan,
            &oblique,
            plane,
            cut,
            level,
            viewport,
            fetch_missing,
            fetch_limit,
            transport_generation,
            cancellation,
        )
        .await?;
        oblique_complete = complete;
        oblique_missing = missing;
        output.extend(tiles);
    }
    let (warped_tiles, warped_complete) = warp::build(
        &state,
        &plan,
        plane,
        cut,
        viewport,
        fetch_missing,
        fetch_limit,
        transport_generation,
        cancellation,
    )
    .await?;
    // Read right after this pane's warp pass, before another pane's pass can run.
    let warp_missing = last_warp_missing();
    output.extend(warped_tiles);
    let (label_tiles, labels_complete) = build_raw_label_tiles(
        &state,
        plane,
        cut,
        level,
        viewport,
        fetch_missing,
        fetch_limit,
        texture_resident,
        cancellation,
        on_retry,
    )
    .await?;
    output.extend(label_tiles);
    TRANSPORT_DIAGNOSTICS.with(|diagnostics| {
        diagnostics
            .borrow_mut()
            .record_tile_descriptors(output.len());
    });
    let intensity_complete = desired.iter().all(|request| cache.contains(request));
    Ok(RawPlaneBuild {
        width,
        height,
        tiles: output,
        desired,
        complete: intensity_complete && labels_complete && warped_complete && oblique_complete,
        pending: warp_missing + oblique_missing,
    })
}

/// One raw-plane acquisition pass.
pub(in crate::app) struct RawPlaneBuild {
    pub(in crate::app) width: u32,
    pub(in crate::app) height: u32,
    pub(in crate::app) tiles: Vec<RawPlaneTile>,
    pub(in crate::app) desired: Vec<RawChunkRequest>,
    pub(in crate::app) complete: bool,
    /// Warped boxes and rotated-layer tiles this pass could not draw yet: the fetch loop's
    /// progress signal besides the drawn tile count (a pass that loads blocks for a layer that is
    /// not complete yet adds no tile).
    pub(in crate::app) pending: u64,
}

async fn build_raw_label_tiles(
    state: &RawPlaneState,
    plane: Plane,
    cut: u32,
    reference_level: usize,
    viewport: PlaneViewport,
    fetch_missing: bool,
    fetch_limit: Option<usize>,
    texture_resident: &dyn Fn(&RawTextureKey) -> bool,
    cancellation: &CancellationToken,
    on_retry: &dyn Fn(),
) -> Result<(Vec<RawPlaneTile>, bool), String> {
    cancellation.check()?;
    const EDGE: u32 = 512;
    let focus = viewport.focus_xyz;
    let world_bounds = viewport.visible_bounds();
    let (h_axis, v_axis, _) = plane.axes();
    #[derive(Clone)]
    struct PlannedLabelTile {
        layer: usize,
        level_shape: [u32; 3],
        tile_u: u32,
        tile_v: u32,
        target: crate::transport::core::RouteTarget<
            newvolim_api_contracts::endpoints::LabelsRawPlaneTile,
        >,
        key: RawLabelTileKey,
        priority: f64,
    }

    let mut planned = Vec::new();
    // The outer planner rejects an empty intensity pyramid. Clamp defensively so an old
    // controller identity cannot index past refreshed metadata while its generation is retired.
    let reference_level_shape = state.pyramid_shapes_xyz
        [reference_level.min(state.pyramid_shapes_xyz.len().saturating_sub(1))];
    for (layer_index, layer) in state.labels.iter().enumerate() {
        cancellation.check()?;
        if !label_supports_plane(layer.summary.shape_xyz, plane) || layer.summary.levels.is_empty()
        {
            continue;
        }
        let level = pyramid_level_matching_reference(
            plane,
            state.shape_xyz,
            reference_level_shape,
            layer.summary.shape_xyz,
            &layer.summary.levels,
        );
        let level_shape = layer.summary.levels[level];
        let source_bounds = [
            (world_bounds[0] * f64::from(level_shape[h_axis])
                / f64::from(state.shape_xyz[h_axis].max(1)))
            .floor()
            .max(0.0) as u32,
            (world_bounds[1] * f64::from(level_shape[v_axis])
                / f64::from(state.shape_xyz[v_axis].max(1)))
            .floor()
            .max(0.0) as u32,
            (world_bounds[2] * f64::from(level_shape[h_axis])
                / f64::from(state.shape_xyz[h_axis].max(1)))
            .ceil()
            .min(f64::from(level_shape[h_axis])) as u32,
            (world_bounds[3] * f64::from(level_shape[v_axis])
                / f64::from(state.shape_xyz[v_axis].max(1)))
            .ceil()
            .min(f64::from(level_shape[v_axis])) as u32,
        ];
        if source_bounds[2] <= source_bounds[0] || source_bounds[3] <= source_bounds[1] {
            continue;
        }
        let minimum = [source_bounds[0] / EDGE, source_bounds[1] / EDGE];
        let maximum = [
            source_bounds[2].saturating_sub(1) / EDGE,
            source_bounds[3].saturating_sub(1) / EDGE,
        ];
        for tile_v in minimum[1]..=maximum[1] {
            for tile_u in minimum[0]..=maximum[0] {
                let key = RawLabelTileKey {
                    authority: state.tab_id.authority.clone(),
                    label: layer.summary.name.clone(),
                    plane: plane.index() as u8,
                    level: level as u32,
                    cut,
                    tile_u,
                    tile_v,
                    timepoint: state.timepoint,
                    content_revision: layer.summary.content_revision.clone(),
                    label_revision: state.label_content_revision,
                };
                let target = crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::LabelsRawPlaneTile,
                >(
                    &state.origin,
                    &newvolim_api_contracts::endpoints::DatasetLabelTilePath {
                        dataset: state.dataset.clone(),
                        label: layer.summary.name.clone(),
                        plane: plane.route_token().into(),
                        level,
                        cut,
                        tile_u,
                        tile_v,
                    },
                    &newvolim_protocol::LabelTileQuery {
                        content_authority: Some(newvolim_protocol::QueryValueV1(
                            newvolim_protocol::LabelContentAuthority {
                                dataset_id: state.canonical_dataset_id.clone(),
                                publication: state.publication,
                                source_revision: state.source_revision.clone(),
                                label: layer.summary.name.clone(),
                                content_revision: layer.summary.content_revision.clone(),
                            },
                        )),
                        v: 0,
                        t: state.timepoint,
                        source_revision: Some(state.source_revision.clone()),
                        label_revision: Some(state.label_content_revision),
                        outline: false,
                        selected: None,
                        selected_entity: None,
                        opacity: 1.0,
                        z: 0,
                        table: None,
                        column: None,
                        min: None,
                        max: None,
                        objects: None,
                        toggled_only: false,
                        review_revision: None,
                        segment_map_revision: None,
                        color_domain: None,
                        identity_generation: None,
                        fragments: false,
                        gate: None,
                        highlight_gate: None,
                    },
                )?;
                let center_u = (f64::from(tile_u) + 0.5) * f64::from(EDGE);
                let center_v = (f64::from(tile_v) + 0.5) * f64::from(EDGE);
                let focus_u = focus[h_axis] * f64::from(level_shape[h_axis])
                    / f64::from(state.shape_xyz[h_axis].max(1));
                let focus_v = focus[v_axis] * f64::from(level_shape[v_axis])
                    / f64::from(state.shape_xyz[v_axis].max(1));
                planned.push(PlannedLabelTile {
                    layer: layer_index,
                    level_shape,
                    tile_u,
                    tile_v,
                    target,
                    key,
                    priority: ((center_u - focus_u) / f64::from(EDGE)).powi(2)
                        + ((center_v - focus_v) / f64::from(EDGE)).powi(2),
                });
            }
        }
    }

    let mut missing = planned
        .iter()
        .filter(|tile| state.label_cache.get(&tile.key).is_none())
        .cloned()
        .collect::<Vec<_>>();
    missing.sort_by(|left, right| left.priority.total_cmp(&right.priority));
    if fetch_missing {
        let count = ProgressivePlaneFetchPolicy::SHARED.count(missing.len(), fetch_limit);
        let fetches = missing.into_iter().take(count).map(|tile| {
            let cache = state.label_cache.clone();
            let cancellation = cancellation.clone();
            async move {
                loop {
                    if cache.get(&tile.key).is_some() {
                        return Ok(());
                    }
                    if let Some(claim) = cache.claim_fetch(&tile.key) {
                        let mut retry = TransportRetryState::with_jitter_seed(
                            tile.key.tile_u ^ tile.key.tile_v.rotate_left(11) ^ tile.key.cut,
                        );
                        let bytes = loop {
                            match get_route_bytes(&tile.target).await {
                                Ok(bytes) => break bytes,
                                Err(error) => {
                                    let failure = error.fetch_failure();
                                    if let Some(delay) = error.retry_delay(&mut retry) {
                                        on_retry();
                                        gloo_timers::future::TimeoutFuture::new(delay).await;
                                        cancellation.check()?;
                                        continue;
                                    }
                                    let failure = if failure.kind == FetchFailureKind::Retryable {
                                        FetchFailure::permanent(format!(
                                            "{} after {} bounded attempts",
                                            failure.message,
                                            retry.attempts() + 1
                                        ))
                                    } else {
                                        failure
                                    };
                                    let message = failure.message.clone();
                                    claim.fail(failure);
                                    return Err(message);
                                }
                            }
                        };
                        let decoded = match newvolim_protocol::BinaryLabelTile::decode(&bytes) {
                            Ok(decoded) => decoded,
                            Err(message) => {
                                claim.fail(FetchFailure::permanent(message.clone()));
                                return Err(message);
                            }
                        };
                        claim.complete(Arc::new(decoded));
                        // The immutable response belongs to the shared cache, not to this pane
                        // epoch. Publish it first so a superseding camera can reuse it; only
                        // presentation is cancelled.
                        cancellation.check()?;
                        return Ok(());
                    }
                    match cache.wait_for_fetch(&tile.key).await {
                        FetchOutcome::Ready if cache.get(&tile.key).is_some() => return Ok(()),
                        // Completion does not pin the entry. If it was evicted before this waiter
                        // ran, loop and atomically claim/refetch it.
                        FetchOutcome::Ready => {}
                        FetchOutcome::Failed(failure)
                            if matches!(
                                failure.kind,
                                FetchFailureKind::Retryable | FetchFailureKind::Cancelled
                            ) =>
                        {
                            cancellation.check()?;
                            on_retry();
                        }
                        FetchOutcome::Failed(failure) => return Err(failure.message),
                    }
                }
            }
        });
        let outcomes = futures::stream::iter(fetches)
            .buffer_unordered(ProgressivePlaneFetchPolicy::SHARED.concurrency)
            .collect::<Vec<_>>()
            .await;
        if let Some(error) = outcomes.into_iter().find_map(Result::err) {
            return Err(error.to_string());
        }
    }

    let mut output = Vec::new();
    let mut complete = true;
    for planned in planned {
        cancellation.check()?;
        let Some(tile) = state.label_cache.get(&planned.key) else {
            complete = false;
            continue;
        };
        let layer = &state.labels[planned.layer];
        let texture_key = RawTextureKey::Label {
            tile: planned.key.clone(),
        };
        let words = if texture_resident(&texture_key) {
            None
        } else {
            let mut words = Vec::with_capacity(tile.ids.len() * 2);
            for id in &tile.ids {
                words.push(*id as u32);
                words.push((*id >> 32) as u32);
            }
            Some(words.into())
        };
        let label_presentation = raw_label_presentation(state, layer);
        let source_x = planned.tile_u * EDGE;
        let source_y = planned.tile_v * EDGE;
        let base_h0 = f64::from(source_x) * f64::from(state.shape_xyz[h_axis])
            / f64::from(planned.level_shape[h_axis].max(1));
        let base_h1 = f64::from(source_x + tile.interior_width)
            * f64::from(state.shape_xyz[h_axis])
            / f64::from(planned.level_shape[h_axis].max(1));
        let base_v0 = f64::from(source_y) * f64::from(state.shape_xyz[v_axis])
            / f64::from(planned.level_shape[v_axis].max(1));
        let base_v1 = f64::from(source_y + tile.interior_height)
            * f64::from(state.shape_xyz[v_axis])
            / f64::from(planned.level_shape[v_axis].max(1));
        let lo = viewport.voxel_to_screen([base_h0, base_v0]);
        let hi = viewport.voxel_to_screen([base_h1, base_v1]);
        let rect = [lo[0], lo[1], hi[0], hi[1]];
        let tw = tile.texture_width as f32;
        let th = tile.texture_height as f32;
        output.push(RawPlaneTile {
            layer_id: u64::MAX,
            key: texture_key,
            values: RawTextureValues::Label(words),
            width: tile.texture_width,
            height: tile.texture_height,
            world_frame: [
                base_h0,
                base_v0,
                base_h1 - base_h0,
                0.0,
                0.0,
                base_v1 - base_v0,
            ],
            screen_frame: [
                rect[0] as f32,
                rect[1] as f32,
                (rect[2] - rect[0]) as f32,
                0.0,
                0.0,
                (rect[3] - rect[1]) as f32,
            ],
            window: [0.0, 1.0],
            color: [1.0; 3],
            opacity: layer.opacity,
            inverted: false,
            uv_rect: [
                tile.interior_x as f32 / tw,
                tile.interior_y as f32 / th,
                (tile.interior_x + tile.interior_width) as f32 / tw,
                (tile.interior_y + tile.interior_height) as f32 / th,
            ],
            outline: layer.outline,
            label_presentation: Some(label_presentation),
            warp: None,
        });
    }
    Ok((output, complete))
}

/// How one source-plane batch crosses the wire.
enum WireRequest {
    /// Session-scoped POST (layer instance, view session, render stream generation).
    Session(SourcePlaneChunksRequest),
    /// Stateless content-addressed GET.
    Content(
        crate::transport::core::RouteTarget<
            newvolim_api_contracts::endpoints::PortableSourceContentChunks,
        >,
    ),
}

/// One request and, per entry of its reply, the owned requests that entry answers.
struct WireBatch {
    wire: WireRequest,
    members: Vec<Vec<RawChunkRequest>>,
}

type OwnerClaims = Rc<
    RefCell<
        HashMap<
            crate::plane_loading::RawChunkKey,
            crate::resource_cache::FetchClaim<
                crate::plane_loading::RawChunkKey,
                Arc<newvolim_protocol::SourceChunkValues>,
            >,
        >,
    >,
>;

/// Fetch, decode and publish one batch: bounded retries, RZC1 decode (in the worker for large
/// replies) and completion of every member's ownership claim. Failures fail every member.
async fn fetch_wire_batch(
    cache: &RawChunkCache,
    owner_claims: &OwnerClaims,
    session_target: &crate::transport::core::RouteTarget<
        newvolim_api_contracts::endpoints::PortableSourceChunks,
    >,
    batch: &WireBatch,
    batch_generation: u64,
    cancellation: &CancellationToken,
    on_retry: &dyn Fn(),
) -> Result<(), String> {
    let fail = |failure: FetchFailure| {
        for request in batch.members.iter().flatten() {
            let key = cache.key(request);
            if let Some(claim) = owner_claims.borrow_mut().remove(&key) {
                claim.fail(failure.clone());
            }
        }
    };
    let first = batch
        .members
        .first()
        .and_then(|members| members.first())
        .ok_or("source chunk batch is empty")?;
    let seed = (batch_generation as u32)
        ^ first.source.layer_id as u32
        ^ first.source.level.rotate_left(5)
        ^ first.source.source_index.rotate_left(11)
        ^ first.source.chunk_index;
    let mut retry = TransportRetryState::with_jitter_seed(seed);
    let buffer = loop {
        // Each failure keeps its class so server overload (429) backs off on the long budget.
        let result = match &batch.wire {
            WireRequest::Session(body) => post_route_array_buffer(session_target, body)
                .await
                .map_err(|error| (error.fetch_failure(), error.failure_class())),
            WireRequest::Content(target) => get_content_route_array_buffer(target)
                .await
                .map_err(|error| (error.fetch_failure(), error.failure_class())),
        };
        match result {
            Ok(buffer) => break buffer,
            Err((failure, class)) => match retry.retry_delay_for(class) {
                Some(delay) => {
                    on_retry();
                    gloo_timers::future::TimeoutFuture::new(delay).await;
                    cancellation.check()?;
                }
                None => {
                    let failure = if failure.kind == FetchFailureKind::Retryable {
                        FetchFailure::permanent(format!(
                            "{} after {} bounded attempts",
                            failure.message,
                            retry.attempts() + 1
                        ))
                    } else {
                        failure
                    };
                    let message = failure.message.clone();
                    fail(failure);
                    return Err(message);
                }
            },
        }
    };
    let expected = batch.members.len();
    let wire_bytes = buffer.byte_length() as usize;
    let decode_started = decode_clock_ms();
    let use_worker = wire_bytes >= WORKER_MIN_WIRE_BYTES && worker_decode_enabled();
    let decoded = if use_worker {
        // The echoed authority names the exact request: the serialized body, or the URL of a
        // content GET, which names its bytes completely.
        let request = match &batch.wire {
            WireRequest::Session(body) => serde_json::to_string(body)
                .map_err(|error| format!("source decode authority failed: {error}"))?,
            WireRequest::Content(target) => target.as_str().to_owned(),
        };
        decode_in_worker(
            buffer,
            SourceDecodeAuthority {
                nonce: next_decode_authority_nonce(),
                expected_chunks: expected,
                request,
            },
        )
        .await
        .map(|(chunks, _)| chunks)
    } else {
        let bytes = js_sys::Uint8Array::new(&buffer).to_vec();
        source_chunks_from_le_bytes(&bytes, expected)
    };
    let chunks = match decoded {
        Ok(chunks) => chunks,
        Err(message) => {
            fail(FetchFailure::permanent(message.clone()));
            return Err(message);
        }
    };
    record_source_decode(
        wire_bytes,
        &chunks,
        decode_clock_ms() - decode_started,
        use_worker,
    );
    for (members, values) in batch.members.iter().zip(chunks) {
        let values = Arc::new(values);
        for request in members {
            let key = cache.key(request);
            let claim = owner_claims
                .borrow_mut()
                .remove(&key)
                .ok_or("source chunk fetch lost its ownership claim")?;
            claim.complete(values.clone());
        }
    }
    Ok(())
}

async fn fetch_source_chunk_requests(
    origin: &str,
    dataset: &str,
    cache: &RawChunkCache,
    missing: &[RawChunkRequest],
    batch_generation: u64,
    render_client: newvolim_protocol::RenderClientId,
    render_stream: newvolim_protocol::RenderStreamId,
    cancellation: &CancellationToken,
    on_retry: &dyn Fn(),
) -> Result<(), String> {
    cancellation.check()?;
    let mut owners = Vec::new();
    let owner_claims = Rc::new(RefCell::new(HashMap::new()));
    let mut waiters = Vec::new();
    for request in missing {
        if cache.get(request).is_some() {
            continue;
        }
        if let Some(claim) = cache.claim_fetch(request) {
            owners.push(request.clone());
            owner_claims.borrow_mut().insert(cache.key(request), claim);
        } else {
            waiters.push(request.clone());
        }
    }
    // Content-addressed GETs (stateless, HTTP-cacheable, shared by every instance of a dataset)
    // for every request whose plan names its array timepoint; the session-scoped POST for the
    // rest, i.e. plans from servers that predate the content route.
    let mut content_groups = BTreeMap::<ContentGroupKey, Vec<RawChunkRequest>>::new();
    let mut session_groups =
        HashMap::<(u64, u32, u32, newvolim_protocol::SourceIdentity, Plane, u32), Vec<_>>::new();
    for request in &owners {
        match ContentGroupKey::of(request) {
            Some(key) => content_groups.entry(key).or_default().push(request.clone()),
            None => session_groups
                .entry((
                    request.source.layer_id,
                    request.source.level,
                    request.source.source_index,
                    request.source.source.clone(),
                    request.plane,
                    request.source_cut,
                ))
                .or_default()
                .push(request.clone()),
        }
    }
    let session_target = crate::transport::core::route_target::<
        newvolim_api_contracts::endpoints::PortableSourceChunks,
    >(
        origin,
        &newvolim_api_contracts::endpoints::DatasetPath {
            dataset: dataset.to_owned(),
        },
        &newvolim_protocol::NoParameters {},
    )?;
    let mut group_plans = Vec::<Vec<WireBatch>>::new();
    for (key, requests) in content_groups {
        let path = key.path();
        let mut batches = Vec::new();
        for batch in plan_content_batches(&requests)? {
            let target = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::PortableSourceContentChunks,
            >(origin, &path, &{
                let mut query = batch.list.to_query();
                query.slab = key.slab.map(|slab| slab.token());
                query
            })?;
            batches.push(WireBatch {
                wire: WireRequest::Content(target),
                members: batch
                    .members
                    .iter()
                    .map(|indices| {
                        indices
                            .iter()
                            .map(|&index| requests[index].clone())
                            .collect()
                    })
                    .collect(),
            });
        }
        group_plans.push(batches);
    }
    for ((layer_id, level, source_index, source, plane, cut), requests) in session_groups {
        let ranges = crate::source_batching::source_batch_ranges(
            requests.iter().map(|request| request.chunk_extent_xyz),
        )?;
        let mut batches = Vec::new();
        for range in ranges {
            let batch = &requests[range];
            let cropped = batch[0].crop_uv.is_some();
            if batch
                .iter()
                .any(|request| request.crop_uv.is_some() != cropped)
            {
                return Err("source chunk batch mixes full and cropped transport".into());
            }
            let body = SourcePlaneChunksRequest {
                render_client,
                batch_generation,
                render_stream,
                source: source.clone(),
                layer_id,
                level,
                source_index,
                plane,
                cut,
                chunks: if cropped {
                    Vec::new()
                } else {
                    batch
                        .iter()
                        .map(|request| request.source.chunk_xyz)
                        .collect()
                },
                regions: if cropped {
                    batch
                        .iter()
                        .map(|request| {
                            let [u, v, width, height] =
                                request.crop_uv.expect("cropped batch checked above");
                            newvolim_protocol::SourcePlaneChunkRegion {
                                chunk: request.source.chunk_xyz,
                                offset_uv: [u, v],
                                extent_uv: [width, height],
                            }
                        })
                        .collect()
                } else {
                    Vec::new()
                },
            };
            batches.push(WireBatch {
                wire: WireRequest::Session(body),
                members: batch.iter().map(|request| vec![request.clone()]).collect(),
            });
        }
        group_plans.push(batches);
    }
    // Groups run concurrently and each group's batches in order. A superseded acquisition
    // starts no further batch; replies already in flight complete and fill the caches (content
    // replies also the browser HTTP cache), so a GET needs no server-side generation check.
    let fetches = group_plans.into_iter().map(|batches| {
        let owner_claims = owner_claims.clone();
        let cancellation = cancellation.clone();
        let session_target = session_target.clone();
        async move {
            for batch in &batches {
                cancellation.check()?;
                fetch_wire_batch(
                    cache,
                    &owner_claims,
                    &session_target,
                    batch,
                    batch_generation,
                    &cancellation,
                    on_retry,
                )
                .await?;
                // Decoded scalar fragments are immutable and shared by every pane. A newer pane
                // epoch may reject this task's presentation, but must not discard bytes which
                // have already crossed the network and validated successfully.
                cancellation.check()?;
            }
            Ok::<(), String>(())
        }
    });
    let outcomes = futures::stream::iter(fetches)
        .buffer_unordered(ProgressivePlaneFetchPolicy::SHARED.concurrency)
        .collect::<Vec<_>>()
        .await;
    if let Some(error) = outcomes.into_iter().find_map(Result::err) {
        return Err(error.to_string());
    }
    drop(owner_claims);
    for request in waiters {
        loop {
            cancellation.check()?;
            if cache.get(&request).is_some() {
                break;
            }
            match cache.wait_for_fetch(&request).await {
                FetchOutcome::Ready if cache.get(&request).is_some() => break,
                // Completion does not pin the entry. Eviction between notification and this
                // lookup is a cache miss which follows the ordinary single-flight recovery path.
                FetchOutcome::Ready => {}
                FetchOutcome::Failed(failure)
                    if matches!(
                        failure.kind,
                        FetchFailureKind::Retryable | FetchFailureKind::Cancelled
                    ) =>
                {
                    on_retry();
                    // The policy claim is atomic.  One active waiter becomes the new owner; all
                    // others subscribe to that owner's exact typed outcome.
                    Box::pin(fetch_source_chunk_requests(
                        origin,
                        dataset,
                        cache,
                        std::slice::from_ref(&request),
                        batch_generation,
                        render_client,
                        render_stream,
                        cancellation,
                        on_retry,
                    ))
                    .await?;
                }
                FetchOutcome::Failed(failure) => return Err(failure.message),
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        RawPlaneTransportDiagnostics, MAX_DECODE_TELEMETRY_SAMPLES, WORKER_DECODE_THRESHOLD_MS,
    };

    #[test]
    fn transport_diagnostics_bound_samples_and_account_for_known_copies() {
        let mut diagnostics = RawPlaneTransportDiagnostics::default();
        let replies = MAX_DECODE_TELEMETRY_SAMPLES + 17;
        for reply in 0..replies {
            let elapsed_ms = if reply % 2 == 0 {
                WORKER_DECODE_THRESHOLD_MS + 0.25
            } else {
                WORKER_DECODE_THRESHOLD_MS
            };
            diagnostics.record_decode(128, 96, 3, elapsed_ms, false);
        }

        assert_eq!(diagnostics.replies, replies as u64);
        assert_eq!(diagnostics.wire_bytes, replies as u64 * 128);
        assert_eq!(diagnostics.browser_to_wasm_copy_bytes, replies as u64 * 128);
        assert_eq!(diagnostics.scalar_copy_bytes, replies as u64 * 96);
        assert_eq!(diagnostics.decoded_chunks, replies as u64 * 3);
        assert_eq!(diagnostics.decode_over_4ms, replies.div_ceil(2) as u64);
        assert_eq!(diagnostics.max_decode_ms, WORKER_DECODE_THRESHOLD_MS + 0.25);
        assert_eq!(diagnostics.decode_ms.len(), MAX_DECODE_TELEMETRY_SAMPLES);
    }
}
