use std::path::{Path, PathBuf};

use newvolim_io::{level_transform, DatasetMetadata};

use super::SessionError;
use crate::session::open::portable_axis_aligned_transform;

/// The opened dataset's indivisible coordinate/source identity.
///
/// Parsed NGFF transforms and the level-zero voxel extent are valid only for the root they were
/// read from. Owning them together prevents coordinate conversion or bounds checks from observing
/// metadata left behind by a previous dataset.
#[derive(Clone, Debug, Default)]
pub(in crate::session) struct DatasetSourceState {
    root: Option<PathBuf>,
    metadata: Option<DatasetMetadata>,
    voxel_shape_xyz: Option<[u64; 3]>,
}

impl DatasetSourceState {
    pub(in crate::session) fn install(
        &mut self,
        root: PathBuf,
        metadata: DatasetMetadata,
        voxel_shape_xyz: Option<[u64; 3]>,
    ) {
        self.root = Some(root);
        self.metadata = Some(metadata);
        self.voxel_shape_xyz = voxel_shape_xyz;
    }

    pub(in crate::session) fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    pub(in crate::session) fn cloned_root(&self) -> Option<PathBuf> {
        self.root.clone()
    }

    pub(in crate::session) fn metadata(&self) -> Option<&DatasetMetadata> {
        self.metadata.as_ref()
    }

    pub(in crate::session) fn cloned_metadata(&self) -> Option<DatasetMetadata> {
        self.metadata.clone()
    }

    pub(in crate::session) fn voxel_shape_xyz(&self) -> Option<[u64; 3]> {
        self.voxel_shape_xyz
    }

    pub(in crate::session) fn validate_voxel_point(
        &self,
        voxel_xyz: [u64; 3],
    ) -> Result<(), SessionError> {
        if let Some(shape) = self.voxel_shape_xyz {
            if voxel_xyz
                .iter()
                .zip(shape)
                .any(|(value, extent)| *value >= extent)
            {
                return Err(SessionError::Annotation(
                    "annotation voxel point lies outside array bounds".into(),
                ));
            }
        }
        Ok(())
    }

    pub(in crate::session) fn physical_point(
        &self,
        voxel_xyz: [u64; 3],
    ) -> Result<[f64; 3], SessionError> {
        let metadata = self
            .metadata()
            .ok_or_else(|| SessionError::Annotation("open an OME-Zarr dataset first".into()))?;
        let multiscale = metadata
            .multiscales
            .first()
            .ok_or_else(|| SessionError::Annotation("dataset has no multiscale metadata".into()))?;
        if multiscale.datasets.is_empty() {
            return Err(SessionError::Annotation(
                "dataset has no level-zero array metadata".into(),
            ));
        }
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
        let mut point = vec![0.0; multiscale.axes.len()];
        point[x] = voxel_xyz[0] as f64;
        point[y] = voxel_xyz[1] as f64;
        if let Some(z) = z {
            point[z] = voxel_xyz[2] as f64;
        }
        let transformed = level_transform(multiscale, 0)
            .and_then(|transform| transform.apply(&point))
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        let physical_z = match z {
            Some(z) => transformed[z],
            None => {
                voxel_xyz[2] as f64
                    * portable_axis_aligned_transform(multiscale, 0)
                        .map_err(|error| SessionError::Annotation(error.to_string()))?
                        .scale[2]
            }
        };
        Ok([transformed[x], transformed[y], physical_z])
    }

    pub(in crate::session) fn spatial_calibration(
        &self,
    ) -> Result<([f64; 3], [Option<String>; 3]), SessionError> {
        let metadata = self.metadata().ok_or_else(|| {
            SessionError::LayerSource("opened dataset has no parsed metadata".into())
        })?;
        let multiscale = metadata.multiscales.first().ok_or_else(|| {
            SessionError::LayerSource("dataset has no multiscale metadata".into())
        })?;
        let transform = portable_axis_aligned_transform(multiscale, 0)?;
        let units = std::array::from_fn(|output_axis| {
            let name = ["x", "y", "z"][output_axis];
            multiscale
                .axes
                .iter()
                .find(|axis| axis.name.eq_ignore_ascii_case(name))
                .and_then(|axis| axis.unit.clone())
        });
        Ok((transform.scale, units))
    }

    pub(in crate::session) fn clamp_crosshair_xyz(
        &self,
        requested: [u32; 3],
    ) -> Result<[u32; 3], SessionError> {
        let shape = self.voxel_shape_xyz().ok_or_else(|| {
            SessionError::Annotation(
                "opened OME-Zarr dataset has no usable level-zero X/Y/Z array shape".into(),
            )
        })?;
        let clamp_axis = |axis: usize| {
            let maximum = shape[axis].checked_sub(1).ok_or_else(|| {
                SessionError::Annotation("level-zero array has an empty spatial axis".into())
            })?;
            u32::try_from(u64::from(requested[axis]).min(maximum)).map_err(|_| {
                SessionError::Annotation(
                    "level-zero array extent cannot be represented by the slice API".into(),
                )
            })
        };
        Ok([clamp_axis(0)?, clamp_axis(1)?, clamp_axis(2)?])
    }

    pub(in crate::session) fn orthogonal_physical_aspect_ratios(&self) -> [f64; 3] {
        let Some(multiscale) = self
            .metadata()
            .and_then(|metadata| metadata.multiscales.first())
        else {
            return [1.0; 3];
        };
        let Ok(transform) = portable_axis_aligned_transform(multiscale, 0) else {
            return [1.0; 3];
        };
        let spacing = transform.scale.map(f64::abs);
        let Some(shape) = self.voxel_shape_xyz() else {
            return [1.0; 3];
        };
        let ratio = |horizontal: usize, vertical: usize| {
            let horizontal_extent = spacing[horizontal] * shape[horizontal] as f64;
            let vertical_extent = spacing[vertical] * shape[vertical] as f64;
            (horizontal_extent.is_finite()
                && vertical_extent.is_finite()
                && horizontal_extent > 0.0
                && vertical_extent > 0.0)
                .then_some(horizontal_extent / vertical_extent)
                .filter(|value| value.is_finite() && *value > 0.0)
                .unwrap_or(1.0)
        };
        [ratio(0, 1), ratio(0, 2), ratio(1, 2)]
    }
}
