use super::{DatasetAssetEntry, DatasetAssetStat};
use crate::{ArrayInfo, DatasetMetadata};
use std::fmt;

#[derive(Clone, Debug, Default)]
pub struct S3SourcePolicy;

impl S3SourcePolicy {
    pub fn new(
        _buckets: impl IntoIterator<Item = String>,
        _profiles: impl IntoIterator<Item = String>,
    ) -> Result<Self, S3SourcePolicyError> {
        Ok(Self)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum S3SourcePolicyError {
    Unavailable,
}

impl fmt::Display for S3SourcePolicyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "S3 dataset sources are not compiled in")
    }
}

impl std::error::Error for S3SourcePolicyError {}

#[derive(Clone, Debug)]
pub struct S3ZarrStore;

impl S3ZarrStore {
    pub fn authority(&self) -> String {
        "s3:unavailable".to_owned()
    }
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        _policy: S3SourcePolicy,
        _bucket: &str,
        _prefix: &str,
        _profile: &str,
        _region: Option<&str>,
        _max_asset_bytes: u64,
    ) -> Result<Self, S3StoreError> {
        Err(S3StoreError::Unavailable)
    }

    pub fn fetch_asset(&self, _asset: &str) -> Result<Vec<u8>, S3StoreError> {
        Err(S3StoreError::Unavailable)
    }

    pub fn stat_asset(&self, _asset: &str) -> Result<DatasetAssetStat, S3StoreError> {
        Err(S3StoreError::Unavailable)
    }

    pub fn read_asset_range(
        &self,
        _asset: &str,
        _range: std::ops::Range<u64>,
        _max_bytes: u64,
    ) -> Result<Vec<u8>, S3StoreError> {
        Err(S3StoreError::Unavailable)
    }

    pub fn list_assets(
        &self,
        _prefix: &str,
        _max_entries: usize,
    ) -> Result<Vec<DatasetAssetEntry>, S3StoreError> {
        Err(S3StoreError::Unavailable)
    }

    pub fn read_dataset_metadata(&self) -> Result<DatasetMetadata, S3StoreError> {
        Err(S3StoreError::Unavailable)
    }

    pub fn read_array_info(&self, _relative_path: &str) -> Result<ArrayInfo, S3StoreError> {
        Err(S3StoreError::Unavailable)
    }
}

#[derive(Debug)]
pub enum S3StoreError {
    Unavailable,
}

impl S3StoreError {
    pub fn is_not_found(&self) -> bool {
        false
    }
}

impl fmt::Display for S3StoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "S3 dataset sources are not compiled in")
    }
}

impl std::error::Error for S3StoreError {}
