//! Cohesive authority required by job application services.

use std::{path::PathBuf, sync::Arc};

use crate::{
    annotation_snapshot_store::AnnotationSnapshotStore,
    annotation_store::owner::AnnotationStore,
    auth_store::AuthStore,
    catalog::{
        config::RegistryConfig,
        coordinator::CatalogScanCoordinator,
        model::LiveCatalogSnapshot,
        service::{CatalogAccess, CatalogAccessError, CatalogSnapshotStore},
    },
    features::store::FeatureStore,
    jobs::store::owner::JobStore,
    model_catalog::ModelCatalog,
    movie_store::MovieStore,
    session_store::SessionStore,
    upload_store::UploadStore,
};

#[derive(Clone)]
pub(crate) struct JobResolutionContext {
    pub(crate) catalog: CatalogSnapshotStore,
    pub(crate) catalog_scan: CatalogScanCoordinator,
    pub(crate) registry_config: RegistryConfig,
    pub(crate) sessions: SessionStore,
    pub(crate) uploads: UploadStore,
    pub(crate) features: FeatureStore,
    pub(crate) jobs: JobStore,
    pub(crate) auth: AuthStore,
    pub(crate) annotations: AnnotationStore,
    pub(crate) annotation_snapshots: AnnotationSnapshotStore,
    pub(crate) model_catalog: ModelCatalog,
    pub(crate) movies: MovieStore,
}

/// Exact authority for lifecycle mutations and clear operations.
#[derive(Clone)]
pub(crate) struct JobControlContext {
    pub(crate) jobs: JobStore,
    pub(crate) auth: AuthStore,
}

/// Exact authority for staged-label preview reads.
#[derive(Clone)]
pub(crate) struct JobPreviewContext {
    pub(crate) jobs: JobStore,
    pub(crate) features: FeatureStore,
}

impl JobResolutionContext {
    fn catalog_access(&self) -> CatalogAccess<'_> {
        CatalogAccess::new(
            &self.catalog,
            &self.catalog_scan,
            &self.registry_config,
            &self.sessions,
        )
    }

    pub(crate) fn catalog_snapshot(&self) -> Result<Arc<LiveCatalogSnapshot>, CatalogAccessError> {
        self.catalog_access().snapshot()
    }

    pub(crate) fn dataset_list(
        &self,
    ) -> Result<newvolim_protocol::DatasetList, CatalogAccessError> {
        self.catalog_access().dataset_list()
    }

    pub(crate) fn resolve_canonical_dataset_record(
        &self,
        locator: impl AsRef<str>,
    ) -> Result<(newvolim_protocol::CanonicalDatasetId, String, PathBuf), CatalogAccessError> {
        self.catalog_access()
            .resolve_canonical_dataset_record(locator)
    }

    pub(crate) fn resolve_dataset_record(
        &self,
        locator: impl AsRef<str>,
    ) -> Result<(newvolim_protocol::DatasetId, String, PathBuf), CatalogAccessError> {
        self.catalog_access().resolve_dataset_record(locator)
    }

    pub(crate) fn resolve_dataset(
        &self,
        locator: impl AsRef<str>,
    ) -> Result<PathBuf, CatalogAccessError> {
        self.catalog_access().resolve_dataset(locator)
    }

    pub(crate) fn resolve_features(
        &self,
        locator: impl AsRef<str>,
    ) -> Result<PathBuf, CatalogAccessError> {
        self.catalog_access().resolve_features(locator)
    }
}
