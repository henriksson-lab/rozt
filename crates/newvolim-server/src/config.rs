use crate::{
    catalog::{identity_index::CatalogIdentityIndex, index::CatalogIndex},
    collection_store::CollectionCatalog,
    jobs::store::model::JobOutputRoot,
    plates::model::PlateCatalog,
};
use newvolim_io::LocalSourcePolicy;
use newvolim_protocol::DatasetListEntry;
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, path::PathBuf};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct CachedCheckpointDigest {
    pub(crate) bytes: u64,
    pub(crate) modified_ns: u128,
    pub(crate) revision_id: String,
}

#[derive(Clone, Debug)]
pub(crate) struct CatalogSourceConfig {
    pub(crate) id: String,
    pub(crate) display_name: String,
    pub(crate) root: Option<PathBuf>,
    pub(crate) writable: bool,
}

#[derive(Clone, Default)]
pub(crate) struct RegistryConfig {
    pub(crate) explicit: Vec<String>,
    pub(crate) directories: Vec<PathBuf>,
    pub(crate) output_roots: Vec<JobOutputRoot>,
    pub(crate) sources: Vec<CatalogSourceConfig>,
    pub(crate) analysis_roots: Vec<PathBuf>,
    pub(crate) collections: CollectionCatalog,
    pub(crate) catalog_index: CatalogIndex,
    pub(crate) policy: LocalSourcePolicy,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct LiveCatalogSnapshot {
    pub(crate) identity: CatalogIdentityIndex,
    pub(crate) datasets: HashMap<String, PathBuf>,
    pub(crate) overlays: HashMap<String, PathBuf>,
    /// Metadata/publication identity observed when this generation was installed. Controlled
    /// publications still bump the monotonic dataset version even when this digest is unchanged.
    pub(crate) fingerprints: HashMap<String, String>,
    pub(crate) entries: Vec<DatasetListEntry>,
    pub(crate) plates: PlateCatalog,
    /// Collection manifests belong to the same immutable generation as datasets and metadata.
    /// A rescan constructs a detached catalogue and installs both owners in one pointer swap.
    pub(crate) collections: CollectionCatalog,
    pub(crate) revision: u64,
}
