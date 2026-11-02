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
