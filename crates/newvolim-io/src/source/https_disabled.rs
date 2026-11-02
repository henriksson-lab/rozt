use super::{DatasetAssetStat, RemoteMetadataError};
use crate::{ArrayInfo, DatasetMetadata};
use std::fmt;
use url::Url;

#[derive(Clone, Debug, Default)]
pub struct RemoteSourcePolicy;

impl RemoteSourcePolicy {
    pub fn new(_hosts: impl IntoIterator<Item = String>) -> Result<Self, RemoteSourcePolicyError> {
        Ok(Self)
    }

    pub fn authorize(&self, candidate: &str) -> Result<Url, RemoteSourcePolicyError> {
        Err(RemoteSourcePolicyError::Unavailable(candidate.to_owned()))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RemoteSourcePolicyError {
    Unavailable(String),
}

impl fmt::Display for RemoteSourcePolicyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(value) => write!(
                formatter,
                "HTTPS dataset sources are not compiled in: {value}"
            ),
        }
    }
}

impl std::error::Error for RemoteSourcePolicyError {}

#[derive(Debug)]
pub enum RemoteFetchError {
    Unavailable,
}

impl fmt::Display for RemoteFetchError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "HTTPS dataset sources are not compiled in")
    }
}

impl std::error::Error for RemoteFetchError {}

#[derive(Clone, Debug)]
pub struct RemoteZarrStore;

impl RemoteZarrStore {
    pub fn authority(&self) -> String {
        "https:unavailable".to_owned()
    }
    pub fn new(
        _policy: RemoteSourcePolicy,
        _root: &str,
        _max_asset_bytes: u64,
    ) -> Result<Self, RemoteStoreError> {
        Err(RemoteStoreError::Unavailable)
    }

    pub fn fetch_asset(&self, _asset: &str) -> Result<Vec<u8>, RemoteStoreError> {
        Err(RemoteStoreError::Unavailable)
    }

    pub fn stat_asset(&self, _asset: &str) -> Result<DatasetAssetStat, RemoteStoreError> {
        Err(RemoteStoreError::Unavailable)
    }

    pub fn read_asset_range(
        &self,
        _asset: &str,
        _range: std::ops::Range<u64>,
        _max_bytes: u64,
    ) -> Result<Vec<u8>, RemoteStoreError> {
        Err(RemoteStoreError::Unavailable)
    }

    pub fn read_dataset_metadata(&self) -> Result<DatasetMetadata, RemoteStoreError> {
        Err(RemoteStoreError::Unavailable)
    }

    pub fn read_array_info(&self, _relative_path: &str) -> Result<ArrayInfo, RemoteStoreError> {
        Err(RemoteStoreError::Unavailable)
    }
}

#[derive(Debug)]
pub enum RemoteStoreError {
    Unavailable,
}

impl RemoteStoreError {
    pub fn is_not_found(&self) -> bool {
        false
    }
}

impl fmt::Display for RemoteStoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "HTTPS dataset sources are not compiled in")
    }
}

impl std::error::Error for RemoteStoreError {}

pub fn fetch_remote_metadata(
    _policy: &RemoteSourcePolicy,
    _requested: &str,
) -> Result<Vec<u8>, RemoteFetchError> {
    Err(RemoteFetchError::Unavailable)
}

pub fn fetch_remote_bytes(
    _policy: &RemoteSourcePolicy,
    _requested: &str,
    _max_bytes: u64,
) -> Result<Vec<u8>, RemoteFetchError> {
    Err(RemoteFetchError::Unavailable)
}

pub fn read_remote_dataset_metadata(
    _policy: &RemoteSourcePolicy,
    _root: &str,
) -> Result<DatasetMetadata, RemoteMetadataError> {
    Err(RemoteMetadataError::Fetch(RemoteFetchError::Unavailable))
}
