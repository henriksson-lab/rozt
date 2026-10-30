//! Detection markers in the 3D view.
//!
//! Object tables (cFos-scale cell lists: 10^5–10^6 rows) are drawn as sphere-shaded screen-space
//! discs splatted on the CPU into a finished volume frame. Scene compositors use
//! [`overlay_marker_set`] so objects inside an opaque volume remain visible; the lower-level
//! depth-tested routines remain available for ordering markers and track segments against each
//! other. The same code runs on the server and in the browser, so both paths draw identical
//! markers.
//!
//! Positions are Palace-local physical coordinates in ZYX order: the level-zero voxel position
//! times the level-zero spacing, without the NGFF translation — exactly what the fitted camera
//! basis (`palace_frame::CameraRayBasis`, the plan's [`crate::RayCamera`]) projects. The ray
//! distance of a projection supplies the private marker depth buffer used to order overlapping
//! objects and track segments.

use crate::RayCamera;

/// The fitted perspective camera, as the volume frame used it. All vectors are ZYX.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProjectionCamera {
    pub origin: [f32; 3],
    pub forward: [f32; 3],
    pub right: [f32; 3],
    pub up: [f32; 3],
    pub focal_scale: f32,
}

impl From<&RayCamera> for ProjectionCamera {
    fn from(camera: &RayCamera) -> Self {
        Self {
            origin: camera.origin_zyx,
            forward: camera.forward_zyx,
            right: camera.right_zyx,
            up: camera.up_zyx,
            focal_scale: camera.focal_scale,
        }
    }
}

/// One projected marker centre.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MarkerProjection {
    pub pixel: [f32; 2],
    /// Distance along the unit camera ray, comparable with the first-opacity attachment.
    pub ray_distance: f32,
    /// Distance along the camera's forward axis, which sets the perspective scale.
    pub forward_distance: f32,
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

impl ProjectionCamera {
    /// Project one ZYX point. This is `palace_frame::project_point_with_basis`, restated
    /// without its vector types so it also compiles for the browser.
    pub fn project(&self, point: [f32; 3], width: u32, height: u32) -> Option<MarkerProjection> {
        if point.iter().any(|value| !value.is_finite()) || width == 0 || height == 0 {
            return None;
        }
        let relative = [
            point[0] - self.origin[0],
            point[1] - self.origin[1],
            point[2] - self.origin[2],
        ];
        let forward_distance = dot(relative, self.forward);
        if !forward_distance.is_finite() || forward_distance <= f32::EPSILON {
            return None;
        }
        let aspect = width as f32 / height as f32;
        let horizontal = dot(relative, self.right) / (forward_distance * aspect * self.focal_scale);
        let vertical = dot(relative, self.up) / (forward_distance * self.focal_scale);
        let ray_distance = dot(relative, relative).sqrt();
        if !horizontal.is_finite() || !vertical.is_finite() || !ray_distance.is_finite() {
            return None;
        }
        Some(MarkerProjection {
            pixel: [
                ((horizontal + 1.0) * 0.5 * width as f32) - 0.5,
                ((1.0 - vertical) * 0.5 * height as f32) - 0.5,
            ],
            ray_distance,
            forward_distance,
        })
    }

    /// Screen pixels per physical unit at a forward distance.
    pub fn pixels_per_unit(&self, forward_distance: f32, height: u32) -> f32 {
        0.5 * height as f32 / (forward_distance * self.focal_scale)
    }
}

/// One marker: where, how big and what colour.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MarkerPoint {
    /// Palace-local physical ZYX position (level-zero voxel × level-zero spacing).
    pub position_zyx: [f32; 3],
    /// Physical sphere radius, or `0` for a marker of constant screen size.
    pub radius_world: f32,
    /// Minimum on-screen radius in frame pixels (the whole radius when `radius_world` is 0).
    pub radius_pixels: f32,
    pub rgba: [u8; 4],
}

/// How many of one overlay's matching objects a marker set carries.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MarkerLayerStats {
    /// Objects matching the overlay's filters (before decimation).
    pub total: u64,
    /// Objects actually carried (after deterministic decimation).
    pub shown: u64,
}

/// One straight piece of a track trail between two detections.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MarkerSegment {
    /// Palace-local physical ZYX end points, like [`MarkerPoint::position_zyx`].
    pub from_zyx: [f32; 3],
    pub to_zyx: [f32; 3],
    /// Line width in frame pixels.
    pub width_pixels: f32,
    /// Colour; alpha fades the line over whatever lies behind it.
    pub rgba: [u8; 4],
}

/// One selected integer mask retained as exact voxel occupancy for 3D ray casting.
#[derive(Clone, Debug, PartialEq)]
pub struct MaskVolume {
    /// Process-local immutable content identity used by renderer caches. Zero means that the
    /// producer did not provide a stable identity and GPU upload caching must not assume one.
    /// It is deliberately not serialized: a decoder belongs to a different cache lifetime.
    pub cache_id: u64,
    /// Proper map from native mask physical coordinates to the reference camera frame.
    pub placement: newvolim_protocol::RigidPlacement,
    pub dimensions_xyz: [u32; 3],
    /// Tight half-open bounds of nonzero occupancy. These are derived data and are intentionally
    /// omitted from the wire format; decoders recover them once while unpacking the volume.
    pub occupied_min_xyz: [u32; 3],
    pub occupied_max_xyz: [u32; 3],
    /// Physical size of one voxel in XYZ order.
    pub voxel_size_xyz: [f32; 3],
    /// X-fastest occupancy, packed eight voxels per byte.
    /// Immutable storage shared by every frame/session clone. A selected volume can contain
    /// millions of voxels; cloning a [`MarkerSet`] must not copy that payload on every camera
    /// movement.
    pub occupancy: std::sync::Arc<[u8]>,
    /// Optional X-fastest categorical indices. Zero is empty and values 1.. index `palette`.
    /// A categorical volume replaces `occupancy` and lets many selected objects share one ray
    /// traversal while retaining their individual colours.
    pub palette_indices: std::sync::Arc<[u32]>,
    pub palette: std::sync::Arc<[[u8; 4]]>,
    pub rgba: [u8; 4],
    pub shaded: bool,
    pub surface_only: bool,
    pub exclude_volume_boundary: bool,
}

fn occupied_bounds(
    dimensions_xyz: [u32; 3],
    occupancy: &[u8],
    palette_indices: &[u32],
) -> ([u32; 3], [u32; 3]) {
    let mut minimum = dimensions_xyz;
    let mut maximum = [0_u32; 3];
    let plane = dimensions_xyz[0] as usize * dimensions_xyz[1] as usize;
    let voxels = plane.saturating_mul(dimensions_xyz[2] as usize);
    for index in 0..voxels {
        let present = if !palette_indices.is_empty() {
            palette_indices.get(index).is_some_and(|value| *value != 0)
        } else {
            occupancy
                .get(index / 8)
                .is_some_and(|byte| byte & (1 << (index % 8)) != 0)
        };
        if !present {
            continue;
        }
        let z = index / plane;
        let within_plane = index % plane;
        let y = within_plane / dimensions_xyz[0] as usize;
        let x = within_plane % dimensions_xyz[0] as usize;
        let xyz = [x as u32, y as u32, z as u32];
        for axis in 0..3 {
            minimum[axis] = minimum[axis].min(xyz[axis]);
            maximum[axis] = maximum[axis].max(xyz[axis] + 1);
        }
    }
    (minimum, maximum)
}

impl MaskVolume {
    /// Nearest categorical lookup in the displayed physical camera frame. IDs are never blended.
    pub fn sample_scene_rgba(&self, scene_xyz: [f64; 3]) -> [u8; 4] {
        if scene_xyz.iter().any(|x| !x.is_finite())
            || self
                .voxel_size_xyz
                .iter()
                .any(|x| !x.is_finite() || *x <= 0.)
        {
            return [0; 4];
        }
        let native = self.placement.inverse_point(scene_xyz);
        let voxel = std::array::from_fn::<_, 3, _>(|d| {
            (native[d] / self.voxel_size_xyz[d] as f64).floor() as i32
        });
        if !self.in_bounds(voxel[0], voxel[1], voxel[2])
            || self.class_at(voxel[0], voxel[1], voxel[2]) == 0
        {
            return [0; 4];
        }
        self.color_at(voxel)
    }

    fn linear_index(&self, x: i32, y: i32, z: i32) -> Option<usize> {
        self.in_bounds(x, y, z).then(|| {
            z as usize * self.dimensions_xyz[0] as usize * self.dimensions_xyz[1] as usize
                + y as usize * self.dimensions_xyz[0] as usize
                + x as usize
        })
    }

    fn class_at(&self, x: i32, y: i32, z: i32) -> u32 {
        let Some(index) = self.linear_index(x, y, z) else {
            return 0;
        };
        if !self.palette_indices.is_empty() {
            return self.palette_indices.get(index).copied().unwrap_or(0);
        }
        u32::from(
            self.occupancy
                .get(index / 8)
                .is_some_and(|byte| byte & (1 << (index % 8)) != 0),
        )
    }

    fn color_at(&self, voxel: [i32; 3]) -> [u8; 4] {
        self.linear_index(voxel[0], voxel[1], voxel[2])
            .and_then(|index| self.palette_indices.get(index))
            .and_then(|index| index.checked_sub(1))
            .and_then(|index| self.palette.get(index as usize))
            .copied()
            .unwrap_or(self.rgba)
    }

    fn in_bounds(&self, x: i32, y: i32, z: i32) -> bool {
        x >= 0
            && y >= 0
            && z >= 0
            && x < self.dimensions_xyz[0] as i32
            && y < self.dimensions_xyz[1] as i32
            && z < self.dimensions_xyz[2] as i32
    }

    fn included(&self, x: i32, y: i32, z: i32) -> bool {
        let class = self.class_at(x, y, z);
        if class == 0 {
            return false;
        }
        !self.surface_only
            || [
                (x - 1, y, z),
                (x + 1, y, z),
                (x, y - 1, z),
                (x, y + 1, z),
                (x, y, z - 1),
                (x, y, z + 1),
            ]
            .into_iter()
            .any(|(nx, ny, nz)| {
                if self.in_bounds(nx, ny, nz) {
                    self.class_at(nx, ny, nz) != class
                } else {
                    !self.exclude_volume_boundary
                }
            })
    }
}

/// The markers of every visible object overlay plus per-overlay counts, and the trail
/// segments of overlays that asked for them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MarkerSet {
    pub layers: Vec<MarkerLayerStats>,
    pub points: Vec<MarkerPoint>,
    pub segments: Vec<MarkerSegment>,
    pub masks: Vec<MaskVolume>,
}

/// Version 1 has no segment count and no segments; it is still decoded.
const MARKER_MAGIC_V1: &[u8; 8] = b"RZMARK01";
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
/// The splat never draws a disc larger than this, whatever the camera distance.
pub const MAX_MARKER_RADIUS_PIXELS: f32 = 48.0;
/// Nor smaller: a sub-pixel cell still lights one pixel.
pub const MIN_MARKER_RADIUS_PIXELS: f32 = 0.6;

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

/// Splat a whole marker set: trail segments first, then markers over them.
pub fn splat_marker_set(
    rgba: &mut [u8],
    depth: &mut [f32],
    width: u32,
    height: u32,
    camera: &ProjectionCamera,
    set: &MarkerSet,
) -> Result<usize, String> {
    raycast_masks(rgba, depth, width, height, camera, &set.masks)?;
    splat_segments(rgba, depth, width, height, camera, &set.segments)?;
    splat_markers(rgba, depth, width, height, camera, &set.points)
}

fn normalize(vector: [f32; 3]) -> Option<[f32; 3]> {
    let length = dot(vector, vector).sqrt();
    (length > f32::EPSILON && length.is_finite()).then(|| vector.map(|value| value / length))
}

fn camera_ray(camera: &ProjectionCamera, x: u32, y: u32, width: u32, height: u32) -> [f32; 3] {
    let horizontal = (2.0 * (x as f32 + 0.5) / width as f32) - 1.0;
    let vertical = 1.0 - (2.0 * (y as f32 + 0.5) / height as f32);
    let aspect = width as f32 / height as f32;
    normalize(std::array::from_fn(|axis| {
        camera.forward[axis]
            + camera.right[axis] * horizontal * aspect * camera.focal_scale
            + camera.up[axis] * vertical * camera.focal_scale
    }))
    .unwrap_or(camera.forward)
}

fn mask_normal(mask: &MaskVolume, x: i32, y: i32, z: i32) -> [f32; 3] {
    let weights = [1.0_f32, 2.0, 1.0];
    let mut xyz = [0.0_f32; 3];
    let class = mask.class_at(x, y, z);
    let same = |x, y, z| (mask.class_at(x, y, z) == class) as u8 as f32;
    for oz in -1..=1 {
        for oy in -1..=1 {
            let weight = weights[(oz + 1) as usize] * weights[(oy + 1) as usize];
            xyz[0] += weight * (same(x - 1, y + oy, z + oz) - same(x + 1, y + oy, z + oz));
        }
    }
    for oz in -1..=1 {
        for ox in -1..=1 {
            let weight = weights[(oz + 1) as usize] * weights[(ox + 1) as usize];
            xyz[1] += weight * (same(x + ox, y - 1, z + oz) - same(x + ox, y + 1, z + oz));
        }
    }
    for oy in -1..=1 {
        for ox in -1..=1 {
            let weight = weights[(oy + 1) as usize] * weights[(ox + 1) as usize];
            xyz[2] += weight * (same(x + ox, y + oy, z - 1) - same(x + ox, y + oy, z + 1));
        }
    }
    for axis in 0..3 {
        xyz[axis] /= mask.voxel_size_xyz[axis].max(f32::EPSILON);
    }
    normalize([xyz[2], xyz[1], xyz[0]]).unwrap_or([0.0; 3])
}

/// Selected masks are closed voxel boundaries, but surface-only masks can expose either side of
/// a boundary (and imperfect segmentations can contain sheets). Orient the normal toward the
/// camera for lighting so the same surface has the same brightness from either side.
fn mask_shade(normal: [f32; 3], camera_ray: [f32; 3]) -> f32 {
    let facing = dot(normal, camera_ray.map(|value| -value)).abs().min(1.0);
    0.28 + 0.72 * facing
}

fn mask_ray_hit(
    mask: &MaskVolume,
    origin_zyx: [f32; 3],
    direction_zyx: [f32; 3],
) -> Option<(f32, [i32; 3])> {
    if mask.dimensions_xyz.contains(&0)
        || (0..3).any(|axis| mask.occupied_min_xyz[axis] >= mask.occupied_max_xyz[axis])
        || mask
            .voxel_size_xyz
            .iter()
            .any(|value| *value <= 0.0 || !value.is_finite())
    {
        return None;
    }
    let native_origin = mask.placement.inverse_point([
        origin_zyx[2] as f64,
        origin_zyx[1] as f64,
        origin_zyx[0] as f64,
    ]);
    let native_direction = mask.placement.inverse_rotate([
        direction_zyx[2] as f64,
        direction_zyx[1] as f64,
        direction_zyx[0] as f64,
    ]);
    let origin =
        std::array::from_fn::<_, 3, _>(|d| native_origin[d] as f32 / mask.voxel_size_xyz[d]);
    let direction =
        std::array::from_fn::<_, 3, _>(|d| native_direction[d] as f32 / mask.voxel_size_xyz[d]);
    let mut enter = 0.0_f32;
    let mut exit = f32::INFINITY;
    for axis in 0..3 {
        let minimum = mask.occupied_min_xyz[axis] as f32;
        let maximum = mask.occupied_max_xyz[axis] as f32;
        if direction[axis].abs() <= f32::EPSILON {
            if origin[axis] < minimum || origin[axis] > maximum {
                return None;
            }
            continue;
        }
        let mut near = (minimum - origin[axis]) / direction[axis];
        let mut far = (maximum - origin[axis]) / direction[axis];
        if near > far {
            std::mem::swap(&mut near, &mut far);
        }
        enter = enter.max(near);
        exit = exit.min(far);
    }
    if enter > exit || exit < 0.0 {
        return None;
    }
    let mut distance = enter.max(0.0) + 1e-4;
    let start: [f32; 3] = std::array::from_fn(|axis| origin[axis] + direction[axis] * distance);
    let mut voxel: [i32; 3] = std::array::from_fn(|axis| {
        (start[axis].floor() as i32).clamp(
            mask.occupied_min_xyz[axis] as i32,
            mask.occupied_max_xyz[axis] as i32 - 1,
        )
    });
    let step: [i32; 3] = direction.map(|value| if value >= 0.0 { 1 } else { -1 });
    let delta: [f32; 3] = direction.map(|value| {
        if value.abs() <= f32::EPSILON {
            f32::INFINITY
        } else {
            1.0 / value.abs()
        }
    });
    let mut next: [f32; 3] = std::array::from_fn(|axis| {
        if direction[axis].abs() <= f32::EPSILON {
            f32::INFINITY
        } else {
            let boundary = if step[axis] > 0 {
                voxel[axis] as f32 + 1.0
            } else {
                voxel[axis] as f32
            };
            (boundary - origin[axis]) / direction[axis]
        }
    });
    while distance <= exit {
        if mask.included(voxel[0], voxel[1], voxel[2]) {
            return Some((distance, voxel));
        }
        let axis = if next[0] <= next[1] && next[0] <= next[2] {
            0
        } else if next[1] <= next[2] {
            1
        } else {
            2
        };
        distance = next[axis];
        next[axis] += delta[axis];
        voxel[axis] += step[axis];
        if voxel[axis] < mask.occupied_min_xyz[axis] as i32
            || voxel[axis] >= mask.occupied_max_xyz[axis] as i32
        {
            break;
        }
    }
    None
}

/// Ray cast selected masks as coherent voxel volumes. This shared CPU implementation keeps
/// server and browser frames identical; it can later become a compute pass without changing the
/// wire representation or selection contract.
fn composite_mask_pixel(out: &mut [u8], rgb: [f32; 3], alpha: f32, in_front: bool) {
    let destination_alpha = f32::from(out[3]) / 255.0;
    let output_alpha = if in_front {
        alpha + destination_alpha * (1.0 - alpha)
    } else {
        destination_alpha + alpha * (1.0 - destination_alpha)
    };
    for channel in 0..3 {
        let destination = f32::from(out[channel]);
        let premultiplied = if in_front {
            rgb[channel] * alpha + destination * destination_alpha * (1.0 - alpha)
        } else {
            destination * destination_alpha + rgb[channel] * alpha * (1.0 - destination_alpha)
        };
        out[channel] = if output_alpha <= f32::EPSILON {
            0
        } else {
            (premultiplied / output_alpha).round() as u8
        };
    }
    out[3] = (output_alpha * 255.0).round() as u8;
}

/// Conservative pixel rectangle of a mask's occupied voxel box. A box crossing the camera plane
/// falls back to the full frame; otherwise small selected masks avoid casting rays through pixels
/// they cannot cover.
fn mask_screen_bounds(
    mask: &MaskVolume,
    camera: &ProjectionCamera,
    width: u32,
    height: u32,
) -> Option<[u32; 4]> {
    if width == 0
        || height == 0
        || (0..3).any(|axis| mask.occupied_min_xyz[axis] >= mask.occupied_max_xyz[axis])
    {
        return None;
    }
    let mut minimum = [f32::INFINITY; 2];
    let mut maximum = [f32::NEG_INFINITY; 2];
    for z in [mask.occupied_min_xyz[2], mask.occupied_max_xyz[2]] {
        for y in [mask.occupied_min_xyz[1], mask.occupied_max_xyz[1]] {
            for x in [mask.occupied_min_xyz[0], mask.occupied_max_xyz[0]] {
                let world = mask.placement.transform_point([
                    x as f64 * mask.voxel_size_xyz[0] as f64,
                    y as f64 * mask.voxel_size_xyz[1] as f64,
                    z as f64 * mask.voxel_size_xyz[2] as f64,
                ]);
                let point_zyx = [world[2] as f32, world[1] as f32, world[0] as f32];
                let Some(projected) = camera.project(point_zyx, width, height) else {
                    return Some([0, 0, width, height]);
                };
                for axis in 0..2 {
                    minimum[axis] = minimum[axis].min(projected.pixel[axis]);
                    maximum[axis] = maximum[axis].max(projected.pixel[axis]);
                }
            }
        }
    }
    let x0 = (minimum[0].floor() as i64 - 1).clamp(0, i64::from(width));
    let y0 = (minimum[1].floor() as i64 - 1).clamp(0, i64::from(height));
    let x1 = (maximum[0].ceil() as i64 + 2).clamp(0, i64::from(width));
    let y1 = (maximum[1].ceil() as i64 + 2).clamp(0, i64::from(height));
    (x0 < x1 && y0 < y1).then_some([x0 as u32, y0 as u32, x1 as u32, y1 as u32])
}

fn raycast_masks_with_volume_depth(
    rgba: &mut [u8],
    depth: &mut [f32],
    volume_depth: Option<&[f32]>,
    width: u32,
    height: u32,
    camera: &ProjectionCamera,
    masks: &[MaskVolume],
) -> Result<usize, String> {
    let pixels = width as usize * height as usize;
    if rgba.len() != pixels * 4
        || depth.len() != pixels
        || volume_depth.is_some_and(|depth| depth.len() != pixels)
    {
        return Err("mask ray cast needs matching colour and depth attachments".into());
    }
    let mut covered = 0usize;
    for mask in masks {
        let Some([x0, y0, x1, y1]) = mask_screen_bounds(mask, camera, width, height) else {
            continue;
        };
        for y in y0..y1 {
            for x in x0..x1 {
                let ray = camera_ray(camera, x, y, width, height);
                let index = (y as usize * width as usize) + x as usize;
                let Some((distance, voxel)) = mask_ray_hit(mask, camera.origin, ray) else {
                    continue;
                };
                if distance >= depth[index] {
                    continue;
                }
                let shade = if mask.shaded {
                    let normal = mask_normal(mask, voxel[0], voxel[1], voxel[2]);
                    let rotated = mask.placement.rotate([
                        normal[2] as f64,
                        normal[1] as f64,
                        normal[0] as f64,
                    ]);
                    mask_shade(
                        [rotated[2] as f32, rotated[1] as f32, rotated[0] as f32],
                        ray,
                    )
                } else {
                    1.0
                };
                let color = mask.color_at(voxel);
                let alpha = f32::from(color[3]) / 255.0;
                let out = &mut rgba[index * 4..index * 4 + 4];
                let in_front = volume_depth.is_none_or(|depth| distance <= depth[index]);
                composite_mask_pixel(
                    out,
                    [
                        f32::from(color[0]) * shade,
                        f32::from(color[1]) * shade,
                        f32::from(color[2]) * shade,
                    ],
                    alpha,
                    in_front,
                );
                depth[index] = distance;
                covered += 1;
            }
        }
    }
    Ok(covered)
}

/// Ray cast masks into an empty/private depth attachment. This is retained for callers that do
/// not have a paired image-volume depth attachment.
pub fn raycast_masks(
    rgba: &mut [u8],
    depth: &mut [f32],
    width: u32,
    height: u32,
    camera: &ProjectionCamera,
    masks: &[MaskVolume],
) -> Result<usize, String> {
    raycast_masks_with_volume_depth(rgba, depth, None, width, height, camera, masks)
}

/// Draw a marker set over a finished scene without letting the intensity volume hide objects.
///
/// The temporary depth attachment starts at infinity, so it orders trail segments and marker
/// spheres against each other while remaining independent of the volume's first-opacity
/// attachment. This is the public scene-overlay contract used by both rendering routes.
pub fn overlay_marker_set(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    camera: &ProjectionCamera,
    set: &MarkerSet,
) -> Result<usize, String> {
    let pixels = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| "marker overlay dimensions overflow usize".to_owned())?;
    if rgba.len() != pixels.saturating_mul(4) {
        return Err("marker overlay needs a matching colour attachment".into());
    }
    let mut marker_depth = vec![f32::INFINITY; pixels];
    splat_marker_set(rgba, &mut marker_depth, width, height, camera, set)
}

/// Sample independent overlay fragments before image rendering. No volume colour/depth
/// is needed: the GPU resolves these records against the original image attachments.
/// Mask-only passes retain every successively nearer mask in declaration order,
/// including transparent masks, so their legacy alpha/depth semantics remain exact.
pub fn prepare_scene_overlay_fragments(
    width: u32,
    height: u32,
    camera: &ProjectionCamera,
    set: &MarkerSet,
) -> Result<palace_core::gpu::scene_overlay::SceneOverlayPacket, String> {
    use palace_core::gpu::scene_overlay::{SceneOverlayKind, SceneOverlayPacket, SceneOverlayPass};
    use std::sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    };
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);
    let pixels = width
        .checked_mul(height)
        .filter(|n| *n > 0)
        .ok_or("invalid overlay frame dimensions")?;
    let mut passes = Vec::new();
    if set.points.is_empty() && set.segments.is_empty() {
        let mut total_bytes = 0usize;
        for mask in &set.masks {
            let Some([x0, y0, x1, y1]) = mask_screen_bounds(mask, camera, width, height) else {
                continue;
            };
            let mut words = Vec::new();
            for y in y0..y1 {
                for x in x0..x1 {
                    let ray = camera_ray(camera, x, y, width, height);
                    let Some((distance, voxel)) = mask_ray_hit(mask, camera.origin, ray) else {
                        continue;
                    };
                    let shade = if mask.shaded {
                        let n = mask_normal(mask, voxel[0], voxel[1], voxel[2]);
                        let r = mask
                            .placement
                            .rotate([n[2] as f64, n[1] as f64, n[0] as f64]);
                        mask_shade([r[2] as f32, r[1] as f32, r[0] as f32], ray)
                    } else {
                        1.
                    };
                    words.extend([
                        y * width + x,
                        distance.to_bits(),
                        u32::from_le_bytes(mask.color_at(voxel)),
                        shade.to_bits(),
                    ]);
                    if total_bytes.saturating_add(words.len() * 4) > SceneOverlayPacket::MAX_BYTES {
                        return Err("scene-overlay fragment budget exceeded".into());
                    }
                }
            }
            total_bytes += words.len() * 4;
            if !words.is_empty() {
                passes.push(SceneOverlayPass::new(
                    SceneOverlayKind::MaskSamples,
                    words.into(),
                    pixels,
                )?);
            }
        }
    } else {
        let (mut masks, mut mask_depth) = empty_frame(width, height);
        raycast_masks(
            &mut masks,
            &mut mask_depth,
            width,
            height,
            camera,
            &set.masks,
        )?;
        let (mut objects, mut object_depth) = empty_frame(width, height);
        splat_segments(
            &mut objects,
            &mut object_depth,
            width,
            height,
            camera,
            &set.segments,
        )?;
        splat_markers(
            &mut objects,
            &mut object_depth,
            width,
            height,
            camera,
            &set.points,
        )?;
        let mut words = Vec::new();
        for i in 0..pixels as usize {
            if mask_depth[i] == f32::INFINITY && object_depth[i] == f32::INFINITY {
                continue;
            }
            words.extend([
                i as u32,
                mask_depth[i].to_bits(),
                u32::from_le_bytes(masks[i * 4..i * 4 + 4].try_into().unwrap()),
                object_depth[i].to_bits(),
                u32::from_le_bytes(objects[i * 4..i * 4 + 4].try_into().unwrap()),
            ]);
            if words.len() * 4 > SceneOverlayPacket::MAX_BYTES {
                return Err("scene-overlay fragment budget exceeded".into());
            }
        }
        passes.push(SceneOverlayPass::new(
            SceneOverlayKind::OrderedLayers,
            Arc::from(words),
            pixels,
        )?);
    }
    SceneOverlayPacket::new(
        NEXT_ID.fetch_add(1, Ordering::Relaxed),
        width,
        height,
        passes,
    )
}

/// Composite masks, points and trails with the image volume in ray-distance order.
pub fn overlay_marker_set_with_volume_depth(
    rgba: &mut [u8],
    volume_depth: &[f32],
    width: u32,
    height: u32,
    camera: &ProjectionCamera,
    set: &MarkerSet,
) -> Result<usize, String> {
    let pixels = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| "marker overlay dimensions overflow usize".to_owned())?;
    if rgba.len() != pixels.saturating_mul(4) || volume_depth.len() != pixels {
        return Err("marker overlay needs matching colour and volume-depth attachments".into());
    }
    if set.points.is_empty() && set.segments.is_empty() {
        let mut mask_depth = vec![f32::INFINITY; pixels];
        return raycast_masks_with_volume_depth(
            rgba,
            &mut mask_depth,
            Some(volume_depth),
            width,
            height,
            camera,
            &set.masks,
        );
    }
    if set.masks.is_empty() {
        let mut object_rgba = vec![0_u8; pixels * 4];
        let mut object_depth = vec![f32::INFINITY; pixels];
        let mut covered = splat_segments(
            &mut object_rgba,
            &mut object_depth,
            width,
            height,
            camera,
            &set.segments,
        )?;
        covered += splat_markers(
            &mut object_rgba,
            &mut object_depth,
            width,
            height,
            camera,
            &set.points,
        )?;
        for index in 0..pixels {
            let at = index * 4;
            let volume: [u8; 4] = rgba[at..at + 4].try_into().expect("RGBA pixel");
            let object: [u8; 4] = object_rgba[at..at + 4].try_into().expect("RGBA pixel");
            let mut resolved = [0_u8; 4];
            if object_depth[index] > volume_depth[index] {
                composite_rgba_over(&mut resolved, object);
                composite_rgba_over(&mut resolved, volume);
            } else {
                composite_rgba_over(&mut resolved, volume);
                composite_rgba_over(&mut resolved, object);
            }
            rgba[at..at + 4].copy_from_slice(&resolved);
        }
        return Ok(covered);
    }
    // Each overlay family first produces a colour and ray-distance attachment. Previously masks
    // were composited into the volume before points and trails used a fresh depth buffer, which
    // made every object appear above even a physically nearer mask.
    let mut mask_rgba = vec![0_u8; pixels * 4];
    let mut mask_depth = vec![f32::INFINITY; pixels];
    let mut covered = raycast_masks(
        &mut mask_rgba,
        &mut mask_depth,
        width,
        height,
        camera,
        &set.masks,
    )?;
    let mut object_rgba = vec![0_u8; pixels * 4];
    let mut object_depth = vec![f32::INFINITY; pixels];
    covered += splat_segments(
        &mut object_rgba,
        &mut object_depth,
        width,
        height,
        camera,
        &set.segments,
    )?;
    covered += splat_markers(
        &mut object_rgba,
        &mut object_depth,
        width,
        height,
        camera,
        &set.points,
    )?;
    for index in 0..pixels {
        let at = index * 4;
        let mut fragments = [
            (
                volume_depth[index],
                rgba[at..at + 4].try_into().expect("RGBA pixel"),
            ),
            (
                mask_depth[index],
                mask_rgba[at..at + 4].try_into().expect("RGBA pixel"),
            ),
            (
                object_depth[index],
                object_rgba[at..at + 4].try_into().expect("RGBA pixel"),
            ),
        ];
        fragments.sort_by(|left, right| {
            right
                .0
                .partial_cmp(&left.0)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let mut resolved = [0_u8; 4];
        for (_, fragment) in fragments {
            composite_rgba_over(&mut resolved, fragment);
        }
        rgba[at..at + 4].copy_from_slice(&resolved);
    }
    Ok(covered)
}

fn composite_rgba_over(destination: &mut [u8; 4], source: [u8; 4]) {
    if source[3] == 0 {
        return;
    }
    // Exact byte-domain source-over, also implemented by Palace's marker resolver. Besides
    // making CPU and Vulkan overlays identical, this avoids architecture/driver-dependent FMA
    // rounding while preserving round-to-nearest semantics.
    let inverse_source_alpha = 255_u32 - u32::from(source[3]);
    let alpha_numerator =
        u32::from(source[3]) * 255 + u32::from(destination[3]) * inverse_source_alpha;
    for channel in 0..3 {
        let numerator = u32::from(source[channel]) * u32::from(source[3]) * 255
            + u32::from(destination[channel]) * u32::from(destination[3]) * inverse_source_alpha;
        destination[channel] = ((numerator + alpha_numerator / 2) / alpha_numerator) as u8;
    }
    destination[3] = ((alpha_numerator + 127) / 255) as u8;
}

/// The most stamps one segment may take, so a segment crossing the camera plane cannot stall
/// a frame.
const MAX_SEGMENT_STAMPS: usize = 8192;

/// Splat trail segments into a finished frame as depth-tested lines.
///
/// The line is stamped once per screen pixel along its length. Each stamp is a 3-D point on the
/// segment, projected exactly, so its depth is correct under perspective. A stamp pixel is drawn
/// only in front of `depth`, blended by the segment's alpha, and lowers `depth` so markers
/// behind a line stay behind it. A segment partly behind the camera is clipped to the part in
/// front. Returns how many segments covered at least one pixel.
pub fn splat_segments(
    rgba: &mut [u8],
    depth: &mut [f32],
    width: u32,
    height: u32,
    camera: &ProjectionCamera,
    segments: &[MarkerSegment],
) -> Result<usize, String> {
    let pixels = width as usize * height as usize;
    if rgba.len() != pixels * 4 || depth.len() != pixels {
        return Err("segment splat needs matching colour and depth attachments".into());
    }
    let near = |point: [f32; 3]| {
        let relative = [
            point[0] - camera.origin[0],
            point[1] - camera.origin[1],
            point[2] - camera.origin[2],
        ];
        dot(relative, camera.forward)
    };
    let lerp = |a: [f32; 3], b: [f32; 3], s: f32| {
        [
            a[0] + (b[0] - a[0]) * s,
            a[1] + (b[1] - a[1]) * s,
            a[2] + (b[2] - a[2]) * s,
        ]
    };
    let mut drawn = 0_usize;
    for segment in segments {
        if segment.rgba[3] == 0 {
            continue;
        }
        // Clip to the part in front of the camera.
        let (mut a, mut b) = (segment.from_zyx, segment.to_zyx);
        let (da, db) = (near(a), near(b));
        let epsilon = 1e-3_f32;
        if !da.is_finite() || !db.is_finite() || (da <= epsilon && db <= epsilon) {
            continue;
        }
        if da <= epsilon {
            a = lerp(a, b, (epsilon - da) / (db - da));
        } else if db <= epsilon {
            b = lerp(a, b, (epsilon - da) / (db - da));
        }
        let (Some(pa), Some(pb)) = (
            camera.project(a, width, height),
            camera.project(b, width, height),
        ) else {
            continue;
        };
        let length =
            ((pb.pixel[0] - pa.pixel[0]).powi(2) + (pb.pixel[1] - pa.pixel[1]).powi(2)).sqrt();
        if !length.is_finite() {
            continue;
        }
        let stamps = (length.ceil() as usize + 1).min(MAX_SEGMENT_STAMPS);
        let radius = (segment.width_pixels.max(1.0) * 0.5).min(MAX_MARKER_RADIUS_PIXELS);
        let reach = radius.ceil() as i64;
        let alpha = f32::from(segment.rgba[3]) / 255.0;
        let mut any = false;
        for step in 0..=stamps {
            let s = step as f32 / stamps as f32;
            let Some(projection) = camera.project(lerp(a, b, s), width, height) else {
                continue;
            };
            let [cx, cy] = projection.pixel;
            let (px, py) = (cx.round() as i64, cy.round() as i64);
            for y in py - reach..=py + reach {
                if y < 0 || y >= i64::from(height) {
                    continue;
                }
                for x in px - reach..=px + reach {
                    if x < 0 || x >= i64::from(width) {
                        continue;
                    }
                    let (dx, dy) = (x as f32 - cx, y as f32 - cy);
                    if dx * dx + dy * dy > radius * radius + 0.25 {
                        continue;
                    }
                    let index = y as usize * width as usize + x as usize;
                    if projection.ray_distance >= depth[index] {
                        continue;
                    }
                    depth[index] = projection.ray_distance;
                    let out = &mut rgba[index * 4..index * 4 + 4];
                    for channel in 0..3 {
                        out[channel] = (f32::from(segment.rgba[channel]) * alpha
                            + f32::from(out[channel]) * (1.0 - alpha))
                            .round() as u8;
                    }
                    out[3] = (255.0 * alpha + f32::from(out[3]) * (1.0 - alpha)).round() as u8;
                    any = true;
                }
            }
        }
        drawn += usize::from(any);
    }
    Ok(drawn)
}

/// Splat markers into a finished frame.
///
/// `depth` holds the frame's first-opacity ray distance per pixel (`+∞` where the ray hit
/// nothing, and all `+∞` for an empty frame). A marker pixel is drawn only where its sphere
/// surface lies in front of both the volume and every marker drawn so far, and `depth` is
/// lowered to it — so a later pass (annotations) is occluded by markers too. Marker colour is
/// opaque and shaded as a sphere lit from the camera. Returns how many markers covered at least
/// one pixel.
pub fn splat_markers(
    rgba: &mut [u8],
    depth: &mut [f32],
    width: u32,
    height: u32,
    camera: &ProjectionCamera,
    points: &[MarkerPoint],
) -> Result<usize, String> {
    let pixels = width as usize * height as usize;
    if rgba.len() != pixels * 4 || depth.len() != pixels {
        return Err("marker splat needs matching colour and depth attachments".into());
    }
    let (w, h) = (width as f32, height as f32);
    let mut drawn = 0_usize;
    for point in points {
        let Some(projection) = camera.project(point.position_zyx, width, height) else {
            continue;
        };
        let scale = camera.pixels_per_unit(projection.forward_distance, height);
        let radius = (point.radius_world.max(0.0) * scale)
            .max(point.radius_pixels)
            .clamp(MIN_MARKER_RADIUS_PIXELS, MAX_MARKER_RADIUS_PIXELS);
        if !radius.is_finite() || !scale.is_finite() || scale <= 0.0 {
            continue;
        }
        let [cx, cy] = projection.pixel;
        if cx + radius < -0.5
            || cy + radius < -0.5
            || cx - radius > w - 0.5
            || cy - radius > h - 0.5
        {
            continue;
        }
        // The displayed disc's physical radius: sphere depth follows what is drawn.
        let depth_radius = radius / scale;
        let x0 = (cx - radius).round().max(0.0) as u32;
        let x1 = ((cx + radius).round().max(0.0) as u32).min(width - 1);
        let y0 = (cy - radius).round().max(0.0) as u32;
        let y1 = ((cy + radius).round().max(0.0) as u32).min(height - 1);
        let inverse = 1.0 / (radius * radius);
        let mut any = false;
        for y in y0..=y1 {
            let dy = y as f32 - cy;
            let row = y as usize * width as usize;
            for x in x0..=x1 {
                let dx = x as f32 - cx;
                let mut rho = (dx * dx + dy * dy) * inverse;
                if rho > 1.0 {
                    // A disc smaller than a pixel still lights the pixel nearest its centre.
                    if radius >= 1.0 || x != cx.round() as u32 || y != cy.round() as u32 {
                        continue;
                    }
                    rho = 0.0;
                }
                let bulge = (1.0 - rho).sqrt();
                let surface = projection.ray_distance - depth_radius * bulge;
                let index = row + x as usize;
                if surface >= depth[index] {
                    continue;
                }
                depth[index] = surface;
                let shade = 0.55 + 0.45 * bulge;
                let out = &mut rgba[index * 4..index * 4 + 4];
                out[0] = (point.rgba[0] as f32 * shade) as u8;
                out[1] = (point.rgba[1] as f32 * shade) as u8;
                out[2] = (point.rgba[2] as f32 * shade) as u8;
                out[3] = 255;
                any = true;
            }
        }
        drawn += usize::from(any);
    }
    Ok(drawn)
}

/// The colour of a frame pixel whose ray met nothing (the raymarchers leave it transparent),
/// used for every pixel of a frame with no visible image layer.
pub const EMPTY_FRAME_RGBA: [u8; 4] = [0, 0, 0, 0];

/// An empty frame of the right size: background colour and no first-opacity hit anywhere.
pub fn empty_frame(width: u32, height: u32) -> (Vec<u8>, Vec<f32>) {
    let pixels = width as usize * height as usize;
    (EMPTY_FRAME_RGBA.repeat(pixels), vec![f32::INFINITY; pixels])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn camera() -> ProjectionCamera {
        // Looking down +Z (ZYX index 0) from z = -10, X to the right, Y up.
        ProjectionCamera {
            origin: [-10.0, 0.0, 0.0],
            forward: [1.0, 0.0, 0.0],
            right: [0.0, 0.0, 1.0],
            up: [0.0, 1.0, 0.0],
            focal_scale: 0.5,
        }
    }

    #[test]
    fn placed_categorical_masks_points_and_wire_roundtrip_agree() {
        let mask = MaskVolume {
            cache_id: 0,
            placement: newvolim_protocol::RigidPlacement::IDENTITY,
            dimensions_xyz: [2, 1, 1],
            occupied_min_xyz: [0; 3],
            occupied_max_xyz: [2, 1, 1],
            voxel_size_xyz: [2., 3., 5.],
            occupancy: Vec::new().into(),
            palette_indices: vec![1, 2].into(),
            palette: vec![[255, 0, 0, 255], [0, 0, 255, 255]].into(),
            rgba: [255; 4],
            shaded: true,
            surface_only: false,
            exclude_volume_boundary: false,
        };
        let pose = newvolim_protocol::RigidPlacement::new([0.5; 4], [7., 8., 9.]).unwrap();
        let native = MarkerSet {
            points: vec![MarkerPoint {
                position_zyx: [2.5, 1.5, 1.],
                radius_world: 1.,
                radius_pixels: 1.,
                rgba: [255; 4],
            }],
            masks: vec![mask.clone()],
            ..MarkerSet::default()
        };
        let placed = native.placed_by(pose).unwrap();
        let red = pose.transform_point([1., 1.5, 2.5]);
        let blue = pose.transform_point([3., 1.5, 2.5]);
        assert_eq!(placed.masks[0].sample_scene_rgba(red), [255, 0, 0, 255]);
        assert_eq!(placed.masks[0].sample_scene_rgba(blue), [0, 0, 255, 255]);
        assert_eq!(placed.masks[0].sample_scene_rgba([f64::NAN; 3]), [0; 4]);
        assert_eq!(
            placed.points[0].position_zyx,
            [red[2] as f32, red[1] as f32, red[0] as f32]
        );
        let origin = pose.transform_point([-2., 1.5, 2.5]);
        let direction = pose.rotate([1., 0., 0.]);
        let hit = mask_ray_hit(
            &placed.masks[0],
            [origin[2] as f32, origin[1] as f32, origin[0] as f32],
            [
                direction[2] as f32,
                direction[1] as f32,
                direction[0] as f32,
            ],
        )
        .unwrap();
        assert_eq!(hit.1, [0, 0, 0]);
        assert!((hit.0 - 2.).abs() < 0.001);
        assert_eq!(MarkerSet::decode(&placed.encode()).unwrap(), placed);
        assert_eq!(native.masks[0], mask);
    }

    #[test]
    fn cloning_a_marker_set_shares_large_mask_payloads() {
        let indices: std::sync::Arc<[u32]> = vec![1; 1024 * 1024].into();
        let set = MarkerSet {
            masks: vec![MaskVolume {
                cache_id: 7,
                placement: newvolim_protocol::RigidPlacement::IDENTITY,
                dimensions_xyz: [1024, 1024, 1],
                occupied_min_xyz: [0; 3],
                occupied_max_xyz: [1024, 1024, 1],
                voxel_size_xyz: [1.; 3],
                occupancy: Vec::new().into(),
                palette_indices: indices.clone(),
                palette: vec![[255; 4]].into(),
                rgba: [255; 4],
                shaded: false,
                surface_only: false,
                exclude_volume_boundary: false,
            }],
            ..MarkerSet::default()
        };
        let cloned = set.clone();
        assert!(std::sync::Arc::ptr_eq(
            &set.masks[0].palette_indices,
            &cloned.masks[0].palette_indices,
        ));
        assert_eq!(std::sync::Arc::strong_count(&indices), 3);
    }

    #[test]
    fn projection_matches_the_fitted_camera_convention() {
        let projection = camera().project([0.0, 0.0, 0.0], 64, 32).unwrap();
        assert_eq!(projection.pixel, [31.5, 15.5]);
        assert_eq!(projection.ray_distance, 10.0);
        assert!(camera().project([-20.0, 0.0, 0.0], 64, 32).is_none());
        // Up is screen-up: a positive Y lands on a smaller row.
        let above = camera().project([0.0, 1.0, 0.0], 64, 32).unwrap();
        assert!(above.pixel[1] < 15.5);
    }

    #[test]
    fn selected_mask_is_raycast_as_a_voxel_volume_and_honours_boundary_mode() {
        let camera = ProjectionCamera {
            origin: [-10.0, 2.0, 2.0],
            ..camera()
        };
        let mask = MaskVolume {
            cache_id: 0,
            placement: newvolim_protocol::RigidPlacement::IDENTITY,
            dimensions_xyz: [4, 4, 2],
            occupied_min_xyz: [0, 0, 0],
            occupied_max_xyz: [4, 4, 2],
            voxel_size_xyz: [1.0; 3],
            occupancy: vec![0xff; 4].into(),
            palette_indices: Vec::new().into(),
            palette: Vec::new().into(),
            rgba: [200, 20, 10, 255],
            shaded: false,
            surface_only: false,
            exclude_volume_boundary: false,
        };
        let (mut rgba, mut depth) = empty_frame(32, 32);
        assert!(
            raycast_masks(&mut rgba, &mut depth, 32, 32, &camera, &[mask.clone()]).unwrap() > 0
        );
        let centre = (16 * 32 + 16) * 4;
        assert_eq!(&rgba[centre..centre + 4], &[200, 20, 10, 255]);
        assert!(depth[16 * 32 + 16].is_finite());
        assert_eq!(&rgba[..4], &EMPTY_FRAME_RGBA);

        let (mut rgba, mut depth) = empty_frame(32, 32);
        let clipped = MaskVolume {
            placement: newvolim_protocol::RigidPlacement::IDENTITY,
            surface_only: true,
            exclude_volume_boundary: true,
            ..mask
        };
        assert_eq!(
            raycast_masks(&mut rgba, &mut depth, 32, 32, &camera, &[clipped]).unwrap(),
            0,
            "a mask filling the complete acquired extent has no internal boundary"
        );
    }

    #[test]
    fn selected_mask_shading_is_two_sided() {
        let ray = [1.0, 0.0, 0.0];
        let toward_camera = [-1.0, 0.0, 0.0];
        let away_from_camera = [1.0, 0.0, 0.0];
        assert_eq!(
            mask_shade(toward_camera, ray),
            mask_shade(away_from_camera, ray),
            "a mask boundary must shade identically when its normal is reversed"
        );
        assert_eq!(mask_shade(toward_camera, ray), 1.0);
        assert_eq!(mask_shade([0.0, 1.0, 0.0], ray), 0.28);
    }

    #[test]
    fn selected_mask_composites_in_front_of_or_through_the_image_volume() {
        let camera = ProjectionCamera {
            origin: [-10.0, 2.0, 2.0],
            ..camera()
        };
        let mask = MaskVolume {
            cache_id: 0,
            placement: newvolim_protocol::RigidPlacement::IDENTITY,
            dimensions_xyz: [4, 4, 2],
            occupied_min_xyz: [0, 0, 0],
            occupied_max_xyz: [4, 4, 2],
            voxel_size_xyz: [1.0; 3],
            occupancy: vec![0xff; 4].into(),
            palette_indices: Vec::new().into(),
            palette: Vec::new().into(),
            rgba: [200, 20, 10, 255],
            shaded: false,
            surface_only: false,
            exclude_volume_boundary: false,
        };
        let set = MarkerSet {
            masks: vec![mask],
            ..Default::default()
        };
        let pixels = 32 * 32;
        let centre = (16 * 32 + 16) * 4;

        let mut opaque = vec![20_u8, 40, 60, 255].repeat(pixels);
        overlay_marker_set_with_volume_depth(
            &mut opaque,
            &vec![5.0; pixels],
            32,
            32,
            &camera,
            &set,
        )
        .unwrap();
        assert_eq!(
            &opaque[centre..centre + 4],
            &[20, 40, 60, 255],
            "an opaque image volume in front occludes the selected mask"
        );

        let mut transparent = vec![20_u8, 40, 60, 128].repeat(pixels);
        overlay_marker_set_with_volume_depth(
            &mut transparent,
            &vec![5.0; pixels],
            32,
            32,
            &camera,
            &set,
        )
        .unwrap();
        assert!(transparent[centre] > 20 && transparent[centre] < 200);

        let mut behind = vec![20_u8, 40, 60, 255].repeat(pixels);
        overlay_marker_set_with_volume_depth(
            &mut behind,
            &vec![20.0; pixels],
            32,
            32,
            &camera,
            &set,
        )
        .unwrap();
        assert_eq!(&behind[centre..centre + 4], &[200, 20, 10, 255]);
    }

    #[test]
    fn masks_and_objects_share_ray_distance_order() {
        let camera = ProjectionCamera {
            origin: [-10.0, 2.0, 2.0],
            ..camera()
        };
        let mask = MaskVolume {
            cache_id: 0,
            placement: newvolim_protocol::RigidPlacement::IDENTITY,
            dimensions_xyz: [4, 4, 2],
            occupied_min_xyz: [0, 0, 0],
            occupied_max_xyz: [4, 4, 2],
            voxel_size_xyz: [1.0; 3],
            occupancy: vec![0xff; 4].into(),
            palette_indices: Vec::new().into(),
            palette: Vec::new().into(),
            rgba: [220, 20, 10, 255],
            shaded: false,
            surface_only: false,
            exclude_volume_boundary: false,
        };
        let marker = |z, color| MarkerPoint {
            position_zyx: [z, 2.0, 2.0],
            radius_world: 0.0,
            radius_pixels: 3.0,
            rgba: color,
        };
        let pixels = 32 * 32;
        let centre = (16 * 32 + 16) * 4;
        let mut rgba = EMPTY_FRAME_RGBA.repeat(pixels);
        overlay_marker_set_with_volume_depth(
            &mut rgba,
            &vec![f32::INFINITY; pixels],
            32,
            32,
            &camera,
            &MarkerSet {
                points: vec![marker(5.0, [0, 255, 0, 255])],
                masks: vec![mask.clone()],
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(&rgba[centre..centre + 4], &[220, 20, 10, 255]);

        let mut rgba = EMPTY_FRAME_RGBA.repeat(pixels);
        overlay_marker_set_with_volume_depth(
            &mut rgba,
            &vec![f32::INFINITY; pixels],
            32,
            32,
            &camera,
            &MarkerSet {
                points: vec![marker(-5.0, [0, 255, 0, 255])],
                masks: vec![mask],
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(rgba[centre], 0);
        assert!(rgba[centre + 1] > 240);
        assert_eq!(&rgba[centre + 2..centre + 4], &[0, 255]);
    }

    #[test]
    fn splat_respects_volume_depth_and_marker_order() {
        let (width, height) = (32_u32, 32_u32);
        let (mut rgba, mut depth) = empty_frame(width, height);
        let near = MarkerPoint {
            position_zyx: [0.0, 0.0, 0.0],
            radius_world: 0.0,
            radius_pixels: 3.0,
            rgba: [255, 0, 0, 255],
        };
        let far = MarkerPoint {
            position_zyx: [5.0, 0.0, 0.0],
            radius_pixels: 6.0,
            rgba: [0, 255, 0, 255],
            ..near
        };
        // Far drawn first, then near overwrites the centre.
        let drawn = splat_markers(
            &mut rgba,
            &mut depth,
            width,
            height,
            &camera(),
            &[far, near],
        )
        .unwrap();
        assert_eq!(drawn, 2);
        let centre = (16 * 32 + 16) * 4;
        assert!(
            rgba[centre] > 0 && rgba[centre + 1] == 0,
            "near marker wins at the centre"
        );
        // Far's rim, beyond near's radius, stays green.
        let rim = (16 * 32 + 21) * 4;
        assert!(rgba[rim + 1] > 0);
        // Reversed order: the z-buffer gives the same picture.
        let (mut rgba2, mut depth2) = empty_frame(width, height);
        splat_markers(
            &mut rgba2,
            &mut depth2,
            width,
            height,
            &camera(),
            &[near, far],
        )
        .unwrap();
        assert_eq!(rgba, rgba2);

        // An opaque volume surface in front of both hides them.
        let (mut rgba3, _) = empty_frame(width, height);
        let mut wall = vec![5.0_f32; (width * height) as usize];
        let drawn = splat_markers(
            &mut rgba3,
            &mut wall,
            width,
            height,
            &camera(),
            &[near, far],
        )
        .unwrap();
        assert_eq!(drawn, 0);
        assert!(rgba3.chunks(4).all(|pixel| pixel == EMPTY_FRAME_RGBA));
    }

    #[test]
    fn scene_overlay_draws_objects_over_an_opaque_volume_and_orders_them_by_depth() {
        let (width, height) = (32_u32, 32_u32);
        let mut rgba = [12, 34, 56, 255].repeat((width * height) as usize);
        let near = MarkerPoint {
            position_zyx: [0.0, 0.0, 0.0],
            radius_world: 0.0,
            radius_pixels: 3.0,
            rgba: [255, 0, 0, 255],
        };
        let far = MarkerPoint {
            position_zyx: [5.0, 0.0, 0.0],
            radius_pixels: 6.0,
            rgba: [0, 255, 0, 255],
            ..near
        };
        let set = MarkerSet {
            points: vec![far, near],
            ..MarkerSet::default()
        };

        assert_eq!(
            overlay_marker_set(&mut rgba, width, height, &camera(), &set).unwrap(),
            2
        );
        let centre = (16 * 32 + 16) * 4;
        assert!(rgba[centre] > 0 && rgba[centre + 1] == 0);
        let rim = (16 * 32 + 21) * 4;
        assert!(rgba[rim + 1] > 0);
    }

    #[test]
    fn world_radius_scales_with_distance_and_tiny_markers_light_a_pixel() {
        let cam = camera();
        let (width, height) = (64_u32, 64_u32);
        let count = |position: f32, radius_world: f32| {
            let (mut rgba, mut depth) = empty_frame(width, height);
            splat_markers(
                &mut rgba,
                &mut depth,
                width,
                height,
                &cam,
                &[MarkerPoint {
                    position_zyx: [position, 0.0, 0.0],
                    radius_world,
                    radius_pixels: 0.0,
                    rgba: [9, 9, 9, 255],
                }],
            )
            .unwrap();
            depth.iter().filter(|value| value.is_finite()).count()
        };
        assert!(count(0.0, 0.5) > count(20.0, 0.5));
        assert!((1..=4).contains(&count(1000.0, 0.001)));
    }

    #[test]
    fn marker_sets_round_trip_and_reject_truncation() {
        let set = MarkerSet {
            layers: vec![MarkerLayerStats {
                total: 500_000,
                shown: 2,
            }],
            points: vec![
                MarkerPoint {
                    position_zyx: [1.0, 2.0, 3.0],
                    radius_world: 1.5,
                    radius_pixels: 1.0,
                    rgba: [1, 2, 3, 4],
                },
                MarkerPoint {
                    position_zyx: [4.0, 5.0, 6.5],
                    radius_world: 0.0,
                    radius_pixels: 4.0,
                    rgba: [5, 6, 7, 255],
                },
            ],
            segments: vec![MarkerSegment {
                from_zyx: [1.0, 2.0, 3.0],
                to_zyx: [4.0, 5.0, 6.5],
                width_pixels: 2.0,
                rgba: [9, 8, 7, 200],
            }],
            masks: vec![
                MaskVolume {
                    cache_id: 0,
                    placement: newvolim_protocol::RigidPlacement::IDENTITY,
                    dimensions_xyz: [2, 2, 1],
                    occupied_min_xyz: [0, 0, 0],
                    occupied_max_xyz: [2, 2, 1],
                    voxel_size_xyz: [1.0, 2.0, 3.0],
                    occupancy: vec![0b0000_1001].into(),
                    palette_indices: Vec::new().into(),
                    palette: Vec::new().into(),
                    rgba: [10, 20, 30, 200],
                    shaded: true,
                    surface_only: true,
                    exclude_volume_boundary: false,
                },
                MaskVolume {
                    cache_id: 0,
                    placement: newvolim_protocol::RigidPlacement::IDENTITY,
                    dimensions_xyz: [8, 1, 1],
                    occupied_min_xyz: [2, 0, 0],
                    occupied_max_xyz: [8, 1, 1],
                    voxel_size_xyz: [1.0; 3],
                    occupancy: Vec::new().into(),
                    palette_indices: vec![0, 0, 1, 1, 1, 1, 2, 2].into(),
                    palette: vec![[255, 0, 0, 220], [0, 255, 0, 220]].into(),
                    rgba: [255, 255, 255, 220],
                    shaded: false,
                    surface_only: false,
                    exclude_volume_boundary: false,
                },
            ],
        };
        let bytes = set.encode();
        assert_eq!(MarkerSet::decode(&bytes).unwrap(), set);
        assert!(MarkerSet::decode(&bytes[..bytes.len() - 1]).is_err());
        assert_eq!(set.total(), 500_000);
        assert_eq!(set.shown(), 2);
    }

    #[test]
    fn version_one_marker_sets_still_decode() {
        let set = MarkerSet {
            layers: vec![MarkerLayerStats { total: 1, shown: 1 }],
            points: vec![MarkerPoint {
                position_zyx: [1.0, 2.0, 3.0],
                radius_world: 0.0,
                radius_pixels: 2.0,
                rgba: [1, 2, 3, 255],
            }],
            segments: Vec::new(),
            masks: Vec::new(),
        };
        let mut bytes = set.encode();
        bytes[..8].copy_from_slice(MARKER_MAGIC_V1);
        bytes.drain(16..24);
        assert_eq!(MarkerSet::decode(&bytes).unwrap(), set);
    }

    #[test]
    fn segments_are_depth_tested_blended_and_clipped_at_the_camera() {
        let (width, height) = (32_u32, 32_u32);
        let across = MarkerSegment {
            from_zyx: [0.0, 0.0, -3.0],
            to_zyx: [0.0, 0.0, 3.0],
            width_pixels: 2.0,
            rgba: [0, 0, 255, 255],
        };
        let (mut rgba, mut depth) = empty_frame(width, height);
        assert_eq!(
            splat_segments(&mut rgba, &mut depth, width, height, &camera(), &[across]).unwrap(),
            1
        );
        // A horizontal line through the centre row, exact depth 10 in the middle.
        let centre = 16 * 32 + 16;
        assert_eq!(rgba[centre * 4 + 2], 255);
        assert!((depth[centre] - 10.0).abs() < 0.05);
        assert_eq!(
            rgba[(4 * 32 + 16) * 4 + 2],
            0,
            "rows far from the line stay empty"
        );

        // A marker behind the line does not cover it.
        let behind = MarkerPoint {
            position_zyx: [5.0, 0.0, 0.0],
            radius_world: 0.0,
            radius_pixels: 4.0,
            rgba: [255, 0, 0, 255],
        };
        let set = MarkerSet {
            layers: Vec::new(),
            points: vec![behind],
            segments: vec![across],
            masks: Vec::new(),
        };
        let (mut rgba2, mut depth2) = empty_frame(width, height);
        splat_marker_set(&mut rgba2, &mut depth2, width, height, &camera(), &set).unwrap();
        assert_eq!(rgba2[centre * 4 + 2], 255);
        assert_eq!(rgba2[centre * 4], 0);

        // Half alpha over an empty frame gives half the colour.
        let faded = MarkerSegment {
            rgba: [0, 0, 200, 128],
            ..across
        };
        let (mut rgba3, mut depth3) = empty_frame(width, height);
        splat_segments(&mut rgba3, &mut depth3, width, height, &camera(), &[faded]).unwrap();
        assert!((99..=101).contains(&rgba3[centre * 4 + 2]));

        // Behind the camera: nothing; crossing it: only the front part.
        let hidden = MarkerSegment {
            from_zyx: [-20.0, 0.0, -1.0],
            to_zyx: [-15.0, 0.0, 1.0],
            ..across
        };
        let crossing = MarkerSegment {
            from_zyx: [-20.0, 0.0, 0.0],
            to_zyx: [0.0, 0.0, 0.0],
            ..across
        };
        let (mut rgba4, mut depth4) = empty_frame(width, height);
        assert_eq!(
            splat_segments(&mut rgba4, &mut depth4, width, height, &camera(), &[hidden]).unwrap(),
            0
        );
        splat_segments(
            &mut rgba4,
            &mut depth4,
            width,
            height,
            &camera(),
            &[crossing],
        )
        .unwrap();
        assert!(depth4.iter().all(|d| !d.is_finite() || *d > 0.0));
    }
}
