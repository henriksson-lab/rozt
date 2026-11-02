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
}

/// Temporary compatibility name. New code should use [`DatasetSourcePlugin`].
pub type DatasetSourceProviderDescriptor = DatasetSourcePlugin;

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
};

pub const LOCAL_SOURCE_PROVIDER: DatasetSourceProviderDescriptor = LOCAL_SOURCE_PLUGIN;
pub const HTTPS_SOURCE_PROVIDER: DatasetSourceProviderDescriptor = HTTPS_SOURCE_PLUGIN;
pub const S3_SOURCE_PROVIDER: DatasetSourceProviderDescriptor = S3_SOURCE_PLUGIN;

/// Canonical source-provider catalogue. Entries are sorted by stable ID, making discovery
/// independent of registration order. Lookup is exact: an unavailable scheme is an error and is
/// never retried as a local path or another network transport.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DatasetSourceProviderRegistry {
    descriptors: Vec<DatasetSourceProviderDescriptor>,
}

impl DatasetSourceProviderRegistry {
    pub fn new(
        descriptors: impl IntoIterator<Item = DatasetSourceProviderDescriptor>,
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
        }
        Ok(Self { descriptors })
    }

    pub fn builtin() -> Self {
        let providers = vec![
            #[cfg(feature = "source-local")]
            LOCAL_SOURCE_PROVIDER,
            #[cfg(feature = "source-http")]
            HTTPS_SOURCE_PROVIDER,
            #[cfg(feature = "source-s3")]
            S3_SOURCE_PROVIDER,
        ];
        Self::new(providers).expect("built-in dataset source IDs and kinds are unique")
    }

    pub fn descriptors(&self) -> &[DatasetSourceProviderDescriptor] {
        &self.descriptors
    }

    pub fn by_id(
        &self,
        id: DatasetSourceProviderId,
    ) -> Result<&DatasetSourceProviderDescriptor, SourceProviderRegistryError> {
        self.descriptors
            .binary_search_by_key(&id, |descriptor| descriptor.id)
            .map(|index| &self.descriptors[index])
            .map_err(|_| SourceProviderRegistryError::NotInstalled(id))
    }

    pub fn by_kind(
        &self,
        kind: DatasetSourceKind,
    ) -> Result<&DatasetSourceProviderDescriptor, SourceProviderRegistryError> {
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
        }
    }
}

impl std::error::Error for SourceProviderRegistryError {}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(all(
        feature = "source-local",
        feature = "source-http",
        feature = "source-s3"
    ))]
    use crate::S3SourcePolicy;
    use crate::{LocalSourcePolicy, RemoteSourcePolicy, SourceRegistry};

    #[test]
    fn builtins_are_unique_deterministic_and_dispatch_complete() {
        let registry = DatasetSourceProviderRegistry::builtin();
        let ids: Vec<_> = registry
            .descriptors()
            .iter()
            .map(|descriptor| descriptor.id.as_str())
            .collect();
        let mut expected = Vec::new();
        if cfg!(feature = "source-http") {
            expected.push("rozt.source.https");
        }
        if cfg!(feature = "source-local") {
            expected.push("rozt.source.local");
        }
        if cfg!(feature = "source-s3") {
            expected.push("rozt.source.s3");
        }
        assert_eq!(ids, expected);
        for descriptor in registry.descriptors() {
            assert_eq!(registry.by_id(descriptor.id).unwrap(), descriptor);
            assert_eq!(registry.by_kind(descriptor.kind).unwrap(), descriptor);
        }
    }

    #[test]
    fn duplicate_and_missing_providers_are_rejected_without_fallback() {
        assert_eq!(
            DatasetSourceProviderRegistry::new([LOCAL_SOURCE_PROVIDER, LOCAL_SOURCE_PROVIDER]),
            Err(SourceProviderRegistryError::DuplicateId(
                LOCAL_SOURCE_PROVIDER.id
            ))
        );
        let local = DatasetSourceProviderRegistry::new([LOCAL_SOURCE_PROVIDER]).unwrap();
        assert_eq!(
            local.by_kind(DatasetSourceKind::Https),
            Err(SourceProviderRegistryError::KindNotInstalled(
                DatasetSourceKind::Https
            ))
        );
    }

    #[cfg(all(
        feature = "source-local",
        feature = "source-http",
        feature = "source-s3"
    ))]
    #[test]
    fn source_facade_dispatch_matches_every_advertised_provider() {
        let root = tempfile::tempdir().unwrap();
        let dataset = root.path().join("dataset.zarr");
        std::fs::create_dir(&dataset).unwrap();
        let registry = SourceRegistry::new(
            LocalSourcePolicy::new([root.path().to_owned()]).unwrap(),
            RemoteSourcePolicy::new(["data.example.org".to_owned()]).unwrap(),
            1024,
        )
        .unwrap()
        .with_s3_policy(
            S3SourcePolicy::new(["microscopy-data".to_owned()], ["readonly".to_owned()]).unwrap(),
        );

        let sources = [
            registry.open_local(&dataset).unwrap(),
            registry
                .open_https("https://data.example.org/dataset.zarr")
                .unwrap(),
            registry
                .open_s3(
                    "microscopy-data",
                    "dataset.zarr",
                    "readonly",
                    Some("eu-north-1"),
                )
                .unwrap(),
        ];
        for source in sources {
            let advertised = registry
                .providers()
                .by_kind(source.provider_kind())
                .unwrap();
            assert_eq!(advertised.id, source.provider_id());
        }
    }

    #[test]
    fn source_facade_never_substitutes_an_uninstalled_provider() {
        let root = tempfile::tempdir().unwrap();
        let registry = SourceRegistry::with_providers(
            LocalSourcePolicy::new([root.path().to_owned()]).unwrap(),
            RemoteSourcePolicy::new(["data.example.org".to_owned()]).unwrap(),
            1024,
            DatasetSourceProviderRegistry::new([LOCAL_SOURCE_PROVIDER]).unwrap(),
        )
        .unwrap();
        assert!(matches!(
            registry.open_https("https://data.example.org/dataset.zarr"),
            Err(crate::SourceRegistryError::Provider(
                SourceProviderRegistryError::KindNotInstalled(DatasetSourceKind::Https)
            ))
        ));
    }
}
