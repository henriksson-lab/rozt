use newvolim_io::read_array_info;
use newvolim_io::DatasetMetadata;
use serde::Serialize;
use std::path::Path;

use crate::session::model::SessionError;

/// A missing Z axis is represented as a virtual singleton dimension. NGFF permits 2D
/// multiscales (`c,y,x`), while the renderer always consumes XYZ volumes.
pub(in crate::session) const VIRTUAL_SPATIAL_AXIS: u32 = u32::MAX;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum LocalChunkKeyEncoding {
    /// Zarr v2 with the default `.` dimension separator: `0/1.2.3.4`.
    V2Dot,
    /// Zarr v2 with `"dimension_separator": "/"`.
    V2Slash,
    /// Zarr v3 `default` chunk key encoding with a `/` separator.
    V3Slash,
}

/// A local, canonicalized OME-Zarr address for one image layer.  The layer plan selects display
/// channels; this source states exactly which array axis and timepoint those indices address.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalOmeZarrSource {
    pub root: String,
    pub multiscale_index: u32,
    pub level: u32,
    pub array_path: String,
    pub axes: Vec<String>,
    pub shape: Vec<u64>,
    pub chunk_shape: Vec<u64>,
    pub dtype: String,
    pub chunk_key_encoding: LocalChunkKeyEncoding,
    pub spatial_axes_xyz: [u32; 3],
    pub channel_axis: Option<u32>,
    pub time_axis: Option<u32>,
    pub timepoint: u32,
}

impl LocalOmeZarrSource {
    pub(crate) fn spatial_axis(&self, xyz: usize) -> Option<usize> {
        (self.spatial_axes_xyz[xyz] != VIRTUAL_SPATIAL_AXIS)
            .then_some(self.spatial_axes_xyz[xyz] as usize)
    }

    /// Logical XYZ size, including the virtual singleton Z axis of a 2D source.
    pub fn spatial_shape(&self, xyz: usize) -> u64 {
        self.spatial_axis(xyz).map_or(1, |axis| self.shape[axis])
    }

    pub fn spatial_chunk_shape(&self, xyz: usize) -> u64 {
        self.spatial_axis(xyz)
            .map_or(1, |axis| self.chunk_shape[axis])
    }

    pub(in crate::session) fn logical_extent_xyz(&self, extent: &[u64], xyz: usize) -> u64 {
        self.spatial_axis(xyz).map_or(1, |axis| extent[axis])
    }
}

impl LocalOmeZarrSource {
    pub(in crate::session) fn level_zero(
        root: &Path,
        metadata: &DatasetMetadata,
    ) -> Result<Self, SessionError> {
        Self::for_level(root, metadata, 0)
    }

    /// Admit one pyramid level of the first multiscale.
    ///
    /// The `level` field existed from the start but nothing ever set it to anything but zero, so
    /// the desktop could not express a level choice at all. Levels are ordered finest first, as
    /// NGFF declares them and as Palace's `LODTensorOperator::levels` is ordered.
    pub fn for_level(
        root: &Path,
        metadata: &DatasetMetadata,
        level: u32,
    ) -> Result<Self, SessionError> {
        let multiscale = metadata.multiscales.first().ok_or_else(|| {
            SessionError::LayerSource("dataset has no multiscale metadata".into())
        })?;
        let dataset = multiscale.datasets.get(level as usize).ok_or_else(|| {
            SessionError::LayerSource(format!(
                "dataset declares {} levels, so level {level} does not exist",
                multiscale.datasets.len()
            ))
        })?;
        let array = read_array_info(root, &dataset.path)?;
        let array_directory = root.join(&dataset.path);
        let chunk_key_encoding = if array_directory.join("zarr.json").is_file() {
            LocalChunkKeyEncoding::V3Slash
        } else if array_directory.join(".zarray").is_file() {
            match array.dimension_separator.as_deref() {
                None | Some(".") => LocalChunkKeyEncoding::V2Dot,
                Some("/") => LocalChunkKeyEncoding::V2Slash,
                Some(other) => {
                    return Err(SessionError::LayerSource(format!(
                        "array {} declares dimension_separator {other:?}; only \".\" and \"/\" exist",
                        dataset.path
                    )));
                }
            }
        } else {
            return Err(SessionError::LayerSource(format!(
                "array {} has neither zarr.json nor .zarray metadata",
                dataset.path
            )));
        };
        if array.shape.len() != multiscale.axes.len() {
            return Err(SessionError::LayerSource(format!(
                "array {} has {} dimensions but NGFF declares {} axes",
                dataset.path,
                array.shape.len(),
                multiscale.axes.len()
            )));
        }
        let axis_index = |name: &str| -> Result<u32, SessionError> {
            let matches = multiscale
                .axes
                .iter()
                .enumerate()
                .filter(|(_, axis)| axis.name.eq_ignore_ascii_case(name))
                .map(|(index, _)| index)
                .collect::<Vec<_>>();
            match matches.as_slice() {
                [index] => u32::try_from(*index).map_err(|_| {
                    SessionError::LayerSource(format!(
                        "{name} axis index cannot fit the wire contract"
                    ))
                }),
                [] => Err(SessionError::LayerSource(format!(
                    "multiscale lacks a {name} axis"
                ))),
                _ => Err(SessionError::LayerSource(format!(
                    "multiscale declares {name} more than once"
                ))),
            }
        };
        let optional_axis = |name: &str| -> Result<Option<u32>, SessionError> {
            let matches = multiscale
                .axes
                .iter()
                .enumerate()
                .filter(|(_, axis)| axis.name.eq_ignore_ascii_case(name))
                .map(|(index, _)| index)
                .collect::<Vec<_>>();
            match matches.as_slice() {
                [] => Ok(None),
                [index] => u32::try_from(*index).map(Some).map_err(|_| {
                    SessionError::LayerSource(format!(
                        "{name} axis index cannot fit the wire contract"
                    ))
                }),
                _ => Err(SessionError::LayerSource(format!(
                    "multiscale declares {name} more than once"
                ))),
            }
        };
        if multiscale.axes.iter().any(|axis| {
            !["x", "y", "z", "c", "t"]
                .iter()
                .any(|supported| axis.name.eq_ignore_ascii_case(supported))
        }) {
            return Err(SessionError::LayerSource(
                "local chunk planner supports only X/Y/Z/C/T NGFF axes".into(),
            ));
        }
        if array.chunks.len() != array.shape.len() || array.chunks.contains(&0) {
            return Err(SessionError::LayerSource(
                "array chunk shape must match array dimensions and be non-zero".into(),
            ));
        }
        let channel_axis = optional_axis("c")?;
        let time_axis = optional_axis("t")?;
        // The read unit holds one channel and one timepoint: planners address a channel or
        // timepoint by its index on that axis, while a stored chunk (or inner chunk) may hold
        // several. Reads go through zarrs by region, so a narrower read unit stays exact.
        let mut chunk_shape = array.chunks;
        for axis in [channel_axis, time_axis].into_iter().flatten() {
            chunk_shape[axis as usize] = 1;
        }
        Ok(Self {
            root: root.display().to_string(),
            multiscale_index: 0,
            level,
            array_path: dataset.path.clone(),
            axes: multiscale
                .axes
                .iter()
                .map(|axis| axis.name.clone())
                .collect(),
            shape: array.shape,
            chunk_shape,
            dtype: array.dtype,
            chunk_key_encoding,
            spatial_axes_xyz: [
                axis_index("x")?,
                axis_index("y")?,
                optional_axis("z")?.unwrap_or(VIRTUAL_SPATIAL_AXIS),
            ],
            channel_axis,
            time_axis,
            timepoint: 0,
        })
    }
}
