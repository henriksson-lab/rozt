use newvolim_io::{level_transform, CoordinateTransformation};
use newvolim_render::PickRay;

use super::{DatasetSourceState, PalacePhysicalRay, SessionError};
use crate::session::open::portable_axis_aligned_transform;

impl DatasetSourceState {
    /// Converts a unit Palace camera ray in the opened level-zero array's native axis order to
    /// physical annotation coordinates. Palace currently embeds an NGFF source with the first
    /// *dataset-local* scale operation; this bridge intentionally mirrors that representation,
    /// then applies the complete NGFF transform (including shared transforms and translation)
    /// before reordering to `[x, y, z]`.
    ///
    /// The returned distance factor is essential: the PFM attachment measures Palace-local
    /// world distance, while annotation picking runs in the physical NGFF coordinate system.
    /// A translated or anisotropic transform therefore cannot silently compare incompatible
    /// units.
    pub(in crate::session) fn palace_ray_to_physical(
        &self,
        palace_origin: [f64; 3],
        palace_direction: [f64; 3],
    ) -> Result<PalacePhysicalRay, SessionError> {
        if palace_origin
            .iter()
            .chain(palace_direction.iter())
            .any(|value| !value.is_finite())
        {
            return Err(SessionError::Annotation(
                "Palace camera ray contains a non-finite component".into(),
            ));
        }
        let metadata = self.metadata().ok_or_else(|| {
            SessionError::Annotation(
                "open an OME-Zarr dataset before converting a camera ray".into(),
            )
        })?;
        let multiscale = metadata
            .multiscales
            .first()
            .ok_or_else(|| SessionError::Annotation("dataset has no multiscale metadata".into()))?;
        if multiscale.axes.len() != 3 {
            return Err(SessionError::Annotation(format!(
                "Palace ray conversion requires exactly three array axes, found {}",
                multiscale.axes.len()
            )));
        }
        let dataset = multiscale.datasets.first().ok_or_else(|| {
            SessionError::Annotation("dataset has no level-zero array metadata".into())
        })?;
        fn scale_in(transform: &CoordinateTransformation) -> Option<&[f64]> {
            match transform {
                CoordinateTransformation::Scale { scale } => Some(scale),
                CoordinateTransformation::Sequence { transformations } => {
                    transformations.iter().find_map(scale_in)
                }
                _ => None,
            }
        }
        let spacing = dataset
            .coordinate_transformations
            .iter()
            .find_map(scale_in)
            .unwrap_or(&[1.0, 1.0, 1.0]);
        if spacing.len() != multiscale.axes.len()
            || spacing
                .iter()
                .any(|value| !value.is_finite() || *value <= 0.0)
        {
            return Err(SessionError::Annotation(
                "Palace level-zero scale must be finite, positive, and match the array axes".into(),
            ));
        }
        let axis_index = |name: &str| {
            multiscale
                .axes
                .iter()
                .position(|axis| axis.name.eq_ignore_ascii_case(name))
                .ok_or_else(|| SessionError::Annotation(format!("multiscale lacks a {name} axis")))
        };
        let x = axis_index("x")?;
        let y = axis_index("y")?;
        let z = axis_index("z")?;
        let voxel_origin = palace_origin
            .iter()
            .zip(spacing)
            .map(|(coordinate, scale)| coordinate / scale)
            .collect::<Vec<_>>();
        let voxel_endpoint = voxel_origin
            .iter()
            .zip(palace_direction.iter().zip(spacing))
            .map(|(origin, (direction, scale))| origin + direction / scale)
            .collect::<Vec<_>>();
        let transform = level_transform(multiscale, 0)
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        let physical_origin = transform
            .apply(&voxel_origin)
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        let physical_endpoint = transform
            .apply(&voxel_endpoint)
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        let origin = [physical_origin[x], physical_origin[y], physical_origin[z]];
        let direction = [
            physical_endpoint[x] - physical_origin[x],
            physical_endpoint[y] - physical_origin[y],
            physical_endpoint[z] - physical_origin[z],
        ];
        let physical_distance_per_palace_unit = direction
            .iter()
            .map(|value| value * value)
            .sum::<f64>()
            .sqrt();
        if physical_distance_per_palace_unit <= f64::EPSILON {
            return Err(SessionError::Annotation(
                "Palace camera ray collapses under the NGFF transform".into(),
            ));
        }
        Ok(PalacePhysicalRay {
            ray: PickRay::new(origin, direction)
                .map_err(|error| SessionError::Annotation(error.to_string()))?,
            physical_distance_per_palace_unit,
        })
    }

    /// Converts a normalized direct-portable XYZ voxel ray to physical annotation coordinates.
    /// Unlike Palace's source-local ray, this starts in level-zero voxel units already; its
    /// distance factor therefore converts one unit of the portable ray parameter to NGFF space.
    pub(in crate::session) fn portable_voxel_ray_to_physical(
        &self,
        origin_xyz: [f64; 3],
        direction_xyz: [f64; 3],
    ) -> Result<PalacePhysicalRay, SessionError> {
        if origin_xyz
            .iter()
            .chain(direction_xyz.iter())
            .any(|value| !value.is_finite())
        {
            return Err(SessionError::Annotation(
                "portable camera ray contains a non-finite component".into(),
            ));
        }
        let length = direction_xyz
            .iter()
            .map(|value| value * value)
            .sum::<f64>()
            .sqrt();
        if !(0.999..=1.001).contains(&length) {
            return Err(SessionError::Annotation(
                "portable camera ray direction is not normalized".into(),
            ));
        }
        let metadata = self.metadata().ok_or_else(|| {
            SessionError::Annotation(
                "open an OME-Zarr dataset before converting a camera ray".into(),
            )
        })?;
        let multiscale = metadata
            .multiscales
            .first()
            .ok_or_else(|| SessionError::Annotation("dataset has no multiscale metadata".into()))?;
        let axis = |name: &str| {
            multiscale
                .axes
                .iter()
                .position(|candidate| candidate.name.eq_ignore_ascii_case(name))
        };
        let xyz = [
            Some(
                axis("x")
                    .ok_or_else(|| SessionError::Annotation("multiscale lacks an x axis".into()))?,
            ),
            Some(
                axis("y")
                    .ok_or_else(|| SessionError::Annotation("multiscale lacks a y axis".into()))?,
            ),
            axis("z"),
        ];
        let mut voxel_origin = vec![0.0; multiscale.axes.len()];
        let mut voxel_endpoint = vec![0.0; multiscale.axes.len()];
        for component in 0..3 {
            if let Some(axis) = xyz[component] {
                voxel_origin[axis] = origin_xyz[component];
                voxel_endpoint[axis] = origin_xyz[component] + direction_xyz[component];
            }
        }
        let transform = level_transform(multiscale, 0)
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        let physical_origin = transform
            .apply(&voxel_origin)
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        let physical_endpoint = transform
            .apply(&voxel_endpoint)
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        let virtual_z_scale = portable_axis_aligned_transform(multiscale, 0)
            .map_err(|error| SessionError::Annotation(error.to_string()))?
            .scale[2];
        let origin = std::array::from_fn(|component| match xyz[component] {
            Some(axis) => physical_origin[axis],
            None => origin_xyz[component] * virtual_z_scale,
        });
        let direction = std::array::from_fn(|component| match xyz[component] {
            Some(axis) => physical_endpoint[axis] - physical_origin[axis],
            None => direction_xyz[component] * virtual_z_scale,
        });
        let physical_distance_per_palace_unit = direction
            .iter()
            .map(|value| value * value)
            .sum::<f64>()
            .sqrt();
        if physical_distance_per_palace_unit <= f64::EPSILON {
            return Err(SessionError::Annotation(
                "portable camera ray collapses under the NGFF transform".into(),
            ));
        }
        Ok(PalacePhysicalRay {
            ray: PickRay::new(origin, direction)
                .map_err(|error| SessionError::Annotation(error.to_string()))?,
            physical_distance_per_palace_unit,
        })
    }

    /// Converts one physical `[x, y, z]` coordinate into a nearest level-zero voxel for a
    /// display overlay. The physical coordinate remains the persisted authority.
    pub(in crate::session) fn physical_point_voxel_xyz(
        &self,
        physical: [f64; 3],
    ) -> Result<[u64; 3], SessionError> {
        Ok(self
            .physical_point_voxel_xyz_f64(physical)?
            .map(|value| value.round() as u64))
    }

    /// Converts one physical point into an unrounded level-zero voxel position. This is the
    /// camera-projection form: rounding first would visibly move an annotation before Palace's
    /// perspective transform is applied.
    pub(in crate::session) fn physical_point_voxel_xyz_f64(
        &self,
        physical: [f64; 3],
    ) -> Result<[f64; 3], SessionError> {
        let metadata = self.metadata().ok_or_else(|| {
            SessionError::Annotation(
                "open an OME-Zarr dataset before projecting annotations".into(),
            )
        })?;
        let multiscale = metadata
            .multiscales
            .first()
            .ok_or_else(|| SessionError::Annotation("dataset has no multiscale metadata".into()))?;
        let axis_index = |name: &str| {
            multiscale
                .axes
                .iter()
                .position(|axis| axis.name.eq_ignore_ascii_case(name))
        };
        let x = axis_index("x")
            .ok_or_else(|| SessionError::Annotation("multiscale lacks an x axis".into()))?;
        let y = axis_index("y")
            .ok_or_else(|| SessionError::Annotation("multiscale lacks a y axis".into()))?;
        let z = axis_index("z");
        let mut world = vec![0.0; multiscale.axes.len()];
        world[x] = physical[0];
        world[y] = physical[1];
        if let Some(z) = z {
            world[z] = physical[2];
        }
        let voxel = level_transform(multiscale, 0)
            .and_then(|transform| transform.inverse_apply(&world))
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        let voxel_z = match z {
            Some(z) => voxel[z],
            None => {
                physical[2]
                    / portable_axis_aligned_transform(multiscale, 0)
                        .map_err(|error| SessionError::Annotation(error.to_string()))?
                        .scale[2]
            }
        };
        let xyz = [voxel[x], voxel[y], voxel_z];
        if xyz.iter().any(|value| !value.is_finite() || *value < 0.0) {
            return Err(SessionError::Annotation(
                "physical point maps outside voxel space".into(),
            ));
        }
        if let Some(shape) = self.voxel_shape_xyz() {
            if xyz
                .iter()
                .zip(shape)
                .any(|(value, extent)| *value > extent as f64)
            {
                return Err(SessionError::Annotation(
                    "physical point maps outside array bounds".into(),
                ));
            }
        }
        Ok(xyz)
    }
}
