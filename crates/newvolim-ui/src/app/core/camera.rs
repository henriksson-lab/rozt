//! Camera value object.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    pub orientation: [f32; 4],
    pub zoom: f32,
    /// UI position for camera-local roll. The quaternion remains the rendering authority.
    pub roll_degrees: f32,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            orientation: [0.0, 0.0, 0.0, 1.0],
            zoom: 1.0,
            roll_degrees: 0.0,
        }
    }
}

pub(in crate::app) fn quaternion_product(left: [f32; 4], right: [f32; 4]) -> [f32; 4] {
    let [lx, ly, lz, lw] = left;
    let [rx, ry, rz, rw] = right;
    let value = [
        lw * rx + lx * rw + ly * rz - lz * ry,
        lw * ry - lx * rz + ly * rw + lz * rx,
        lw * rz + lx * ry - ly * rx + lz * rw,
        lw * rw - lx * rx - ly * ry - lz * rz,
    ];
    let norm = value.iter().map(|part| part * part).sum::<f32>().sqrt();
    if norm > f32::EPSILON {
        value.map(|part| part / norm)
    } else {
        [0.0, 0.0, 0.0, 1.0]
    }
}
