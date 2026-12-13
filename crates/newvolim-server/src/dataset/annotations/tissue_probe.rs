//! Content tests for context picking: does an image channel hold displayed tissue at a point,
//! or anywhere along a ray segment? Reads native chunks at one pyramid level through the
//! session's decoded-chunk cache, so repeated picks over the same region stay cheap.
use super::error::AnnotationError;
use newvolim_portable::session::{LocalSession, NativeChunkScalar};
use newvolim_render::LayerRenderLimits;
use newvolim_scene::LayerId;
use std::{collections::HashMap, sync::Arc};

/// Upper bound on samples along one ray inside one instance.
const MAX_RAY_SAMPLES: usize = 4_096;

pub(super) struct TissueProbe<'a> {
    session: &'a LocalSession,
    layer: LayerId,
    channel: u32,
    level: u32,
    /// Level-0 voxels per voxel of `level`, per axis.
    scale: [f64; 3],
    shape: [u64; 3],
    chunk: [u64; 3],
    counts: [u64; 3],
    threshold: f64,
    chunks: HashMap<u32, Option<(NativeChunkScalar, Arc<Vec<u8>>, [u64; 3])>>,
}

impl<'a> TissueProbe<'a> {
    /// Choose the finest level whose largest axis is at most `max_axis` voxels (the coarsest
    /// level when none is that small). A value is tissue when it exceeds `threshold`.
    pub(super) fn new(
        session: &'a LocalSession,
        layer: LayerId,
        channel: u32,
        max_axis: u64,
        threshold: f64,
    ) -> Result<Self, AnnotationError> {
        let bad = |e: &dyn std::fmt::Display| AnnotationError::bad_request(e.to_string());
        let spacings = session
            .portable_layer_level_spacings(layer)
            .map_err(|e| bad(&e))?;
        let levels = spacings.len().max(1) as u32;
        let mut chosen = None;
        for level in 0..levels {
            let request = session
                .local_layer_source_request_at_level(layer, level, channel)
                .map_err(|e| bad(&e))?;
            let shape: [u64; 3] = std::array::from_fn(|d| request.source.spatial_shape(d));
            let chunk: [u64; 3] =
                std::array::from_fn(|d| request.source.spatial_chunk_shape(d).max(1));
            chosen = Some((level, shape, chunk));
            if shape.iter().copied().max().unwrap_or(0) <= max_axis {
                break;
            }
        }
        let (level, shape, chunk) =
            chosen.ok_or_else(|| AnnotationError::bad_request("image has no pyramid level"))?;
        let base = session
            .local_layer_source_request_at_level(layer, 0, channel)
            .map_err(|e| bad(&e))?;
        let scale = std::array::from_fn(|d| {
            base.source.spatial_shape(d) as f64 / shape[d].max(1) as f64
        });
        Ok(Self {
            session,
            layer,
            channel,
            level,
            scale,
            shape,
            chunk,
            counts: std::array::from_fn(|d| shape[d].div_ceil(chunk[d])),
            threshold,
            chunks: HashMap::new(),
        })
    }

    /// Smallest level-0 step that still visits every voxel of the probed level.
    pub(super) fn level0_step(&self) -> f64 {
        self.scale.iter().copied().fold(f64::INFINITY, f64::min).max(1.0)
    }

    /// Whether a level-0 voxel-edge point lies inside the probed volume or within `margin`
    /// level-0 voxels of it.
    pub(super) fn reaches(&self, level0: [f64; 3], margin: f64) -> bool {
        (0..3).all(|d| {
            let extent = self.shape[d] as f64 * self.scale[d];
            level0[d] >= -margin && level0[d] <= extent + margin
        })
    }

    /// Tissue at a level-0 voxel index (voxel-edge coordinates: index = floor).
    pub(super) fn tissue_at_edge_coordinate(
        &mut self,
        level0: [f64; 3],
    ) -> Result<bool, AnnotationError> {
        let mut voxel = [0u64; 3];
        for d in 0..3 {
            let v = (level0[d] / self.scale[d]).floor();
            if !v.is_finite() || v < 0.0 || v >= self.shape[d] as f64 {
                return Ok(false);
            }
            voxel[d] = v as u64;
        }
        Ok(self.value(voxel)?.is_some_and(|value| value > self.threshold))
    }

    /// Ray parameter of the first tissue sample between `near` and `far`, for a ray given in
    /// level-0 voxel-centre coordinates (`origin + t * direction`).
    pub(super) fn first_tissue_on_ray(
        &mut self,
        origin: [f64; 3],
        direction: [f64; 3],
        near: f64,
        far: f64,
    ) -> Result<Option<f64>, AnnotationError> {
        let length = direction.iter().map(|v| v * v).sum::<f64>().sqrt();
        if !(length > 0.0) || !(far > near) {
            return Ok(None);
        }
        let span = (far - near) * length;
        let samples = ((span / self.level0_step()).ceil() as usize + 1).min(MAX_RAY_SAMPLES);
        let dt = (far - near) / samples.max(1) as f64;
        for i in 0..=samples {
            let t = near + dt * i as f64;
            // Voxel centres sit on integers; shift to edge coordinates.
            let point = std::array::from_fn(|d| origin[d] + direction[d] * t + 0.5);
            if self.tissue_at_edge_coordinate(point)? {
                return Ok(Some(t));
            }
        }
        Ok(None)
    }

    fn value(&mut self, voxel: [u64; 3]) -> Result<Option<f64>, AnnotationError> {
        let chunk_xyz: [u64; 3] = std::array::from_fn(|d| voxel[d] / self.chunk[d]);
        let index = chunk_xyz[0]
            + self.counts[0] * (chunk_xyz[1] + self.counts[1] * chunk_xyz[2]);
        let Ok(index) = u32::try_from(index) else {
            return Ok(None);
        };
        if !self.chunks.contains_key(&index) {
            let loaded = self
                .session
                .layer_chunk_native_cached(
                    LayerRenderLimits::new(usize::MAX, usize::MAX),
                    self.layer,
                    self.level,
                    self.channel,
                    &[index],
                )
                .ok()
                .and_then(|(scalar, mut chunks)| chunks.pop().map(|bytes| (scalar, bytes)))
                .map(|(scalar, bytes)| {
                    let extent = std::array::from_fn(|d| {
                        (self.shape[d] - chunk_xyz[d] * self.chunk[d]).min(self.chunk[d])
                    });
                    (scalar, bytes, extent)
                });
            self.chunks.insert(index, loaded);
        }
        let Some((scalar, bytes, extent)) = self.chunks.get(&index).and_then(Option::as_ref)
        else {
            return Ok(None);
        };
        let local: [u64; 3] = std::array::from_fn(|d| voxel[d] - chunk_xyz[d] * self.chunk[d]);
        let offset = (local[0] + extent[0] * (local[1] + extent[1] * local[2])) as usize;
        let width = scalar.bytes();
        let Some(raw) = bytes.get(offset * width..(offset + 1) * width) else {
            return Ok(None);
        };
        Ok(Some(match scalar {
            NativeChunkScalar::U8 => f64::from(raw[0]),
            NativeChunkScalar::U16 => f64::from(u16::from_le_bytes([raw[0], raw[1]])),
            NativeChunkScalar::U32 => {
                f64::from(u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]))
            }
            NativeChunkScalar::F32 => {
                f64::from(f32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]))
            }
        }))
    }
}
