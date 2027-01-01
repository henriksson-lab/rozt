//! Immutable catalog publication versions.

use std::num::NonZeroU64;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    Deserialize,
    Eq,
    Hash,
    JsonSchema,
    Ord,
    PartialEq,
    PartialOrd,
    Serialize,
)]
#[serde(transparent)]
pub struct DatasetVersion(pub u64);

impl std::fmt::Display for DatasetVersion {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(formatter)
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, JsonSchema, Ord, PartialEq, PartialOrd)]
pub struct PinnedDatasetVersion(NonZeroU64);

impl PinnedDatasetVersion {
    pub const fn new(value: NonZeroU64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

impl TryFrom<DatasetVersion> for PinnedDatasetVersion {
    type Error = &'static str;

    fn try_from(value: DatasetVersion) -> Result<Self, Self::Error> {
        NonZeroU64::new(value.0)
            .map(Self)
            .ok_or("dataset publication version must be nonzero")
    }
}

impl From<PinnedDatasetVersion> for DatasetVersion {
    fn from(value: PinnedDatasetVersion) -> Self {
        Self(value.get())
    }
}

impl Serialize for PinnedDatasetVersion {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u64(self.get())
    }
}

impl<'de> Deserialize<'de> for PinnedDatasetVersion {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = u64::deserialize(deserializer)?;
        NonZeroU64::new(value)
            .map(Self)
            .ok_or_else(|| serde::de::Error::custom("pinned dataset version must be nonzero"))
    }
}
