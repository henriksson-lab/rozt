//! Shared raw-plane planning, cache, and transport pipeline.
mod model;

use model::{PlaneChannelDisplayKey, PlaneLabelDisplayKey};
pub(in crate::app) use model::{
    PlaneDisplayKey, RawLabelLayer, RawPlaneContent, RawPlaneState, RawPlaneTile, RawTextureKey,
    RawTextureValues,
};

use crate::app::core::plane_support::label_supports_plane;
use crate::app::services::chunk_transport::CHUNKS_PER_REQUEST;
use crate::app::services::http_client::{get_route_bytes, post_route, post_route_bytes};
use crate::app::services::plane_viewport::PlaneViewport;
use crate::lifecycle::CancellationToken;
use crate::plane_loading::{
    plane_transport_crops, RawChunkCache, RawChunkKey, RawChunkRequest, SourcePlanKey,
};
use crate::plane_loading::{RawLabelTileCache, RawLabelTileKey, RawSourcePlanCache};
use crate::plane_mapping::plane_tile_level;
use crate::plane_mapping::PlaneLayerMapping;
use crate::transport::render::raw_plane_channel_enabled;
use crate::transport::retry::TransportRetryState;
use futures::StreamExt;
use newvolim_cache::{FetchFailure, FetchFailureKind, FetchOutcome};
use newvolim_protocol::decode_source_chunks_binary as source_chunks_from_le_bytes;
use newvolim_protocol::OrthogonalPlane as Plane;
use newvolim_protocol::{SourcePlaneChunksRequest, TileDisplayRecipe};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

/// Shared centre-first policy for intensity chunks and label tiles. Payload planning/decoding
/// remains format-specific; batching and concurrency do not.
#[derive(Clone, Copy)]
struct ProgressivePlaneFetchPolicy {
    concurrency: usize,
}

const MAX_FULL_CHUNK_OVERFETCH: u64 = 4;

impl ProgressivePlaneFetchPolicy {
    const SHARED: Self = Self { concurrency: 4 };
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
    for tile in preferred {
        if matches!(tile.values, RawTextureValues::Label(_)) {
            labels.push(tile.clone());
        } else if let Some(existing) = intensity.iter_mut().find(|old| old.key == tile.key) {
            // Exact cache identities represent the same scalar footprint. Replacing instead of
            // appending prevents opacity/LUT blending the same source values twice.
            *existing = tile.clone();
        } else {
            intensity.push(tile.clone());
        }
    }
    // A smaller level number is finer. Draw coarse coverage first so it can fill holes, then
    // retain the finest resident data on top while the preferred target is incomplete. Equal
    // levels keep their stable fallback/preferred order.
    intensity.sort_by(|left, right| {
        let level = |tile: &RawPlaneTile| match &tile.key {
            RawTextureKey::Source { chunk, .. } => chunk.source.level,
            RawTextureKey::Label { .. } => 0,
        };
        level(right).cmp(&level(left))
    });
    let mut output = intensity;
    output.extend(labels);
    output
}

/// Reapply the current browser-side LUT to reusable intensity tiles. Geometry and immutable
/// source values stay untouched; labels are excluded by callers because selection/hover state
/// has its own presentation lifecycle.
pub(in crate::app) fn restyle_raw_plane_intensity_tiles(
    state: &RawPlaneState,
    tiles: &mut [RawPlaneTile],
) {
    for tile in tiles {
        let RawTextureKey::Source { chunk, .. } = &tile.key else {
            continue;
        };
        let Some(layer) = state.layers.iter().find(|layer| {
            layer.dataset_id == chunk.source.source.dataset_id.as_str()
                && layer.publication == chunk.source.source.publication
                && layer.source_revision == chunk.source.source.source_revision
                && layer.instance_id == chunk.source.source.layer_instance
        }) else {
            continue;
        };
        let Some(channel) = layer
            .channels
            .iter()
            .find(|channel| channel.source_index == chunk.source.source_index)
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
    texture_resident: &dyn Fn(&str) -> bool,
    fetch_missing: bool,
    fetch_limit: Option<usize>,
    cancellation: &CancellationToken,
    on_retry: &dyn Fn(),
) -> Result<(u32, u32, Vec<RawPlaneTile>, Vec<RawChunkRequest>, bool), String> {
    cancellation.check()?;
    if let Some(owner) = state.owner_token.as_ref() {
        owner.check()?;
    }
    let dataset = state.dataset.clone();
    let shape0 = state.shape_xyz;
    let pyramid = state.pyramid_shapes_xyz.clone();
    if pyramid.is_empty() {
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
        return Ok((width, height, Vec::new(), Vec::new(), true));
    }
    let zoom = state.zoom;
    let level = plane_tile_level(
        plane,
        shape0,
        &pyramid,
        [width, height],
        zoom,
        state.spacing_xyz,
    );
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
                        if let Some(delay) = retry.retry_delay(failure.kind) {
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
        zoom,
    )
    .ok_or("invalid plane viewport")?;
    let world_bounds = viewport.visible_bounds();
    let cache = state.cache.clone();
    let reference_transform = layers
        .iter()
        .find(|layer| layer.instance_id == "primary" || layer.layer_id == 0)
        .or_else(|| layers.first())
        .map(|layer| layer.transform)
        .ok_or("source plan has no reference image")?;
    let mut mappings = HashMap::new();
    for layer in &plan.layers {
        let Some(display_layer) = layers.iter().find(|value| value.layer_id == layer.layer_id)
        else {
            continue;
        };
        let mapping = PlaneLayerMapping::new(reference_transform, layer.voxel_to_world)
            .ok_or_else(|| format!("image {} has a singular calibration", display_layer.name))?;
        let (source_bounds, source_cut) = mapping
            .source_plane_bounds(plane, world_bounds, f64::from(cut) + 0.5)
            .map_err(|message| format!("image {}: {message}", display_layer.name))?;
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
                                plane,
                                source_cut,
                                crop_uv,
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
            state.batch_generation,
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
                let Some(source_values) = cache.get(&request) else {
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
                    key: RawTextureKey::Source {
                        chunk: cache.key(&request),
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
                });
            }
        }
    }
    let (label_tiles, labels_complete) = build_raw_label_tiles(
        &state,
        plane,
        cut,
        viewport,
        fetch_missing,
        fetch_limit,
        texture_resident,
        cancellation,
        on_retry,
    )
    .await?;
    output.extend(label_tiles);
    let intensity_complete = desired.iter().all(|request| cache.contains(request));
    Ok((
        width,
        height,
        output,
        desired,
        intensity_complete && labels_complete,
    ))
}

async fn build_raw_label_tiles(
    state: &RawPlaneState,
    plane: Plane,
    cut: u32,
    viewport: PlaneViewport,
    fetch_missing: bool,
    fetch_limit: Option<usize>,
    texture_resident: &dyn Fn(&str) -> bool,
    cancellation: &CancellationToken,
    on_retry: &dyn Fn(),
) -> Result<(Vec<RawPlaneTile>, bool), String> {
    cancellation.check()?;
    const EDGE: u32 = 512;
    let pane_size = viewport.pane_size.map(|n| n as u32);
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
    for (layer_index, layer) in state.labels.iter().enumerate() {
        cancellation.check()?;
        if !label_supports_plane(layer.summary.shape_xyz, plane) || layer.summary.levels.is_empty()
        {
            continue;
        }
        let level = plane_tile_level(
            plane,
            layer.summary.shape_xyz,
            &layer.summary.levels,
            pane_size,
            state.zoom,
            state.spacing_xyz,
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
                                    if let Some(delay) = retry.retry_delay(failure.kind) {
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
            presentation_revision: state.label_presentation_revision,
        };
        let words = if texture_resident(&texture_key.webgl_key()) {
            None
        } else {
            let mut words = Vec::with_capacity(tile.ids.len() * 4);
            for id in &tile.ids {
                let visible_id = if layer.isolate && !layer.selected.contains(id) {
                    0
                } else {
                    *id
                };
                words.push(visible_id as u32);
                words.push((visible_id >> 32) as u32);
                words.push(
                    u32::from(layer.selected.contains(id))
                        | (u32::from(layer.hovered.contains(id)) << 1),
                );
                words.push(0);
            }
            Some(words.into())
        };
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
        });
    }
    Ok((output, complete))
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
    let mut groups =
        HashMap::<(u64, u32, u32, newvolim_protocol::SourceIdentity, Plane, u32), Vec<_>>::new();
    for request in &owners {
        groups
            .entry((
                request.source.layer_id,
                request.source.level,
                request.source.source_index,
                request.source.source.clone(),
                request.plane,
                request.source_cut,
            ))
            .or_default()
            .push(request.clone());
    }
    let target = crate::transport::core::route_target::<
        newvolim_api_contracts::endpoints::PortableSourceChunks,
    >(
        origin,
        &newvolim_api_contracts::endpoints::DatasetPath {
            dataset: dataset.to_owned(),
        },
        &newvolim_protocol::NoParameters {},
    )?;
    let fetches = groups.into_iter().map(
        |((layer_id, level, source_index, source, plane, cut), requests)| {
            let target = target.clone();
            let owner_claims = owner_claims.clone();
            let cancellation = cancellation.clone();
            async move {
                for batch in requests.chunks(CHUNKS_PER_REQUEST) {
                    cancellation.check()?;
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
                    let seed = (batch_generation as u32)
                        ^ layer_id as u32
                        ^ level.rotate_left(5)
                        ^ source_index.rotate_left(11)
                        ^ batch[0].source.chunk_index;
                    let mut retry = TransportRetryState::with_jitter_seed(seed);
                    let bytes = loop {
                        match post_route_bytes(&target, &body).await {
                            Ok(bytes) => break bytes,
                            Err(error) => {
                                let failure = error.fetch_failure();
                                match retry.retry_delay(failure.kind) {
                                    Some(delay) => {
                                        on_retry();
                                        gloo_timers::future::TimeoutFuture::new(delay).await;
                                        cancellation.check()?;
                                    }
                                    None => {
                                        let failure = if failure.kind == FetchFailureKind::Retryable
                                        {
                                            FetchFailure::permanent(format!(
                                                "{} after {} bounded attempts",
                                                failure.message,
                                                retry.attempts() + 1
                                            ))
                                        } else {
                                            failure
                                        };
                                        let message = failure.message.clone();
                                        for request in batch {
                                            let key = cache.key(request);
                                            if let Some(claim) =
                                                owner_claims.borrow_mut().remove(&key)
                                            {
                                                claim.fail(failure.clone());
                                            }
                                        }
                                        return Err(message);
                                    }
                                }
                            }
                        }
                    };
                    let chunks = match source_chunks_from_le_bytes(&bytes, batch.len()) {
                        Ok(chunks) => chunks,
                        Err(message) => {
                            let failure = FetchFailure::permanent(message.clone());
                            for request in batch {
                                let key = cache.key(request);
                                if let Some(claim) = owner_claims.borrow_mut().remove(&key) {
                                    claim.fail(failure.clone());
                                }
                            }
                            return Err(message);
                        }
                    };
                    for (request, values) in batch.iter().zip(chunks) {
                        let key = cache.key(request);
                        let claim = owner_claims
                            .borrow_mut()
                            .remove(&key)
                            .ok_or("source chunk fetch lost its ownership claim")?;
                        claim.complete(Arc::new(values));
                    }
                    // Decoded scalar fragments are immutable and shared by every pane. A newer
                    // pane epoch may reject this task's presentation, but must not discard bytes
                    // which have already crossed the network and validated successfully.
                    cancellation.check()?;
                }
                Ok::<(), String>(())
            }
        },
    );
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
