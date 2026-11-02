use super::error::PortableRenderFailure;
use super::projection::portable_linear_premultiplied_to_srgb8;
use crate::render_budget::{orthogonal_decode_message, MAX_ORTHOGONAL_VIEW_DECODE_BYTES};
use crate::session::{LocalLayerRenderRequest, LocalSession};
use newvolim_render::LayerRenderLimits;

pub(crate) fn portable_orthogonal_view_plane(
    session: &LocalSession,
    base: &LocalLayerRenderRequest,
    shape0: [u64; 3],
    crosshair_xyz: [u32; 3],
    focus_xyz: [f64; 3],
    pane_size: [u32; 2],
    zoom: f64,
    plane_index: usize,
) -> Result<((u32, u32, Vec<u8>), u32), String> {
    let plan = plan_orthogonal_views_within_budget(
        session,
        base,
        shape0,
        crosshair_xyz,
        focus_xyz,
        pane_size,
        &[(plane_index, zoom)],
    )?
    .remove(0);
    render_orthogonal_view_plane(session, &plan)
}

/// Plan each `(plane, zoom)` at its screen-resolution level; then, while the planes together
/// would decode more than the per-view budget, step the most expensive plane that still has a
/// coarser level one level coarser. A view a little below screen resolution beats a refused
/// one — this is what lets a store whose fine levels have huge shards but whose coarse levels
/// do not (a pyramid added in place) show its fitted views. Only a view still over budget at
/// the coarsest levels is refused, with the budget's message.
pub(crate) fn plan_orthogonal_views_within_budget(
    session: &LocalSession,
    base: &LocalLayerRenderRequest,
    shape0: [u64; 3],
    crosshair_xyz: [u32; 3],
    focus_xyz: [f64; 3],
    pane_size: [u32; 2],
    planes: &[(usize, f64)],
) -> Result<Vec<OrthogonalPlanePlan>, PortableRenderFailure> {
    let plan = |(plane_index, zoom): (usize, f64), coarsen: u32| {
        plan_orthogonal_view_plane_coarsened(
            session,
            base,
            shape0,
            crosshair_xyz,
            focus_xyz,
            pane_size,
            zoom,
            plane_index,
            coarsen,
        )
    };
    let mut coarsen = vec![0_u32; planes.len()];
    let mut plans = planes
        .iter()
        .map(|&plane| plan(plane, 0))
        .collect::<Result<Vec<_>, _>>()?;
    loop {
        let refusal = match check_orthogonal_view_decode(session, &plans) {
            Ok(()) => return Ok(plans),
            Err(refusal) => refusal,
        };
        let Some(index) = (0..plans.len())
            .filter(|&index| plans[index].level < plans[index].coarsest_level)
            .max_by_key(|&index| plans[index].decode_voxels())
        else {
            return Err(refusal);
        };
        coarsen[index] += 1;
        plans[index] = plan(planes[index], coarsen[index])?;
    }
}

/// One orthogonal viewport's level and the chunks it crosses: everything decided before any
/// chunk is decoded, so a view's total decode can be judged first.
pub(crate) struct OrthogonalPlanePlan {
    pub(crate) level: u32,
    request: LocalLayerRenderRequest,
    shape0: [u64; 3],
    shape: [u64; 3],
    chunk_shape: [u64; 3],
    chunk_counts: [u64; 3],
    chunk_indices: Vec<u32>,
    axes: (usize, usize, usize),
    cut: u64,
    scale: f64,
    focus_xyz: [f64; 3],
    pane_size: [u32; 2],
    /// The layer's coarsest level, so a caller knows whether it can coarsen further.
    coarsest_level: u32,
}

impl OrthogonalPlanePlan {
    /// Voxels this plane decodes per channel: its chunks, each clipped to the level.
    fn decode_voxels(&self) -> u64 {
        let chunk: u64 = (0..3)
            .map(|axis| self.chunk_shape[axis].min(self.shape[axis]).max(1))
            .product();
        chunk.saturating_mul(self.chunk_indices.len() as u64)
    }
}

/// Exact screen-selected plan retained for coordinate and budget regression tests.
#[cfg(test)]
pub(crate) fn plan_orthogonal_view_plane(
    session: &LocalSession,
    base: &LocalLayerRenderRequest,
    shape0: [u64; 3],
    crosshair_xyz: [u32; 3],
    focus_xyz: [f64; 3],
    pane_size: [u32; 2],
    zoom: f64,
    plane_index: usize,
) -> Result<OrthogonalPlanePlan, String> {
    plan_orthogonal_view_plane_coarsened(
        session,
        base,
        shape0,
        crosshair_xyz,
        focus_xyz,
        pane_size,
        zoom,
        plane_index,
        0,
    )
}

/// Plans one orthogonal plane at `coarsen` levels coarser than the screen asks for (clamped to
/// the coarsest level).
#[allow(clippy::too_many_arguments)]
fn plan_orthogonal_view_plane_coarsened(
    session: &LocalSession,
    base: &LocalLayerRenderRequest,
    shape0: [u64; 3],
    crosshair_xyz: [u32; 3],
    focus_xyz: [f64; 3],
    pane_size: [u32; 2],
    zoom: f64,
    plane_index: usize,
    coarsen: u32,
) -> Result<OrthogonalPlanePlan, String> {
    let limits = LayerRenderLimits::new(4, 4);
    let (horizontal_axis, vertical_axis, cut_axis) = match plane_index {
        0 => (0, 1, 2),
        1 => (0, 2, 1),
        2 => (1, 2, 0),
        _ => return Err("orthogonal plane index is outside XY/XZ/YZ".into()),
    };
    let [width, height] = pane_size;
    let fit = (width as f64 / shape0[horizontal_axis].max(1) as f64)
        .min(height as f64 / shape0[vertical_axis].max(1) as f64);
    let scale = fit * zoom;
    if !scale.is_finite() || scale <= 0.0 {
        return Err("orthogonal viewport scale is invalid".into());
    }
    let meets_screen = |shape: [u64; 3]| {
        shape[horizontal_axis] as f64 >= shape0[horizontal_axis] as f64 * scale
            && shape[vertical_axis] as f64 >= shape0[vertical_axis] as f64 * scale
    };
    let mut candidates = Vec::new();
    let mut screen_level = 0;
    for level in 0.. {
        let Ok(requests) = session.local_layer_render_requests_at_level(limits, level) else {
            break;
        };
        let Some(request) = requests
            .into_iter()
            .find(|request| request.layer.layer_id == base.layer.layer_id)
        else {
            break;
        };
        let shape: [u64; 3] = std::array::from_fn(|axis| request.source.spatial_shape(axis));
        if meets_screen(shape) {
            screen_level = candidates.len();
        }
        candidates.push((level, request, shape));
    }
    let coarsest_level = candidates
        .len()
        .checked_sub(1)
        .ok_or_else(|| "no pyramid level to slice".to_owned())?;
    let (level, request, shape) = candidates.swap_remove(
        screen_level
            .saturating_add(coarsen as usize)
            .min(coarsest_level),
    );
    let coarsest_level = coarsest_level as u32;
    let chunk_shape: [u64; 3] =
        std::array::from_fn(|axis| request.source.spatial_chunk_shape(axis).max(1));
    let chunk_counts: [u64; 3] =
        std::array::from_fn(|axis| shape[axis].div_ceil(chunk_shape[axis]));
    let source_at = |axis: usize, pixel: f64, extent: u32| {
        let level_zero = focus_xyz[axis] + (pixel + 0.5 - extent as f64 * 0.5) / scale;
        (level_zero * shape[axis] as f64 / shape0[axis].max(1) as f64).floor() as i64
    };
    let axis_range = |axis: usize, extent: u32| {
        let first = source_at(axis, 0.0, extent);
        let last = source_at(axis, extent.saturating_sub(1) as f64, extent);
        let maximum = shape[axis].saturating_sub(1) as i64;
        (
            first.min(last).clamp(0, maximum) as u64,
            first.max(last).clamp(0, maximum) as u64,
        )
    };
    let (horizontal_min, horizontal_max) = axis_range(horizontal_axis, width);
    let (vertical_min, vertical_max) = axis_range(vertical_axis, height);
    let cut = (u64::from(crosshair_xyz[cut_axis]) * shape[cut_axis] / shape0[cut_axis].max(1))
        .min(shape[cut_axis].saturating_sub(1));
    let mut voxel_min = [0; 3];
    let mut voxel_max = shape.map(|extent| extent.saturating_sub(1));
    voxel_min[horizontal_axis] = horizontal_min;
    voxel_max[horizontal_axis] = horizontal_max;
    voxel_min[vertical_axis] = vertical_min;
    voxel_max[vertical_axis] = vertical_max;
    voxel_min[cut_axis] = cut;
    voxel_max[cut_axis] = cut;
    let chunk_min: [u64; 3] = std::array::from_fn(|axis| voxel_min[axis] / chunk_shape[axis]);
    let chunk_max: [u64; 3] = std::array::from_fn(|axis| voxel_max[axis] / chunk_shape[axis]);
    let mut chunk_indices = Vec::new();
    for z in chunk_min[2]..=chunk_max[2] {
        for y in chunk_min[1]..=chunk_max[1] {
            for x in chunk_min[0]..=chunk_max[0] {
                let index = x + chunk_counts[0] * (y + chunk_counts[1] * z);
                chunk_indices
                    .push(u32::try_from(index).map_err(|_| "slice chunk index exceeds u32")?);
            }
        }
    }
    Ok(OrthogonalPlanePlan {
        level,
        request,
        shape0,
        shape,
        chunk_shape,
        chunk_counts,
        chunk_indices,
        axes: (horizontal_axis, vertical_axis, cut_axis),
        cut,
        scale,
        focus_xyz,
        pane_size,
        coarsest_level,
    })
}

/// Refuse a view whose planes together would decode more than
/// [`MAX_ORTHOGONAL_VIEW_DECODE_BYTES`]: distinct chunks (planes share some) × channels × the
/// chunk's stored bytes. Cheap — shapes only — and run before any chunk is read, so a store
/// with huge shards and no pyramid is reported instead of decoded for minutes.
pub(crate) fn check_orthogonal_view_decode(
    session: &LocalSession,
    plans: &[OrthogonalPlanePlan],
) -> Result<(), PortableRenderFailure> {
    let Some(first) = plans.first() else {
        return Ok(());
    };
    let width = crate::session::portable_dtype_width(&first.request.source.dtype)
        .map_err(|error| error.to_string())? as u64;
    let mut distinct = std::collections::HashSet::new();
    let mut decode_bytes = 0_u64;
    let mut largest_chunk = [0_u64; 3];
    for plan in plans {
        let channels = plan.request.layer.channels.len().max(1) as u64;
        let chunk: [u64; 3] =
            std::array::from_fn(|axis| plan.chunk_shape[axis].min(plan.shape[axis]).max(1));
        if chunk.iter().product::<u64>() > largest_chunk.iter().product::<u64>() {
            largest_chunk = chunk;
        }
        for &index in &plan.chunk_indices {
            if distinct.insert((plan.request.layer.layer_id, plan.level, index)) {
                decode_bytes = decode_bytes
                    .saturating_add(chunk.iter().product::<u64>().saturating_mul(width) * channels);
            }
        }
    }
    if decode_bytes <= MAX_ORTHOGONAL_VIEW_DECODE_BYTES {
        return Ok(());
    }
    let (levels, budget) = session
        .layer_storage(first.request.layer.layer_id)
        .map_err(|error| error.to_string())?;
    Err(PortableRenderFailure::unrenderable(
        orthogonal_decode_message(
            &budget,
            &levels,
            distinct.len() as u64,
            [largest_chunk[2], largest_chunk[1], largest_chunk[0]],
            largest_chunk.iter().product::<u64>() * width,
            decode_bytes,
        ),
    ))
}

pub(crate) fn render_orthogonal_view_plane(
    session: &LocalSession,
    plan: &OrthogonalPlanePlan,
) -> Result<((u32, u32, Vec<u8>), u32), String> {
    let limits = LayerRenderLimits::new(4, 4);
    let OrthogonalPlanePlan {
        level,
        ref request,
        shape0,
        shape,
        chunk_shape,
        chunk_counts,
        ref chunk_indices,
        axes: (horizontal_axis, vertical_axis, _),
        cut,
        scale,
        focus_xyz,
        pane_size: [width, height],
        coarsest_level: _,
    } = *plan;
    let source_at = |axis: usize, pixel: f64, extent: u32| {
        let level_zero = focus_xyz[axis] + (pixel + 0.5 - extent as f64 * 0.5) / scale;
        (level_zero * shape[axis] as f64 / shape0[axis].max(1) as f64).floor() as i64
    };
    let channel_words = request
        .layer
        .channels
        .iter()
        .map(|channel| {
            session
                .layer_chunk_words_cached(
                    limits,
                    request.layer.layer_id,
                    level,
                    channel.source_index,
                    chunk_indices,
                )
                .map_err(|error| error.to_string())
        })
        .collect::<Result<Vec<_>, _>>()?;
    let transfers = request
        .layer
        .channels
        .iter()
        .map(newvolim_render::PortableChannelTransfer::from)
        .collect::<Vec<_>>();
    let pixels = usize::try_from(width)
        .ok()
        .and_then(|width| width.checked_mul(height as usize))
        .ok_or_else(|| "orthogonal viewport dimensions overflow".to_owned())?;
    let rgba = (0..pixels)
        .flat_map(|pixel| {
            let screen = [pixel % width as usize, pixel / width as usize];
            let mut coordinate = [cut as i64; 3];
            coordinate[horizontal_axis] = source_at(horizontal_axis, screen[0] as f64, width);
            coordinate[vertical_axis] = source_at(vertical_axis, screen[1] as f64, height);
            let samples = channel_words
                .iter()
                .map(|chunks| {
                    if coordinate
                        .iter()
                        .enumerate()
                        .any(|(axis, &value)| value < 0 || value as u64 >= shape[axis])
                    {
                        return f64::NAN;
                    }
                    let chunk_xyz: [u64; 3] =
                        std::array::from_fn(|axis| coordinate[axis] as u64 / chunk_shape[axis]);
                    let chunk_index = (chunk_xyz[0]
                        + chunk_counts[0] * (chunk_xyz[1] + chunk_counts[1] * chunk_xyz[2]))
                        as u32;
                    let Ok(chunk_position) = chunk_indices.binary_search(&chunk_index) else {
                        return f64::NAN;
                    };
                    let local: [u64; 3] = std::array::from_fn(|axis| {
                        coordinate[axis] as u64 - chunk_xyz[axis] * chunk_shape[axis]
                    });
                    let logical: [u64; 3] = std::array::from_fn(|axis| {
                        (shape[axis] - chunk_xyz[axis] * chunk_shape[axis]).min(chunk_shape[axis])
                    });
                    let offset = local[0] + logical[0] * (local[1] + logical[1] * local[2]);
                    chunks[chunk_position]
                        .get(offset as usize)
                        .copied()
                        .map(f64::from)
                        .unwrap_or(f64::NAN)
                })
                .collect::<Vec<_>>();
            let linear =
                newvolim_render::composite_portable_scene_samples(&[(&transfers, &samples)])
                    .expect("orthogonal viewport channel samples match transfers");
            portable_linear_premultiplied_to_srgb8(linear)
        })
        .collect();
    Ok(((width, height, rgba), level))
}
