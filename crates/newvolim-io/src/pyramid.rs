use crate::RawV3U16Volume;
use std::{
    fmt, fs,
    path::{Path, PathBuf},
};

/// One resolution level in an anisotropic multiscale pyramid.
///
/// `factors` are cumulative factors relative to level zero, not the single step from the
/// preceding level. This makes the physical voxel size and every level's NGFF scale explicit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PyramidLevel {
    pub factors: [u64; 3],
    pub shape: [u64; 3],
}

/// Proposes a BigDataViewer-style anisotropic pyramid schedule for `[x, y, z]` data.
///
/// At each level it halves axes whose *current physical voxel size* is within a factor of two
/// of the finest axis. Thus a 10:1 volume starts `[1,1,1] → [2,2,1] → [4,4,1] → [8,8,1] →
/// [16,16,2]`, rather than prematurely blurring z or pretending all levels have one scalar
/// scale. Levels stop once every dimension is at most `max_size` samples.
pub fn propose_pyramid(
    base_shape: [u64; 3],
    voxel_size: [f64; 3],
    max_size: u64,
) -> Result<Vec<PyramidLevel>, PyramidError> {
    if max_size == 0 {
        return Err(PyramidError::InvalidMaxSize);
    }
    if base_shape.contains(&0) {
        return Err(PyramidError::ZeroDimension);
    }
    if voxel_size
        .iter()
        .any(|value| !value.is_finite() || *value <= 0.0)
    {
        return Err(PyramidError::InvalidVoxelSize(voxel_size));
    }

    let mut factors = [1_u64; 3];
    let mut levels = vec![PyramidLevel {
        factors,
        shape: level_shape(base_shape, factors),
    }];
    while levels
        .last()
        .expect("one level is always present")
        .shape
        .iter()
        .any(|&size| size > max_size)
    {
        let spacing: [f64; 3] = std::array::from_fn(|axis| voxel_size[axis] * factors[axis] as f64);
        let finest = spacing.iter().copied().fold(f64::INFINITY, f64::min);
        let current_shape = levels.last().expect("one level is always present").shape;
        let mut advanced = false;
        for axis in 0..3 {
            if current_shape[axis] > 1 && spacing[axis] / finest <= 2.0 {
                factors[axis] = factors[axis]
                    .checked_mul(2)
                    .ok_or(PyramidError::FactorOverflow)?;
                advanced = true;
            }
        }
        if !advanced {
            return Err(PyramidError::CannotReduceFurther);
        }
        levels.push(PyramidLevel {
            factors,
            shape: level_shape(base_shape, factors),
        });
    }
    Ok(levels)
}

/// Write a raw Zarr v3 OME-NGFF 0.5 pyramid from a dense level-zero volume.
///
/// This deliberately writes the same narrow `uint16`/little-endian/regular-chunk subset that
/// [`read_v3_raw_u16_volume`] accepts. It is a deterministic fixture and small-data builder, not
/// a TB-scale streaming or compressed production writer: callers must already hold level zero in
/// memory and the destination must be absent or empty. `voxel_size_zyx` and `chunk_shape_zyx`
/// use the on-disk NGFF order.
pub fn write_v3_raw_u16_pyramid(
    root: impl AsRef<Path>,
    level_zero: &RawV3U16Volume,
    voxel_size_zyx: [f64; 3],
    chunk_shape_zyx: [usize; 3],
    max_size: u64,
) -> Result<Vec<PyramidLevel>, PyramidWriteError> {
    write_v3_raw_u16_pyramid_with_origin(
        root,
        level_zero,
        voxel_size_zyx,
        [0.0; 3],
        chunk_shape_zyx,
        max_size,
    )
}

/// As [`write_v3_raw_u16_pyramid`], preserving the physical centre of native voxel zero.
///
/// All geometry uses Z,Y,X order. Integer indices locate voxel centres. Each level is
/// averaged directly from native blocks, so its origin advances by half the distance
/// between its native and coarse voxel spacings. Odd trailing blocks retain the mean
/// of available samples at the nominal regular-grid centre, rather than introducing
/// an irregular last coordinate. The native origin and every generated coordinate
/// must be finite; validation happens before creating the destination.
pub fn write_v3_raw_u16_pyramid_with_origin(
    root: impl AsRef<Path>,
    level_zero: &RawV3U16Volume,
    voxel_size_zyx: [f64; 3],
    origin_zyx: [f64; 3],
    chunk_shape_zyx: [usize; 3],
    max_size: u64,
) -> Result<Vec<PyramidLevel>, PyramidWriteError> {
    if origin_zyx.iter().any(|value| !value.is_finite()) {
        return Err(PyramidWriteError::InvalidOrigin(origin_zyx));
    }
    if level_zero.dimensions_zyx.contains(&0)
        || level_zero.voxels.len()
            != level_zero.dimensions_zyx[0]
                .checked_mul(level_zero.dimensions_zyx[1])
                .and_then(|count| count.checked_mul(level_zero.dimensions_zyx[2]))
                .ok_or(PyramidWriteError::VolumeShapeOverflow)?
    {
        return Err(PyramidWriteError::InvalidVolume);
    }
    if chunk_shape_zyx.contains(&0) {
        return Err(PyramidWriteError::InvalidChunkShape(chunk_shape_zyx));
    }
    checked_chunk_byte_len(chunk_shape_zyx)?;
    if voxel_size_zyx
        .iter()
        .any(|value| !value.is_finite() || *value <= 0.0)
    {
        return Err(PyramidWriteError::InvalidVoxelSize(voxel_size_zyx));
    }
    let base_shape_xyz = [
        u64::try_from(level_zero.dimensions_zyx[2])
            .map_err(|_| PyramidWriteError::VolumeShapeOverflow)?,
        u64::try_from(level_zero.dimensions_zyx[1])
            .map_err(|_| PyramidWriteError::VolumeShapeOverflow)?,
        u64::try_from(level_zero.dimensions_zyx[0])
            .map_err(|_| PyramidWriteError::VolumeShapeOverflow)?,
    ];
    let levels = propose_pyramid(
        base_shape_xyz,
        [voxel_size_zyx[2], voxel_size_zyx[1], voxel_size_zyx[0]],
        max_size,
    )
    .map_err(PyramidWriteError::Plan)?;
    let datasets: Vec<_> = levels
        .iter()
        .enumerate()
        .map(|(index, level)| {
            let factors_zyx = [level.factors[2], level.factors[1], level.factors[0]];
            let scale: [f64; 3] =
                std::array::from_fn(|axis| voxel_size_zyx[axis] * factors_zyx[axis] as f64);
            let translation: [f64; 3] = std::array::from_fn(|axis| {
                origin_zyx[axis] + (factors_zyx[axis] - 1) as f64 * voxel_size_zyx[axis] / 2.0
            });
            if scale
                .iter()
                .chain(translation.iter())
                .any(|value| !value.is_finite())
            {
                return Err(PyramidWriteError::NonFiniteLevelGeometry);
            }
            Ok(serde_json::json!({
                "path": index.to_string(),
                "coordinateTransformations": [{
                    "type": "scale",
                    "scale": scale,
                }, {
                    "type": "translation",
                    "translation": translation,
                }],
            }))
        })
        .collect::<Result<_, PyramidWriteError>>()?;
    let root = root.as_ref();
    prepare_empty_pyramid_root(root)?;
    write_json(
        &root.join("zarr.json"),
        &serde_json::json!({
            "zarr_format": 3,
            "node_type": "group",
            "attributes": {
                "ome": {
                    "version": "0.5",
                    "multiscales": [{
                        "axes": [
                            {"name": "z", "type": "space"},
                            {"name": "y", "type": "space"},
                            {"name": "x", "type": "space"},
                        ],
                        "datasets": datasets,
                    }],
                },
            },
        }),
    )?;
    for (index, level) in levels.iter().enumerate() {
        let volume = downsample_u16_from_level_zero(level_zero, level.factors)?;
        write_v3_raw_u16_array(&root.join(index.to_string()), &volume, chunk_shape_zyx)?;
    }
    Ok(levels)
}

fn prepare_empty_pyramid_root(root: &Path) -> Result<(), PyramidWriteError> {
    match fs::read_dir(root) {
        Ok(mut entries) => {
            if entries.next().is_some() {
                Err(PyramidWriteError::DestinationNotEmpty(root.to_path_buf()))
            } else {
                Ok(())
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(root).map_err(PyramidWriteError::Io)
        }
        Err(error) => Err(PyramidWriteError::Io(error)),
    }
}

fn downsample_u16_from_level_zero(
    level_zero: &RawV3U16Volume,
    factors_xyz: [u64; 3],
) -> Result<RawV3U16Volume, PyramidWriteError> {
    let factor_xyz = [
        usize::try_from(factors_xyz[0]).map_err(|_| PyramidWriteError::FactorTooLarge)?,
        usize::try_from(factors_xyz[1]).map_err(|_| PyramidWriteError::FactorTooLarge)?,
        usize::try_from(factors_xyz[2]).map_err(|_| PyramidWriteError::FactorTooLarge)?,
    ];
    let input = level_zero.dimensions_zyx;
    let output = [
        input[0].div_ceil(factor_xyz[2]),
        input[1].div_ceil(factor_xyz[1]),
        input[2].div_ceil(factor_xyz[0]),
    ];
    let voxel_count = output[0]
        .checked_mul(output[1])
        .and_then(|count| count.checked_mul(output[2]))
        .ok_or(PyramidWriteError::VolumeShapeOverflow)?;
    let mut voxels = vec![0_u16; voxel_count];
    for z in 0..output[0] {
        for y in 0..output[1] {
            for x in 0..output[2] {
                let mut sum = 0_u128;
                let mut count = 0_u128;
                for source_z in z * factor_xyz[2]..((z + 1) * factor_xyz[2]).min(input[0]) {
                    for source_y in y * factor_xyz[1]..((y + 1) * factor_xyz[1]).min(input[1]) {
                        for source_x in x * factor_xyz[0]..((x + 1) * factor_xyz[0]).min(input[2]) {
                            let source = source_x + input[2] * (source_y + input[1] * source_z);
                            sum += u128::from(level_zero.voxels[source]);
                            count += 1;
                        }
                    }
                }
                let destination = x + output[2] * (y + output[1] * z);
                voxels[destination] = u16::try_from((sum + count / 2) / count)
                    .expect("the rounded mean of u16 values remains u16");
            }
        }
    }
    Ok(RawV3U16Volume {
        dimensions_zyx: output,
        voxels,
    })
}

fn write_v3_raw_u16_array(
    root: &Path,
    volume: &RawV3U16Volume,
    chunk_shape_zyx: [usize; 3],
) -> Result<(), PyramidWriteError> {
    let chunk_byte_len = checked_chunk_byte_len(chunk_shape_zyx)?;
    fs::create_dir_all(root.join("c")).map_err(PyramidWriteError::Io)?;
    write_json(
        &root.join("zarr.json"),
        &serde_json::json!({
            "zarr_format": 3,
            "node_type": "array",
            "shape": volume.dimensions_zyx,
            "dimension_names": ["z", "y", "x"],
            "data_type": "uint16",
            "chunk_grid": {"name": "regular", "configuration": {"chunk_shape": chunk_shape_zyx}},
            "chunk_key_encoding": {"name": "default", "configuration": {"separator": "/"}},
            "fill_value": 0,
            "codecs": [{"name": "bytes", "configuration": {"endian": "little"}}],
            "attributes": {},
        }),
    )?;
    let chunk_counts: [usize; 3] =
        std::array::from_fn(|axis| volume.dimensions_zyx[axis].div_ceil(chunk_shape_zyx[axis]));
    for chunk_z in 0..chunk_counts[0] {
        for chunk_y in 0..chunk_counts[1] {
            for chunk_x in 0..chunk_counts[2] {
                let mut bytes = vec![0_u8; chunk_byte_len];
                for local_z in 0..chunk_shape_zyx[0] {
                    let z = chunk_z * chunk_shape_zyx[0] + local_z;
                    if z >= volume.dimensions_zyx[0] {
                        continue;
                    }
                    for local_y in 0..chunk_shape_zyx[1] {
                        let y = chunk_y * chunk_shape_zyx[1] + local_y;
                        if y >= volume.dimensions_zyx[1] {
                            continue;
                        }
                        for local_x in 0..chunk_shape_zyx[2] {
                            let x = chunk_x * chunk_shape_zyx[2] + local_x;
                            if x >= volume.dimensions_zyx[2] {
                                continue;
                            }
                            let source =
                                x + volume.dimensions_zyx[2] * (y + volume.dimensions_zyx[1] * z);
                            let destination = local_x
                                + chunk_shape_zyx[2] * (local_y + chunk_shape_zyx[1] * local_z);
                            bytes[destination * 2..destination * 2 + 2]
                                .copy_from_slice(&volume.voxels[source].to_le_bytes());
                        }
                    }
                }
                let chunk = root
                    .join("c")
                    .join(chunk_z.to_string())
                    .join(chunk_y.to_string());
                fs::create_dir_all(&chunk).map_err(PyramidWriteError::Io)?;
                fs::write(chunk.join(chunk_x.to_string()), bytes).map_err(PyramidWriteError::Io)?;
            }
        }
    }
    Ok(())
}

fn checked_chunk_byte_len(chunk_shape_zyx: [usize; 3]) -> Result<usize, PyramidWriteError> {
    chunk_shape_zyx[0]
        .checked_mul(chunk_shape_zyx[1])
        .and_then(|count| count.checked_mul(chunk_shape_zyx[2]))
        .and_then(|count| count.checked_mul(std::mem::size_of::<u16>()))
        .ok_or(PyramidWriteError::ChunkShapeOverflow(chunk_shape_zyx))
}

fn write_json(path: &Path, value: &serde_json::Value) -> Result<(), PyramidWriteError> {
    let bytes = serde_json::to_vec_pretty(value).map_err(PyramidWriteError::Json)?;
    fs::write(path, bytes).map_err(PyramidWriteError::Io)
}

fn level_shape(base_shape: [u64; 3], factors: [u64; 3]) -> [u64; 3] {
    std::array::from_fn(|axis| base_shape[axis].div_ceil(factors[axis]))
}

#[derive(Clone, Debug, PartialEq)]
pub enum PyramidError {
    CannotReduceFurther,
    FactorOverflow,
    InvalidMaxSize,
    InvalidVoxelSize([f64; 3]),
    ZeroDimension,
}

#[derive(Debug)]
pub enum PyramidWriteError {
    ChunkShapeOverflow([usize; 3]),
    DestinationNotEmpty(PathBuf),
    FactorTooLarge,
    InvalidChunkShape([usize; 3]),
    InvalidVolume,
    InvalidOrigin([f64; 3]),
    NonFiniteLevelGeometry,
    InvalidVoxelSize([f64; 3]),
    Io(std::io::Error),
    Json(serde_json::Error),
    Plan(PyramidError),
    VolumeShapeOverflow,
}

impl fmt::Display for PyramidWriteError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ChunkShapeOverflow(shape) => write!(
                formatter,
                "pyramid chunk dimensions overflow an addressable byte length: {shape:?}"
            ),
            Self::DestinationNotEmpty(path) => write!(
                formatter,
                "pyramid destination is not empty: {}",
                path.display()
            ),
            Self::FactorTooLarge => {
                write!(formatter, "pyramid factor does not fit this platform")
            }
            Self::InvalidChunkShape(shape) => write!(
                formatter,
                "pyramid chunk dimensions must be non-zero, got {shape:?}"
            ),
            Self::InvalidVolume => write!(
                formatter,
                "pyramid level-zero dimensions do not match its voxel data"
            ),
            Self::InvalidOrigin(origin) => {
                write!(formatter, "invalid pyramid origin {origin:?}")
            }
            Self::NonFiniteLevelGeometry => {
                write!(formatter, "pyramid level geometry is not finite")
            }
            Self::InvalidVoxelSize(size) => {
                write!(formatter, "invalid pyramid voxel size {size:?}")
            }
            Self::Io(error) => write!(formatter, "pyramid IO error: {error}"),
            Self::Json(error) => write!(formatter, "pyramid metadata JSON error: {error}"),
            Self::Plan(error) => write!(formatter, "pyramid planning error: {error}"),
            Self::VolumeShapeOverflow => {
                write!(formatter, "pyramid volume shape overflows this platform")
            }
        }
    }
}

impl std::error::Error for PyramidWriteError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Json(error) => Some(error),
            Self::Plan(error) => Some(error),
            Self::ChunkShapeOverflow(_)
            | Self::DestinationNotEmpty(_)
            | Self::FactorTooLarge
            | Self::InvalidChunkShape(_)
            | Self::InvalidVolume
            | Self::InvalidOrigin(_)
            | Self::NonFiniteLevelGeometry
            | Self::InvalidVoxelSize(_)
            | Self::VolumeShapeOverflow => None,
        }
    }
}

impl fmt::Display for PyramidError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CannotReduceFurther => write!(formatter, "pyramid cannot reduce further"),
            Self::FactorOverflow => write!(formatter, "pyramid factor overflow"),
            Self::InvalidMaxSize => write!(formatter, "pyramid max size must be positive"),
            Self::InvalidVoxelSize(size) => write!(formatter, "invalid voxel size {size:?}"),
            Self::ZeroDimension => write!(formatter, "pyramid dimensions must be positive"),
        }
    }
}

impl std::error::Error for PyramidError {}
