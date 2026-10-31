//! Typed voxel navigation conversions shared by viewer surfaces.

use newvolim_protocol::Xyz;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VoxelFocus(pub Xyz<f64>);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VoxelIndex(pub Xyz<u32>);

impl VoxelIndex {
    pub fn clamped(value: [u32; 3], shape: [u32; 3]) -> Self {
        Self(Xyz::from_fn(|axis| {
            value[axis.index()].min(shape[axis.index()].saturating_sub(1))
        }))
    }

    pub fn center(self) -> VoxelFocus {
        VoxelFocus(Xyz::from_fn(|axis| f64::from(self.0[axis]) + 0.5))
    }

    pub fn into_array(self) -> [u32; 3] {
        self.0.into_array()
    }
}

impl VoxelFocus {
    pub fn clamped(value: [f64; 3], shape: [u32; 3]) -> Self {
        Self(Xyz::from_fn(|axis| {
            value[axis.index()].clamp(0.0, f64::from(shape[axis.index()].max(1)))
        }))
    }

    pub fn containing_voxel(self, shape: [u32; 3]) -> VoxelIndex {
        VoxelIndex(Xyz::from_fn(|axis| {
            (self.0[axis].floor().max(0.0) as u32).min(shape[axis.index()].saturating_sub(1))
        }))
    }

    pub fn into_array(self) -> [f64; 3] {
        self.0.into_array()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_center_and_containing_voxel_are_inverse() {
        let shape = [10, 20, 30];
        let index = VoxelIndex::clamped([12, 3, 4], shape);
        assert_eq!(index.into_array(), [9, 3, 4]);
        assert_eq!(index.center().containing_voxel(shape), index);
    }
}
