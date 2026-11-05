//! Immutable projection snapshots for one orthogonal pane.

use crate::app::services::plane_viewport::PlaneViewport;
use crate::plane_mapping::plane_tile_level;
use newvolim_protocol::OrthogonalPlane as Plane;

#[derive(Clone, Copy, Debug)]
pub(in crate::app) struct OrthoPaneProjection {
    pub(in crate::app) viewport: PlaneViewport,
    client_origin: [f64; 2],
}

#[derive(Clone, Copy, Debug)]
pub(in crate::app) struct OverlayCompositionInputs {
    pub(in crate::app) plane: Plane,
    pub(in crate::app) cut: u32,
    pub(in crate::app) axes: (usize, usize, usize),
    pub(in crate::app) content_bounds: [f64; 4],
    pub(in crate::app) scale: f64,
    pub(in crate::app) pixel_radius: f64,
}

impl OrthoPaneProjection {
    pub(in crate::app) fn new(viewport: PlaneViewport, client_origin: [f64; 2]) -> Self {
        Self {
            viewport,
            client_origin,
        }
    }

    pub(in crate::app) fn client_to_voxel(self, client: [f64; 2]) -> [f64; 2] {
        self.viewport.screen_to_voxel([
            client[0] - self.client_origin[0],
            client[1] - self.client_origin[1],
        ])
    }

    pub(in crate::app) fn offset_from_center(self, client: [f64; 2]) -> [f64; 2] {
        [
            client[0] - self.client_origin[0] - self.viewport.pane_size[0] * 0.5,
            client[1] - self.client_origin[1] - self.viewport.pane_size[1] * 0.5,
        ]
    }

    pub(in crate::app) fn overlay_inputs(self) -> OverlayCompositionInputs {
        OverlayCompositionInputs {
            plane: self.viewport.plane,
            cut: self.viewport.cut,
            axes: self.viewport.axes(),
            content_bounds: self.viewport.content_bounds(),
            scale: self.viewport.scale[0],
            pixel_radius: self.viewport.isotropic_pixel_radius(1.0),
        }
    }

    pub(in crate::app) fn object_query_bounds(self, slab: f64) -> [f64; 6] {
        let (horizontal, vertical, cut_axis) = self.viewport.axes();
        let visible = self.viewport.unclipped_bounds();
        let mut bounds = [0.0; 6];
        bounds[2 * horizontal] = visible[0];
        bounds[2 * horizontal + 1] = visible[2];
        bounds[2 * vertical] = visible[1];
        bounds[2 * vertical + 1] = visible[3];
        bounds[2 * cut_axis] = f64::from(self.viewport.cut) - slab.max(0.5);
        bounds[2 * cut_axis + 1] = f64::from(self.viewport.cut) + slab.max(0.5);
        bounds
    }

    pub(in crate::app) fn mask_style(self, origin: [f64; 2], extent: [f64; 2]) -> String {
        let low = self.viewport.voxel_to_screen(origin);
        let high = self
            .viewport
            .voxel_to_screen([origin[0] + extent[0], origin[1] + extent[1]]);
        format!(
            "left:{}px;top:{}px;width:{}px;height:{}px",
            low[0],
            low[1],
            high[0] - low[0],
            high[1] - low[1]
        )
    }

    pub(in crate::app) fn pyramid_level(self, levels: &[[u32; 3]]) -> u32 {
        plane_tile_level(
            self.viewport.plane,
            self.viewport.shape_xyz,
            levels,
            self.viewport.pane_size.map(|value| value.max(0.0) as u32),
            self.viewport.zoom,
            self.viewport.spacing_xyz,
        ) as u32
    }
}

#[cfg(test)]
mod tests {
    use super::{OrthoPaneProjection, Plane, PlaneViewport};

    fn projection(plane: Plane) -> OrthoPaneProjection {
        OrthoPaneProjection::new(
            PlaneViewport::new(
                plane,
                7,
                [800.0, 600.0],
                [100, 80, 40],
                [1.0, 2.0, 4.0],
                [50.0, 40.0, 20.0],
                2.0,
            )
            .unwrap(),
            [100.0, 200.0],
        )
    }

    #[test]
    fn client_voxel_roundtrip_is_plane_neutral() {
        for plane in [Plane::Xy, Plane::Xz, Plane::Yz] {
            let projection = projection(plane);
            let client = [480.0, 490.0];
            let voxel = projection.client_to_voxel(client);
            let screen = projection.viewport.voxel_to_screen(voxel);
            assert!((screen[0] - (client[0] - 100.0)).abs() < 1e-9);
            assert!((screen[1] - (client[1] - 200.0)).abs() < 1e-9);
        }
    }

    #[test]
    fn object_bounds_follow_each_plane_axes() {
        for plane in [Plane::Xy, Plane::Xz, Plane::Yz] {
            let projection = projection(plane);
            let bounds = projection.object_query_bounds(3.0);
            let cut_axis = plane.axes().2;
            assert_eq!(bounds[2 * cut_axis], 4.0);
            assert_eq!(bounds[2 * cut_axis + 1], 10.0);
        }
    }
}
