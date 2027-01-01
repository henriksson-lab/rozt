use super::schema::ZarrV3RawArray;
use crate::{DatasetReadError, DatasetReadPort, MAX_ROOT_METADATA_BYTES};
use std::fmt;

/// A fully assembled, row-major Zarr v3 `uint16` volume. Dimensions and voxel order remain
/// NGFF/Zarr `[z, y, x]`; renderers must make any API-specific axis conversion explicit.
#[derive(Clone, Debug, PartialEq)]
pub struct RawV3U16Volume {
    pub dimensions_zyx: [usize; 3],
    pub voxels: Vec<u16>,
}

/// Assemble a regular, default-keyed Zarr v3 volume with the portable `bytes` little-endian
/// codec. This is intentionally a narrow raw-data boundary: compressed codecs are rejected here
/// so a caller cannot accidentally treat compressed bytes as pixels.
pub fn read_v3_raw_u16_volume(
    source: &dyn DatasetReadPort,
    array_path: &str,
    max_voxel_bytes: u64,
) -> Result<RawV3U16Volume, RawV3U16VolumeError> {
    if max_voxel_bytes == 0 {
        return Err(RawV3U16VolumeError::InvalidByteLimit);
    }
    let metadata_asset = format!("{array_path}/zarr.json");
    let metadata = source
        .read_bounded(&metadata_asset, MAX_ROOT_METADATA_BYTES)
        .map_err(RawV3U16VolumeError::Asset)?;
    let layout = parse_v3_raw_u16_layout(&metadata).map_err(RawV3U16VolumeError::Layout)?;
    let voxel_count = layout
        .shape
        .iter()
        .try_fold(1_usize, |count, size| count.checked_mul(*size))
        .ok_or(RawV3U16VolumeError::Layout(
            "volume shape overflows addressable memory".into(),
        ))?;
    let voxel_bytes =
        voxel_count
            .checked_mul(std::mem::size_of::<u16>())
            .ok_or(RawV3U16VolumeError::Layout(
                "volume byte length overflows addressable memory".into(),
            ))?;
    if voxel_bytes as u64 > max_voxel_bytes {
        return Err(RawV3U16VolumeError::OutputTooLarge {
            bytes: voxel_bytes as u64,
            limit: max_voxel_bytes,
        });
    }
    let chunk_bytes = layout
        .chunks
        .iter()
        .try_fold(1_usize, |count, size| count.checked_mul(*size))
        .and_then(|count| count.checked_mul(std::mem::size_of::<u16>()))
        .ok_or(RawV3U16VolumeError::Layout(
            "chunk byte length overflows addressable memory".into(),
        ))?;
    let chunk_counts: [usize; 3] =
        std::array::from_fn(|axis| layout.shape[axis].div_ceil(layout.chunks[axis]));
    let mut voxels = vec![0_u16; voxel_count];
    for chunk_z in 0..chunk_counts[0] {
        for chunk_y in 0..chunk_counts[1] {
            for chunk_x in 0..chunk_counts[2] {
                let asset = format!("{array_path}/c/{chunk_z}/{chunk_y}/{chunk_x}");
                let bytes = source
                    .read_bounded(&asset, chunk_bytes as u64)
                    .map_err(RawV3U16VolumeError::Asset)?;
                if bytes.len() != chunk_bytes {
                    return Err(RawV3U16VolumeError::InvalidChunkLength {
                        asset,
                        actual: bytes.len(),
                        expected: chunk_bytes,
                    });
                }
                let (words, remainder) = bytes.as_chunks::<2>();
                debug_assert!(remainder.is_empty());
                for local_z in 0..layout.chunks[0] {
                    let z = chunk_z * layout.chunks[0] + local_z;
                    if z >= layout.shape[0] {
                        continue;
                    }
                    for local_y in 0..layout.chunks[1] {
                        let y = chunk_y * layout.chunks[1] + local_y;
                        if y >= layout.shape[1] {
                            continue;
                        }
                        for local_x in 0..layout.chunks[2] {
                            let x = chunk_x * layout.chunks[2] + local_x;
                            if x >= layout.shape[2] {
                                continue;
                            }
                            let local =
                                local_x + layout.chunks[2] * (local_y + layout.chunks[1] * local_z);
                            let global = x + layout.shape[2] * (y + layout.shape[1] * z);
                            voxels[global] = u16::from_le_bytes(words[local]);
                        }
                    }
                }
            }
        }
    }
    Ok(RawV3U16Volume {
        dimensions_zyx: layout.shape,
        voxels,
    })
}

struct RawV3U16Layout {
    shape: [usize; 3],
    chunks: [usize; 3],
}

fn parse_v3_raw_u16_layout(bytes: &[u8]) -> Result<RawV3U16Layout, String> {
    let metadata: ZarrV3RawArray =
        serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
    if metadata.data_type != "uint16" {
        return Err(format!(
            "expected uint16 data_type, found {}",
            metadata.data_type
        ));
    }
    if metadata.chunk_grid.name != "regular" {
        return Err(format!(
            "expected regular chunk grid, found {}",
            metadata.chunk_grid.name
        ));
    }
    let shape = three_usize(&metadata.shape, "shape")?;
    let chunks = three_usize(
        &metadata.chunk_grid.configuration.chunk_shape,
        "chunk shape",
    )?;
    if chunks.contains(&0) {
        return Err("chunk dimensions must be non-zero".into());
    }
    let key_encoding = metadata
        .chunk_key_encoding
        .ok_or_else(|| "missing chunk_key_encoding".to_owned())?;
    if key_encoding.name != "default"
        || key_encoding.configuration.separator.as_deref() != Some("/")
    {
        return Err("only default slash-separated Zarr v3 chunk keys are supported".into());
    }
    if metadata.codecs.len() != 1
        || metadata.codecs[0].name != "bytes"
        || metadata.codecs[0].configuration.endian.as_deref() != Some("little")
    {
        return Err("only one little-endian Zarr v3 bytes codec is supported".into());
    }
    Ok(RawV3U16Layout { shape, chunks })
}

fn three_usize(values: &[u64], name: &str) -> Result<[usize; 3], String> {
    let values: Vec<_> = values
        .iter()
        .map(|value| usize::try_from(*value).map_err(|_| ()))
        .collect::<Result<_, _>>()
        .map_err(|_| format!("{name} contains a value too large for this platform"))?;
    let values: [usize; 3] = values
        .try_into()
        .map_err(|_| format!("{name} must have exactly three Z,Y,X dimensions"))?;
    if values.contains(&0) {
        return Err(format!("{name} dimensions must be non-zero"));
    }
    Ok(values)
}

#[derive(Debug)]
pub enum RawV3U16VolumeError {
    Asset(DatasetReadError),
    InvalidByteLimit,
    InvalidChunkLength {
        asset: String,
        actual: usize,
        expected: usize,
    },
    Layout(String),
    OutputTooLarge {
        bytes: u64,
        limit: u64,
    },
}

impl fmt::Display for RawV3U16VolumeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Asset(error) => write!(formatter, "raw Zarr volume asset failed: {error}"),
            Self::InvalidByteLimit => {
                write!(formatter, "raw Zarr volume byte limit must be non-zero")
            }
            Self::InvalidChunkLength {
                asset,
                actual,
                expected,
            } => write!(
                formatter,
                "raw Zarr chunk {asset} has {actual} bytes; expected {expected}"
            ),
            Self::Layout(error) => write!(formatter, "unsupported raw Zarr v3 layout: {error}"),
            Self::OutputTooLarge { bytes, limit } => write!(
                formatter,
                "raw Zarr volume requires {bytes} bytes, exceeding the {limit}-byte limit"
            ),
        }
    }
}

impl std::error::Error for RawV3U16VolumeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Asset(error) => Some(error),
            Self::InvalidByteLimit
            | Self::InvalidChunkLength { .. }
            | Self::Layout(_)
            | Self::OutputTooLarge { .. } => None,
        }
    }
}
