// rust-refactor: test-only
use super::*;
#[cfg(all(
    feature = "source-local",
    feature = "source-http",
    feature = "source-s3"
))]
use crate::S3SourcePolicy;
#[cfg(all(
    feature = "source-local",
    feature = "source-http",
    feature = "source-s3"
))]
use crate::{DatasetReadPort, DatasetReadSource};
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
        DatasetSourceProviderRegistry::new([LOCAL_SOURCE_PLUGIN, LOCAL_SOURCE_PLUGIN]),
        Err(SourceProviderRegistryError::DuplicateId(
            LOCAL_SOURCE_PLUGIN.id
        ))
    );
    let mismatched = DatasetSourcePlugin {
        open_adapter: DatasetSourceOpenAdapter::Https,
        ..LOCAL_SOURCE_PLUGIN
    };
    assert_eq!(
        DatasetSourceProviderRegistry::new([mismatched]),
        Err(SourceProviderRegistryError::AdapterKindMismatch(
            mismatched.id
        ))
    );
    let local = DatasetSourceProviderRegistry::new([LOCAL_SOURCE_PLUGIN]).unwrap();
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
        let advertised = registry.provider(source.provider_kind()).unwrap();
        assert_eq!(advertised.id, source.provider_id());
        assert!(!source.authority().is_empty());
    }
    std::fs::write(dataset.join("zarr.json"), b"{}").unwrap();
    let local = registry.open_local(&dataset).unwrap();
    assert!(local.stat("zarr.json").unwrap().revision.is_some());
}

#[test]
fn source_facade_never_substitutes_an_uninstalled_provider() {
    let root = tempfile::tempdir().unwrap();
    let registry = SourceRegistry::with_providers(
        LocalSourcePolicy::new([root.path().to_owned()]).unwrap(),
        RemoteSourcePolicy::new(["data.example.org".to_owned()]).unwrap(),
        1024,
        DatasetSourceProviderRegistry::new([LOCAL_SOURCE_PLUGIN]).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        registry.open_https("https://data.example.org/dataset.zarr"),
        Err(crate::SourceRegistryError::Provider(
            SourceProviderRegistryError::KindNotInstalled(DatasetSourceKind::Https)
        ))
    ));
}
