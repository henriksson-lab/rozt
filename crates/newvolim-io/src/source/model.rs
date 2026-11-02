use super::{
    plugin::{checked_range, validate_asset},
    read_source_array_info, read_source_dataset_metadata, DatasetReadSource, DatasetSourceKind,
    DatasetSourcePlugin, LocalZarrStore, RemoteStoreError, RemoteZarrStore, S3StoreError,
    S3ZarrStore, SourcePolicyError, SourceProviderRegistryError, HTTPS_SOURCE_PLUGIN,
    LOCAL_SOURCE_PLUGIN, S3_SOURCE_PLUGIN,
};
use crate::{
    array::{read_local_asset, LocalAssetError},
    ArrayInfo, DatasetAssetEntry, DatasetAssetStat, DatasetMetadata, DatasetReadError,
    DatasetReadPort, DatasetSourceProviderId, MetadataError, MAX_REMOTE_ASSET_BYTES,
};
use std::{fmt, ops::Range, path::Path};

/// An opened dataset source with its authorization decision attached.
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

    pub fn read_array_info(&self, relative_path: &str) -> Result<ArrayInfo, DatasetSourceError> {
        read_source_array_info(self, relative_path).map_err(DatasetSourceError::Plugin)
    }

    pub fn fetch_asset(&self, asset: &str) -> Result<Vec<u8>, DatasetAssetError> {
        match self {
            Self::Local(store) => read_local_asset(store.root(), asset, MAX_REMOTE_ASSET_BYTES)
                .map_err(DatasetAssetError::Local),
            Self::Https(store) => store.fetch_asset(asset).map_err(DatasetAssetError::Remote),
            Self::S3(store) => store.fetch_asset(asset).map_err(DatasetAssetError::S3),
        }
    }
}

impl DatasetReadSource for DatasetSource {
    fn plugin(&self) -> &'static DatasetSourcePlugin {
        match self {
            Self::Local(_) => &LOCAL_SOURCE_PLUGIN,
            Self::Https(_) => &HTTPS_SOURCE_PLUGIN,
            Self::S3(_) => &S3_SOURCE_PLUGIN,
        }
    }

    fn authority(&self) -> String {
        match self {
            Self::Local(store) => store.authority(),
            Self::Https(store) => store.authority(),
            Self::S3(store) => store.authority(),
        }
    }
}

impl DatasetReadPort for DatasetSource {
    fn stat(&self, asset: &str) -> Result<DatasetAssetStat, DatasetReadError> {
        match self {
            Self::Local(store) => store.stat(asset),
            Self::Https(store) => store.stat(asset),
            Self::S3(store) => store.stat(asset),
        }
    }

    fn read_range(
        &self,
        asset: &str,
        range: Range<u64>,
        max_bytes: u64,
    ) -> Result<Vec<u8>, DatasetReadError> {
        checked_range(range.clone(), max_bytes)?;
        validate_asset(asset)?;
        match self {
            Self::Local(store) => store.read_range(asset, range, max_bytes),
            Self::Https(store) => store.read_range(asset, range, max_bytes),
            Self::S3(store) => store.read_range(asset, range, max_bytes),
        }
    }

    fn list(
        &self,
        prefix: &str,
        max_entries: usize,
    ) -> Result<Vec<DatasetAssetEntry>, DatasetReadError> {
        if max_entries == 0 {
            return Err(DatasetReadError::InvalidBound);
        }
        match self {
            Self::Local(store) => store.list(prefix, max_entries),
            Self::Https(store) => store.list(prefix, max_entries),
            Self::S3(store) => store.list(prefix, max_entries),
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

/// Authorized-open input. Its variant fixes the provider kind before descriptor lookup.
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
            Self::LocalStore(error) => write!(formatter, "local dataset store rejected: {error}"),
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
