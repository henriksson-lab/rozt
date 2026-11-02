use std::{collections::BTreeSet, fmt};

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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SourceProviderVersion {
    pub major: u16,
    pub minor: u16,
}

impl SourceProviderVersion {
    pub const V1: Self = Self { major: 1, minor: 0 };
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum DatasetSourceKind {
    Local,
    Https,
    S3,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DatasetSourceCapabilities {
    pub stat: bool,
    pub read_range: bool,
    pub list: bool,
    pub mutation: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DatasetSourcePlugin {
    pub id: DatasetSourceProviderId,
    pub version: SourceProviderVersion,
    pub kind: DatasetSourceKind,
    pub capabilities: DatasetSourceCapabilities,
    /// Typed constructor identity. The descriptor, not each caller, owns transport dispatch.
    pub open_adapter: DatasetSourceOpenAdapter,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DatasetSourceOpenAdapter {
    Local,
    Https,
    S3,
}

impl DatasetSourceOpenAdapter {
    pub const fn kind(self) -> DatasetSourceKind {
        match self {
            Self::Local => DatasetSourceKind::Local,
            Self::Https => DatasetSourceKind::Https,
            Self::S3 => DatasetSourceKind::S3,
        }
    }
}

pub const LOCAL_SOURCE_PLUGIN: DatasetSourcePlugin = DatasetSourcePlugin {
    id: DatasetSourceProviderId::new("rozt.source.local"),
    version: SourceProviderVersion::V1,
    kind: DatasetSourceKind::Local,
    capabilities: DatasetSourceCapabilities {
        stat: true,
        read_range: true,
        list: true,
        mutation: false,
    },
    open_adapter: DatasetSourceOpenAdapter::Local,
};
pub const HTTPS_SOURCE_PLUGIN: DatasetSourcePlugin = DatasetSourcePlugin {
    id: DatasetSourceProviderId::new("rozt.source.https"),
    version: SourceProviderVersion::V1,
    kind: DatasetSourceKind::Https,
    capabilities: DatasetSourceCapabilities {
        stat: true,
        read_range: true,
        list: false,
        mutation: false,
    },
    open_adapter: DatasetSourceOpenAdapter::Https,
};
pub const S3_SOURCE_PLUGIN: DatasetSourcePlugin = DatasetSourcePlugin {
    id: DatasetSourceProviderId::new("rozt.source.s3"),
    version: SourceProviderVersion::V1,
    kind: DatasetSourceKind::S3,
    capabilities: DatasetSourceCapabilities {
        stat: true,
        read_range: true,
        list: true,
        mutation: false,
    },
    open_adapter: DatasetSourceOpenAdapter::S3,
};

/// Canonical source-provider catalogue. Entries are sorted by stable ID, making discovery
/// independent of registration order. Lookup is exact: an unavailable scheme is an error and is
/// never retried as a local path or another network transport.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DatasetSourceProviderRegistry {
    descriptors: Vec<DatasetSourcePlugin>,
}

impl DatasetSourceProviderRegistry {
    pub fn new(
        descriptors: impl IntoIterator<Item = DatasetSourcePlugin>,
    ) -> Result<Self, SourceProviderRegistryError> {
        let mut descriptors: Vec<_> = descriptors.into_iter().collect();
        descriptors.sort_by_key(|descriptor| descriptor.id);
        let mut ids = BTreeSet::new();
        let mut kinds = BTreeSet::new();
        for descriptor in &descriptors {
            if descriptor.id.as_str().is_empty() {
                return Err(SourceProviderRegistryError::EmptyId);
            }
            if !ids.insert(descriptor.id) {
                return Err(SourceProviderRegistryError::DuplicateId(descriptor.id));
            }
            if !kinds.insert(descriptor.kind) {
                return Err(SourceProviderRegistryError::DuplicateKind(descriptor.kind));
            }
            if descriptor.open_adapter.kind() != descriptor.kind {
                return Err(SourceProviderRegistryError::AdapterKindMismatch(
                    descriptor.id,
                ));
            }
        }
        Ok(Self { descriptors })
    }

    pub fn builtin() -> Self {
        let providers = vec![
            #[cfg(feature = "source-local")]
            LOCAL_SOURCE_PLUGIN,
            #[cfg(feature = "source-http")]
            HTTPS_SOURCE_PLUGIN,
            #[cfg(feature = "source-s3")]
            S3_SOURCE_PLUGIN,
        ];
        Self::new(providers).expect("built-in dataset source IDs and kinds are unique")
    }

    pub fn descriptors(&self) -> &[DatasetSourcePlugin] {
        &self.descriptors
    }

    pub fn by_id(
        &self,
        id: DatasetSourceProviderId,
    ) -> Result<&DatasetSourcePlugin, SourceProviderRegistryError> {
        self.descriptors
            .binary_search_by_key(&id, |descriptor| descriptor.id)
            .map(|index| &self.descriptors[index])
            .map_err(|_| SourceProviderRegistryError::NotInstalled(id))
    }

    pub fn by_kind(
        &self,
        kind: DatasetSourceKind,
    ) -> Result<&DatasetSourcePlugin, SourceProviderRegistryError> {
        self.descriptors
            .iter()
            .find(|descriptor| descriptor.kind == kind)
            .ok_or(SourceProviderRegistryError::KindNotInstalled(kind))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SourceProviderRegistryError {
    DuplicateId(DatasetSourceProviderId),
    DuplicateKind(DatasetSourceKind),
    EmptyId,
    NotInstalled(DatasetSourceProviderId),
    KindNotInstalled(DatasetSourceKind),
    AdapterKindMismatch(DatasetSourceProviderId),
}

impl fmt::Display for SourceProviderRegistryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateId(id) => write!(
                formatter,
                "duplicate dataset source provider ID {}",
                id.as_str()
            ),
            Self::DuplicateKind(kind) => {
                write!(formatter, "duplicate dataset source provider kind {kind:?}")
            }
            Self::EmptyId => write!(formatter, "dataset source provider ID cannot be empty"),
            Self::NotInstalled(id) => write!(
                formatter,
                "dataset source provider {} is not installed",
                id.as_str()
            ),
            Self::KindNotInstalled(kind) => write!(
                formatter,
                "dataset source provider kind {kind:?} is not installed"
            ),
            Self::AdapterKindMismatch(id) => write!(
                formatter,
                "dataset source provider {} has an adapter for a different source kind",
                id.as_str()
            ),
        }
    }
}

impl std::error::Error for SourceProviderRegistryError {}

#[cfg(test)]
mod tests;
