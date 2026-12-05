use crate::session::LocalSession;
use newvolim_render::{AnnotationProjector, ProjectedAnnotationVertex};
use palace_frame::{project_point_for_local_zarr, CameraControls, FrameSize};
use std::path::Path;
pub struct DesktopAnnotationProjector<'a> {
    pub session: &'a LocalSession,
    pub root: &'a Path,
    pub size: FrameSize,
    pub controls: CameraControls,
}

impl DesktopAnnotationProjector<'_> {
    pub fn projection(&self, position: [f64; 3]) -> Option<ProjectedAnnotationVertex> {
        let [x, y, z] = self.session.physical_point_voxel_xyz_f64(position).ok()?;
        let spacing = self
            .session
            .portable_level_spacings()
            .ok()?
            .into_iter()
            .next()?;
        let projection = project_point_for_local_zarr(
            self.root,
            self.size,
            self.controls,
            [
                z as f32 * spacing[2],
                y as f32 * spacing[1],
                x as f32 * spacing[0],
            ],
        )
        .ok()??;
        Some(ProjectedAnnotationVertex {
            pixel: projection.pixel,
            ray_distance: projection.ray_distance,
        })
    }
}

impl AnnotationProjector for DesktopAnnotationProjector<'_> {
    fn project(&self, position: [f64; 3]) -> Option<ProjectedAnnotationVertex> {
        self.projection(position)
    }

    fn project_radius(&self, center: [f64; 3], radius: f32) -> Option<f32> {
        let center_projection = self.projection(center)?;
        [
            [radius as f64, 0.0, 0.0],
            [0.0, radius as f64, 0.0],
            [0.0, 0.0, radius as f64],
        ]
        .into_iter()
        .filter_map(|offset| {
            self.projection(std::array::from_fn(|axis| center[axis] + offset[axis]))
        })
        .map(|projection| {
            let dx = projection.pixel[0] - center_projection.pixel[0];
            let dy = projection.pixel[1] - center_projection.pixel[1];
            dx.hypot(dy)
        })
        .reduce(f32::max)
        .filter(|radius| radius.is_finite() && *radius > 0.0)
    }
}

pub(crate) struct FittedAnnotationProjector {
    pub(crate) calibration: newvolim_scene::LayerTransform,
    pub(crate) shape: [u64; 3],
    pub(crate) basis: palace_frame::CameraRayBasis,
    pub(crate) spacing_zyx: [f32; 3],
    pub(crate) size: FrameSize,
}

impl FittedAnnotationProjector {
    pub(crate) fn projection(&self, position: [f64; 3]) -> Option<ProjectedAnnotationVertex> {
        // Calibration is camera-independent. Resolve it once per projection pass rather than
        // rebuilding/inverting the NGFF affine and allocating axis vectors for each of the
        // seven projection queries per graph segment.
        let xyz = self.calibration.world_to_voxel(position);
        if xyz
            .iter()
            .zip(self.shape)
            .any(|(v, n)| !v.is_finite() || *v < 0.0 || *v > n as f64)
        {
            return None;
        }
        self.projection_unbounded(position)
    }

    /// Frame-local physical coordinates (z, y, x) of a world point, as the ray caster uses them.
    pub(crate) fn local(&self, position: [f64; 3]) -> Option<[f32; 3]> {
        let [x, y, z] = self.calibration.world_to_voxel(position);
        [x, y, z].iter().all(|v| v.is_finite()).then(|| {
            [
                z as f32 * self.spacing_zyx[0],
                y as f32 * self.spacing_zyx[1],
                x as f32 * self.spacing_zyx[2],
            ]
        })
    }

    /// A world segment in frame pixels, clipped at a near plane in front of the camera (a
    /// segment partly behind the camera keeps its visible part). Ray distances are the camera's.
    pub(crate) fn segment_unbounded(
        &self,
        a: [f64; 3],
        b: [f64; 3],
    ) -> Option<(ProjectedAnnotationVertex, ProjectedAnnotationVertex)> {
        let (la, lb) = (self.local(a)?, self.local(b)?);
        let depth = |p: [f32; 3]| (0..3).map(|i| (p[i] - self.basis.origin[i]) * self.basis.forward[i]).sum::<f32>();
        let (da, db) = (depth(la), depth(lb));
        let near = 1e-4 * da.abs().max(db.abs()).max(1e-3);
        let toward = |from: [f32; 3], d_from: f32, to: [f32; 3], d_to: f32| -> [f32; 3] {
            let t = (near - d_from) / (d_to - d_from);
            std::array::from_fn(|i| from[i] + (to[i] - from[i]) * t)
        };
        let (la, lb) = match (da > near, db > near) {
            (true, true) => (la, lb),
            (true, false) => (la, toward(lb, db, la, da)),
            (false, true) => (toward(la, da, lb, db), lb),
            (false, false) => return None,
        };
        let project = |p: [f32; 3]| {
            palace_frame::project_point_with_basis(self.basis, self.size, p).map(|projection| ProjectedAnnotationVertex {
                pixel: projection.pixel,
                ray_distance: projection.ray_distance,
            })
        };
        Some((project(la)?, project(lb)?))
    }

    /// Placed graph centerlines may extend beyond the primary acquisition box.
    /// Camera clipping, not array bounds, determines their visibility and picking.
    pub(crate) fn projection_unbounded(
        &self,
        position: [f64; 3],
    ) -> Option<ProjectedAnnotationVertex> {
        let [x, y, z] = self.calibration.world_to_voxel(position);
        if ![x, y, z].iter().all(|v| v.is_finite()) {
            return None;
        }
        let projection = palace_frame::project_point_with_basis(
            self.basis,
            self.size,
            [
                z as f32 * self.spacing_zyx[0],
                y as f32 * self.spacing_zyx[1],
                x as f32 * self.spacing_zyx[2],
            ],
        )?;
        Some(ProjectedAnnotationVertex {
            pixel: projection.pixel,
            ray_distance: projection.ray_distance,
        })
    }
}

impl AnnotationProjector for FittedAnnotationProjector {
    fn project(&self, position: [f64; 3]) -> Option<ProjectedAnnotationVertex> {
        self.projection(position)
    }

    fn project_radius(&self, center: [f64; 3], radius: f32) -> Option<f32> {
        let center_projection = self.projection(center)?;
        [
            [radius as f64, 0.0, 0.0],
            [0.0, radius as f64, 0.0],
            [0.0, 0.0, radius as f64],
        ]
        .into_iter()
        .filter_map(|offset| {
            self.projection(std::array::from_fn(|axis| center[axis] + offset[axis]))
        })
        .map(|projection| {
            (projection.pixel[0] - center_projection.pixel[0])
                .hypot(projection.pixel[1] - center_projection.pixel[1])
        })
        .reduce(f32::max)
        .filter(|radius| radius.is_finite() && *radius > 0.0)
    }
}
