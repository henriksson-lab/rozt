//! Oblique scalar tiles from the existing authority-bound 3D chunk cache.
//! This service owns no stores or presentation. The ordinary thin-plane path is unchanged.
use super::*;
use crate::plane_loading::{PlaneSampleId, ResliceSampleId};
use crate::plane_reslice::{voxel, ChunkWords, ResliceGrid, TileChunks};
use newvolim_residency::{ChunkCache, ChunkRequest};
use std::collections::HashSet;

const EDGE: u32 = 64;
/// Viewport tiles of one pane (64x64 f32 each, 16 KiB): 64 MiB per layer. A view never fails on
/// it: the sampling grid is coarsened until the viewport fits.
const MAX_TILES: usize = 4096;
/// Floor of one layer-channel's allotment, so a crowded view still shows the focus region.
const MIN_TILES_PER_SOURCE: usize = 16;
/// Guard on the tiles one pane resamples across all tilted layers (64x64 f32 each: 256 MiB).
/// The visible working set is taken whole below it: per layer, the viewport tiles that cross
/// the layer, so a whole-organ XZ/YZ view (one or two layers under each viewport tile) needs about
/// the viewport's tile count, whatever the window size or number of layers. Only a pathological
/// stack of many fully overlapping layers reaches it; then the largest layers are capped equally.
const MAX_PANE_TILES: usize = 4 * MAX_TILES;
/// Source blocks fetched per pass when the caller sets no limit. The controller's limit (a small
/// first batch, then a bulk one) and a share of the block cache govern otherwise: a fixed cap of
/// 16 made a view with 41 rotated instances take ~60 sequential passes (25-30 s) to fill its
/// XZ/YZ panes. Blocks are requested layer by layer, so whole layers complete (and are drawn) in
/// order.
const FETCH_BATCH: usize = newvolim_protocol::MAX_SOURCE_CHUNKS_PER_REQUEST;
/// A pass fetches at most this fraction of the shared block cache. With XZ and YZ filling
/// together, a half share also kept the server's concurrent source-byte admission (512 MiB)
/// saturated and answered some requests with 429; a quarter did not, and fills nearly as fast.
const PASS_CACHE_SHARE: usize = 4;

struct TileWork {
    layer_id: u64,
    key: RawChunkKey,
    cached: Option<Arc<newvolim_protocol::SourceChunkValues>>,
    grid: ResliceGrid,
    shape: [u32; 3],
    chunk: [u32; 3],
    encoding: u32,
    requests: Vec<ChunkRequest>,
    /// Touched chunks that the source plan's occupancy reports absent on disk. They are zero fill:
    /// sampled as 0 without a fetch. A sparse canvas (e.g. one disc in a whole-organ volume) is
    /// mostly such chunks; fetching them made every rotated layer cost one request per chunk
    /// along the cut line and many sequential passes per pane update.
    absent: Vec<[u32; 3]>,
    world_frame: [f64; 6],
    window: [f32; 2],
    color: [f32; 3],
    opacity: f32,
    inverted: bool,
}

fn cached_words(cache: &ChunkCache, work: &TileWork) -> Option<TileChunks> {
    let mut start = [u32::MAX; 3];
    let mut end = [0u32; 3];
    let touched = work
        .requests
        .iter()
        .map(|request| request.chunk_xyz.0)
        .chain(work.absent.iter().copied());
    for xyz in touched {
        for d in 0..3 {
            start[d] = start[d].min(xyz[d]);
            end[d] = end[d].max(xyz[d]);
        }
    }
    if work.requests.is_empty() && work.absent.is_empty() {
        return Some(TileChunks { start: [0; 3], dims: [0; 3], words: Vec::new() });
    }
    let dims = std::array::from_fn::<_, 3, _>(|d| end[d] - start[d] + 1);
    let slot = |xyz: [u32; 3]| {
        (xyz[0] - start[0]) as usize
            + dims[0] as usize
                * ((xyz[1] - start[1]) as usize + dims[1] as usize * (xyz[2] - start[2]) as usize)
    };
    let mut words = vec![ChunkWords::Missing; dims.iter().map(|&n| n as usize).product()];
    for &xyz in &work.absent {
        words[slot(xyz)] = ChunkWords::Fill;
    }
    for request in &work.requests {
        words[slot(request.chunk_xyz.0)] = ChunkWords::Resident(cache.get(request)?);
    }
    Some(TileChunks { start, dims, words })
}

fn sample(work: &TileWork, chunks: &TileChunks) -> Vec<f32> {
    work.grid
        .sample(work.shape, |p| voxel(chunks, work.shape, work.chunk, work.encoding, p))
}

pub(super) async fn build(
    state: &RawPlaneState,
    plan: &newvolim_residency::SourcePlan,
    only: &HashSet<u64>,
    plane: Plane,
    cut: u32,
    level: usize,
    viewport: PlaneViewport,
    fetch_missing: bool,
    fetch_limit: Option<usize>,
    transport_generation: u64,
    cancellation: &CancellationToken,
) -> Result<(Vec<RawPlaneTile>, bool, u64), String> {
    let blocks = state
        .cache
        .full_block_cache()
        .ok_or("oblique plane has no shared source cache")?;
    let reference = state
        .layers
        .iter()
        .find(|l| l.layer_id == 0)
        .ok_or("reference image absent")?;
    let (h, v, c) = plane.axes();
    let reference_level = state
        .pyramid_shapes_xyz
        .get(level)
        .unwrap_or(&state.shape_xyz);
    let mut step = [
        state.shape_xyz[h] as f64 / reference_level[h].max(1) as f64,
        state.shape_xyz[v] as f64 / reference_level[v].max(1) as f64,
    ];
    let bounds = viewport.unclipped_bounds();
    // Coarsen the sampling grid (never refuse) until the viewport fits the tile budget.
    let (tile_span, u0, v0, u1, v1) = loop {
        let tile_span = [EDGE as f64 * step[0], EDGE as f64 * step[1]];
        let u0 = (bounds[0] / tile_span[0]).floor() as i32;
        let v0 = (bounds[1] / tile_span[1]).floor() as i32;
        let u1 = (bounds[2] / tile_span[0]).ceil() as i32;
        let v1 = (bounds[3] / tile_span[1]).ceil() as i32;
        let count = (u1 as i64 - u0 as i64).max(0) * (v1 as i64 - v0 as i64).max(0);
        if count <= MAX_TILES as i64 || !step.iter().all(|s| s.is_finite() && *s < 1e12) {
            break (tile_span, u0, v0, u1, v1);
        }
        step = step.map(|s| s * 2.0);
    };
    let mut coordinates = (v0..v1)
        .flat_map(|y| (u0..u1).map(move |x| (x, y)))
        .collect::<Vec<_>>();
    // Nearest the crosshair first while it is in view; after a pan away from it, nearest the
    // viewport centre, so the newly visible area fills from the middle out.
    let centre = if (bounds[0]..=bounds[2]).contains(&state.focus[h])
        && (bounds[1]..=bounds[3]).contains(&state.focus[v])
    {
        [state.focus[h], state.focus[v]]
    } else {
        [(bounds[0] + bounds[2]) / 2.0, (bounds[1] + bounds[3]) / 2.0]
    };
    coordinates.sort_by_key(|&(x, y)| {
        let distance = |x: i32, y: i32| {
            ((x as f64 + 0.5) * tile_span[0] - centre[0])
                .hypot((y as f64 + 0.5) * tile_span[1] - centre[1])
        };
        // The second key is stable when two tiles have identical focus distance.
        (distance(x, y).to_bits(), x, y)
    });
    // Candidates: per tilted layer-channel, the viewport tiles that touch stored data, nearest
    // the focus first. Tiles outside the plane's footprint of the layer are skipped up front
    // (slice culling), so a whole-organ view costs per layer what that layer covers.
    struct Candidate {
        world_frame: [f64; 6],
        grid: ResliceGrid,
        present: Vec<[u32; 3]>,
        absent: Vec<[u32; 3]>,
    }
    let mut sources = Vec::new();
    for layer in plan.layers.iter().filter(|layer| only.contains(&layer.layer_id)) {
        let Some(display_layer) = state
            .layers
            .iter()
            .find(|l| l.layer_id == layer.layer_id && l.visible && !super::warp::is_warped(l))
        else {
            continue;
        };
        let mapping = PlaneLayerMapping::new(reference.transform, layer.voxel_to_world)
            .ok_or("singular image calibration")?;
        if layer.chunk_shape_xyz.contains(&0) {
            return Err("invalid storage chunk geometry".into());
        }
        let Some(footprint) = crate::plane_reslice::plane_footprint(
            layer.dimensions_xyz,
            (h, v, c),
            cut as f64 + 0.5,
            |q| mapping.source_to_reference(q),
        ) else {
            continue;
        };
        let channels = layer
            .channels
            .iter()
            .filter_map(|channel| {
                display_layer
                    .channels
                    .iter()
                    .find(|d| d.enabled && d.source_index as u32 == channel.source_index)
                    .map(|display| (channel, display))
            })
            .collect::<Vec<_>>();
        if channels.is_empty() {
            continue;
        }
        let mut per_channel = channels.iter().map(|_| Vec::<Candidate>::new()).collect::<Vec<_>>();
        for &(x, y) in &coordinates {
            let world_frame = [
                x as f64 * tile_span[0],
                y as f64 * tile_span[1],
                tile_span[0],
                0.,
                0.,
                tile_span[1],
            ];
            // One tile of margin around the footprint (tiles sample their voxel centres).
            if world_frame[0] + 2.0 * tile_span[0] < footprint[0]
                || world_frame[0] - tile_span[0] > footprint[2]
                || world_frame[1] + 2.0 * tile_span[1] < footprint[1]
                || world_frame[1] - tile_span[1] > footprint[3]
            {
                continue;
            }
            cancellation.check()?;
            let mut p = [0.; 3];
            p[h] = world_frame[0] + step[0] * 0.5;
            p[v] = world_frame[1] + step[1] * 0.5;
            p[c] = cut as f64 + 0.5;
            let mapped = mapping.reference_to_source(p);
            let mut pu = p;
            pu[h] += step[0];
            let mut pv = p;
            pv[v] += step[1];
            let mu = mapping.reference_to_source(pu);
            let mv = mapping.reference_to_source(pv);
            let grid = ResliceGrid {
                origin: mapped.map(|q| q - 0.5),
                horizontal: std::array::from_fn(|d| mu[d] - mapped[d]),
                vertical: std::array::from_fn(|d| mv[d] - mapped[d]),
                size: [EDGE; 2],
            };
            let chunks = grid.touched_chunks(layer.dimensions_xyz, layer.chunk_shape_xyz)?;
            if chunks.is_empty() {
                // The tile lies wholly outside this layer: every sample would be NaN. Emitting it
                // anyway gave each plane step of a tilted layer hundreds of fully transparent
                // textures to sample and upload (the thin-plane path emits none outside a layer).
                continue;
            }
            for (slot, (channel, _)) in channels.iter().enumerate() {
                // Chunks absent on disk are zero fill: a tile touching only such chunks draws
                // nothing (as on the thin-plane path) and is neither fetched nor sampled.
                let (present, absent): (Vec<[u32; 3]>, Vec<[u32; 3]>) =
                    chunks.iter().copied().partition(|&xyz| {
                        layer.occupancy.as_ref().is_none_or(|occupancy| {
                            occupancy.may_hold_data(channel.source_index, xyz)
                        })
                    });
                if present.is_empty() {
                    continue;
                }
                per_channel[slot].push(Candidate { world_frame, grid, present, absent });
            }
        }
        for (candidates, (channel, display)) in per_channel.into_iter().zip(channels) {
            if !candidates.is_empty() {
                sources.push((layer, channel, display, candidates));
            }
        }
    }
    // Every visible tile of every layer, unless a pathological overlap exceeds MAX_PANE_TILES;
    // then the largest layers are capped equally (nearest the centre kept). The former equal share
    // of 4096 tiles per layer-channel, nearest the crosshair, cut every layer of a 68-layer view to
    // 60 tiles: panning the XZ/YZ pane away from the crosshair dropped the layers' tiles.
    let needs = sources.iter().map(|(.., candidates)| candidates.len()).collect::<Vec<_>>();
    let allotted = crate::plane_reslice::water_fill(&needs, MAX_PANE_TILES, MIN_TILES_PER_SOURCE);
    let (visible, kept) = (needs.iter().sum::<usize>() as u64, allotted.iter().sum::<usize>() as u64);
    TRANSPORT_DIAGNOSTICS.with(|diagnostics| {
        let mut diagnostics = diagnostics.borrow_mut();
        diagnostics.reslice_pass = [visible, kept];
        diagnostics.reslice_dropped_tiles += visible.saturating_sub(kept);
    });
    let mut works = Vec::new();
    let mut needed = Vec::new();
    let mut seen = HashSet::new();
    for ((layer, channel, display, candidates), allot) in sources.into_iter().zip(allotted) {
        let counts = std::array::from_fn::<_, 3, _>(|d| {
            layer.dimensions_xyz[d].div_ceil(layer.chunk_shape_xyz[d])
        });
        let window = state
            .windows
            .get(&(layer.layer_id, display.source_index))
            .copied()
            .unwrap_or([display.window_start, display.window_end]);
        for Candidate { world_frame, grid, present, absent } in candidates.into_iter().take(allot) {
            let key = PlaneSampleId::Reslice(ResliceSampleId {
                authority: state.tab_id.authority.clone(),
                source: layer.source.clone(),
                level: layer.level,
                source_index: channel.source_index,
                grid: grid.identity(),
            });
            let cached = state.cache.0.borrow_mut().get_cloned(&key);
            let mut requests = Vec::new();
            if cached.is_none() {
                for &xyz in &present {
                    let index = xyz[0] as u64
                        + counts[0] as u64 * (xyz[1] as u64 + counts[1] as u64 * xyz[2] as u64);
                    let request = ChunkRequest {
                        layer_id: layer.layer_id,
                        source: layer.source.clone(),
                        level: layer.level,
                        source_index: channel.source_index,
                        scalar_encoding: layer.scalar_encoding,
                        ordinal: channel.ordinal,
                        chunk_index: u32::try_from(index).map_err(|_| "chunk index exceeds u32")?,
                        chunk_xyz: newvolim_protocol::Xyz::from(xyz),
                    };
                    if !blocks.contains(&request) && seen.insert(ChunkCache::key(&request)) {
                        needed.push(request.clone());
                    }
                    requests.push(request);
                }
            }
            works.push(TileWork {
                layer_id: layer.layer_id,
                key,
                cached,
                grid,
                shape: layer.dimensions_xyz,
                chunk: layer.chunk_shape_xyz,
                encoding: layer.scalar_encoding,
                requests,
                absent,
                world_frame,
                window: window.map(|q| q as f32),
                color: display.color_srgb.map(|q| q as f32 / 255.),
                opacity: display.opacity,
                inverted: display.inverted,
            });
        }
    }
    if fetch_missing && !needed.is_empty() {
        // Bound a pass by bytes as well: blocks fetched for a layer must still be resident when
        // its tiles are sampled, and another pane fills from the same cache at the same time.
        let shapes = crate::app::services::chunk_transport::chunk_shapes(plan);
        let pass_words = crate::app::services::render_store::chunk_cache_words() / PASS_CACHE_SHARE;
        let mut words = 0usize;
        let affordable = needed
            .iter()
            .take_while(|request| {
                let shape = shapes.get(&request.layer_id).copied().unwrap_or([1; 3]);
                words += shape.iter().map(|&n| n as usize).product::<usize>();
                words <= pass_words
            })
            .count()
            .max(1);
        let count = fetch_limit
            .unwrap_or(FETCH_BATCH)
            .min(affordable)
            .min(needed.len());
        crate::app::services::chunk_transport::fetch_cached_chunks(
            &state.origin,
            &state.dataset,
            &blocks,
            &needed[..count],
            Some(&crate::app::services::chunk_transport::chunk_shapes(plan)),
            transport_generation,
            state.render_client,
            state.render_stream,
            cancellation,
        )
        .await?;
    }
    let mut output = Vec::new();
    let mut incomplete_layers = HashSet::new();
    let mut missing = 0u64;
    for (i, work) in works.into_iter().enumerate() {
        if i % 16 == 15 {
            gloo_timers::future::TimeoutFuture::new(0).await;
        }
        cancellation.check()?;
        let cached = work
            .cached
            .clone()
            .or_else(|| state.cache.0.borrow_mut().get_cloned(&work.key));
        let values = if let Some(values) = cached {
            values
        } else {
            let Some(words) = cached_words(&blocks, &work) else {
                incomplete_layers.insert(work.layer_id);
                missing += 1;
                continue;
            };
            let values = Arc::new(newvolim_protocol::SourceChunkValues::F32(sample(
                &work, &words,
            )));
            state
                .cache
                .0
                .borrow_mut()
                .preload(work.key.clone(), values.clone());
            values
        };
        output.push(RawPlaneTile {
            layer_id: work.layer_id,
            key: RawTextureKey::Source {
                chunk: work.key,
                local_cut: 0,
            },
            values: RawTextureValues::Source(values),
            width: EDGE,
            height: EDGE,
            world_frame: work.world_frame,
            screen_frame: viewport.project_frame(work.world_frame),
            window: work.window,
            color: work.color,
            opacity: work.opacity,
            inverted: work.inverted,
            uv_rect: [0., 0., 1., 1.],
            outline: false,
            label_presentation: None,
            warp: None,
        });
    }
    // Never show holes caused by partially decoded interpolation neighborhoods: a layer is drawn
    // once all of its tiles are ready. Layers are independent, as in the warp pass: with many
    // rotated instances, holding every layer back until the last one is complete left the
    // finished ones undrawn for tens of seconds.
    output.retain(|tile| !incomplete_layers.contains(&tile.layer_id));
    Ok((output, incomplete_layers.is_empty(), missing))
}
