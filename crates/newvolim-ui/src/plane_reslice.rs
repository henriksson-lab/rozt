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
}
