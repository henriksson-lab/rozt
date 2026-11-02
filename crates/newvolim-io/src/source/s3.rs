use super::{
    read_source_array_info, read_source_dataset_metadata, DatasetAssetEntry, DatasetAssetStat,
    DatasetReadError,
};
use crate::{array::is_normal_asset_path, ArrayInfo, DatasetMetadata};
use opendal::{services, Operator};
use std::fmt;

/// Explicit S3 bucket and credential-profile policy. A caller must select both a bucket and a
/// named profile that this policy admits; no implicit default profile is used by this boundary.
#[derive(Clone, Debug, Default)]
pub struct S3SourcePolicy {
    buckets: Vec<String>,
    profiles: Vec<String>,
}

impl S3SourcePolicy {
    pub fn new(
        buckets: impl IntoIterator<Item = String>,
        profiles: impl IntoIterator<Item = String>,
    ) -> Result<Self, S3SourcePolicyError> {
        let mut allowed_buckets = Vec::new();
        for bucket in buckets {
            let bucket = bucket.trim().to_owned();
            if !is_valid_s3_bucket(&bucket) {
                return Err(S3SourcePolicyError::InvalidBucket(bucket));
            }
            if !allowed_buckets.contains(&bucket) {
                allowed_buckets.push(bucket);
            }
        }
        let mut allowed_profiles = Vec::new();
        for profile in profiles {
            let profile = profile.trim().to_owned();
            if !is_valid_profile_name(&profile) {
                return Err(S3SourcePolicyError::InvalidProfile(profile));
            }
            if !allowed_profiles.contains(&profile) {
                allowed_profiles.push(profile);
            }
        }
        Ok(Self {
            buckets: allowed_buckets,
            profiles: allowed_profiles,
        })
    }

    fn authorize(&self, bucket: &str, profile: &str) -> Result<(), S3SourcePolicyError> {
        if !self.buckets.iter().any(|allowed| allowed == bucket) {
            return Err(S3SourcePolicyError::BucketNotAllowed(bucket.to_owned()));
        }
        if !self.profiles.iter().any(|allowed| allowed == profile) {
            return Err(S3SourcePolicyError::ProfileNotAllowed(profile.to_owned()));
        }
        Ok(())
    }
}

fn is_valid_s3_bucket(value: &str) -> bool {
    (3..=63).contains(&value.len())
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'-')
        })
        // Dotted decimal strings are not valid virtual-hosted S3 bucket names. Rejecting them
        // also keeps an administrator's allow-list from accidentally looking like an IP target.
        && value.parse::<std::net::Ipv4Addr>().is_err()
        && value.split('.').all(|label| {
            !label.is_empty()
                && label
                    .as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_alphanumeric)
                && label
                    .as_bytes()
                    .last()
                    .is_some_and(u8::is_ascii_alphanumeric)
        })
}

fn is_valid_profile_name(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

#[derive(Debug, Eq, PartialEq)]
pub enum S3SourcePolicyError {
    BucketNotAllowed(String),
    InvalidBucket(String),
    InvalidProfile(String),
    ProfileNotAllowed(String),
}

impl fmt::Display for S3SourcePolicyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BucketNotAllowed(bucket) => {
                write!(formatter, "S3 bucket is not allow-listed: {bucket}")
            }
            Self::InvalidBucket(bucket) => {
                write!(formatter, "invalid S3 bucket policy entry: {bucket:?}")
            }
            Self::InvalidProfile(profile) => {
                write!(formatter, "invalid S3 profile policy entry: {profile:?}")
            }
            Self::ProfileNotAllowed(profile) => write!(
                formatter,
                "S3 credential profile is not allow-listed: {profile}"
            ),
        }
    }
}

impl std::error::Error for S3SourcePolicyError {}

/// A bounded S3 OME-Zarr root. Credentials are resolved only by OpenDAL for the caller-selected,
/// policy-authorized profile; credential values never enter this API or Palace.
#[derive(Clone, Debug)]
pub struct S3ZarrStore {
    operator: Operator,
    bucket: String,
    prefix: String,
    max_asset_bytes: u64,
}

impl S3ZarrStore {
    pub fn new(
        policy: S3SourcePolicy,
        bucket: &str,
        prefix: &str,
        profile: &str,
        region: Option<&str>,
        max_asset_bytes: u64,
    ) -> Result<Self, S3StoreError> {
        if max_asset_bytes == 0 {
            return Err(S3StoreError::InvalidByteLimit);
        }
        policy
            .authorize(bucket, profile)
            .map_err(S3StoreError::Policy)?;
        let prefix = normalize_s3_prefix(prefix)?;
        let mut builder = services::S3::default()
            .bucket(bucket)
            .root(&prefix)
            .profile(profile);
        if let Some(region) = region.filter(|region| !region.is_empty()) {
            builder = builder.region(region);
        }
        let operator = Operator::new(builder).map_err(S3StoreError::Operator)?;
        Ok(Self {
            operator,
            bucket: bucket.to_owned(),
            prefix,
            max_asset_bytes,
        })
    }

    pub fn bucket(&self) -> &str {
        &self.bucket
    }

    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    pub fn authority(&self) -> String {
        format!("s3://{}/{}", self.bucket, self.prefix)
    }

    pub fn fetch_asset(&self, asset: &str) -> Result<Vec<u8>, S3StoreError> {
        if !is_normal_asset_path(asset) {
            return Err(S3StoreError::InvalidAssetPath(asset.to_owned()));
        }
        let metadata =
            pollster::block_on(self.operator.stat(asset)).map_err(S3StoreError::Operator)?;
        if metadata.content_length() > self.max_asset_bytes {
            return Err(S3StoreError::TooLarge);
        }
        let read_limit = self
            .max_asset_bytes
            .checked_add(1)
            .ok_or(S3StoreError::InvalidByteLimit)?;
        let bytes = pollster::block_on(self.operator.read_with(asset).range(0..read_limit))
            .map_err(S3StoreError::Operator)?;
        let bytes = bytes.to_bytes();
        if bytes.len() as u64 > self.max_asset_bytes {
            return Err(S3StoreError::TooLarge);
        }
        Ok(bytes.to_vec())
    }

    pub fn stat_asset(&self, asset: &str) -> Result<DatasetAssetStat, S3StoreError> {
        if !is_normal_asset_path(asset) {
            return Err(S3StoreError::InvalidAssetPath(asset.to_owned()));
        }
        let metadata =
            pollster::block_on(self.operator.stat(asset)).map_err(S3StoreError::Operator)?;
        if metadata.content_length() > self.max_asset_bytes {
            return Err(S3StoreError::TooLarge);
        }
        Ok(DatasetAssetStat {
            byte_len: metadata.content_length(),
            revision: metadata.etag().map(str::to_owned),
        })
    }

    pub fn read_asset_range(
        &self,
        asset: &str,
        range: std::ops::Range<u64>,
        max_bytes: u64,
    ) -> Result<Vec<u8>, S3StoreError> {
        if !is_normal_asset_path(asset) {
            return Err(S3StoreError::InvalidAssetPath(asset.to_owned()));
        }
        let len = range
            .end
            .checked_sub(range.start)
            .ok_or(S3StoreError::InvalidRange)?;
        if max_bytes == 0 || len > max_bytes || len > self.max_asset_bytes {
            return Err(S3StoreError::TooLarge);
        }
        let bytes = pollster::block_on(self.operator.read_with(asset).range(range))
            .map_err(S3StoreError::Operator)?
            .to_bytes();
        if bytes.len() as u64 != len {
            return Err(S3StoreError::InvalidRange);
        }
        Ok(bytes.to_vec())
    }

    pub fn list_assets(
        &self,
        prefix: &str,
        max_entries: usize,
    ) -> Result<Vec<DatasetAssetEntry>, S3StoreError> {
        if max_entries == 0 {
            return Err(S3StoreError::InvalidListLimit);
        }
        if !prefix.is_empty() && !is_normal_asset_path(prefix.trim_end_matches('/')) {
            return Err(S3StoreError::InvalidAssetPath(prefix.to_owned()));
        }
        let entries = pollster::block_on(
            self.operator
                .list_with(prefix)
                .recursive(true)
                .limit(max_entries.saturating_add(1)),
        )
        .map_err(S3StoreError::Operator)?;
        if entries.len() > max_entries {
            return Err(S3StoreError::TooManyEntries);
        }
        let mut assets: Vec<_> = entries
            .into_iter()
            .filter(|entry| entry.metadata().is_file())
            .map(|entry| DatasetAssetEntry {
                path: entry.path().to_owned(),
                byte_len: entry.metadata().content_length(),
            })
            .collect();
        assets.sort_by(|left, right| left.path.cmp(&right.path));
        Ok(assets)
    }

    pub fn read_dataset_metadata(&self) -> Result<DatasetMetadata, S3StoreError> {
        read_source_dataset_metadata(self).map_err(S3StoreError::Plugin)
    }

    pub fn read_array_info(&self, relative_path: &str) -> Result<ArrayInfo, S3StoreError> {
        read_source_array_info(self, relative_path).map_err(S3StoreError::Plugin)
    }
}

fn normalize_s3_prefix(prefix: &str) -> Result<String, S3StoreError> {
    let prefix = prefix.trim_matches('/');
    if prefix.is_empty() {
        return Ok(String::new());
    }
    if !is_normal_asset_path(prefix) {
        return Err(S3StoreError::InvalidPrefix(prefix.to_owned()));
    }
    Ok(prefix.to_owned())
}

#[derive(Debug)]
pub enum S3StoreError {
    InvalidAssetPath(String),
    InvalidByteLimit,
    InvalidListLimit,
    InvalidRange,
    InvalidPrefix(String),
    Json(serde_json::Error),
    Plugin(DatasetReadError),
    Operator(opendal::Error),
    Policy(S3SourcePolicyError),
    TooLarge,
    TooManyEntries,
}

impl fmt::Display for S3StoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidAssetPath(path) => write!(
                formatter,
                "S3 Zarr asset path must be a non-empty normal relative path: {path:?}"
            ),
            Self::InvalidByteLimit => {
                write!(formatter, "S3 Zarr asset byte limit must be non-zero")
            }
            Self::InvalidListLimit => write!(formatter, "S3 list limit must be non-zero"),
            Self::InvalidRange => write!(formatter, "invalid S3 byte range"),
            Self::InvalidPrefix(prefix) => write!(
                formatter,
                "S3 Zarr root prefix must be empty or normal relative path: {prefix:?}"
            ),
            Self::Json(error) => write!(formatter, "invalid S3 OME-Zarr metadata: {error}"),
            Self::Plugin(error) => write!(formatter, "S3 dataset plugin failed: {error}"),
            Self::Operator(error) => write!(formatter, "S3 Zarr operation failed: {error}"),
            Self::Policy(error) => write!(formatter, "S3 source rejected: {error}"),
            Self::TooLarge => {
                write!(formatter, "S3 Zarr asset exceeds the configured size limit")
            }
            Self::TooManyEntries => write!(formatter, "S3 listing exceeds its entry limit"),
        }
    }
}

impl std::error::Error for S3StoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Json(error) => Some(error),
            Self::Plugin(error) => Some(error),
            Self::Operator(error) => Some(error),
            Self::Policy(error) => Some(error),
            Self::InvalidAssetPath(_)
            | Self::InvalidByteLimit
            | Self::InvalidListLimit
            | Self::InvalidRange
            | Self::InvalidPrefix(_)
            | Self::TooLarge
            | Self::TooManyEntries => None,
        }
    }
}

impl S3StoreError {
    pub fn is_not_found(&self) -> bool {
        matches!(self, Self::Operator(error) if error.kind() == opendal::ErrorKind::NotFound)
    }
}
