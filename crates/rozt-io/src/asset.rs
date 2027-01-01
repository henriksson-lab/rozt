use std::{fmt, ops::Range};

/// Largest accepted root metadata document. Metadata is untrusted input when a store is remote.
pub const MAX_ROOT_METADATA_BYTES: u64 = 16 * 1024 * 1024;

/// Default cap for one compressed remote Zarr asset.
pub const MAX_REMOTE_ASSET_BYTES: u64 = 64 * 1024 * 1024;

/// Stable identity of an installed dataset transport. Persist this value rather than an enum
/// discriminant so adding a provider cannot renumber existing sources.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct DatasetSourceProviderId(&'static str);

impl DatasetSourceProviderId {
    pub const fn new(value: &'static str) -> Self {
        Self(value)
    }

    pub const fn as_str(self) -> &'static str {
        self.0
    }
}

/// Provider-neutral information about one bounded dataset asset.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DatasetAssetStat {
    pub byte_len: u64,
    /// Provider revision (mtime/ETag/version) when available. Cache publication requires this or
    /// a separately pinned immutable source revision.
    pub revision: Option<String>,
}

/// One provider-neutral list result. Paths are always normal, root-relative Zarr paths.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DatasetAssetEntry {
    pub path: String,
    pub byte_len: u64,
}

/// The transport-independent, bounded asset-read port used by array decoders.
///
/// This deliberately knows nothing about provider registries or source construction. Array
/// interpretation can therefore depend on this port without depending back on the source family.
pub trait DatasetReadPort {
    fn stat(&self, asset: &str) -> Result<DatasetAssetStat, DatasetReadError>;

    fn read_range(
        &self,
        asset: &str,
        range: Range<u64>,
        max_bytes: u64,
    ) -> Result<Vec<u8>, DatasetReadError>;

    fn list(
        &self,
        prefix: &str,
        max_entries: usize,
    ) -> Result<Vec<DatasetAssetEntry>, DatasetReadError>;

    fn read_bounded(&self, asset: &str, max_bytes: u64) -> Result<Vec<u8>, DatasetReadError> {
        let stat = self.stat(asset)?;
        if stat.byte_len > max_bytes {
            return Err(DatasetReadError::TooLarge {
                requested: stat.byte_len,
                limit: max_bytes,
            });
        }
        self.read_range(asset, 0..stat.byte_len, max_bytes)
    }
}

pub trait DatasetMutationPort: DatasetReadPort {
    fn write_asset(&mut self, asset: &str, bytes: &[u8]) -> Result<(), DatasetMutationError>;
    fn remove_asset(&mut self, asset: &str) -> Result<(), DatasetMutationError>;
}

#[derive(Debug)]
pub enum DatasetReadError {
    Backend(String),
    InvalidAssetPath(String),
    InvalidBound,
    InvalidRange {
        start: u64,
        end: u64,
    },
    NotFound(String),
    TooLarge {
        requested: u64,
        limit: u64,
    },
    Unsupported {
        provider: DatasetSourceProviderId,
        operation: &'static str,
    },
}

impl DatasetReadError {
    pub fn is_not_found(&self) -> bool {
        matches!(self, Self::NotFound(_))
    }
}

impl fmt::Display for DatasetReadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Backend(message) => write!(formatter, "dataset backend failed: {message}"),
            Self::InvalidAssetPath(path) => {
                write!(formatter, "invalid dataset asset path {path:?}")
            }
            Self::InvalidBound => write!(formatter, "dataset operation bound must be non-zero"),
            Self::InvalidRange { start, end } => {
                write!(formatter, "invalid dataset byte range {start}..{end}")
            }
            Self::NotFound(path) => write!(formatter, "dataset asset was not found: {path}"),
            Self::TooLarge { requested, limit } => write!(
                formatter,
                "dataset operation requires {requested} bytes, exceeding limit {limit}"
            ),
            Self::Unsupported {
                provider,
                operation,
            } => write!(
                formatter,
                "dataset source {} does not support {operation}",
                provider.as_str()
            ),
        }
    }
}

impl std::error::Error for DatasetReadError {}

#[derive(Debug)]
pub enum DatasetMutationError {
    InvalidAssetPath(String),
    Backend(String),
}

impl fmt::Display for DatasetMutationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidAssetPath(path) => {
                write!(formatter, "invalid dataset asset path {path:?}")
            }
            Self::Backend(message) => write!(formatter, "dataset mutation failed: {message}"),
        }
    }
}

impl std::error::Error for DatasetMutationError {}
