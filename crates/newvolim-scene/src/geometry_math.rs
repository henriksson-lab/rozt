// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use super::*;

pub(super) fn dot(left: PhysicalVec3, right: PhysicalVec3) -> f64 {
    left.iter()
        .zip(right)
        .map(|(left, right)| left * right)
        .sum()
}

pub(super) fn cross(left: PhysicalVec3, right: PhysicalVec3) -> PhysicalVec3 {
    [
        left[1] * right[2] - left[2] * right[1],
        left[2] * right[0] - left[0] * right[2],
        left[0] * right[1] - left[1] * right[0],
    ]
}
