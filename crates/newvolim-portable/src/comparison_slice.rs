//! Bounded on-demand sampling of image instances into one physical reference plane.
//! The source arrays/chunk cache remain native; only the requested RGBA plane is produced.
use crate::{
    render_budget::MAX_ORTHOGONAL_VIEW_DECODE_BYTES,
    session::{portable_scalar_type, LocalLayerRenderRequest, LocalSession},
};
use newvolim_render::{LayerRenderLimits, PortableChannelTransfer, PortableScalarType};
use newvolim_scene::LayerTransform;
use std::{collections::BTreeSet, sync::Arc};

#[derive(Clone, Copy, Debug)]
pub struct PhysicalSliceGrid {
    pub origin: [f64; 3],
    pub horizontal: [f64; 3],
    pub vertical: [f64; 3],
    pub size: [u32; 2],
}
impl PhysicalSliceGrid {
    pub fn point(self, index: usize) -> [f64; 3] {
        let x = (index % self.size[0] as usize) as f64;
        let y = (index / self.size[0] as usize) as f64;
        std::array::from_fn(|d| self.origin[d] + self.horizontal[d] * x + self.vertical[d] * y)
    }
    fn pixels(self) -> Result<usize, String> {
        let n = (self.size[0] as usize)
            .checked_mul(self.size[1] as usize)
            .ok_or("slice dimensions overflow")?;
        if n == 0
            || n > 4 * 1024 * 1024
            || self
                .origin
                .iter()
                .chain(self.horizontal.iter())
                .chain(self.vertical.iter())
                .any(|v| !v.is_finite())
        {
            return Err("comparison slice exceeds the four-million-pixel view budget or has invalid geometry".into());
        }
        Ok(n)
    }
}

pub fn needs_common_frame(session: &LocalSession) -> bool {
    let layers = session.layer_channels();
    layers.len() > 1 || layers.iter().any(|l| !l.transform.placement.is_identity())
}

struct Plan {
    level: u32,
    request: LocalLayerRenderRequest,
    transform: LayerTransform,
    shape: [u64; 3],
    chunk: [u64; 3],
    counts: [u64; 3],
    indices: Vec<u32>,
    decode_bytes: u64,
}
impl Plan {
    fn coordinate(&self, p: [f64; 3]) -> Option<[f64; 3]> {
        let q = self.transform.world_to_voxel(p);
        if (0..3).any(|d| !q[d].is_finite() || q[d] < -0.5 || q[d] > self.shape[d] as f64 - 0.5) {
            return None;
        }
        Some(std::array::from_fn(|d| {
            q[d].clamp(0., self.shape[d] as f64 - 1.)
        }))
    }
    fn corners(q: [f64; 3], shape: [u64; 3]) -> [([u64; 3], f64); 8] {
        let lo = q.map(|v| v.floor() as u64);
        let fraction = std::array::from_fn::<_, 3, _>(|d| q[d] - lo[d] as f64);
        std::array::from_fn(|k| {
            (
                std::array::from_fn(|d| (lo[d] + ((k >> d) & 1) as u64).min(shape[d] - 1)),
                (0..3)
                    .map(|d| {
                        if (k >> d) & 1 == 0 {
                            1. - fraction[d]
                        } else {
                            fraction[d]
                        }
                    })
                    .product(),
            )
        })
    }
    fn chunk_index(&self, p: [u64; 3]) -> Result<u32, String> {
        let c = std::array::from_fn::<_, 3, _>(|d| p[d] / self.chunk[d]);
        u32::try_from(c[0] + self.counts[0] * (c[1] + self.counts[1] * c[2]))
            .map_err(|_| "comparison chunk index exceeds u32".into())
    }
    fn plan(
        session: &LocalSession,
        request: LocalLayerRenderRequest,
        level: u32,
        grid: PhysicalSliceGrid,
    ) -> Result<Self, String> {
        let transform = session
            .portable_layer_level_transform(request.layer.layer_id, level)
            .map_err(|e| e.to_string())?;
        let shape = std::array::from_fn(|d| request.source.spatial_shape(d));
        let chunk = std::array::from_fn(|d| request.source.spatial_chunk_shape(d).max(1));
        let counts = std::array::from_fn(|d| shape[d].div_ceil(chunk[d]));
        let mut plan = Self {
            level,
            request,
            transform,
            shape,
            chunk,
            counts,
            indices: Vec::new(),
            decode_bytes: 0,
        };
        let mut indices = BTreeSet::new();
        for pixel in 0..grid.pixels()? {
            if let Some(q) = plan.coordinate(grid.point(pixel)) {
                for (p, w) in Self::corners(q, shape) {
                    if w > 0. {
                        indices.insert(plan.chunk_index(p)?);
                        if indices.len() > 4096 {
                            return Err(
                                "comparison slice touches more than 4096 chunks at this level"
                                    .into(),
                            );
                        }
                    }
                }
            }
        }
        if indices.len() > 4096 {
            return Err("comparison slice touches more than 4096 chunks at this level".into());
        }
        plan.indices = indices.into_iter().collect();
        let width = crate::session::portable_dtype_width(&plan.request.source.dtype)
            .map_err(|e| e.to_string())? as u64;
        let voxels = (0..3).fold(1_u64, |n, d| n.saturating_mul(chunk[d].min(shape[d])));
        plan.decode_bytes = voxels
            .saturating_mul(plan.indices.len() as u64)
            // Decoded native uint8/uint16 samples occupy u32 cache words as well.
            .saturating_mul(width.max(4))
            .saturating_mul(plan.request.layer.channels.len() as u64);
        Ok(plan)
    }
}

struct Loaded {
    plan: Plan,
    words: Vec<Vec<Arc<Vec<u32>>>>,
    transfers: Vec<PortableChannelTransfer>,
    scalar: PortableScalarType,
}
impl Loaded {
    fn sample(&self, q: [f64; 3], channel: usize) -> Option<f64> {
        let mut value = 0.;
        for (p, w) in Plan::corners(q, self.plan.shape) {
            if w == 0. {
                continue;
            }
            let chunk = std::array::from_fn::<_, 3, _>(|d| p[d] / self.plan.chunk[d]);
            let index = self.plan.chunk_index(p).ok()?;
            let position = self.plan.indices.binary_search(&index).ok()?;
            let local = std::array::from_fn::<_, 3, _>(|d| p[d] - chunk[d] * self.plan.chunk[d]);
            let logical = std::array::from_fn::<_, 3, _>(|d| {
                (self.plan.shape[d] - chunk[d] * self.plan.chunk[d]).min(self.plan.chunk[d])
            });
            let offset = (local[0] + logical[0] * (local[1] + logical[1] * local[2])) as usize;
            let word = *self.words.get(channel)?.get(position)?.get(offset)?;
            value += w * f64::from(crate::routes::portable_scalar_value(self.scalar, word));
        }
        Some(value)
    }
}

/// Colour samples are trilinear; acquisition edge half-voxels clamp to the edge
/// sample. Empty support is transparent, never extrapolated across an image edge.
pub fn render(
    session: &LocalSession,
    grid: PhysicalSliceGrid,
    window_overrides: &[(usize, [f64; 2])],
) -> Result<Vec<u8>, String> {
    let pixels = grid.pixels()?;
    let limits = LayerRenderLimits::new(4, 4);
    let base = session
        .local_layer_render_requests(limits)
        .map_err(|e| e.to_string())?;
    if base.is_empty() {
        return Ok(vec![0; pixels * 4]);
    }
    let mut levels = Vec::new();
    let mut maxima = Vec::new();
    for image in &base {
        let spacings = session
            .portable_layer_level_spacings(image.layer.layer_id)
            .map_err(|e| e.to_string())?;
        let max = spacings
            .len()
            .checked_sub(1)
            .ok_or("image has no pyramid")? as u32;
        let mut selected = 0;
        for level in 0..=max {
            let transform = session
                .portable_layer_level_transform(image.layer.layer_id, level)
                .map_err(|e| e.to_string())?;
            let h = transform.world_direction_to_voxel(grid.horizontal);
            let v = transform.world_direction_to_voxel(grid.vertical);
            let length = |p: [f64; 3]| p.iter().map(|v| v * v).sum::<f64>().sqrt();
            if length(h) >= 0.99 && length(v) >= 0.99 {
                selected = level;
            }
        }
        levels.push(selected);
        maxima.push(max);
    }
    let plans = loop {
        let requests = session
            .local_layer_render_requests_at_levels(limits, &levels)
            .map_err(|e| e.to_string())?;
        let candidates = requests
            .into_iter()
            .zip(&levels)
            .map(|(request, &level)| Plan::plan(session, request, level, grid))
            .collect::<Vec<_>>();
        let costs = candidates
            .iter()
            .map(|p| p.as_ref().map(|p| p.decode_bytes).unwrap_or(u64::MAX))
            .collect::<Vec<_>>();
        let bytes = costs.iter().fold(0u64, |sum, &n| sum.saturating_add(n));
        if bytes <= MAX_ORTHOGONAL_VIEW_DECODE_BYTES {
            break candidates.into_iter().collect::<Result<Vec<_>, _>>()?;
        }
        let next = (0..levels.len())
            .filter(|&i| levels[i] < maxima[i])
            .max_by_key(|&i| costs[i])
            .ok_or("comparison slice exceeds the decode/chunk budget even at coarsest levels")?;
        levels[next] += 1;
    };
    let mut loaded = Vec::new();
    let primary = session
        .layer_channels()
        .into_iter()
        .find(|l| l.instance_id == "primary")
        .map(|l| l.layer_id);
    for plan in plans {
        let scalar = portable_scalar_type(&plan.request.source.dtype).map_err(|e| e.to_string())?;
        let mut words = Vec::new();
        let mut transfers = Vec::new();
        for channel in &plan.request.layer.channels {
            words.push(if plan.indices.is_empty() {
                Vec::new()
            } else {
                session
                    .layer_chunk_words_cached(
                        limits,
                        plan.request.layer.layer_id,
                        plan.level,
                        channel.source_index,
                        &plan.indices,
                    )
                    .map_err(|e| e.to_string())?
            });
            let mut transfer = PortableChannelTransfer::from(channel);
            if Some(plan.request.layer.layer_id.0) == primary {
                if let Some((_, [start, end])) = window_overrides
                    .iter()
                    .find(|(index, _)| *index == channel.source_index as usize)
                {
                    if !start.is_finite() || !end.is_finite() || start >= end {
                        return Err("comparison window must be finite and increasing".into());
                    }
                    transfer.window_start = *start;
                    transfer.window_end = *end;
                }
            }
            transfers.push(transfer);
        }
        loaded.push(Loaded {
            plan,
            words,
            transfers,
            scalar,
        });
    }
    let mut rgba = Vec::with_capacity(pixels * 4);
    for pixel in 0..pixels {
        let point = grid.point(pixel);
        let mut output = [0f32; 4];
        for layer in &loaded {
            let Some(q) = layer.plan.coordinate(point) else {
                continue;
            };
            let mut samples = [f64::NAN; 4];
            for (channel, sample) in samples[..layer.transfers.len()].iter_mut().enumerate() {
                *sample = layer.sample(q, channel).unwrap_or(f64::NAN);
            }
            let colour = newvolim_render::composite_portable_scene_samples(&[(
                &layer.transfers,
                &samples[..layer.transfers.len()],
            )])
            .map_err(|e| e.to_string())?;
            for d in 0..4 {
                output[d] = colour[d] + output[d] * (1. - colour[3]);
            }
        }
        rgba.extend(crate::routes::portable_linear_premultiplied_to_srgb8(
            output,
        ));
    }
    Ok(rgba)
}

fn reference(
    session: &LocalSession,
    level: u32,
) -> Result<([u32; 3], LayerTransform, LayerTransform), String> {
    let primary = session
        .layer_channels()
        .into_iter()
        .find(|l| l.instance_id == "primary")
        .ok_or("comparison has no primary reference")?;
    let (levels, _) = session
        .layer_storage(newvolim_scene::LayerId(primary.layer_id))
        .map_err(|e| e.to_string())?;
    let shape = levels
        .get(level as usize)
        .ok_or("reference pyramid level is absent")?
        .shape_xyz;
    let shape = shape
        .map(u32::try_from)
        .into_iter()
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| "reference shape exceeds u32")?;
    Ok((
        [shape[0], shape[1], shape[2]],
        session
            .portable_level_transform(level)
            .map_err(|e| e.to_string())?,
        session
            .portable_level_transform(0)
            .map_err(|e| e.to_string())?,
    ))
}

pub fn tile(
    session: &LocalSession,
    plane: newvolim_protocol::OrthogonalPlane,
    level: u32,
    cut: u32,
    tile_u: u32,
    tile_v: u32,
    edge: u32,
    windows: &[(usize, [f64; 2])],
) -> Result<(Vec<u8>, [u32; 2]), String> {
    let (shape, transform, zero) = reference(session, level)?;
    let (h, v, c) = plane.frame().axis_indices();
    let start = [
        u64::from(tile_u) * u64::from(edge),
        u64::from(tile_v) * u64::from(edge),
    ];
    if start[0] >= u64::from(shape[h]) || start[1] >= u64::from(shape[v]) {
        return Err("comparison tile is outside reference image".into());
    }
    let size = [
        (u64::from(shape[h]) - start[0]).min(u64::from(edge)) as u32,
        (u64::from(shape[v]) - start[1]).min(u64::from(edge)) as u32,
    ];
    let mut coordinate = [0.; 3];
    coordinate[h] = start[0] as f64;
    coordinate[v] = start[1] as f64;
    let mut origin = transform.voxel_to_world(coordinate);
    origin[c] = zero.voxel_to_world(std::array::from_fn(|d| {
        if d == c {
            f64::from(cut)
        } else {
            0.
        }
    }))[c];
    let horizontal =
        transform.voxel_direction_to_world(std::array::from_fn(|d| if d == h { 1. } else { 0. }));
    let vertical =
        transform.voxel_direction_to_world(std::array::from_fn(|d| if d == v { 1. } else { 0. }));
    let rgba = render(
        session,
        PhysicalSliceGrid {
            origin,
            horizontal,
            vertical,
            size,
        },
        windows,
    )?;
    let image = palace_png::RgbaFrame::new(size[0], size[1], rgba).map_err(|e| e.to_string())?;
    Ok((palace_png::encode_rgba(&image), size))
}

pub fn viewport(
    session: &LocalSession,
    plane: newvolim_protocol::OrthogonalPlane,
    cut: u32,
    focus: [f64; 3],
    pane: [u32; 2],
    zoom: f64,
) -> Result<(u32, u32, Vec<u8>), String> {
    let (shape, transform, _) = reference(session, 0)?;
    let (h, v, c) = plane.frame().axis_indices();
    let fit =
        (f64::from(pane[0]) / f64::from(shape[h])).min(f64::from(pane[1]) / f64::from(shape[v]));
    let scale = fit * zoom;
    if !scale.is_finite() || scale <= 0. {
        return Err("comparison viewport scale is invalid".into());
    }
    // View focus is measured from the image edge; the native scientific coordinates
    // are voxel centres. Preserve that distinction instead of rotating screen rows.
    let mut p = focus;
    p[h] += (0.5 - f64::from(pane[0]) * 0.5) / scale - 0.5;
    p[v] += (0.5 - f64::from(pane[1]) * 0.5) / scale - 0.5;
    p[c] = f64::from(cut);
    let grid = PhysicalSliceGrid {
        origin: transform.voxel_to_world(p),
        horizontal: transform.voxel_direction_to_world(std::array::from_fn(|d| {
            if d == h {
                1. / scale
            } else {
                0.
            }
        })),
        vertical: transform.voxel_direction_to_world(std::array::from_fn(|d| {
            if d == v {
                1. / scale
            } else {
                0.
            }
        })),
        size: pane,
    };
    Ok((pane[0], pane[1], render(session, grid, &[])?))
}

pub fn crop(
    session: &LocalSession,
    cut_axis: usize,
    cut: u32,
    bounds: [f64; 4],
    side: u32,
) -> Result<crate::routes::PortableXyCrop, String> {
    let (shape, transform, _) = reference(session, 0)?;
    let (h, v) = match cut_axis {
        2 => (0, 1),
        1 => (0, 2),
        0 => (1, 2),
        _ => return Err("comparison crop has invalid cut axis".into()),
    };
    let low = [
        bounds[0].min(bounds[2]).clamp(0., f64::from(shape[h])),
        bounds[1].min(bounds[3]).clamp(0., f64::from(shape[v])),
    ];
    let high = [
        bounds[0].max(bounds[2]).clamp(0., f64::from(shape[h])),
        bounds[1].max(bounds[3]).clamp(0., f64::from(shape[v])),
    ];
    let extent = [(high[0] - low[0]).max(1.), (high[1] - low[1]).max(1.)];
    let factor = (f64::from(side.max(1)) / extent[0].max(extent[1])).min(1.);
    let size = extent.map(|n| (n * factor).round().max(1.) as u32);
    let step = [
        extent[0] / f64::from(size[0]),
        extent[1] / f64::from(size[1]),
    ];
    let mut p = [0.; 3];
    p[h] = low[0] + 0.5 * step[0] - 0.5;
    p[v] = low[1] + 0.5 * step[1] - 0.5;
    p[cut_axis] = f64::from(cut.min(shape[cut_axis] - 1));
    let grid = PhysicalSliceGrid {
        origin: transform.voxel_to_world(p),
        horizontal: transform.voxel_direction_to_world(std::array::from_fn(|d| {
            if d == h {
                step[0]
            } else {
                0.
            }
        })),
        vertical: transform.voxel_direction_to_world(std::array::from_fn(|d| {
            if d == v {
                step[1]
            } else {
                0.
            }
        })),
        size,
    };
    Ok(crate::routes::PortableXyCrop {
        width: size[0],
        height: size[1],
        rgba: render(session, grid, &[])?,
        level: 0,
        origin_xy: low,
        extent_xy: extent,
        voxel_shape_xyz: shape,
        z: cut,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn oblique_instance_sampling_reuses_native_chunks_with_reference_hidden() {
        let fixture = tempfile::tempdir().unwrap();
        let reference = fixture.path().join("reference.zarr");
        let moving = fixture.path().join("moving.zarr");
        crate::session::write_placement_test_store(&reference, 1, 3, [1., 2., 3.]);
        crate::session::write_placement_test_store(&moving, 1, 2, [1., 2., 3.]);
        let mut session = LocalSession::default();
        session.open_local_omezarr(&reference).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        session
            .bind_image_layer_identity(newvolim_scene::LayerId(0), "reference", "reference-r1")
            .unwrap();
        let id = session
            .add_portable_image_layer_instance(
                &moving,
                "moving".into(),
                "moving-r1".into(),
                "comparison".into(),
            )
            .unwrap();
        let mut channel = session
            .local_layer_render_requests(LayerRenderLimits::new(4, 4))
            .unwrap()
            .into_iter()
            .find(|r| r.layer.layer_id == id)
            .unwrap()
            .layer
            .channels[0]
            .state
            .clone();
        channel.color_srgb = [0, 255, 0];
        channel.window = newvolim_scene::ChannelWindow::new(0., 4000.).unwrap();
        session.set_channel_state(id, 0, channel).unwrap();
        session
            .set_layer_visible(newvolim_scene::LayerId(0), false)
            .unwrap();
        let angle = std::f64::consts::FRAC_PI_8;
        let pose = newvolim_scene::RigidPlacement::new(
            [angle.sin(), 0., 0., angle.cos()],
            [10., 20., 30.],
        )
        .unwrap();
        session.set_image_layer_placement(id, pose).unwrap();
        let transform = session.portable_layer_level_transform(id, 0).unwrap();
        let point = transform.voxel_to_world([2.5, 2.25, 2.]);
        let grid = PhysicalSliceGrid {
            origin: point,
            horizontal: [0.1, 0., 0.],
            vertical: [0., 0.1, 0.],
            size: [1, 1],
        };
        // The analytic source is 1000+200*x, so x=2.5 gives 1500/4000 opacity.
        assert_eq!(render(&session, grid, &[]).unwrap(), [0, 255, 0, 96]);
        let before = session.chunk_cache_stats();
        let mut shifted = pose;
        shifted.translation_xyz[0] += 0.25;
        session.set_image_layer_placement(id, shifted).unwrap();
        let mut grid = grid;
        grid.origin[0] += 0.25;
        assert_eq!(render(&session, grid, &[]).unwrap(), [0, 255, 0, 96]);
        let after = session.chunk_cache_stats();
        assert_eq!(
            before.1, after.1,
            "placement must not invalidate source chunks"
        );
        assert!(after.0 > before.0);
        assert_eq!(
            session.layer_channels()[0].transform.placement,
            newvolim_scene::RigidPlacement::IDENTITY
        );
    }

    #[test]
    fn physical_plane_uses_world_vectors_and_bounded_storage() {
        let grid = PhysicalSliceGrid {
            origin: [10., 20., 30.],
            horizontal: [0., 2., 0.],
            vertical: [0., 0., 3.],
            size: [2, 2],
        };
        assert_eq!(grid.point(3), [10., 22., 33.]);
        assert_eq!(grid.pixels().unwrap(), 4);
        assert!(PhysicalSliceGrid {
            size: [4096, 4096],
            ..grid
        }
        .pixels()
        .is_err());
    }
    #[test]
    fn trilinear_weights_cover_anisotropic_voxel_centres() {
        let samples = Plan::corners([0.25, 0.5, 0.75], [2, 2, 2]);
        assert!((samples.iter().map(|p| p.1).sum::<f64>() - 1.).abs() < 1e-12);
        let linear = samples
            .iter()
            .map(|(p, w)| w * (p[0] as f64 + 10. * p[1] as f64 + 100. * p[2] as f64))
            .sum::<f64>();
        assert!((linear - 80.25).abs() < 1e-12);
    }
}
