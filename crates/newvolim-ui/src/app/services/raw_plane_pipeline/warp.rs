//! B-spline displaced image layers: 3D source sub-boxes for GPU-side per-fragment warping.
//!
//! The CPU plans which storage chunks any visible pane pixel can read after displacement,
//! fetches them through the shared authority-bound block cache and emits one tile per
//! (chunk box, channel). The renderer evaluates the exact pane -> physical -> displaced ->
//! voxel mapping per fragment, so knot edits change only a small control-grid texture.
use super::*;
use crate::plane_loading::{PlaneSampleId, WarpBoxId};
use crate::plane_warp::{crop_chunk_words, plan_warp_boxes, planning_margin_for, WarpMapping};
use newvolim_residency::{ChunkCache, ChunkRequest};
use std::collections::HashSet;

const MAX_BOXES: usize = 2048;

type AcquisitionPin = crate::resource_cache::PinGuard<
    crate::plane_loading::RawChunkKey,
    std::sync::Arc<newvolim_protocol::SourceChunkValues>,
>;

thread_local! {
    /// Per pane: pins on the resident boxes of warped layers that are still incomplete.
    static ACQUISITION_PINS: std::cell::RefCell<std::collections::HashMap<Plane, Vec<AcquisitionPin>>> =
        Default::default();
}
/// Raw chunks fetched per warp pass, nearest the viewport centre first across all instances.
const FETCH_BATCH: usize = 64;

thread_local! {
    /// |D| tint in micrometres per full colour; 0 disables. A presentation-only uniform.
    static MAGNITUDE_UM: Cell<f32> = const { Cell::new(0.0) };
}

pub(in crate::app) fn set_magnitude_tint(micrometres: f32) {
    MAGNITUDE_UM.with(|value| value.set(micrometres.max(0.0)));
}

pub(in crate::app) fn magnitude_tint() -> f32 {
    MAGNITUDE_UM.with(Cell::get)
}

/// Whether this layer is drawn by the warp path. An identity (all-zero) field is drawn as an
/// undeformed layer: plain tiles at the viewport's pyramid level instead of full-resolution raw
/// chunks and warp boxes. Editing a knot gives it a nonzero field and moves it to this path.
pub(super) fn is_warped(layer: &newvolim_protocol::LayerChannelSummary) -> bool {
    layer
        .deformation
        .as_ref()
        .is_some_and(newvolim_protocol::LayerDeformation::displaces)
}

/// The cache key of a layer's field resource (changes with every accepted or local revision).
pub(super) fn field_key(layer: &newvolim_protocol::LayerChannelSummary) -> Option<String> {
    let deformation = layer.deformation.as_ref()?;
    Some(format!("{}:{}:{}", layer.instance_id, layer.dataset_id, deformation.revision))
}

/// The layer's field resource, memoised by [`field_key`]: building it copies every control of
/// every level, and warp passes ask for it per displaced layer on every camera or cut change.
pub(super) fn field_resource(
    layer: &newvolim_protocol::LayerChannelSummary,
) -> Option<Arc<RawWarpField>> {
    thread_local! {
        static FIELDS: std::cell::RefCell<HashMap<String, Arc<RawWarpField>>> = Default::default();
    }
    let key = field_key(layer)?;
    if let Some(field) = FIELDS.with(|fields| fields.borrow().get(&key).cloned()) {
        return Some(field);
    }
    let field = build_field_resource(layer)?;
    FIELDS.with(|fields| {
        let mut fields = fields.borrow_mut();
        // Bounded: a few revisions per instance are live at once.
        if fields.len() >= 2 * newvolim_protocol::MAX_IMAGE_INSTANCES {
            fields.clear();
        }
        fields.insert(key, field.clone());
    });
    Some(field)
}

fn build_field_resource(
    layer: &newvolim_protocol::LayerChannelSummary,
) -> Option<Arc<RawWarpField>> {
    let deformation = layer.deformation.as_ref()?;
    let field = &deformation.field;
    let axes = field.field_axes().ok()?;
    // The base grid and every level (summed by the shader).
    let levels = std::iter::once(field.base_only())
        .chain((0..field.levels.len()).filter_map(|index| field.level_only(index)))
        .map(|grid| RawWarpLevel {
            origin: std::array::from_fn(|d| grid.origin_um.get(d).copied().unwrap_or(0.0)),
            spacing: std::array::from_fn(|d| grid.spacing_um.get(d).copied().unwrap_or(1.0)),
            counts: grid.counts().map(|count| count as u32),
            values: Arc::from(grid.interleaved_xyz_f32()),
        })
        .collect();
    Some(Arc::new(RawWarpField {
        key: format!(
            "{}:{}:{}",
            layer.instance_id, layer.dataset_id, deformation.revision
        ),
        eval_axes: axes.clone(),
        axes,
        levels,
    }))
}

thread_local! {
    static COLLAPSED: std::cell::RefCell<std::collections::HashMap<String, Arc<RawWarpField>>> = Default::default();
}

/// The field as one pane samples it. In an orthogonal pane a three-axis field's axis along the
/// pane normal is constant, so its four B-spline weights are known: the grid collapses to the two
/// in-plane axes (three components kept), and the shader takes 16 taps instead of 64. Panes not
/// aligned with a field axis (a rotated placement) keep the full field.
pub(super) fn field_for_pane(
    field: Option<Arc<RawWarpField>>,
    phys_origin: [f64; 3],
    phys_h: [f64; 3],
    phys_v: [f64; 3],
) -> Option<Arc<RawWarpField>> {
    let field = field?;
    if field.eval_axes.len() != 3 {
        return Some(field);
    }
    let scale = phys_h.iter().chain(&phys_v).fold(0.0_f64, |a, b| a.max(b.abs())).max(1e-300);
    let Some(slot) = (0..3).find(|&s| {
        let axis = field.axes[s];
        phys_h[axis].abs() <= 1e-9 * scale && phys_v[axis].abs() <= 1e-9 * scale
    }) else {
        return Some(field);
    };
    let coordinate = phys_origin[field.axes[slot]];
    let key = format!("{}|{}:{:x}", field.key, slot, coordinate.to_bits());
    if let Some(found) = COLLAPSED.with(|cache| cache.borrow().get(&key).cloned()) {
        return Some(found);
    }
    let remaining: [usize; 2] = match slot {
        0 => [1, 2],
        1 => [0, 2],
        _ => [0, 1],
    };
    let levels = field
        .levels
        .iter()
        .map(|level| {
            let n = level.counts.map(|count| count as usize);
            let (base, weights) =
                newvolim_protocol::bspline_weights((coordinate - level.origin[slot]) / level.spacing[slot]);
            let (n0, n1) = (n[remaining[0]], n[remaining[1]]);
            let mut values = vec![0.0_f32; n0 * n1 * 3];
            for (e, weight) in weights.iter().enumerate() {
                let k = base + e as i64;
                if !(0..n[slot] as i64).contains(&k) || *weight == 0.0 {
                    continue;
                }
                for i in 0..n1 {
                    for j in 0..n0 {
                        let mut index = [0usize; 3];
                        index[slot] = k as usize;
                        index[remaining[0]] = j;
                        index[remaining[1]] = i;
                        let from = ((index[2] * n[1] + index[1]) * n[0] + index[0]) * 3;
                        let to = (i * n0 + j) * 3;
                        for c in 0..3 {
                            values[to + c] += (*weight as f32) * level.values[from + c];
                        }
                    }
                }
            }
            RawWarpLevel {
                origin: [level.origin[remaining[0]], level.origin[remaining[1]], 0.0],
                spacing: [level.spacing[remaining[0]], level.spacing[remaining[1]], 1.0],
                counts: [n0 as u32, n1 as u32, 1],
                values: Arc::from(values),
            }
        })
        .collect();
    let collapsed = Arc::new(RawWarpField {
        key: key.clone(),
        axes: field.axes.clone(),
        eval_axes: remaining.iter().map(|slot| field.axes[*slot]).collect(),
        levels,
    });
    COLLAPSED.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.len() > 64 {
            cache.clear();
        }
        cache.insert(key, collapsed.clone());
    });
    Some(collapsed)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn build(
    state: &RawPlaneState,
    plan: &newvolim_residency::SourcePlan,
    plane: Plane,
    cut: u32,
    viewport: PlaneViewport,
    fetch_missing: bool,
    fetch_limit: Option<usize>,
    transport_generation: u64,
    cancellation: &CancellationToken,
) -> Result<(Vec<RawPlaneTile>, bool), String> {
    let started = js_sys::Date::now();
    let seen = state
        .layers
        .iter()
        .map(|layer| {
            format!(
                "{}:{}:{}",
                layer.instance_id,
                layer.visible,
                layer.deformation.is_some()
            )
        })
        .collect::<Vec<_>>();
    let result = build_inner(
        state,
        plan,
        plane,
        cut,
        viewport,
        fetch_missing,
        fetch_limit,
        transport_generation,
        cancellation,
    )
    .await;
    let elapsed = js_sys::Date::now() - started;
    TRANSPORT_DIAGNOSTICS.with(|diagnostics| {
        let mut diagnostics = diagnostics.borrow_mut();
        diagnostics.warp_seen_layers = seen;
        match &result {
            Ok((tiles, complete, layers, boxes)) => {
                if *layers == 0 {
                    // No warped layer: nothing is pending (`last_warp_missing` is per pass).
                    diagnostics.warp_pass = [0; 5];
                }
                diagnostics.record_warp(*layers, *boxes, tiles.len(), *complete, elapsed, None)
            }
            Err(error) => diagnostics.record_warp(0, 0, 0, false, elapsed, Some(error.clone())),
        }
    });
    result.map(|(tiles, complete, _, _)| (tiles, complete))
}

#[allow(clippy::too_many_arguments)]
async fn build_inner(
    state: &RawPlaneState,
    plan: &newvolim_residency::SourcePlan,
    plane: Plane,
    cut: u32,
    viewport: PlaneViewport,
    fetch_missing: bool,
    fetch_limit: Option<usize>,
    transport_generation: u64,
    cancellation: &CancellationToken,
) -> Result<(Vec<RawPlaneTile>, bool, usize, usize), String> {
    let warped = state
        .layers
        .iter()
        .filter(|layer| layer.visible && is_warped(layer))
        .collect::<Vec<_>>();
    if warped.is_empty() {
        return Ok((Vec::new(), true, 0, 0));
    }
    let warped_layers = warped.len();
    let mut planned_boxes = 0usize;
    let blocks = state
        .cache
        .full_block_cache()
        .ok_or("warped plane has no shared source cache")?;
    let reference = state
        .layers
        .iter()
        .find(|layer| layer.instance_id == "primary" || layer.layer_id == 0)
        .or_else(|| state.layers.first())
        .ok_or("reference image absent")?;
    let axes = plane.axes();
    let bounds = viewport.unclipped_bounds();
    let magnitude_um = magnitude_tint();
    struct Work {
        layer_id: u64,
        key: PlaneSampleId,
        request: ChunkRequest,
        chunk_origin: [u32; 3],
        chunk_extent: [u32; 3],
        voxel_box: [u32; 6],
        encoding: u32,
        spec: Arc<RawWarpSpec>,
        world_frame: [f64; 6],
        window: [f32; 2],
        color: [f32; 3],
        opacity: f32,
        inverted: bool,
    }
    let mut works = Vec::new();
    let mut needed = Vec::new();
    let mut seen = HashSet::new();
    for display_layer in warped {
        let Some(layer) = plan
            .layers
            .iter()
            .find(|layer| layer.layer_id == display_layer.layer_id)
        else {
            continue;
        };
        let deformation = display_layer
            .deformation
            .as_ref()
            .expect("warped layers have a deformation");
        let mapping = WarpMapping::new(
            reference.transform,
            display_layer.transform,
            layer.voxel_to_world,
            axes,
            f64::from(cut) + 0.5,
        )
        .ok_or_else(|| format!("image {} has a singular calibration", display_layer.name))?;
        // Plan against the quantised displacement bound, not the exact knots: a knot edit
        // within that bound reuses every planned box and only replaces the control texture.
        let boxes = plan_warp_boxes(
            &mapping,
            None,
            planning_margin_for(
                (&display_layer.instance_id, &display_layer.dataset_id, deformation.revision),
                &deformation.field,
            ),
            bounds,
            layer.dimensions_xyz,
            layer.chunk_shape_xyz,
            MAX_BOXES,
        )?;
        planned_boxes += boxes.len();
        if boxes.is_empty() {
            // The slice misses this instance even allowing for its displacement reach.
            continue;
        }
        let field = field_resource(display_layer);
        let counts: [u32; 3] = std::array::from_fn(|d| {
            layer.dimensions_xyz[d].div_ceil(layer.chunk_shape_xyz[d])
        });
        for planned in boxes {
            cancellation.check()?;
            let chunk_origin: [u32; 3] =
                std::array::from_fn(|d| planned.chunk_xyz[d] * layer.chunk_shape_xyz[d]);
            let chunk_extent: [u32; 3] = std::array::from_fn(|d| {
                layer.chunk_shape_xyz[d].min(layer.dimensions_xyz[d] - chunk_origin[d])
            });
            let spec = Arc::new(RawWarpSpec {
                box_size: std::array::from_fn(|d| {
                    planned.voxel_box[d + 3] - planned.voxel_box[d]
                }),
                box_origin: [planned.voxel_box[0], planned.voxel_box[1], planned.voxel_box[2]],
                phys_origin: mapping.phys_origin,
                phys_h: mapping.phys_h,
                phys_v: mapping.phys_v,
                vox_linear: mapping.vox_linear,
                vox_offset: mapping.vox_offset,
                field: field_for_pane(field.clone(), mapping.phys_origin, mapping.phys_h, mapping.phys_v),
                magnitude_um,
            });
            let [h0, v0, h1, v1] = planned.pane_bounds;
            let world_frame = [h0, v0, h1 - h0, 0.0, 0.0, v1 - v0];
            let index = planned.chunk_xyz[0] as u64
                + counts[0] as u64
                    * (planned.chunk_xyz[1] as u64
                        + counts[1] as u64 * planned.chunk_xyz[2] as u64);
            let chunk_index = u32::try_from(index).map_err(|_| "chunk index exceeds u32")?;
            for channel in &layer.channels {
                let Some(display) = display_layer
                    .channels
                    .iter()
                    .find(|d| d.enabled && d.source_index as u32 == channel.source_index)
                else {
                    continue;
                };
                // Chunks absent on disk are zero fill: no box to fetch, crop or draw.
                if layer.occupancy.as_ref().is_some_and(|occupancy| {
                    !occupancy.may_hold_data(channel.source_index, planned.chunk_xyz)
                }) {
                    continue;
                }
                let request = ChunkRequest {
                    layer_id: layer.layer_id,
                    source: layer.source.clone(),
                    level: layer.level,
                    source_index: channel.source_index,
                    scalar_encoding: layer.scalar_encoding,
                    ordinal: channel.ordinal,
                    chunk_index,
                    chunk_xyz: newvolim_protocol::Xyz::from(planned.chunk_xyz),
                };
                let key = PlaneSampleId::Warp(WarpBoxId {
                    authority: state.tab_id.authority.clone(),
                    source: layer.source.clone(),
                    level: layer.level,
                    source_index: channel.source_index,
                    chunk_xyz: planned.chunk_xyz,
                    voxel_box: planned.voxel_box,
                });
                let cached = state.cache.0.borrow_mut().get_cloned(&key).is_some();
                if !cached && !blocks.contains(&request) && seen.insert(ChunkCache::key(&request))
                {
                    let [h0, v0, h1, v1] = planned.pane_bounds;
                    let centre = [(bounds[0] + bounds[2]) * 0.5, (bounds[1] + bounds[3]) * 0.5];
                    let priority = ((h0 + h1) * 0.5 - centre[0]).powi(2)
                        + ((v0 + v1) * 0.5 - centre[1]).powi(2);
                    needed.push((priority, request.clone()));
                }
                let window = state
                    .windows
                    .get(&(layer.layer_id, display.source_index))
                    .copied()
                    .unwrap_or([display.window_start, display.window_end]);
                works.push(Work {
                    layer_id: layer.layer_id,
                    key,
                    request,
                    chunk_origin,
                    chunk_extent,
                    voxel_box: planned.voxel_box,
                    encoding: layer.scalar_encoding,
                    spec: spec.clone(),
                    world_frame,
                    window: window.map(|q| q as f32),
                    color: display.color_srgb.map(|q| q as f32 / 255.),
                    opacity: display.opacity,
                    inverted: display.inverted,
                });
            }
        }
    }
    // Centre-first across instances: per-layer order starved the instances listed last.
    needed.sort_by(|left, right| left.0.total_cmp(&right.0));
    let needed = needed
        .into_iter()
        .map(|(_, request)| request)
        .collect::<Vec<_>>();
    let needed_count = needed.len();
    let mut requested = 0usize;
    if fetch_missing && !needed.is_empty() {
        let count = fetch_limit
            .unwrap_or(FETCH_BATCH)
            .min(FETCH_BATCH)
            .min(needed.len());
        requested = count;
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
    let mut output: Vec<(u64, RawPlaneTile)> = Vec::with_capacity(works.len());
    let mut complete = true;
    let mut incomplete_layers = std::collections::HashSet::new();
    let mut resident: Vec<(u64, PlaneSampleId)> = Vec::new();
    let (mut from_cache, mut from_blocks, mut missing) = (0u64, 0u64, 0u64);
    for (i, work) in works.into_iter().enumerate() {
        if i % 32 == 31 {
            gloo_timers::future::TimeoutFuture::new(0).await;
        }
        cancellation.check()?;
        let cached = state.cache.0.borrow_mut().get_cloned(&work.key);
        let values = if let Some(values) = cached {
            from_cache += 1;
            resident.push((work.layer_id, work.key.clone()));
            values
        } else {
            let Some(words) = blocks.get(&work.request) else {
                complete = false;
                missing += 1;
                incomplete_layers.insert(work.layer_id);
                continue;
            };
            from_blocks += 1;
            let cropped = crop_chunk_words(
                &words,
                work.chunk_origin,
                work.chunk_extent,
                work.voxel_box,
            )
            .ok_or("storage chunk does not match its declared geometry")?;
            let values = Arc::new(if work.encoding == 1 {
                newvolim_protocol::SourceChunkValues::F32(
                    cropped.into_iter().map(f32::from_bits).collect(),
                )
            } else if cropped.iter().all(|&word| word <= u32::from(u16::MAX)) {
                // 16-bit sources (and any box whose values fit): half the CPU cache and GPU
                // texture memory of 32-bit words; the renderer uploads them as R16UI.
                newvolim_protocol::SourceChunkValues::U16(
                    cropped.into_iter().map(|word| word as u16).collect(),
                )
            } else {
                newvolim_protocol::SourceChunkValues::U32(cropped)
            });
            state
                .cache
                .0
                .borrow_mut()
                .preload(work.key.clone(), values.clone());
            resident.push((work.layer_id, work.key.clone()));
            values
        };
        let [bx, by, bz] = work.spec.box_size;
        output.push((work.layer_id, RawPlaneTile {
            layer_id: work.layer_id,
            key: RawTextureKey::Source {
                chunk: work.key,
                local_cut: 0,
            },
            values: RawTextureValues::Source(values),
            width: bx,
            height: by * bz,
            world_frame: work.world_frame,
            screen_frame: viewport.project_frame(work.world_frame),
            window: work.window,
            color: work.color,
            opacity: work.opacity,
            inverted: work.inverted,
            uv_rect: [0., 0., 1., 1.],
            outline: false,
            label_presentation: None,
            warp: Some(work.spec),
        }));
    }
    // Never present a partially loaded warped layer: missing boxes would be indistinguishable
    // from displaced-out tissue. Completeness is per layer, so each displaced instance appears as
    // soon as all of its boxes are resident (and its presented tiles are pinned), instead of every
    // layer waiting for all others: with many displaced instances their combined working set can
    // approach the cache budget, and all-or-nothing never completed.
    let output: Vec<RawPlaneTile> = output
        .into_iter()
        .filter(|(layer_id, _)| !incomplete_layers.contains(layer_id))
        .map(|(_, tile)| tile)
        .collect();
    // While a layer is incomplete, keep its resident boxes: otherwise fetching its remaining
    // boxes can evict the ones already loaded (with many displaced instances their combined
    // working set approaches the cache budget) and the layer never completes. Pins are held per
    // pane until that pane's next warp pass; presented tiles are pinned by the controller.
    let pins: Vec<_> = resident
        .iter()
        .filter(|(layer_id, _)| incomplete_layers.contains(layer_id))
        .map(|(_, key)| state.cache.pin_key(key))
        .collect();
    ACQUISITION_PINS.with(|all| {
        all.borrow_mut().insert(plane, pins);
    });
    super::TRANSPORT_DIAGNOSTICS.with(|diagnostics| {
        diagnostics.borrow_mut().warp_pass = [from_cache, from_blocks, missing, needed_count as u64, requested as u64];
    });
    Ok((output, complete, warped_layers, planned_boxes))
}
