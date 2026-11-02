//! Selected-mask data model and occupancy queries.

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

    pub(super) fn linear_index(&self, x: i32, y: i32, z: i32) -> Option<usize> {
        self.in_bounds(x, y, z).then(|| {
            z as usize * self.dimensions_xyz[0] as usize * self.dimensions_xyz[1] as usize
                + y as usize * self.dimensions_xyz[0] as usize
                + x as usize
        })
    }

    pub(super) fn class_at(&self, x: i32, y: i32, z: i32) -> u32 {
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

    pub(super) fn color_at(&self, voxel: [i32; 3]) -> [u8; 4] {
        self.linear_index(voxel[0], voxel[1], voxel[2])
            .and_then(|index| self.palette_indices.get(index))
            .and_then(|index| index.checked_sub(1))
            .and_then(|index| self.palette.get(index as usize))
            .copied()
            .unwrap_or(self.rgba)
    }

    pub(super) fn in_bounds(&self, x: i32, y: i32, z: i32) -> bool {
        x >= 0
            && y >= 0
            && z >= 0
            && x < self.dimensions_xyz[0] as i32
            && y < self.dimensions_xyz[1] as i32
            && z < self.dimensions_xyz[2] as i32
    }

    pub(super) fn included(&self, x: i32, y: i32, z: i32) -> bool {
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

pub(super) fn occupied_bounds(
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
