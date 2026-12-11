//! Native-testable sampling geometry for oblique planes. No IO, stores or DOM.

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct ResliceGridIdentity {
    origin: [u64; 3],
    horizontal: [u64; 3],
    vertical: [u64; 3],
    size: [u32; 2],
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ResliceGrid {
    /// Native source voxel-centre coordinates; integer values name exact voxels.
    pub origin: [f64; 3],
    pub horizontal: [f64; 3],
    pub vertical: [f64; 3],
    pub size: [u32; 2],
}

impl ResliceGrid {
    pub fn identity(self) -> ResliceGridIdentity {
        ResliceGridIdentity {
            origin: self.origin.map(f64::to_bits),
            horizontal: self.horizontal.map(f64::to_bits),
            vertical: self.vertical.map(f64::to_bits),
            size: self.size,
        }
    }
    pub fn point(self, x: u32, y: u32) -> [f64; 3] {
        std::array::from_fn(|d| {
            self.origin[d] + x as f64 * self.horizontal[d] + y as f64 * self.vertical[d]
        })
    }
    pub fn corners(q: [f64; 3], shape: [u32; 3]) -> Option<[([u32; 3], f64); 8]> {
        if shape.contains(&0)
            || (0..3).any(|d| !q[d].is_finite() || q[d] < -0.5 || q[d] > shape[d] as f64 - 0.5)
        {
            return None;
        }
        let q = std::array::from_fn::<_, 3, _>(|d| q[d].clamp(0., (shape[d] - 1) as f64));
        let lo = q.map(|v| v.floor() as u32);
        let f = std::array::from_fn::<_, 3, _>(|d| q[d] - lo[d] as f64);
        Some(std::array::from_fn(|k| {
            (
                std::array::from_fn(|d| (lo[d] + ((k >> d) & 1) as u32).min(shape[d] - 1)),
                (0..3)
                    .map(|d| if (k >> d) & 1 == 0 { 1. - f[d] } else { f[d] })
                    .product(),
            )
        }))
    }
    pub fn touched_chunks(self, shape: [u32; 3], chunk: [u32; 3]) -> Result<Vec<[u32; 3]>, String> {
        if chunk.contains(&0)
            || self.size.contains(&0)
            || self.size[0] as u64 * self.size[1] as u64 > 65536
        {
            return Err("invalid or oversized reslice tile".into());
        }
        if shape.contains(&0) {
            return Ok(Vec::new());
        }
        let corners = [
            self.point(0, 0),
            self.point(self.size[0] - 1, 0),
            self.point(0, self.size[1] - 1),
            self.point(self.size[0] - 1, self.size[1] - 1),
        ];
        let lo = std::array::from_fn::<_, 3, _>(|d| {
            corners.iter().map(|p| p[d]).fold(f64::INFINITY, f64::min)
        });
        let hi = std::array::from_fn::<_, 3, _>(|d| {
            corners
                .iter()
                .map(|p| p[d])
                .fold(f64::NEG_INFINITY, f64::max)
        });
        if (0..3).any(|d| !lo[d].is_finite() || !hi[d].is_finite()) {
            return Err("nonfinite reslice geometry".into());
        }
        if (0..3).any(|d| hi[d] < -0.5 || lo[d] > shape[d] as f64 - 0.5) {
            return Ok(Vec::new());
        }
        let start = std::array::from_fn::<_, 3, _>(|d| {
            lo[d].clamp(0., (shape[d] - 1) as f64).floor() as u32 / chunk[d]
        });
        let end = std::array::from_fn::<_, 3, _>(|d| {
            hi[d].clamp(0., (shape[d] - 1) as f64).ceil() as u32 / chunk[d]
        });
        let count = (0..3)
            .try_fold(1u64, |n, d| n.checked_mul((end[d] - start[d] + 1) as u64))
            .ok_or("reslice chunk count overflow")?;
        if count > 4096 {
            return Err("reslice tile exceeds its source chunk budget".into());
        }
        Ok((start[2]..=end[2])
            .flat_map(|z| {
                (start[1]..=end[1]).flat_map(move |y| (start[0]..=end[0]).map(move |x| [x, y, z]))
            })
            .collect())
    }
    pub fn sample(self, shape: [u32; 3], voxel: impl Fn([u32; 3]) -> Option<f64>) -> Vec<f32> {
        (0..self.size[1])
            .flat_map(|y| {
                let voxel = &voxel;
                (0..self.size[0]).map(move |x| {
                    let Some(corners) = Self::corners(self.point(x, y), shape) else {
                        return f32::NAN;
                    };
                    let mut value = 0.;
                    for (p, w) in corners {
                        if w == 0. {
                            continue;
                        }
                        let Some(v) = voxel(p).filter(|v| v.is_finite()) else {
                            return f32::NAN;
                        };
                        value += w * v;
                    }
                    value as f32
                })
            })
            .collect()
    }
}

/// The resident source chunks one tile samples, in a dense table over the chunk-index box they
/// span (a tile touches a handful of chunks; a hashed lookup per trilinear corner made sampling
/// dominate every plane step of a tilted layer).
pub(crate) struct TileChunks {
    pub start: [u32; 3],
    pub dims: [u32; 3],
    pub words: Vec<ChunkWords>,
}

#[derive(Clone)]
pub(crate) enum ChunkWords {
    /// Not touched by this tile (or not resident): samples there are missing.
    Missing,
    /// Absent on disk: zero fill.
    Fill,
    Resident(std::sync::Arc<[u32]>),
}

/// One source voxel from the tile's chunk table: `None` when its chunk is not resident, 0 when
/// the chunk is absent on disk (zero fill).
pub(crate) fn voxel(
    chunks: &TileChunks,
    shape: [u32; 3],
    chunk: [u32; 3],
    encoding: u32,
    p: [u32; 3],
) -> Option<f64> {
    let block = std::array::from_fn::<_, 3, _>(|d| p[d] / chunk[d]);
    let offset = std::array::from_fn::<_, 3, _>(|d| block[d].wrapping_sub(chunks.start[d]));
    if (0..3).any(|d| offset[d] >= chunks.dims[d]) {
        return None;
    }
    let words = match &chunks.words[offset[0] as usize
        + chunks.dims[0] as usize
            * (offset[1] as usize + chunks.dims[1] as usize * offset[2] as usize)]
    {
        ChunkWords::Missing => return None,
        ChunkWords::Fill => return Some(0.0),
        ChunkWords::Resident(words) => words,
    };
    let local = std::array::from_fn::<_, 3, _>(|d| p[d] - block[d] * chunk[d]);
    let extent = std::array::from_fn::<_, 3, _>(|d| chunk[d].min(shape[d] - block[d] * chunk[d]));
    let index = local[0] as usize
        + extent[0] as usize * (local[1] as usize + extent[1] as usize * local[2] as usize);
    let word = *words.get(index)?;
    Some(if encoding == 1 {
        f32::from_bits(word) as f64
    } else {
        word as f64
    })
}

/// Per-source tile allotments within a pane's tile bound: every source gets all the tiles it
/// needs when they fit together; otherwise the largest needs are capped at one common level
/// (water filling), so sources needing few tiles are never cut to make room for large ones and
/// no bound goes unused. An equal share per source instead truncated every layer of a view with
/// many tilted instances (68 layers: 60 tiles each) even when most layers needed far fewer.
/// Each allotment is at least `floor` (or the need, if smaller), as before.
pub(crate) fn water_fill(needs: &[usize], total: usize, floor: usize) -> Vec<usize> {
    if needs.iter().sum::<usize>() <= total {
        return needs.to_vec();
    }
    let used = |cap: usize| needs.iter().map(|&n| n.min(cap)).sum::<usize>();
    // Largest cap whose total fits; at least `floor`.
    let (mut lo, mut hi) = (0usize, needs.iter().copied().max().unwrap_or(0));
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if used(mid) <= total {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let cap = lo.max(floor);
    let mut allotted = needs.iter().map(|&n| n.min(cap)).collect::<Vec<_>>();
    // Hand the remainder below the next cap level to the first sources still short of their need.
    let mut spare = total.saturating_sub(allotted.iter().sum::<usize>());
    for (allot, &need) in allotted.iter_mut().zip(needs) {
        if spare == 0 {
            break;
        }
        if *allot < need {
            *allot += 1;
            spare -= 1;
        }
    }
    allotted
}

/// The (h, v) rectangle in which the plane `p[c] = cut` crosses a source box of `shape` voxels
/// (voxel i spanning i..i+1, as in `PlaneLayerMapping`: box 0..shape), mapped into reference
/// space by `to_reference`; `None` when the plane misses the box. Used to skip, per tilted layer, the pane
/// tiles that cannot touch it before any per-tile geometry is computed.
pub(crate) fn plane_footprint(
    shape: [u32; 3],
    axes: (usize, usize, usize),
    cut: f64,
    to_reference: impl Fn([f64; 3]) -> [f64; 3],
) -> Option<[f64; 4]> {
    let (h, v, c) = axes;
    let corner = |i: usize| -> [f64; 3] {
        to_reference(std::array::from_fn(|d| {
            if i >> d & 1 == 1 { shape[d] as f64 } else { 0.0 }
        }))
    };
    let corners = (0..8).map(corner).collect::<Vec<_>>();
    let mut rect = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
    let mut add = |p: [f64; 3]| {
        rect[0] = rect[0].min(p[h]);
        rect[1] = rect[1].min(p[v]);
        rect[2] = rect[2].max(p[h]);
        rect[3] = rect[3].max(p[v]);
    };
    for a in 0..8usize {
        for d in 0..3 {
            let b = a | 1 << d;
            if b == a {
                continue;
            }
            let (pa, pb) = (corners[a], corners[b]);
            let (da, db) = (pa[c] - cut, pb[c] - cut);
            if da == 0.0 {
                add(pa);
            }
            if db == 0.0 {
                add(pb);
            }
            if (da < 0.0 && db > 0.0) || (da > 0.0 && db < 0.0) {
                let t = da / (da - db);
                add(std::array::from_fn(|k| pa[k] + t * (pb[k] - pa[k])));
            }
        }
    }
    (rect[0] <= rect[2] && rect[1] <= rect[3] && rect.iter().all(|x| x.is_finite())).then_some(rect)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn oblique_ramp_and_chunk_boundary_are_trilinear() {
        let grid = ResliceGrid {
            origin: [1.25, 1.5, 0.5],
            horizontal: [0.5, 0.25, 0.],
            vertical: [0., 0., 0.5],
            size: [3, 2],
        };
        let values = grid.sample([5, 5, 5], |p| {
            Some(p[0] as f64 + 10. * p[1] as f64 + 100. * p[2] as f64)
        });
        assert_eq!(values, vec![66.25, 69.25, 72.25, 116.25, 119.25, 122.25]);
        let chunks = grid.touched_chunks([5, 5, 5], [2; 3]).unwrap();
        assert!(chunks.contains(&[0, 0, 0]) && chunks.contains(&[1, 1, 0]));
    }
    #[test]
    fn missing_data_is_not_filled_and_grid_identity_includes_pose() {
        let grid = ResliceGrid {
            origin: [1.5; 3],
            horizontal: [1., 0., 0.],
            vertical: [0., 1., 0.],
            size: [2, 1],
        };
        assert!(grid.sample([4; 3], |p| (p != [2; 3]).then_some(10.))[0].is_nan());
        let changed = ResliceGrid {
            origin: [1.6; 3],
            ..grid
        };
        assert_ne!(grid.identity(), changed.identity());
        assert_eq!(grid.sample([4; 3], |_| Some(7.)), vec![7.; 2]);
    }

    #[test]
    fn absent_chunks_sample_as_zero_fill_and_unresident_ones_as_missing() {
        // Three chunks of 2x2x2 voxels along x: resident (value 7), absent on disk, not resident.
        let chunks = TileChunks {
            start: [0, 0, 0],
            dims: [3, 1, 1],
            words: vec![
                ChunkWords::Resident(std::sync::Arc::from(vec![7u32; 8])),
                ChunkWords::Fill,
                ChunkWords::Missing,
            ],
        };
        let shape = [6, 2, 2];
        assert_eq!(voxel(&chunks, shape, [2; 3], 0, [1, 1, 1]), Some(7.0));
        assert_eq!(voxel(&chunks, shape, [2; 3], 0, [2, 0, 1]), Some(0.0));
        assert_eq!(voxel(&chunks, shape, [2; 3], 0, [5, 1, 0]), None);
        // Outside the tile's chunk table.
        assert_eq!(voxel(&chunks, [8, 2, 2], [2; 3], 0, [7, 0, 0]), None);
        // A trilinear sample across the resident/absent boundary blends towards the fill.
        let grid = ResliceGrid {
            origin: [1.5, 0., 0.],
            horizontal: [1., 0., 0.],
            vertical: [0., 1., 0.],
            size: [1, 1],
        };
        let values = grid.sample(shape, |p| voxel(&chunks, shape, [2; 3], 0, p));
        assert_eq!(values, vec![3.5]);
    }

    #[test]
    fn water_fill_gives_every_source_its_need_when_the_bound_allows() {
        // 68 tilted layers needing 20-90 tiles each fit a 4096 bound together: nothing is cut
        // (an equal share gave each at most 60).
        let needs = (0..68).map(|i| 20 + i).collect::<Vec<_>>();
        assert!(needs.iter().sum::<usize>() <= 4096);
        assert_eq!(water_fill(&needs, 4096, 16), needs);
    }

    #[test]
    fn water_fill_caps_only_the_largest_needs() {
        let allotted = water_fill(&[10, 500, 30, 2000], 1000, 16);
        assert_eq!(allotted[0], 10);
        assert_eq!(allotted[2], 30);
        assert_eq!(allotted.iter().sum::<usize>(), 1000);
        assert!(allotted[1].abs_diff(allotted[3]) <= 1);
        // The floor still applies when the bound is tiny.
        assert_eq!(water_fill(&[100, 100, 100], 30, 16), vec![16, 16, 16]);
    }

    #[test]
    fn plane_footprint_of_a_tilted_box() {
        // Identity: the XZ plane y = 2 crosses a 4x4x8 box in x 0..4, z 0..8.
        let rect = plane_footprint([4, 4, 8], (0, 2, 1), 2.0, |p| p).unwrap();
        assert_eq!(rect, [0.0, 0.0, 4.0, 8.0]);
        assert!(plane_footprint([4, 4, 8], (0, 2, 1), 9.0, |p| p).is_none());
        // Rotated 90 degrees about z (x' = -y, y' = x) and shifted: the plane y' = 1 crosses
        // source x = 1, i.e. the full source y range -> x' in -4..0.
        let rect = plane_footprint([4, 4, 8], (0, 2, 1), 1.0, |p| [-p[1], p[0], p[2]]).unwrap();
        assert_eq!(rect, [-4.0, 0.0, 0.0, 8.0]);
    }
}
