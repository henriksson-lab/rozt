use blockflow::Dtype;
use newvolim_render::{ImageLayerRenderRequest, PortableScalarType};
use newvolim_scene::LayerId;
use serde::Serialize;

use crate::session::{
    model::SessionError,
    open::{LocalChunkKeyEncoding, LocalOmeZarrSource, VIRTUAL_SPATIAL_AXIS},
};

/// Scalar representation used by the native-width browser source-chunk route.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum NativeChunkScalar {
    U8 = 1,
    U16 = 2,
    U32 = 3,
    F32 = 4,
}

impl NativeChunkScalar {
    pub fn bytes(self) -> usize {
        match self {
            Self::U8 => 1,
            Self::U16 => 2,
            Self::U32 | Self::F32 => 4,
        }
    }
}

/// Exact pre-IO charge for a set of source chunks. `decoded_bytes` covers the regions admitted to
/// the shared decoded cache; `response_bytes` is the widest supported browser representation
/// (one u32 per spatial scalar). Routes may send a narrower plane/native representation, but
/// admission deliberately uses the conservative bound.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ChunkTransportBudget {
    pub decoded_bytes: usize,
    pub response_bytes: usize,
}

/// An image-layer request coupled to the one local array it is allowed to read.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalLayerRenderRequest {
    pub layer: ImageLayerRenderRequest,
    pub source: LocalOmeZarrSource,
}

/// Linear chunk index for an XYZ chunk coordinate, X fastest, matching `PortableChunkGrid`.
pub(in crate::session) fn linear_chunk_index(
    chunk_xyz: [u64; 3],
    x_count: u32,
    y_count: u32,
) -> Option<u32> {
    let [x, y, z] = chunk_xyz.map(|value| u32::try_from(value).ok());
    let (x, y, z) = (x?, y?, z?);
    x.checked_add(x_count.checked_mul(y.checked_add(y_count.checked_mul(z)?)?)?)
}

/// Build one chunk address for a bound layer request.
///
/// Shared by both chunk planners so a demand-driven set and a rectangular region cannot construct
/// addresses differently: asset path encoding, dataset axis order, channel and timepoint
/// placement, and the edge-aware logical extent all live here once.
pub(in crate::session) fn chunk_address(
    request: &LocalLayerRenderRequest,
    channel: &newvolim_render::SelectedChannel,
    chunk_xyz: [u64; 3],
) -> Result<LocalChunkAddress, SessionError> {
    if request.source.channel_axis.is_none() && channel.source_index != 0 {
        return Err(SessionError::LayerSource(format!(
            "layer {} selects C={} but source has no C axis",
            request.layer.layer_id.0, channel.source_index
        )));
    }
    source_chunk_address(&request.source, channel.source_index, chunk_xyz)
}

/// The storage address of one XYZ chunk of one source channel at the source's own timepoint.
/// Layer planning and the session-free content reader both use it, so they name identical
/// storage blocks.
pub(in crate::session) fn source_chunk_address(
    source: &LocalOmeZarrSource,
    source_index: u32,
    chunk_xyz: [u64; 3],
) -> Result<LocalChunkAddress, SessionError> {
    let mut coordinates = vec![0_u64; source.axes.len()];
    for axis in 0..3 {
        if let Some(source_axis) = source.spatial_axis(axis) {
            coordinates[source_axis] = chunk_xyz[axis];
        } else if chunk_xyz[axis] != 0 {
            return Err(SessionError::LayerSource(
                "virtual singleton Z accepts only chunk coordinate zero".into(),
            ));
        }
    }
    if let Some(axis) = source.channel_axis {
        coordinates[axis as usize] = u64::from(source_index);
    } else if source_index != 0 {
        return Err(SessionError::LayerSource(format!(
            "source selects C={source_index} but has no C axis"
        )));
    }
    if let Some(axis) = source.time_axis {
        coordinates[axis as usize] = u64::from(source.timepoint);
    }
    let coordinate_key = match source.chunk_key_encoding {
        LocalChunkKeyEncoding::V2Dot => coordinates
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join("."),
        LocalChunkKeyEncoding::V2Slash | LocalChunkKeyEncoding::V3Slash => coordinates
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join("/"),
    };
    let asset_path = match source.chunk_key_encoding {
        LocalChunkKeyEncoding::V2Dot | LocalChunkKeyEncoding::V2Slash => {
            format!("{}/{}", source.array_path, coordinate_key)
        }
        LocalChunkKeyEncoding::V3Slash => format!("{}/c/{}", source.array_path, coordinate_key),
    };
    let logical_extent = coordinates
        .iter()
        .zip(source.shape.iter().zip(source.chunk_shape.iter()))
        .map(|(coordinate, (shape, chunk))| {
            shape
                .saturating_sub(coordinate.saturating_mul(*chunk))
                .min(*chunk)
        })
        .collect();
    Ok(LocalChunkAddress {
        asset_path,
        coordinates,
        channel: source_index,
        timepoint: source.timepoint,
        spatial_chunk_xyz: chunk_xyz,
        logical_extent,
    })
}

/// One concrete asset read, preserving the array's declared coordinate order.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalChunkAddress {
    pub asset_path: String,
    pub coordinates: Vec<u64>,
    pub channel: u32,
    pub timepoint: u32,
    pub spatial_chunk_xyz: [u64; 3],
    pub logical_extent: Vec<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadedLocalChunk {
    pub address: LocalChunkAddress,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalLayerChunkPlan {
    pub request: LocalLayerRenderRequest,
    pub chunks: Vec<LocalChunkAddress>,
}

/// An inclusive-start, exclusive-end box in spatial *chunk*, not voxel, coordinates.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SpatialChunkRegion {
    pub origin_xyz: [u64; 3],
    pub extent_xyz: [u32; 3],
}

impl SpatialChunkRegion {
    pub const fn new(origin_xyz: [u64; 3], extent_xyz: [u32; 3]) -> Self {
        Self {
            origin_xyz,
            extent_xyz,
        }
    }
}

pub(in crate::session) fn portable_words(
    bytes: &[u8],
    dtype: &str,
) -> Result<Vec<u32>, SessionError> {
    let width = portable_dtype_width(dtype)?;
    if !bytes.len().is_multiple_of(width) {
        return Err(SessionError::LayerSource(format!(
            "{dtype} chunk has {} bytes, not a multiple of {width}",
            bytes.len()
        )));
    }
    let words = match dtype {
        "uint8" | "|u1" | "bool" | "|b1" => bytes.iter().map(|&value| u32::from(value)).collect(),
        "int8" | "|i1" => bytes
            .iter()
            .map(|&value| f32::from(value as i8).to_bits())
            .collect(),
        "uint16" | "<u2" => bytes
            .chunks_exact(2)
            .map(|v| u32::from(u16::from_le_bytes([v[0], v[1]])))
            .collect(),
        ">u2" => bytes
            .chunks_exact(2)
            .map(|v| u32::from(u16::from_le_bytes([v[0], v[1]])))
            .collect(),
        "int16" | "<i2" | ">i2" => bytes
            .chunks_exact(2)
            .map(|v| {
                let value = i16::from_le_bytes([v[0], v[1]]);
                f32::from(value).to_bits()
            })
            .collect(),
        "uint32" | "<u4" | ">u4" => bytes
            .chunks_exact(4)
            .map(|v| u32::from_le_bytes([v[0], v[1], v[2], v[3]]))
            .collect(),
        "int32" | "<i4" | ">i4" => bytes
            .chunks_exact(4)
            .map(|v| {
                let value = i32::from_le_bytes([v[0], v[1], v[2], v[3]]);
                (value as f32).to_bits()
            })
            .collect(),
        "float32" | "<f4" | ">f4" => bytes
            .chunks_exact(4)
            .map(|v| {
                let bits = u32::from_le_bytes([v[0], v[1], v[2], v[3]]);
                f32::from_bits(bits).to_bits()
            })
            .collect(),
        "uint64" | "<u8" | ">u8" => bytes
            .chunks_exact(8)
            .map(|v| {
                let bytes: [u8; 8] = v.try_into().expect("eight-byte chunk");
                let value = u64::from_le_bytes(bytes);
                (value as f32).to_bits()
            })
            .collect(),
        "int64" | "<i8" | ">i8" => bytes
            .chunks_exact(8)
            .map(|v| {
                let bytes: [u8; 8] = v.try_into().expect("eight-byte chunk");
                let value = i64::from_le_bytes(bytes);
                (value as f32).to_bits()
            })
            .collect(),
        "float64" | "<f8" | ">f8" => bytes
            .chunks_exact(8)
            .map(|v| {
                let bytes: [u8; 8] = v.try_into().expect("eight-byte chunk");
                let bits = u64::from_le_bytes(bytes);
                (f64::from_bits(bits) as f32).to_bits()
            })
            .collect(),
        _ => unreachable!("validated portable dtype"),
    };
    Ok(words)
}

pub(in crate::session) fn native_chunk_scalar(
    dtype: &str,
) -> Result<NativeChunkScalar, SessionError> {
    match dtype {
        "uint8" | "|u1" | "bool" | "|b1" => Ok(NativeChunkScalar::U8),
        "uint16" | "<u2" | ">u2" => Ok(NativeChunkScalar::U16),
        "uint32" | "<u4" | ">u4" => Ok(NativeChunkScalar::U32),
        "float32" | "<f4" | ">f4" => Ok(NativeChunkScalar::F32),
        // Signed integers and wider scalars already enter Palace as float32. Preserve that exact
        // conversion for the typed 2D route rather than inventing more browser texture kinds.
        other => {
            portable_dtype_width(other)?;
            Ok(NativeChunkScalar::F32)
        }
    }
}

pub(in crate::session) fn native_chunk_words(
    bytes: &[u8],
    scalar: NativeChunkScalar,
) -> Result<Vec<u32>, SessionError> {
    if !bytes.len().is_multiple_of(scalar.bytes()) {
        return Err(SessionError::LayerSource(format!(
            "native {:?} chunk has {} incomplete bytes",
            scalar,
            bytes.len()
        )));
    }
    Ok(match scalar {
        NativeChunkScalar::U8 => bytes.iter().map(|&value| u32::from(value)).collect(),
        NativeChunkScalar::U16 => bytes
            .chunks_exact(2)
            .map(|value| u32::from(u16::from_le_bytes([value[0], value[1]])))
            .collect(),
        NativeChunkScalar::U32 | NativeChunkScalar::F32 => bytes
            .chunks_exact(4)
            .map(|value| u32::from_le_bytes(value.try_into().expect("four-byte scalar")))
            .collect(),
    })
}

pub(crate) fn portable_dtype_width(dtype: &str) -> Result<usize, SessionError> {
    match dtype {
        "uint8" | "|u1" | "int8" | "|i1" | "bool" | "|b1" => Ok(1),
        "uint16" | "<u2" | ">u2" | "int16" | "<i2" | ">i2" => Ok(2),
        "uint32" | "<u4" | ">u4" | "int32" | "<i4" | ">i4" | "float32" | "<f4" | ">f4" => Ok(4),
        "uint64" | "<u8" | ">u8" | "int64" | "<i8" | ">i8" | "float64" | "<f8" | ">f8" => Ok(8),
        dtype => Err(SessionError::LayerSource(format!(
            "portable chunk loader does not support scalar dtype {dtype}"
        ))),
    }
}

pub(in crate::session) fn blockflow_dtype(dtype: &str) -> Result<Dtype, SessionError> {
    match dtype {
        "bool" | "|b1" => Ok(Dtype::Bool),
        "uint8" | "|u1" => Ok(Dtype::U8),
        "int8" | "|i1" => Ok(Dtype::I8),
        "uint16" | "<u2" | ">u2" => Ok(Dtype::U16),
        "int16" | "<i2" | ">i2" => Ok(Dtype::I16),
        "uint32" | "<u4" | ">u4" => Ok(Dtype::U32),
        "int32" | "<i4" | ">i4" => Ok(Dtype::I32),
        "uint64" | "<u8" | ">u8" => Ok(Dtype::U64),
        "int64" | "<i8" | ">i8" => Ok(Dtype::I64),
        "float32" | "<f4" | ">f4" => Ok(Dtype::F32),
        "float64" | "<f8" | ">f8" => Ok(Dtype::F64),
        dtype => Err(SessionError::LayerSource(format!(
            "Blockflow source cache does not support scalar dtype {dtype}"
        ))),
    }
}

pub(crate) fn portable_scalar_type(dtype: &str) -> Result<PortableScalarType, SessionError> {
    match dtype {
        "uint8" | "|u1" | "bool" | "|b1" => Ok(PortableScalarType::Uint8),
        "uint16" | "<u2" | ">u2" => Ok(PortableScalarType::Uint16),
        "uint32" | "<u4" | ">u4" => Ok(PortableScalarType::Uint32),
        "int8" | "|i1" | "int16" | "<i2" | ">i2" | "int32" | "<i4" | ">i4" | "int64" | "<i8"
        | ">i8" | "uint64" | "<u8" | ">u8" | "float32" | "<f4" | ">f4" | "float64" | "<f8"
        | ">f8" => Ok(PortableScalarType::Float32),
        dtype => Err(SessionError::LayerSource(format!(
            "portable volume admission does not support scalar dtype {dtype}"
        ))),
    }
}

pub(in crate::session) fn portable_dimensions_xyz(
    address: &LocalChunkAddress,
    source: &LocalOmeZarrSource,
    layer_id: LayerId,
) -> Result<[u32; 3], SessionError> {
    let dimension = |xyz: usize| {
        u32::try_from(source.logical_extent_xyz(&address.logical_extent, xyz)).map_err(|_| {
            SessionError::LayerSource(format!(
                "layer {} chunk extent does not fit portable u32 dimensions",
                layer_id.0
            ))
        })
    };
    Ok([dimension(0)?, dimension(1)?, dimension(2)?])
}

/// Decode one array-order Zarr chunk into the portable recorder's X-fastest XYZ word order.
/// C/T axes have logical extent one for every admitted chunk, but remain in the stride
/// calculation so arbitrary declared X/Y/Z ordering cannot silently transpose a volume.
pub(in crate::session) fn portable_words_xyz(
    bytes: &[u8],
    address: &LocalChunkAddress,
    source: &LocalOmeZarrSource,
) -> Result<Vec<u32>, SessionError> {
    let source_words = portable_words(bytes, &source.dtype)?;
    if address.logical_extent.len() != source.axes.len() {
        return Err(SessionError::LayerSource(
            "chunk logical extent does not match its declared source axes".into(),
        ));
    }
    let expected = address
        .logical_extent
        .iter()
        .try_fold(1_usize, |count, extent| count.checked_mul(*extent as usize))
        .ok_or_else(|| SessionError::LayerSource("chunk word count overflows usize".into()))?;
    if source_words.len() != expected {
        return Err(SessionError::LayerSource(format!(
            "chunk contains {} scalar words but declared logical extent requires {expected}",
            source_words.len()
        )));
    }
    let dimensions = portable_dimensions_xyz(address, source, LayerId(0))?;
    let mut strides = vec![1_usize; source.axes.len()];
    for axis in (0..source.axes.len()).rev().skip(1) {
        strides[axis] = strides[axis + 1]
            .checked_mul(address.logical_extent[axis + 1] as usize)
            .ok_or_else(|| SessionError::LayerSource("chunk stride overflows usize".into()))?;
    }
    let axes = source
        .spatial_axes_xyz
        .map(|axis| (axis != VIRTUAL_SPATIAL_AXIS).then_some(axis as usize));
    let mut result = Vec::with_capacity(expected);
    for z in 0..dimensions[2] as usize {
        for y in 0..dimensions[1] as usize {
            for x in 0..dimensions[0] as usize {
                let coordinate = [x, y, z];
                let index: usize = axes
                    .iter()
                    .enumerate()
                    .filter_map(|(xyz, axis)| axis.map(|axis| coordinate[xyz] * strides[axis]))
                    .sum();
                result.push(source_words[index]);
            }
        }
    }
    Ok(result)
}

/// Canonical X-fastest XYZ values at the narrowest browser texture width which preserves the
/// source contract. The source cache remains in native bytes; no `u32` expansion occurs here.
pub(in crate::session) fn portable_native_bytes_xyz(
    bytes: &[u8],
    address: &LocalChunkAddress,
    source: &LocalOmeZarrSource,
    scalar: NativeChunkScalar,
) -> Result<Vec<u8>, SessionError> {
    let direct = matches!(
        (scalar, source.dtype.as_str()),
        (NativeChunkScalar::U8, "uint8" | "|u1" | "bool" | "|b1")
            | (NativeChunkScalar::U16, "uint16" | "<u2" | ">u2")
            | (NativeChunkScalar::U32, "uint32" | "<u4" | ">u4")
            | (NativeChunkScalar::F32, "float32" | "<f4" | ">f4")
    );
    if !direct {
        return portable_words_xyz(bytes, address, source).map(|words| {
            words
                .into_iter()
                .flat_map(u32::to_le_bytes)
                .collect::<Vec<_>>()
        });
    }
    if address.logical_extent.len() != source.axes.len() {
        return Err(SessionError::LayerSource(
            "chunk logical extent does not match its declared source axes".into(),
        ));
    }
    let expected = address
        .logical_extent
        .iter()
        .try_fold(1_usize, |count, extent| count.checked_mul(*extent as usize))
        .ok_or_else(|| SessionError::LayerSource("chunk scalar count overflows usize".into()))?;
    let width = scalar.bytes();
    if bytes.len() != expected.saturating_mul(width) {
        return Err(SessionError::LayerSource(format!(
            "chunk contains {} bytes but declared logical extent requires {}",
            bytes.len(),
            expected * width
        )));
    }
    let dimensions = portable_dimensions_xyz(address, source, LayerId(0))?;
    let mut strides = vec![1_usize; source.axes.len()];
    for axis in (0..source.axes.len()).rev().skip(1) {
        strides[axis] = strides[axis + 1]
            .checked_mul(address.logical_extent[axis + 1] as usize)
            .ok_or_else(|| SessionError::LayerSource("chunk stride overflows usize".into()))?;
    }
    let axes = source
        .spatial_axes_xyz
        .map(|axis| (axis != VIRTUAL_SPATIAL_AXIS).then_some(axis as usize));
    // Per-XYZ-axis element strides into the array-order chunk (0 for a virtual axis).
    let xyz_strides: [usize; 3] =
        std::array::from_fn(|xyz| axes[xyz].map_or(0, |axis| strides[axis]));
    let [width_x, height_y, depth_z] = dimensions.map(|value| value as usize);
    let spatial_only = width_x
        .checked_mul(height_y)
        .and_then(|count| count.checked_mul(depth_z))
        == Some(expected);
    // The common OME-Zarr layout (..., z, y, x) with unit C/T extents is already X-fastest XYZ.
    if spatial_only && xyz_strides == [1, width_x, width_x * height_y] {
        return Ok(bytes.to_vec());
    }
    let mut result = Vec::with_capacity(expected * width);
    for z in 0..depth_z {
        for y in 0..height_y {
            let row = z * xyz_strides[2] + y * xyz_strides[1];
            if xyz_strides[0] == 1 {
                result.extend_from_slice(&bytes[row * width..(row + width_x) * width]);
            } else {
                for x in 0..width_x {
                    let index = row + x * xyz_strides[0];
                    result.extend_from_slice(&bytes[index * width..(index + 1) * width]);
                }
            }
        }
    }
    Ok(result)
}

/// Assemble canonical XYZ chunk words into one bounded X-fastest volume. Callers retain the
/// chunk plan as authority; this helper rejects a hole or overlap rather than guessing a fill.
pub(in crate::session) type PortableTileAssembly = (Vec<u32>, [u32; 3], [u64; 3]);

pub(in crate::session) fn assemble_portable_xyz_tiles(
    tiles: &[(LocalChunkAddress, Vec<u32>)],
    source: &LocalOmeZarrSource,
) -> Result<PortableTileAssembly, SessionError> {
    let first = tiles
        .first()
        .ok_or_else(|| SessionError::LayerSource("portable tile set is empty".into()))?;
    let chunk_shape: [u64; 3] = std::array::from_fn(|axis| source.spatial_chunk_shape(axis));
    let origin_chunk: [u64; 3] = std::array::from_fn(|axis| {
        tiles
            .iter()
            .map(|(address, _)| address.spatial_chunk_xyz[axis])
            .min()
            .unwrap()
    });
    let origin = std::array::from_fn(|axis| origin_chunk[axis] * chunk_shape[axis]);
    let end: [u64; 3] = std::array::from_fn(|axis| {
        tiles
            .iter()
            .map(|(address, _)| {
                address.spatial_chunk_xyz[axis] * chunk_shape[axis]
                    + source.logical_extent_xyz(&address.logical_extent, axis)
            })
            .max()
            .unwrap()
    });
    let dimensions: [u32; 3] =
        std::array::from_fn(|axis| u32::try_from(end[axis] - origin[axis]).unwrap_or(0));
    if dimensions.contains(&0) {
        return Err(SessionError::LayerSource(
            "portable tile extent is invalid".into(),
        ));
    }
    let count = dimensions
        .iter()
        .try_fold(1_usize, |n, &d| n.checked_mul(d as usize))
        .ok_or_else(|| SessionError::LayerSource("portable tile volume overflows usize".into()))?;
    if count > 4 * 1024 * 1024 {
        return Err(SessionError::LayerSource(
            "portable tile volume exceeds four-page word capacity".into(),
        ));
    }
    let mut words = vec![0; count];
    let mut covered = vec![false; count];
    for (address, tile) in tiles {
        let dims = portable_dimensions_xyz(address, source, LayerId(0))?;
        if tile.len()
            != dims
                .iter()
                .try_fold(1_usize, |n, &d| n.checked_mul(d as usize))
                .unwrap_or(usize::MAX)
        {
            return Err(SessionError::LayerSource(
                "portable tile word count disagrees with its dimensions".into(),
            ));
        }
        let offset: [usize; 3] = std::array::from_fn(|axis| {
            (address.spatial_chunk_xyz[axis] * chunk_shape[axis] - origin[axis]) as usize
        });
        for z in 0..dims[2] as usize {
            for y in 0..dims[1] as usize {
                for x in 0..dims[0] as usize {
                    let dst = (offset[2] + z) * dimensions[1] as usize * dimensions[0] as usize
                        + (offset[1] + y) * dimensions[0] as usize
                        + offset[0]
                        + x;
                    let src = z * dims[1] as usize * dims[0] as usize + y * dims[0] as usize + x;
                    if covered[dst] {
                        return Err(SessionError::LayerSource("portable tiles overlap".into()));
                    }
                    words[dst] = tile[src];
                    covered[dst] = true;
                }
            }
        }
    }
    if covered.iter().any(|covered| !covered) {
        return Err(SessionError::LayerSource(
            "portable tiles leave a spatial gap".into(),
        ));
    }
    let _ = first;
    Ok((words, dimensions, origin))
}
