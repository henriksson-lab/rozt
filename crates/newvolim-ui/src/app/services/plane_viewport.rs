//! One immutable geometry service for an orthogonal image pane.

use crate::plane_mapping::scale_bar_spec;
use leptos::prelude::window;
use newvolim_protocol::OrthogonalPlane as Plane;

/// Coordinates are reference level-zero voxel centres; device pixels are pane-local.
#[derive(Clone, Copy, Debug)]
pub(in crate::app) struct PlaneViewport {
    pub(in crate::app) plane: Plane,
    pub(in crate::app) cut: u32,
    pub(in crate::app) pane_size: [f64; 2],
    pub(in crate::app) shape_xyz: [u32; 3],
    pub(in crate::app) spacing_xyz: [f64; 3],
    pub(in crate::app) focus_xyz: [f64; 3],
    pub(in crate::app) zoom: f64,
    pub(in crate::app) scale: [f64; 2],
}

impl PlaneViewport {
    pub(in crate::app) fn new(
        plane: Plane,
        cut: u32,
        pane_size: [f64; 2],
        shape_xyz: [u32; 3],
        spacing_xyz: [f64; 3],
        focus_xyz: [f64; 3],
        zoom: f64,
    ) -> Option<Self> {
        let (h, v, _) = plane.axes();
        let physical = [
            f64::from(shape_xyz[h].max(1)) * spacing_xyz[h].max(f64::EPSILON),
            f64::from(shape_xyz[v].max(1)) * spacing_xyz[v].max(f64::EPSILON),
        ];
        let fit = (pane_size[0] / physical[0]).min(pane_size[1] / physical[1]);
        let scale = [fit * spacing_xyz[h] * zoom, fit * spacing_xyz[v] * zoom];
        (pane_size.into_iter().all(|n| n.is_finite() && n > 0.0)
            && zoom.is_finite()
            && zoom > 0.0
            && scale.into_iter().all(|n| n.is_finite() && n > 0.0))
        .then_some(Self {
            plane,
            cut,
            pane_size,
            shape_xyz,
            spacing_xyz,
            focus_xyz,
            zoom,
            scale,
        })
    }

    pub(in crate::app) fn axes(self) -> (usize, usize, usize) {
        self.plane.axes()
    }

    fn base_scale(self) -> [f64; 2] {
        self.scale.map(|n| n / self.zoom)
    }

    pub(in crate::app) fn voxel_to_screen(self, voxel: [f64; 2]) -> [f64; 2] {
        let (h, v, _) = self.axes();
        [
            self.pane_size[0] * 0.5 + (voxel[0] - self.focus_xyz[h]) * self.scale[0],
            self.pane_size[1] * 0.5 + (voxel[1] - self.focus_xyz[v]) * self.scale[1],
        ]
    }

    pub(in crate::app) fn screen_to_voxel(self, screen: [f64; 2]) -> [f64; 2] {
        let (h, v, _) = self.axes();
        [
            self.focus_xyz[h] + (screen[0] - self.pane_size[0] * 0.5) / self.scale[0],
            self.focus_xyz[v] + (screen[1] - self.pane_size[1] * 0.5) / self.scale[1],
        ]
    }

    pub(in crate::app) fn focus_after_pan(self, screen_delta: [f64; 2]) -> [f64; 3] {
        let (h, v, _) = self.axes();
        let mut focus = self.focus_xyz;
        focus[h] -= screen_delta[0] / self.scale[0];
        focus[v] -= screen_delta[1] / self.scale[1];
        focus
    }

    pub(in crate::app) fn focus_for_zoom_at(
        self,
        offset_from_center: [f64; 2],
        new_zoom: f64,
    ) -> [f64; 3] {
        let (h, v, _) = self.axes();
        let new_scale = self.base_scale().map(|value| value * new_zoom);
        let mut focus = self.focus_xyz;
        focus[h] += offset_from_center[0] / self.scale[0] - offset_from_center[0] / new_scale[0];
        focus[v] += offset_from_center[1] / self.scale[1] - offset_from_center[1] / new_scale[1];
        focus
    }

    /// Camera-visible reference coordinates, including placed images outside the primary array.
    pub(in crate::app) fn unclipped_bounds(self) -> [f64; 4] {
        let lo = self.screen_to_voxel([0., 0.]);
        let hi = self.screen_to_voxel(self.pane_size);
        [lo[0], lo[1], hi[0], hi[1]]
    }

    pub(in crate::app) fn visible_bounds(self) -> [f64; 4] {
        let (h, v, _) = self.axes();
        let lo = self.screen_to_voxel([0.0, 0.0]);
        let hi = self.screen_to_voxel(self.pane_size);
        [
            lo[0].max(0.0),
            lo[1].max(0.0),
            hi[0].min(f64::from(self.shape_xyz[h])),
            hi[1].min(f64::from(self.shape_xyz[v])),
        ]
    }

    pub(in crate::app) fn project_frame(self, world: [f64; 6]) -> [f32; 6] {
        let origin = self.voxel_to_screen([world[0], world[1]]);
        [
            origin[0] as f32,
            origin[1] as f32,
            (world[2] * self.scale[0]) as f32,
            (world[3] * self.scale[1]) as f32,
            (world[4] * self.scale[0]) as f32,
            (world[5] * self.scale[1]) as f32,
        ]
    }

    pub(in crate::app) fn hit_radius_voxels(self, pixels: f64) -> [f64; 2] {
        [pixels / self.scale[0], pixels / self.scale[1]]
    }

    pub(in crate::app) fn isotropic_pixel_radius(self, pixels: f64) -> f64 {
        self.hit_radius_voxels(pixels)
            .into_iter()
            .fold(0.0, f64::max)
    }

    pub(in crate::app) fn backing_size(self) -> [u32; 2] {
        let ratio = window().device_pixel_ratio().max(0.5);
        self.pane_size
            .map(|length| (length * ratio).round().max(1.0) as u32)
    }

    pub(in crate::app) fn scale_bar(
        self,
        spatial_units: &[Option<String>; 3],
    ) -> Option<(f64, String)> {
        let (horizontal, _, _) = self.axes();
        scale_bar_spec(
            self.scale[0],
            self.spacing_xyz[horizontal],
            spatial_units[horizontal].as_deref(),
        )
    }

    pub(in crate::app) fn content_bounds(self) -> [f64; 4] {
        let (h, v, _) = self.axes();
        let origin = self.voxel_to_screen([0.0, 0.0]);
        [
            origin[0],
            origin[1],
            f64::from(self.shape_xyz[h]) * self.scale[0],
            f64::from(self.shape_xyz[v]) * self.scale[1],
        ]
    }
}
