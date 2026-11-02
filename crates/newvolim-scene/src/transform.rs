// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use crate::{PhysicalVec3, SceneError};
use newvolim_protocol::RigidPlacement;
use serde::{Deserialize, Serialize};

/// Per-layer mapping from voxel coordinates to physical coordinates.
///
/// This deliberately retains all three scale factors. Reducing this to a scalar would corrupt
/// camera, picking, and orthogonal-view geometry for the common anisotropic case.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub struct LayerTransform {
    /// Immutable authored scale/origin; placement is applied afterwards.
    pub scale: PhysicalVec3,
    pub translation: PhysicalVec3,
    #[serde(default, skip_serializing_if = "RigidPlacement::is_identity")]
    pub placement: RigidPlacement,
}

impl LayerTransform {
    pub const IDENTITY: Self = Self {
        scale: [1.0, 1.0, 1.0],
        translation: [0.0, 0.0, 0.0],
        placement: RigidPlacement::IDENTITY,
    };

    pub fn new(scale: PhysicalVec3, translation: PhysicalVec3) -> Result<Self, SceneError> {
        if scale
            .iter()
            .any(|value| !value.is_finite() || *value <= 0.0)
        {
            return Err(SceneError::InvalidScale(scale));
        }
        if translation.iter().any(|value| !value.is_finite()) {
            return Err(SceneError::InvalidTranslation(translation));
        }
        Ok(Self {
            scale,
            translation,
            placement: RigidPlacement::IDENTITY,
        })
    }

    pub fn with_placement(mut self, placement: RigidPlacement) -> Result<Self, SceneError> {
        self.placement = placement
            .validated()
            .map_err(SceneError::InvalidPlacement)?;
        Ok(self)
    }

    pub fn voxel_direction_to_world(self, direction: PhysicalVec3) -> PhysicalVec3 {
        self.placement.rotate(std::array::from_fn(|axis| {
            direction[axis] * self.scale[axis]
        }))
    }

    /// Transform a source-voxel normal by inverse transpose, then normalize.
    pub fn voxel_normal_to_world(self, normal: PhysicalVec3) -> Option<PhysicalVec3> {
        let n = self
            .placement
            .rotate(std::array::from_fn(|axis| normal[axis] / self.scale[axis]));
        let largest = n.iter().map(|x| x.abs()).fold(0., f64::max);
        if largest == 0. || !largest.is_finite() {
            return None;
        }
        let n = n.map(|x| x / largest);
        let length = n.iter().map(|x| x * x).sum::<f64>().sqrt();
        Some(n.map(|x| x / length))
    }

    /// Conservative scene AABB from all eight source corners, including oblique poses.
    pub fn voxel_bounds_to_world(self, low: PhysicalVec3, high: PhysicalVec3) -> [PhysicalVec3; 2] {
        let mut lo = [f64::INFINITY; 3];
        let mut hi = [f64::NEG_INFINITY; 3];
        for corner in 0..8 {
            let p = self.voxel_to_world(std::array::from_fn(|d| {
                if corner & (1 << d) == 0 {
                    low[d]
                } else {
                    high[d]
                }
            }));
            for d in 0..3 {
                lo[d] = lo[d].min(p[d]);
                hi[d] = hi[d].max(p[d]);
            }
        }
        [lo, hi]
    }

    /// Maps a voxel coordinate to physical space without assuming cubic voxels.
    pub fn voxel_to_world(self, voxel: PhysicalVec3) -> PhysicalVec3 {
        self.placement.transform_point(std::array::from_fn(|axis| {
            self.translation[axis] + voxel[axis] * self.scale[axis]
        }))
    }

    /// Maps a physical world coordinate into this layer's local voxel space. Layer scales are
    /// strictly positive by construction, so this is the exact inverse of [`Self::voxel_to_world`]
    /// without introducing a cubic-voxel assumption.
    pub fn world_to_voxel(self, world: PhysicalVec3) -> PhysicalVec3 {
        let source = self.placement.inverse_point(world);
        std::array::from_fn(|axis| (source[axis] - self.translation[axis]) / self.scale[axis])
    }

    /// Maps a physical world-space direction into local voxel units. Translation intentionally
    /// does not participate, which lets camera and pick rays share this transform safely.
    pub fn world_direction_to_voxel(self, direction: PhysicalVec3) -> PhysicalVec3 {
        let source = self.placement.inverse_rotate(direction);
        std::array::from_fn(|axis| source[axis] / self.scale[axis])
    }
}
