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

/// Rotate a physical XYZ vector by the camera's XYZW orientation.
pub(in crate::app) fn rotate_xyz(quaternion: [f32; 4], vector: [f32; 3]) -> [f32; 3] {
    let [x, y, z, w] = quaternion;
    let cross = |a: [f32; 3], b: [f32; 3]| {
        [
            a[1] * b[2] - a[2] * b[1],
            a[2] * b[0] - a[0] * b[2],
            a[0] * b[1] - a[1] * b[0],
        ]
    };
    let first = cross([x, y, z], vector);
    let second = cross([x, y, z], first);
    std::array::from_fn(|axis| vector[axis] + 2.0 * (w * first[axis] + second[axis]))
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
