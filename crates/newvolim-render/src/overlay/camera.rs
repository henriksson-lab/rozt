use newvolim_protocol::RayCamera;

use super::math::{dot, normalize};

/// One projected marker centre.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MarkerProjection {
    pub pixel: [f32; 2],
    /// Distance along the unit camera ray, comparable with the first-opacity attachment.
    pub ray_distance: f32,
    /// Distance along the camera's forward axis, which sets the perspective scale.
    pub forward_distance: f32,
}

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

pub(super) fn camera_ray(
    camera: &ProjectionCamera,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
) -> [f32; 3] {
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
