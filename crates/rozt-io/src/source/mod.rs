mod local;
pub use local::{LocalSourcePolicy, SourcePolicyError};

mod plugin;
pub use plugin::{
    read_source_array_info, read_source_dataset_metadata, DatasetMutationSource, DatasetReadSource,
    LocalZarrStore,
};

mod registry;
pub use registry::{
    DatasetSourceCapabilities, DatasetSourceKind, DatasetSourceOpenAdapter, DatasetSourcePlugin,
    DatasetSourceProviderRegistry, SourceProviderRegistryError, SourceProviderVersion,
    HTTPS_SOURCE_PLUGIN, LOCAL_SOURCE_PLUGIN, S3_SOURCE_PLUGIN,
};

mod open;
pub use open::SourceRegistry;

mod model;
pub use model::{
    DatasetAssetError, DatasetSource, DatasetSourceError, DatasetSourceOpenRequest,
    SourceRegistryError,
};

mod remote_error;
pub use remote_error::{RemoteFetchError, RemoteMetadataError, RemoteSourcePolicyError};

#[cfg(feature = "source-http")]
mod https;
#[cfg(not(feature = "source-http"))]
mod https_disabled;
#[cfg(all(test, feature = "source-http"))]
pub(crate) use https::remote_root_url;
#[cfg(feature = "source-http")]
pub use https::{
    fetch_remote_bytes, fetch_remote_metadata, read_remote_dataset_metadata, RemoteSourcePolicy,
    RemoteStoreError, RemoteZarrStore,
};
#[cfg(not(feature = "source-http"))]
pub use https_disabled::{
    fetch_remote_bytes, fetch_remote_metadata, read_remote_dataset_metadata, RemoteSourcePolicy,
    RemoteStoreError, RemoteZarrStore,
};

#[cfg(feature = "source-s3")]
mod s3;
#[cfg(not(feature = "source-s3"))]
mod s3_disabled;
#[cfg(feature = "source-s3")]
pub use s3::{S3SourcePolicy, S3SourcePolicyError, S3StoreError, S3ZarrStore};
#[cfg(not(feature = "source-s3"))]
pub use s3_disabled::{S3SourcePolicy, S3SourcePolicyError, S3StoreError, S3ZarrStore};
