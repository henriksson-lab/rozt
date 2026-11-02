//! Immutable catalog discovery and publication configuration.

use std::path::PathBuf;

use newvolim_io::LocalSourcePolicy;

use crate::{collections::store::CollectionCatalog, jobs::repository::domain::JobOutputRoot};

use super::index::CatalogIndex;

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
