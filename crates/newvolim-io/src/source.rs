use crate::{
    array::{read_local_asset, LocalAssetError, ZarrV3RawArray},
    ArrayInfo, DatasetMetadata, MetadataError,
};
use std::{fmt, path::Path};
use url::Url;

/// Largest accepted root metadata document. Metadata is untrusted input when a store is remote;
/// this bound prevents a malformed `zarr.json` from becoming an unbounded allocation before the
/// source permission layer has even opened an array.
pub const MAX_ROOT_METADATA_BYTES: u64 = 16 * 1024 * 1024;

/// Default cap for one compressed remote Zarr asset. This is intentionally independent of the
/// metadata cap: a valid chunk can be larger than metadata, but neither may allocate without a
/// caller-visible budget.
pub const MAX_REMOTE_ASSET_BYTES: u64 = 64 * 1024 * 1024;

mod local;
pub use local::*;

mod plugin;
pub use plugin::*;

mod registry;
pub use registry::*;

#[cfg(feature = "source-http")]
mod https;
#[cfg(not(feature = "source-http"))]
mod https_disabled;
#[cfg(all(test, feature = "source-http"))]
pub(crate) use https::remote_root_url;
#[cfg(feature = "source-http")]
pub use https::*;
#[cfg(not(feature = "source-http"))]
pub use https_disabled::*;

#[cfg(feature = "source-s3")]
mod s3;
#[cfg(not(feature = "source-s3"))]
mod s3_disabled;
#[cfg(feature = "source-s3")]
pub use s3::*;
#[cfg(not(feature = "source-s3"))]
pub use s3_disabled::*;

/// An opened dataset source with its authorization decision attached. This deliberately keeps
/// provider credentials and renderer integration out of Palace: callers may use the same
/// metadata-facing source vocabulary for a local root or an allow-listed HTTPS Zarr root.
#[derive(Clone, Debug)]
pub enum DatasetSource {
    Local(LocalZarrStore),
    Https(RemoteZarrStore),
    S3(S3ZarrStore),
}

impl DatasetSource {
    pub const fn provider_kind(&self) -> DatasetSourceKind {
        match self {
            Self::Local(_) => DatasetSourceKind::Local,
            Self::Https(_) => DatasetSourceKind::Https,
            Self::S3(_) => DatasetSourceKind::S3,
        }
    }

    pub const fn provider_id(&self) -> DatasetSourceProviderId {
        match self {
            Self::Local(_) => LOCAL_SOURCE_PLUGIN.id,
            Self::Https(_) => HTTPS_SOURCE_PLUGIN.id,
            Self::S3(_) => S3_SOURCE_PLUGIN.id,
        }
    }

    pub fn read_dataset_metadata(&self) -> Result<DatasetMetadata, DatasetSourceError> {
        read_source_dataset_metadata(self).map_err(DatasetSourceError::Plugin)
    }

    /// Reads compact array metadata at a normal Zarr-relative path. The local and HTTPS variants
    /// each enforce their own root-containment rules before opening an asset.
    pub fn read_array_info(&self, relative_path: &str) -> Result<ArrayInfo, DatasetSourceError> {
        read_source_array_info(self, relative_path).map_err(DatasetSourceError::Plugin)
    }

    /// Fetch a bounded, normal Zarr-relative asset after the source's local or HTTPS
    /// authorization decision. This is the raw-asset boundary used by chunk decoders; it does
    /// not interpret codecs or permit a caller to escape the opened store root.
    pub fn fetch_asset(&self, asset: &str) -> Result<Vec<u8>, DatasetAssetError> {
        match self {
            Self::Local(store) => read_local_asset(store.root(), asset, MAX_REMOTE_ASSET_BYTES)
                .map_err(DatasetAssetError::Local),
            Self::Https(store) => store.fetch_asset(asset).map_err(DatasetAssetError::Remote),
            Self::S3(store) => store.fetch_asset(asset).map_err(DatasetAssetError::S3),
        }
    }
}

#[derive(Debug)]
pub enum DatasetAssetError {
    Local(LocalAssetError),
    Remote(RemoteStoreError),
    S3(S3StoreError),
}

impl fmt::Display for DatasetAssetError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Local(error) => write!(formatter, "local dataset asset failed: {error}"),
            Self::Remote(error) => write!(formatter, "HTTPS dataset asset failed: {error}"),
            Self::S3(error) => write!(formatter, "S3 dataset asset failed: {error}"),
        }
    }
}

impl std::error::Error for DatasetAssetError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Local(error) => Some(error),
            Self::Remote(error) => Some(error),
            Self::S3(error) => Some(error),
        }
    }
}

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
    source: &dyn DatasetReadSource,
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

/// The application-owned registry for source capabilities. It accepts no implicit filesystem or
/// network authority: each local root is canonicalized against `local`, and every HTTPS root is
/// checked against `remote` before a [`DatasetSource`] is returned.
#[derive(Clone, Debug)]
pub struct SourceRegistry {
    providers: DatasetSourceProviderRegistry,
    local: LocalSourcePolicy,
    remote: RemoteSourcePolicy,
    s3: S3SourcePolicy,
    remote_asset_byte_limit: u64,
}

/// Authorized-open input. Its variant fixes the provider kind before descriptor lookup; a
/// provider adapter cannot reinterpret an HTTPS/S3 request as a local path.
pub enum DatasetSourceOpenRequest<'a> {
    Local(&'a Path),
    Https(&'a str),
    S3 {
        bucket: &'a str,
        prefix: &'a str,
        profile: &'a str,
        region: Option<&'a str>,
    },
}

impl DatasetSourceOpenRequest<'_> {
    pub const fn kind(&self) -> DatasetSourceKind {
        match self {
            Self::Local(_) => DatasetSourceKind::Local,
            Self::Https(_) => DatasetSourceKind::Https,
            Self::S3 { .. } => DatasetSourceKind::S3,
        }
    }
}

impl SourceRegistry {
    pub fn new(
        local: LocalSourcePolicy,
        remote: RemoteSourcePolicy,
        remote_asset_byte_limit: u64,
    ) -> Result<Self, SourceRegistryError> {
        Self::with_providers(
            local,
            remote,
            remote_asset_byte_limit,
            DatasetSourceProviderRegistry::builtin(),
        )
    }

    pub fn with_providers(
        local: LocalSourcePolicy,
        remote: RemoteSourcePolicy,
        remote_asset_byte_limit: u64,
        providers: DatasetSourceProviderRegistry,
    ) -> Result<Self, SourceRegistryError> {
        if remote_asset_byte_limit == 0 {
            return Err(SourceRegistryError::InvalidRemoteAssetByteLimit);
        }
        Ok(Self {
            providers,
            local,
            remote,
            s3: S3SourcePolicy::default(),
            remote_asset_byte_limit,
        })
    }

    pub fn open_local(&self, root: impl AsRef<Path>) -> Result<DatasetSource, SourceRegistryError> {
        self.open(DatasetSourceOpenRequest::Local(root.as_ref()))
    }

    pub fn open_https(&self, root: &str) -> Result<DatasetSource, SourceRegistryError> {
        self.open(DatasetSourceOpenRequest::Https(root))
    }

    /// Add an explicit S3 capability policy. Keeping it on the registry means a caller cannot
    /// accidentally use an ambient AWS profile or arbitrary bucket through a generic URL path.
    pub fn with_s3_policy(mut self, policy: S3SourcePolicy) -> Self {
        self.s3 = policy;
        self
    }

    pub fn open_s3(
        &self,
        bucket: &str,
        prefix: &str,
        profile: &str,
        region: Option<&str>,
    ) -> Result<DatasetSource, SourceRegistryError> {
        self.open(DatasetSourceOpenRequest::S3 {
            bucket,
            prefix,
            profile,
            region,
        })
    }

    pub fn open(
        &self,
        request: DatasetSourceOpenRequest<'_>,
    ) -> Result<DatasetSource, SourceRegistryError> {
        let provider = self
            .providers
            .by_kind(request.kind())
            .map_err(SourceRegistryError::Provider)?;
        match (provider.open_adapter, request) {
            (DatasetSourceOpenAdapter::Local, DatasetSourceOpenRequest::Local(root)) => {
                let root = self
                    .local
                    .authorize(root)
                    .map_err(SourceRegistryError::Local)?;
                LocalZarrStore::from_authorized_root(root, self.remote_asset_byte_limit)
                    .map(DatasetSource::Local)
                    .map_err(SourceRegistryError::LocalStore)
            }
            (DatasetSourceOpenAdapter::Https, DatasetSourceOpenRequest::Https(root)) => {
                RemoteZarrStore::new(self.remote.clone(), root, self.remote_asset_byte_limit)
                    .map(DatasetSource::Https)
                    .map_err(SourceRegistryError::Remote)
            }
            (
                DatasetSourceOpenAdapter::S3,
                DatasetSourceOpenRequest::S3 {
                    bucket,
                    prefix,
                    profile,
                    region,
                },
            ) => S3ZarrStore::new(
                self.s3.clone(),
                bucket,
                prefix,
                profile,
                region,
                self.remote_asset_byte_limit,
            )
            .map(DatasetSource::S3)
            .map_err(SourceRegistryError::S3),
            _ => Err(SourceRegistryError::Provider(
                SourceProviderRegistryError::AdapterKindMismatch(provider.id),
            )),
        }
    }
}

#[derive(Debug)]
pub enum DatasetSourceError {
    Plugin(DatasetReadError),
    Local(MetadataError),
    Remote(RemoteStoreError),
    S3(S3StoreError),
}

impl fmt::Display for DatasetSourceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Plugin(error) => write!(formatter, "dataset source failed: {error}"),
            Self::Local(error) => write!(formatter, "local dataset source failed: {error}"),
            Self::Remote(error) => write!(formatter, "HTTPS dataset source failed: {error}"),
            Self::S3(error) => write!(formatter, "S3 dataset source failed: {error}"),
        }
    }
}

impl std::error::Error for DatasetSourceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Plugin(error) => Some(error),
            Self::Local(error) => Some(error),
            Self::Remote(error) => Some(error),
            Self::S3(error) => Some(error),
        }
    }
}

#[derive(Debug)]
pub enum SourceRegistryError {
    InvalidRemoteAssetByteLimit,
    Provider(SourceProviderRegistryError),
    Local(SourcePolicyError),
    LocalStore(DatasetReadError),
    Remote(RemoteStoreError),
    S3(S3StoreError),
}

impl fmt::Display for SourceRegistryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRemoteAssetByteLimit => {
                write!(formatter, "remote source asset byte limit must be non-zero")
            }
            Self::Provider(error) => write!(formatter, "dataset source provider rejected: {error}"),
            Self::Local(error) => write!(formatter, "local dataset source rejected: {error}"),
            Self::LocalStore(error) => {
                write!(formatter, "local dataset store rejected: {error}")
            }
            Self::Remote(error) => write!(formatter, "HTTPS dataset source rejected: {error}"),
            Self::S3(error) => write!(formatter, "S3 dataset source rejected: {error}"),
        }
    }
}

impl std::error::Error for SourceRegistryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Local(error) => Some(error),
            Self::LocalStore(error) => Some(error),
            Self::Remote(error) => Some(error),
            Self::S3(error) => Some(error),
            Self::Provider(error) => Some(error),
            Self::InvalidRemoteAssetByteLimit => None,
        }
    }
}

#[derive(Debug)]
pub enum RemoteMetadataError {
    Fetch(RemoteFetchError),
    InvalidRootUrl(Url),
    Json(serde_json::Error),
    Policy(RemoteSourcePolicyError),
    Url(url::ParseError),
}

impl fmt::Display for RemoteMetadataError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Fetch(error) => write!(f, "remote OME-Zarr metadata fetch failed: {error}"),
            Self::InvalidRootUrl(url) => write!(
                f,
                "remote OME-Zarr root cannot contain a query or fragment: {url}"
            ),
            Self::Json(error) => write!(f, "invalid remote OME-Zarr metadata: {error}"),
            Self::Policy(error) => write!(f, "remote OME-Zarr root rejected: {error}"),
            Self::Url(error) => write!(f, "invalid remote OME-Zarr metadata URL: {error}"),
        }
    }
}

impl std::error::Error for RemoteMetadataError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Fetch(error) => Some(error),
            Self::Json(error) => Some(error),
            Self::Policy(error) => Some(error),
            Self::Url(error) => Some(error),
            Self::InvalidRootUrl(_) => None,
        }
    }
}
