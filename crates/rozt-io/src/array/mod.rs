use crate::{ArrayInfo, DatasetMetadata, MAX_ROOT_METADATA_BYTES};
use std::{
    fmt,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

pub use raw_v3::{read_v3_raw_u16_volume, RawV3U16Volume, RawV3U16VolumeError};
use schema::{ZarrV3Array, ZarrV3Root};

/// Reads OME-NGFF group attributes from a local Zarr v3 root (`zarr.json`) or legacy Zarr v2
/// root (`.zattrs`). Array chunk loading belongs to a store implementation; this function is
/// intentionally limited to the small metadata boundary.
pub fn read_dataset_metadata(root: impl AsRef<Path>) -> Result<DatasetMetadata, MetadataError> {
    let root = root.as_ref();
    let v3 = root.join("zarr.json");
    match read_bounded(&v3) {
        Ok(bytes) => parse_v3_root_metadata(&bytes).map_err(MetadataError::Json),
        Err(MetadataError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
            let v2 = root.join(".zattrs");
            let bytes = read_bounded(&v2)?;
            serde_json::from_slice(&bytes).map_err(MetadataError::Json)
        }
        Err(error) => Err(error),
    }
}

/// Read an array's compact shape/chunk/dtype metadata from either Zarr v3 (`zarr.json`) or
/// Zarr v2 (`.zarray`). `relative_path` is the NGFF dataset path, not an unrestricted path.
pub fn read_array_info(
    root: impl AsRef<Path>,
    relative_path: impl AsRef<Path>,
) -> Result<ArrayInfo, MetadataError> {
    let root = root.as_ref();
    let relative_path = relative_path.as_ref();
    if relative_path.is_absolute()
        || relative_path
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return Err(MetadataError::InvalidArrayPath(relative_path.to_path_buf()));
    }
    let directory = root.join(relative_path);
    let v3 = directory.join("zarr.json");
    match read_bounded(&v3) {
        Ok(bytes) => parse_v3_array_info(&bytes).map_err(MetadataError::Json),
        Err(MetadataError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
            let bytes = read_bounded(&directory.join(".zarray"))?;
            serde_json::from_slice(&bytes).map_err(MetadataError::Json)
        }
        Err(error) => Err(error),
    }
}

/// Read one logical region of a local Zarr array, decoded.
///
/// This goes through `zarrs`, which interprets whatever the array declares — Zarr v2 or v3, the
/// `bytes` codec at either endianness, blosc, zstd, gzip, crc32c, transpose, sharding — and
/// returns the region's elements in C order, in the array's native little-endian byte layout,
/// exactly `shape` elements per axis (an edge region is its logical extent, never a padded
/// chunk). The raw asset reader below stays as it is: it serves stored bytes verbatim to a
/// browser that decodes nothing, and is not a way to read data.
pub fn read_array_region(
    root: impl AsRef<Path>,
    array_path: &str,
    start: &[u64],
    shape: &[u64],
) -> Result<Vec<u8>, String> {
    LocalArrayReader::open(root, array_path)?.read_region(start, shape)
}

/// An opened local Zarr array for repeated region reads.
///
/// Opening an array parses its metadata and constructs its codec pipeline. Interactive tile
/// batches commonly request 4–20 chunks from the same array, so keeping this object in the
/// cache fetcher avoids repeating that setup once per chunk.
///
/// For a sharded array the reader also keeps the decoded indexes of the shards it has read, so
/// a region read (normally one inner chunk) costs one ranged read of that inner chunk instead of
/// an index read plus the chunk read.
pub struct LocalArrayReader {
    array: zarrs::array::Array<zarrs::filesystem::FilesystemStore>,
    node: String,
    shard_indexes: Option<ShardIndexCaches>,
}

/// Independently locked shard-index caches: zarrs reads a missing index while holding its cache
/// lock, so one cache would serialise concurrent cold reads of different shards.
struct ShardIndexCaches {
    stripes: Vec<zarrs::array::ArrayShardedReadableExtCache>,
    shard_shape: Vec<u64>,
}

const SHARD_INDEX_CACHE_STRIPES: usize = 16;
/// Cached shard indexes per stripe before it is cleared. An entry is the decoded index (16 bytes
/// per inner chunk) plus a small decoder, so one reader holds at most a few MiB of indexes.
const SHARD_INDEX_CACHE_STRIPE_CAPACITY: usize = 256;

impl ShardIndexCaches {
    fn stripe(&self, start: &[u64]) -> &zarrs::array::ArrayShardedReadableExtCache {
        let hash = start
            .iter()
            .zip(&self.shard_shape)
            .fold(0xcbf2_9ce4_8422_2325u64, |hash, (start, shard)| {
                (hash ^ (start / shard.max(&1))).wrapping_mul(0x0100_0000_01b3)
            });
        let stripe = &self.stripes[(hash % self.stripes.len() as u64) as usize];
        if stripe.len() >= SHARD_INDEX_CACHE_STRIPE_CAPACITY {
            stripe.clear();
        }
        stripe
    }
}

impl LocalArrayReader {
    pub fn open(root: impl AsRef<Path>, array_path: &str) -> Result<Self, String> {
        use zarrs::array::ArrayShardedExt;
        let store = std::sync::Arc::new(
            zarrs::filesystem::FilesystemStore::new(root.as_ref())
                .map_err(|error| format!("opening the Zarr store: {error}"))?,
        );
        let node = format!("/{}", array_path.trim_matches('/'));
        let array = zarrs::array::Array::open(store, &node)
            .map_err(|error| format!("opening array {node}: {error}"))?;
        let shard_indexes = if array.is_sharded() {
            let shard_shape = array
                .chunk_shape(&vec![0; array.dimensionality()])
                .map_err(|error| format!("array {node} shard shape: {error}"))?
                .iter()
                .map(|extent| extent.get())
                .collect();
            Some(ShardIndexCaches {
                stripes: (0..SHARD_INDEX_CACHE_STRIPES)
                    .map(|_| zarrs::array::ArrayShardedReadableExtCache::new(&array))
                    .collect(),
                shard_shape,
            })
        } else {
            None
        };
        Ok(Self {
            array,
            node,
            shard_indexes,
        })
    }

    pub fn read_region(&self, start: &[u64], shape: &[u64]) -> Result<Vec<u8>, String> {
        use zarrs::array::ArrayShardedReadableExt;
        let node = &self.node;
        let subset =
            zarrs::array_subset::ArraySubset::new_with_start_shape(start.to_vec(), shape.to_vec())
                .map_err(|error| format!("array region {start:?}+{shape:?}: {error}"))?;
        let bytes = match &self.shard_indexes {
            Some(caches) => self.array.retrieve_array_subset_sharded_opt(
                caches.stripe(start),
                &subset,
                &zarrs::array::codec::CodecOptions::default(),
            ),
            None => self.array.retrieve_array_subset(&subset),
        }
        .map_err(|error| format!("reading array {node} region {start:?}+{shape:?}: {error}"))?
        .into_fixed()
        .map_err(|error| format!("array {node} is not a fixed-size element array: {error}"))?;
        Ok(bytes.into_owned())
    }
}

/// Read one raw Zarr asset below a local root under a caller-selected byte cap. The asset must
/// consist entirely of normal path components; absolute paths, traversal, query-like characters,
/// and percent escapes are rejected before filesystem access.
pub fn read_local_asset(
    root: impl AsRef<Path>,
    asset: &str,
    max_bytes: u64,
) -> Result<Vec<u8>, LocalAssetError> {
    if max_bytes == 0 {
        return Err(LocalAssetError::InvalidByteLimit);
    }
    if !is_normal_asset_path(asset) {
        return Err(LocalAssetError::InvalidAssetPath(asset.to_owned()));
    }
    let root = root.as_ref().canonicalize().map_err(LocalAssetError::Io)?;
    let path = root
        .join(asset)
        .canonicalize()
        .map_err(LocalAssetError::Io)?;
    if !path.starts_with(&root) {
        return Err(LocalAssetError::EscapesRoot(path));
    }
    let mut file = File::open(&path).map_err(LocalAssetError::Io)?;
    let mut bytes = Vec::new();
    file.by_ref()
        .take(max_bytes + 1)
        .read_to_end(&mut bytes)
        .map_err(LocalAssetError::Io)?;
    if bytes.len() as u64 > max_bytes {
        return Err(LocalAssetError::TooLarge {
            path,
            limit: max_bytes,
        });
    }
    Ok(bytes)
}

pub(crate) fn is_normal_asset_path(asset: &str) -> bool {
    !asset.is_empty()
        && !asset.contains(['%', '?', '#', '\\'])
        && !Path::new(asset).is_absolute()
        && Path::new(asset)
            .components()
            .all(|component| matches!(component, std::path::Component::Normal(_)))
}

#[derive(Debug)]
pub enum LocalAssetError {
    EscapesRoot(PathBuf),
    InvalidAssetPath(String),
    InvalidByteLimit,
    Io(std::io::Error),
    TooLarge { path: PathBuf, limit: u64 },
}

impl fmt::Display for LocalAssetError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EscapesRoot(path) => write!(
                formatter,
                "local Zarr asset resolves outside its authorized root: {}",
                path.display()
            ),
            Self::InvalidAssetPath(asset) => write!(
                formatter,
                "local Zarr asset path must be a non-empty normal relative path: {asset:?}"
            ),
            Self::InvalidByteLimit => {
                write!(formatter, "local Zarr asset byte limit must be non-zero")
            }
            Self::Io(error) => write!(formatter, "local Zarr asset IO error: {error}"),
            Self::TooLarge { path, limit } => write!(
                formatter,
                "local Zarr asset {} exceeds the {limit}-byte limit",
                path.display()
            ),
        }
    }
}

impl std::error::Error for LocalAssetError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::EscapesRoot(_)
            | Self::InvalidAssetPath(_)
            | Self::InvalidByteLimit
            | Self::TooLarge { .. } => None,
        }
    }
}

/// Parsing is independent of the transport. Local files and a capability-scoped remote store
/// therefore agree on the exact supported Zarr v3 metadata subset.
pub(crate) fn parse_v3_root_metadata(bytes: &[u8]) -> Result<DatasetMetadata, serde_json::Error> {
    let document: ZarrV3Root = serde_json::from_slice(bytes)?;
    Ok(normalize_dataset_metadata(
        document.attributes.into_dataset_metadata(),
    ))
}

pub(crate) fn normalize_dataset_metadata(mut metadata: DatasetMetadata) -> DatasetMetadata {
    // 0.6 replaces `axes` with named coordinate systems. The first system is
    // the specified default/common system; keep the established `axes` view
    // populated so older renderers cannot silently mistake a 0.6 image for a
    // zero-dimensional array.
    for multiscale in &mut metadata.multiscales {
        if multiscale.axes.is_empty() {
            if let Some(system) = multiscale.coordinate_systems.first() {
                multiscale.axes = system.axes.clone();
            }
        }
    }
    metadata
}

pub(crate) fn parse_v3_array_info(bytes: &[u8]) -> Result<ArrayInfo, serde_json::Error> {
    let document: ZarrV3Array = serde_json::from_slice(bytes)?;
    let grid_chunks = document.chunk_grid.configuration.chunk_shape;
    let inner_chunks = sharding_inner_chunk_shape(&document.codecs, &grid_chunks);
    let (chunks, shard_shape) = match inner_chunks {
        Some(inner) => (inner, Some(grid_chunks)),
        None => (grid_chunks, None),
    };
    Ok(ArrayInfo {
        shape: document.shape,
        chunks,
        dtype: document.data_type,
        order: None,
        compressor: None,
        dimension_separator: None,
        shard_shape,
    })
}

/// The inner chunk shape of an array whose array-to-bytes codec is `sharding_indexed`, when it
/// addresses the array's own coordinates (no array-to-array codec precedes it) and evenly
/// divides the shard shape, as the specification requires. Nested sharding is described by its
/// outermost inner chunks, which zarrs reads like any other inner chunk.
fn sharding_inner_chunk_shape(
    codecs: &[schema::ZarrV3CodecDeclaration],
    shard_shape: &[u64],
) -> Option<Vec<u64>> {
    let first = codecs.first()?;
    if first.name != "sharding_indexed" {
        return None;
    }
    let inner = first
        .configuration
        .as_ref()?
        .get("chunk_shape")?
        .as_array()?
        .iter()
        .map(serde_json::Value::as_u64)
        .collect::<Option<Vec<u64>>>()?;
    (inner.len() == shard_shape.len()
        && inner
            .iter()
            .zip(shard_shape)
            .all(|(inner, shard)| *inner > 0 && shard % inner == 0))
    .then_some(inner)
}

fn read_bounded(path: &Path) -> Result<Vec<u8>, MetadataError> {
    let mut file = File::open(path).map_err(MetadataError::Io)?;
    let mut bytes = Vec::new();
    file.by_ref()
        .take(MAX_ROOT_METADATA_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(MetadataError::Io)?;
    if bytes.len() as u64 > MAX_ROOT_METADATA_BYTES {
        return Err(MetadataError::TooLarge {
            path: path.to_path_buf(),
            limit: MAX_ROOT_METADATA_BYTES,
        });
    }
    Ok(bytes)
}

#[derive(Debug)]
pub enum MetadataError {
    Io(std::io::Error),
    Json(serde_json::Error),
    TooLarge { path: PathBuf, limit: u64 },
    InvalidArrayPath(PathBuf),
}

impl fmt::Display for MetadataError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "metadata IO error: {error}"),
            Self::Json(error) => write!(formatter, "invalid OME-Zarr metadata: {error}"),
            Self::TooLarge { path, limit } => write!(
                formatter,
                "metadata file {} exceeds the {limit}-byte limit",
                path.display()
            ),
            Self::InvalidArrayPath(path) => write!(
                formatter,
                "array path must be relative and stay below its Zarr root: {}",
                path.display()
            ),
        }
    }
}

impl std::error::Error for MetadataError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Json(error) => Some(error),
            Self::TooLarge { .. } | Self::InvalidArrayPath(_) => None,
        }
    }
}
mod raw_v3;
mod schema;
