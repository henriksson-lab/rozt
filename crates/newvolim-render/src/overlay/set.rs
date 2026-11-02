//! Revision-stable overlay packet shared by CPU and GPU render adapters.

use super::marker_model::{MarkerLayerStats, MarkerPoint, MarkerSegment};
use super::mask_model::{occupied_bounds, MaskVolume};

/// Version 1 has no segment count and no segments; it is still decoded.
pub(super) const MARKER_MAGIC_V1: &[u8; 8] = b"RZMARK01";
const MARKER_MAGIC_V2: &[u8; 8] = b"RZMARK02";
const MARKER_MAGIC_V3: &[u8; 8] = b"RZMARK03";
const MARKER_MAGIC_V4: &[u8; 8] = b"RZMARK04";
const MARKER_MAGIC_V5: &[u8; 8] = b"RZMARK05";
const MARKER_MAGIC: &[u8; 8] = b"RZMARK06";
const MARKER_BYTES: usize = 24;
const SEGMENT_BYTES: usize = 32;
const MASK_HEADER_BYTES_V3: usize = 36;
const MASK_HEADER_BYTES_V4: usize = 40;
const MASK_HEADER_BYTES: usize = 96;

/// The markers of every visible object overlay plus per-overlay counts, and the trail
/// segments of overlays that asked for them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MarkerSet {
    pub layers: Vec<MarkerLayerStats>,
    pub points: Vec<MarkerPoint>,
    pub segments: Vec<MarkerSegment>,
    pub masks: Vec<MaskVolume>,
}

impl MarkerSet {
    pub fn placed_by(&self, placement: newvolim_protocol::RigidPlacement) -> Result<Self, String> {
        let placement = placement.validated()?;
        let point = |zyx: [f32; 3]| {
            let q = placement.transform_point([zyx[2] as f64, zyx[1] as f64, zyx[0] as f64]);
            [q[2] as f32, q[1] as f32, q[0] as f32]
        };
        let mut display = self.clone();
        for p in &mut display.points {
            p.position_zyx = point(p.position_zyx);
        }
        for s in &mut display.segments {
            s.from_zyx = point(s.from_zyx);
            s.to_zyx = point(s.to_zyx);
        }
        for mask in &mut display.masks {
            mask.placement = mask.placement.then(placement)?;
        }
        Ok(display)
    }

    pub fn shown(&self) -> u64 {
        self.layers.iter().map(|layer| layer.shown).sum()
    }

    pub fn total(&self) -> u64 {
        self.layers.iter().map(|layer| layer.total).sum()
    }

    /// Little-endian wire form: magic, layer count, point count, segment count, per layer
    /// (total, shown) as `u64`, then per point ZYX position, world radius, pixel radius as
    /// `f32` and RGBA, then per segment both ZYX end points and the width as `f32` and RGBA.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(
            24 + self.layers.len() * 16
                + self.points.len() * MARKER_BYTES
                + self.segments.len() * SEGMENT_BYTES,
        );
        out.extend_from_slice(MARKER_MAGIC);
        out.extend_from_slice(&(self.layers.len() as u32).to_le_bytes());
        out.extend_from_slice(&(self.points.len() as u32).to_le_bytes());
        out.extend_from_slice(&(self.segments.len() as u32).to_le_bytes());
        out.extend_from_slice(&(self.masks.len() as u32).to_le_bytes());
        for layer in &self.layers {
            out.extend_from_slice(&layer.total.to_le_bytes());
            out.extend_from_slice(&layer.shown.to_le_bytes());
        }
        for point in &self.points {
            for value in point.position_zyx {
                out.extend_from_slice(&value.to_le_bytes());
            }
            out.extend_from_slice(&point.radius_world.to_le_bytes());
            out.extend_from_slice(&point.radius_pixels.to_le_bytes());
            out.extend_from_slice(&point.rgba);
        }
        for segment in &self.segments {
            for value in segment.from_zyx.into_iter().chain(segment.to_zyx) {
                out.extend_from_slice(&value.to_le_bytes());
            }
            out.extend_from_slice(&segment.width_pixels.to_le_bytes());
            out.extend_from_slice(&segment.rgba);
        }
        for mask in &self.masks {
            for value in mask.dimensions_xyz {
                out.extend_from_slice(&value.to_le_bytes());
            }
            for value in mask.voxel_size_xyz {
                out.extend_from_slice(&value.to_le_bytes());
            }
            out.extend_from_slice(&mask.rgba);
            let (encoding, payload) = if mask.palette_indices.is_empty() {
                (0_u8, mask.occupancy.to_vec())
            } else {
                let mut raw = Vec::with_capacity(mask.palette_indices.len() * 4);
                for value in mask.palette_indices.iter() {
                    raw.extend_from_slice(&value.to_le_bytes());
                }
                let mut rle = Vec::new();
                let mut at = 0;
                while at < mask.palette_indices.len() {
                    let value = mask.palette_indices[at];
                    let mut end = at + 1;
                    while end < mask.palette_indices.len()
                        && mask.palette_indices[end] == value
                        && end - at < u32::MAX as usize
                    {
                        end += 1;
                    }
                    rle.extend_from_slice(&((end - at) as u32).to_le_bytes());
                    rle.extend_from_slice(&value.to_le_bytes());
                    at = end;
                }
                if rle.len() < raw.len() {
                    (2_u8, rle)
                } else {
                    (1_u8, raw)
                }
            };
            out.extend_from_slice(&[
                mask.shaded as u8,
                mask.surface_only as u8,
                mask.exclude_volume_boundary as u8,
                encoding,
            ]);
            out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            out.extend_from_slice(&(mask.palette.len() as u32).to_le_bytes());
            for value in mask
                .placement
                .rotation_xyzw
                .into_iter()
                .chain(mask.placement.translation_xyz)
            {
                out.extend_from_slice(&value.to_le_bytes());
            }
            for color in mask.palette.iter() {
                out.extend_from_slice(color);
            }
            out.extend_from_slice(&payload);
        }
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        let take = |at: usize, len: usize| -> Result<&[u8], String> {
            bytes
                .get(at..at.checked_add(len).ok_or("marker offset overflows")?)
                .ok_or_else(|| "marker set is truncated".to_owned())
        };
        let version = match take(0, 8)? {
            magic if magic == MARKER_MAGIC => 6,
            magic if magic == MARKER_MAGIC_V5 => 5,
            magic if magic == MARKER_MAGIC_V4 => 4,
            magic if magic == MARKER_MAGIC_V3 => 3,
            magic if magic == MARKER_MAGIC_V2 => 2,
            magic if magic == MARKER_MAGIC_V1 => 1,
            _ => return Err("not a marker set".into()),
        };
        let u32_at = |at: usize| -> Result<u32, String> {
            Ok(u32::from_le_bytes(
                take(at, 4)?.try_into().expect("four bytes"),
            ))
        };
        let u64_at = |at: usize| -> Result<u64, String> {
            Ok(u64::from_le_bytes(
                take(at, 8)?.try_into().expect("eight bytes"),
            ))
        };
        let f32_at = |at: usize| -> Result<f32, String> {
            Ok(f32::from_le_bytes(
                take(at, 4)?.try_into().expect("four bytes"),
            ))
        };
        let layer_count = u32_at(8)? as usize;
        let point_count = u32_at(12)? as usize;
        let (segment_count, mask_count, header) = match version {
            1 => (0, 0, 16),
            2 => (u32_at(16)? as usize, 0, 20),
            _ => (u32_at(16)? as usize, u32_at(20)? as usize, 24),
        };
        let points_at = header + layer_count * 16;
        let segments_at = points_at
            .checked_add(
                point_count
                    .checked_mul(MARKER_BYTES)
                    .ok_or("too many markers")?,
            )
            .ok_or("too many markers")?;
        let masks_at = segments_at
            .checked_add(
                segment_count
                    .checked_mul(SEGMENT_BYTES)
                    .ok_or("too many segments")?,
            )
            .ok_or("too many segments")?;
        let mut layers = Vec::with_capacity(layer_count);
        for index in 0..layer_count {
            let at = header + index * 16;
            layers.push(MarkerLayerStats {
                total: u64_at(at)?,
                shown: u64_at(at + 8)?,
            });
        }
        let mut points = Vec::with_capacity(point_count);
        for index in 0..point_count {
            let at = points_at + index * MARKER_BYTES;
            let rgba = take(at + 20, 4)?;
            points.push(MarkerPoint {
                position_zyx: [f32_at(at)?, f32_at(at + 4)?, f32_at(at + 8)?],
                radius_world: f32_at(at + 12)?,
                radius_pixels: f32_at(at + 16)?,
                rgba: [rgba[0], rgba[1], rgba[2], rgba[3]],
            });
        }
        let mut segments = Vec::with_capacity(segment_count);
        for index in 0..segment_count {
            let at = segments_at + index * SEGMENT_BYTES;
            let rgba = take(at + 28, 4)?;
            segments.push(MarkerSegment {
                from_zyx: [f32_at(at)?, f32_at(at + 4)?, f32_at(at + 8)?],
                to_zyx: [f32_at(at + 12)?, f32_at(at + 16)?, f32_at(at + 20)?],
                width_pixels: f32_at(at + 24)?,
                rgba: [rgba[0], rgba[1], rgba[2], rgba[3]],
            });
        }
        let mut masks = Vec::with_capacity(mask_count);
        let mut at = masks_at;
        for _ in 0..mask_count {
            let mask_header_bytes = if version >= 6 {
                MASK_HEADER_BYTES
            } else if version >= 4 {
                MASK_HEADER_BYTES_V4
            } else {
                MASK_HEADER_BYTES_V3
            };
            let header = take(at, mask_header_bytes)?;
            let u32_from = |offset: usize| {
                u32::from_le_bytes(header[offset..offset + 4].try_into().expect("four bytes"))
            };
            let f32_from = |offset: usize| f32::from_bits(u32_from(offset));
            let len = u32_from(32) as usize;
            let palette_len = if version >= 4 {
                u32_from(36) as usize
            } else {
                0
            };
            let palette_bytes = palette_len
                .checked_mul(4)
                .ok_or("mask palette is too large")?;
            let palette_at = at + mask_header_bytes;
            let palette = take(palette_at, palette_bytes)?
                .chunks_exact(4)
                .map(|rgba| [rgba[0], rgba[1], rgba[2], rgba[3]])
                .collect::<Vec<_>>();
            let payload = take(palette_at + palette_bytes, len)?;
            let encoding = if version >= 4 { header[31] } else { 0 };
            let voxel_count = [u32_from(0), u32_from(4), u32_from(8)]
                .into_iter()
                .try_fold(1_usize, |total, extent| total.checked_mul(extent as usize))
                .ok_or("mask volume is too large")?;
            let (occupancy, palette_indices) = match encoding {
                0 => (payload.to_vec(), Vec::new()),
                1 => {
                    let bytes_per_index = if version >= 5 { 4 } else { 2 };
                    if payload.len() != voxel_count.saturating_mul(bytes_per_index) {
                        return Err("categorical mask has an unexpected length".into());
                    }
                    let indices = if version >= 5 {
                        payload
                            .chunks_exact(4)
                            .map(|bytes| u32::from_le_bytes(bytes.try_into().expect("four bytes")))
                            .collect()
                    } else {
                        payload
                            .chunks_exact(2)
                            .map(|bytes| u32::from(u16::from_le_bytes([bytes[0], bytes[1]])))
                            .collect()
                    };
                    (Vec::new(), indices)
                }
                2 => {
                    let run_bytes = if version >= 5 { 8 } else { 6 };
                    if payload.len() % run_bytes != 0 {
                        return Err("categorical mask RLE is truncated".into());
                    }
                    let mut indices = Vec::with_capacity(voxel_count);
                    for run in payload.chunks_exact(run_bytes) {
                        let count =
                            u32::from_le_bytes(run[..4].try_into().expect("four bytes")) as usize;
                        let value = if version >= 5 {
                            u32::from_le_bytes(run[4..8].try_into().expect("four bytes"))
                        } else {
                            u32::from(u16::from_le_bytes([run[4], run[5]]))
                        };
                        let end = indices
                            .len()
                            .checked_add(count)
                            .ok_or("mask RLE overflows")?;
                        if end > voxel_count || count == 0 {
                            return Err("categorical mask RLE has an invalid run".into());
                        }
                        indices.resize(end, value);
                    }
                    if indices.len() != voxel_count {
                        return Err("categorical mask RLE has an unexpected length".into());
                    }
                    (Vec::new(), indices)
                }
                _ => return Err(format!("unknown categorical mask encoding {encoding}")),
            };
            let dimensions_xyz = [u32_from(0), u32_from(4), u32_from(8)];
            let (occupied_min_xyz, occupied_max_xyz) =
                occupied_bounds(dimensions_xyz, &occupancy, &palette_indices);
            let placement = if version >= 6 {
                let read =
                    |offset| f64::from_le_bytes(header[offset..offset + 8].try_into().unwrap());
                newvolim_protocol::RigidPlacement::new(
                    std::array::from_fn(|i| read(40 + i * 8)),
                    std::array::from_fn(|i| read(72 + i * 8)),
                )?
            } else {
                newvolim_protocol::RigidPlacement::IDENTITY
            };
            masks.push(MaskVolume {
                cache_id: 0,
                placement,
                dimensions_xyz,
                occupied_min_xyz,
                occupied_max_xyz,
                voxel_size_xyz: [f32_from(12), f32_from(16), f32_from(20)],
                rgba: [header[24], header[25], header[26], header[27]],
                shaded: header[28] != 0,
                surface_only: header[29] != 0,
                exclude_volume_boundary: header[30] != 0,
                occupancy: occupancy.into(),
                palette_indices: palette_indices.into(),
                palette: palette.into(),
            });
            at = at
                .checked_add(mask_header_bytes + palette_bytes + len)
                .ok_or("mask packet offset overflows")?;
        }
        if at != bytes.len() {
            return Err(format!(
                "marker set has {} bytes, expected {at}",
                bytes.len()
            ));
        }
        Ok(Self {
            layers,
            points,
            segments,
            masks,
        })
    }
}
