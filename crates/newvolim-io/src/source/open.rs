use super::{
    DatasetSource, DatasetSourceOpenAdapter, DatasetSourceOpenRequest,
    DatasetSourceProviderRegistry, LocalSourcePolicy, LocalZarrStore, RemoteSourcePolicy,
    RemoteZarrStore, S3SourcePolicy, S3ZarrStore, SourceProviderRegistryError, SourceRegistryError,
};
use std::path::Path;

/// Application-owned source composition. Provider selection is explicit and every concrete
/// adapter receives the capability policy associated with its transport.
#[derive(Clone, Debug)]
pub struct SourceRegistry {
    providers: DatasetSourceProviderRegistry,
    local: LocalSourcePolicy,
    remote: RemoteSourcePolicy,
    s3: S3SourcePolicy,
    remote_asset_byte_limit: u64,
}

impl SourceRegistry {
    #[cfg(all(
        test,
        feature = "source-local",
        feature = "source-http",
        feature = "source-s3"
    ))]
    pub(super) fn provider(
        &self,
        kind: super::DatasetSourceKind,
    ) -> Result<&super::DatasetSourcePlugin, SourceProviderRegistryError> {
        self.providers.by_kind(kind)
    }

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

    /// Attach the explicit S3 capability policy used by subsequently opened S3 sources.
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
