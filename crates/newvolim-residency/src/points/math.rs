//! Shared projection and vector math for point rasterizers.

pub(super) fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

pub(super) fn normalize(vector: [f32; 3]) -> Option<[f32; 3]> {
    let length = dot(vector, vector).sqrt();
    (length > f32::EPSILON && length.is_finite()).then(|| vector.map(|value| value / length))
}

/// The splat never draws a disc larger than this, whatever the camera distance.
pub const MAX_MARKER_RADIUS_PIXELS: f32 = 48.0;
/// Nor smaller: a sub-pixel cell still lights one pixel.
pub const MIN_MARKER_RADIUS_PIXELS: f32 = 0.6;
