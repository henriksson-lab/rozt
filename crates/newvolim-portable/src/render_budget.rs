//! Up-front render feasibility, decided from array metadata alone.
//!
//! The renderers cannot split one storage chunk: a Zarr v3 shard is read as one chunk (inner
//! chunks are deliberately not addressed), every 3D route places a chunk whole into one 4 MiB
//! GPU page, and the 2D slicer decodes every chunk a plane crosses. A store whose chunks are too
//! large at every pyramid level therefore cannot be drawn by any route, and trying them in turn
//! (browser WebGPU, demand, native, Vulkan) only spends minutes failing. This module says so
//! before a render is attempted, and says what to change in the store.
//!
//! Everything here is a pure function of shapes, dtype and level count so the decision is
//! testable without a store; the session supplies the geometry.

pub use newvolim_protocol::StorageBudget;
use newvolim_render::PortablePageSubmission;

/// One GPU page, the bound a single chunk must fit in for any 3D route.
pub const GPU_PAGE_BYTES: u64 = PortablePageSubmission::PAGE_BYTES;
/// Static pages per frame: the whole working set of a 3D frame.
pub const GPU_PAGE_COUNT: u64 = PortablePageSubmission::PAGE_COUNT as u64;
/// Every voxel becomes one `u32` word on the GPU, whatever its stored dtype.
pub const GPU_WORD_BYTES: u64 = 4;
/// Largest chunk (in voxels) one page can hold: 1 Mi voxels.
pub const GPU_PAGE_VOXELS: u64 = GPU_PAGE_BYTES / GPU_WORD_BYTES;
/// Largest decoded (stored-dtype) bytes one 2D view may pull through the source cache. The cache
/// is at most 512 MB, so a view several times larger thrashes it on every frame; beyond this a
/// view takes tens of seconds and gigabytes of transient memory, and showing why is better.
pub const MAX_ORTHOGONAL_VIEW_DECODE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Stable message prefixes: transports map them to a structured "unrenderable" error, and no
/// caller falls back to another route on them.
pub const UNRENDERABLE_3D: &str = "Cannot render 3D:";
pub const UNRENDERABLE_2D: &str = "Cannot render 2D:";

/// True for a message produced here: a property of the store, not of a route, so no fallback
/// route can succeed either.
pub fn is_unrenderable(message: &str) -> bool {
    message.contains(UNRENDERABLE_3D) || message.contains(UNRENDERABLE_2D)
}

/// One pyramid level's spatial geometry, XYZ, as the renderers see it (a shard is the chunk).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LevelGeometry {
    pub shape_xyz: [u64; 3],
    pub chunk_xyz: [u64; 3],
}

impl LevelGeometry {
    /// The largest chunk actually present: a chunk larger than the array holds only the array.
    pub fn effective_chunk_xyz(&self) -> [u64; 3] {
        std::array::from_fn(|axis| self.chunk_xyz[axis].min(self.shape_xyz[axis]).max(1))
    }

    pub fn chunk_voxels(&self) -> u64 {
        product(self.effective_chunk_xyz())
    }

    pub fn chunk_counts_xyz(&self) -> [u64; 3] {
        std::array::from_fn(|axis| self.shape_xyz[axis].div_ceil(self.chunk_xyz[axis].max(1)))
    }

    /// Pages the whole level needs, packed the way `PortableChunkPlan::from_demand` packs them
    /// (chunk-index order, a chunk never split). `None` when one chunk exceeds a page. Counting
    /// stops past `GPU_PAGE_COUNT`, which is all the caller distinguishes.
    pub fn whole_level_pages(&self) -> Option<u64> {
        self.whole_level_pages_for_channels(1)
    }

    /// Pages needed by `channels` copies of the level. Each enabled channel has independent
    /// chunks and all of them share the same four-page frame budget.
    pub fn whole_level_pages_for_channels(&self, channels: u32) -> Option<u64> {
        if self.chunk_voxels() > GPU_PAGE_VOXELS {
            return None;
        }
        let counts = self.chunk_counts_xyz();
        let extent = |axis: usize, index: u64| {
            let chunk = self.chunk_xyz[axis].max(1);
            self.shape_xyz[axis]
                .saturating_sub(index * chunk)
                .min(chunk)
                .max(1)
        };
        let (mut pages, mut used) = (0_u64, GPU_PAGE_VOXELS);
        for _ in 0..channels.max(1) {
            for z in 0..counts[2] {
                for y in 0..counts[1] {
                    for x in 0..counts[0] {
                        let voxels = extent(0, x) * extent(1, y) * extent(2, z);
                        if used + voxels > GPU_PAGE_VOXELS {
                            pages += 1;
                            used = 0;
                            if pages > GPU_PAGE_COUNT {
                                return Some(pages);
                            }
                        }
                        used += voxels;
                    }
                }
            }
        }
        Some(pages)
    }
}

/// Decide what the levels permit. `levels` is finest first, as NGFF orders them; `None` for an
/// empty list.
pub fn assess_storage(
    levels: &[LevelGeometry],
    dtype: &str,
    dtype_bytes: u64,
    channels: u32,
) -> Option<StorageBudget> {
    let level0 = *levels.first()?;
    let coarsest = *levels.last()?;
    let channels = channels.max(1);
    let dtype_bytes = dtype_bytes.max(1);
    let finest_3d_level = levels
        .iter()
        .position(|level| level.chunk_voxels() <= GPU_PAGE_VOXELS)
        .map(|level| level as u32);
    let coarsest_pages = coarsest.whole_level_pages_for_channels(channels);
    let overview_3d = coarsest_pages.is_some_and(|pages| pages <= GPU_PAGE_COUNT);
    let suggested = suggested_chunk_xyz(level0);
    let fit_view_2d_decode_bytes = central_planes_chunk_count(coarsest)
        .saturating_mul(coarsest.chunk_voxels())
        .saturating_mul(dtype_bytes)
        .saturating_mul(u64::from(channels));
    let mut budget = StorageBudget {
        levels: levels.len() as u32,
        pyramid: levels.len() > 1,
        dtype: dtype.to_owned(),
        dtype_bytes,
        channels,
        level0_shape_zyx: zyx(level0.shape_xyz),
        level0_chunk_zyx: zyx(level0.chunk_xyz),
        level0_chunk_bytes: level0.chunk_voxels() * dtype_bytes,
        coarsest_shape_zyx: zyx(coarsest.shape_xyz),
        coarsest_chunk_zyx: zyx(coarsest.chunk_xyz),
        coarsest_chunk_bytes: coarsest.chunk_voxels() * dtype_bytes,
        coarsest_level_bytes: product(coarsest.shape_xyz).saturating_mul(dtype_bytes),
        finest_3d_level,
        overview_3d,
        fit_view_2d_decode_bytes,
        suggested_chunk_zyx: zyx(suggested),
        three_d_error: None,
        three_d_warning: None,
        two_d_error: None,
    };
    if finest_3d_level.is_none() {
        let chunks = if budget.pyramid {
            format!(
                "this image has a pyramid ({} levels), but its chunks are too large at every level: level 0 {}, coarsest level {}",
                budget.levels,
                describe_chunk(level0, dtype, dtype_bytes),
                describe_chunk(coarsest, dtype, dtype_bytes),
            )
        } else {
            format!(
                "this image has no pyramid (1 level) and its chunks are {}",
                describe_chunk(level0, dtype, dtype_bytes),
            )
        };
        budget.three_d_error = Some(format!(
            "{UNRENDERABLE_3D} {chunks} — larger than the {} GPU page ({} voxels per chunk). {}",
            human_bytes_binary(GPU_PAGE_BYTES),
            human_count(GPU_PAGE_VOXELS),
            fix_advice(&budget, levels, true),
        ));
    } else if !overview_3d {
        budget.three_d_warning = Some(format!(
            "The whole coarsest level ({} voxels) needs more than the {GPU_PAGE_COUNT} GPU pages, so a fitted 3D overview cannot draw; zoom in, or add pyramid levels.",
            dims_zyx(budget.coarsest_shape_zyx),
        ));
    }
    if fit_view_2d_decode_bytes > MAX_ORTHOGONAL_VIEW_DECODE_BYTES {
        budget.two_d_error = Some(orthogonal_decode_message(
            &budget,
            levels,
            central_planes_chunk_count(coarsest),
            zyx(coarsest.chunk_xyz),
            budget.coarsest_chunk_bytes,
            fit_view_2d_decode_bytes,
        ));
    }
    Some(budget)
}

/// The 2D refusal for one concrete view: `chunk_count` distinct chunks of `chunk_zyx`
/// (`chunk_bytes` decoded each, per channel) adding to `decode_bytes`.
pub fn orthogonal_decode_message(
    budget: &StorageBudget,
    levels: &[LevelGeometry],
    chunk_count: u64,
    chunk_zyx: [u64; 3],
    chunk_bytes: u64,
    decode_bytes: u64,
) -> String {
    let channels = if budget.channels > 1 {
        format!(" × {} channels", budget.channels)
    } else {
        String::new()
    };
    format!(
        "{UNRENDERABLE_2D} this view crosses {chunk_count} chunks of {} (z×y×x, {}, {} each){channels} = {} decoded — over the {} per-view budget. {}",
        dims_zyx(chunk_zyx),
        budget.dtype,
        human_bytes(chunk_bytes),
        human_bytes(decode_bytes),
        human_bytes_binary(MAX_ORTHOGONAL_VIEW_DECODE_BYTES),
        fix_advice(budget, levels, false),
    )
}

/// Distinct chunks the three planes through the volume centre cross: each plane covers a
/// chunk slab, and the slabs share their lines and the centre chunk.
pub fn central_planes_chunk_count(level: LevelGeometry) -> u64 {
    let [x, y, z] = level.chunk_counts_xyz();
    (x * y + x * z + y * z + 1).saturating_sub(x + y + z)
}

/// What to change in the store. Rechunking is always named when the chunks exceed a page; a
/// pyramid when there is none or when the coarsest level is too large for an overview.
fn fix_advice(budget: &StorageBudget, levels: &[LevelGeometry], for_3d: bool) -> String {
    let level0 = levels[0];
    let rechunk = level0.chunk_voxels() > GPU_PAGE_VOXELS;
    let target = dims_zyx(budget.suggested_chunk_zyx);
    let more_levels = extra_levels_for_overview(
        *levels.last().expect("levels are not empty"),
        budget.channels,
    );
    let pyramid = if !budget.pyramid {
        Some(format!(
            "add a pyramid (≈{} 2× levels, so the coarsest is ≤{} voxels)",
            more_levels.max(1),
            human_count(GPU_PAGE_COUNT * GPU_PAGE_VOXELS)
        ))
    } else if more_levels > 0 {
        Some(format!("add ≈{more_levels} more 2× pyramid levels"))
    } else {
        None
    };
    let advice = match (rechunk, pyramid) {
        (true, Some(pyramid)) => format!("Rechunk to ≤{target} (z×y×x) and {pyramid}."),
        (true, None) => format!("Rechunk to ≤{target} (z×y×x)."),
        (false, Some(pyramid)) => {
            let mut text = pyramid;
            text[..1].make_ascii_uppercase();
            format!("{text}.")
        }
        (false, None) => "Zoom in to cross fewer chunks.".to_owned(),
    };
    if for_3d || !rechunk {
        advice
    } else {
        format!("{advice} Zooming in may also help.")
    }
}

/// Uniform 2× halvings of the coarsest level until it fits the four pages whole.
fn extra_levels_for_overview(coarsest: LevelGeometry, channels: u32) -> u32 {
    let mut shape = coarsest.shape_xyz;
    let mut levels = 0;
    while product(shape).saturating_mul(u64::from(channels.max(1)))
        > GPU_PAGE_COUNT * GPU_PAGE_VOXELS
        && levels < 32
    {
        shape = shape.map(|extent| extent.div_ceil(2).max(1));
        levels += 1;
    }
    levels
}

/// A page-sized chunk near the current one: each axis rounded down to a power of two (no larger
/// than the array), then the largest axis halved until the chunk fits one page. Ties halve Z
/// first: the target data is anisotropic with coarse Z, so few Z planes per chunk is natural.
pub fn suggested_chunk_xyz(level: LevelGeometry) -> [u64; 3] {
    let mut chunk = level.effective_chunk_xyz().map(floor_power_of_two);
    while product(chunk) > GPU_PAGE_VOXELS {
        let mut largest = 2;
        for axis in [1, 0] {
            if chunk[axis] > chunk[largest] {
                largest = axis;
            }
        }
        chunk[largest] = (chunk[largest] / 2).max(1);
    }
    chunk
}

fn floor_power_of_two(value: u64) -> u64 {
    if value <= 1 {
        1
    } else {
        1 << (63 - value.leading_zeros())
    }
}

fn product(values: [u64; 3]) -> u64 {
    values
        .iter()
        .fold(1_u64, |total, value| total.saturating_mul(*value))
}

fn zyx(xyz: [u64; 3]) -> [u64; 3] {
    [xyz[2], xyz[1], xyz[0]]
}

pub fn dims_zyx(zyx: [u64; 3]) -> String {
    format!("{}×{}×{}", zyx[0], zyx[1], zyx[2])
}

fn describe_chunk(level: LevelGeometry, dtype: &str, dtype_bytes: u64) -> String {
    format!(
        "{} (z×y×x, {} voxels, {} as {dtype})",
        dims_zyx(zyx(level.chunk_xyz)),
        human_count(level.chunk_voxels()),
        human_bytes(level.chunk_voxels() * dtype_bytes),
    )
}

/// Decimal bytes, as people quote file sizes: "131 MB", "6.3 GB".
pub fn human_bytes(bytes: u64) -> String {
    let value = bytes as f64;
    let (scaled, unit) = if value >= 1e9 {
        (value / 1e9, "GB")
    } else if value >= 1e6 {
        (value / 1e6, "MB")
    } else if value >= 1e3 {
        (value / 1e3, "kB")
    } else {
        return format!("{bytes} B");
    };
    if scaled >= 100.0 {
        format!("{scaled:.0} {unit}")
    } else {
        format!("{scaled:.1} {unit}")
    }
}

/// Binary sizes for the fixed budgets, which are powers of two: "4 MiB", "2 GiB".
fn human_bytes_binary(bytes: u64) -> String {
    const GIB: u64 = 1024 * 1024 * 1024;
    const MIB: u64 = 1024 * 1024;
    if bytes >= GIB && bytes % GIB == 0 {
        format!("{} GiB", bytes / GIB)
    } else if bytes >= MIB && bytes % MIB == 0 {
        format!("{} MiB", bytes / MIB)
    } else {
        human_bytes(bytes)
    }
}

fn human_count(count: u64) -> String {
    let value = count as f64;
    if value >= 1e9 {
        format!("{:.1} G", value / 1e9)
    } else if value >= 1e6 {
        format!("{:.1} M", value / 1e6)
    } else if value >= 1e3 {
        format!("{:.0} k", value / 1e3)
    } else {
        count.to_string()
    }
}

#[cfg(test)]
mod tests;
