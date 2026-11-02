//! Capability-oriented authority for job application services.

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
pub(crate) struct DatasetResolverContext {
    pub(crate) catalog: CatalogSnapshotStore,
    pub(crate) catalog_scan: CatalogScanCoordinator,
    pub(crate) registry_config: RegistryConfig,
    pub(crate) sessions: SessionStore,
}

impl DatasetResolverContext {
    fn access(&self) -> CatalogAccess<'_> {
        CatalogAccess::new(
            &self.catalog,
            &self.catalog_scan,
            &self.registry_config,
            &self.sessions,
        )
    }

    pub(crate) fn catalog_snapshot(&self) -> Result<Arc<LiveCatalogSnapshot>, CatalogAccessError> {
        self.access().snapshot()
    }

    pub(crate) fn dataset_list(
        &self,
    ) -> Result<newvolim_protocol::DatasetList, CatalogAccessError> {
        self.access().dataset_list()
    }

    pub(crate) fn resolve_canonical_dataset_record(
        &self,
        locator: impl AsRef<str>,
    ) -> Result<(newvolim_protocol::CanonicalDatasetId, String, PathBuf), CatalogAccessError> {
        self.access().resolve_canonical_dataset_record(locator)
    }

    pub(crate) fn resolve_dataset_record(
        &self,
        locator: impl AsRef<str>,
    ) -> Result<(newvolim_protocol::DatasetId, String, PathBuf), CatalogAccessError> {
        self.access().resolve_dataset_record(locator)
    }

    pub(crate) fn resolve_dataset(
        &self,
        locator: impl AsRef<str>,
    ) -> Result<PathBuf, CatalogAccessError> {
        self.access().resolve_dataset(locator)
    }

    pub(crate) fn resolve_features(
        &self,
        locator: impl AsRef<str>,
    ) -> Result<PathBuf, CatalogAccessError> {
        self.access().resolve_features(locator)
    }
}

#[derive(Clone)]
pub(crate) struct JobCompatibilityContext {
    pub(crate) resolver: DatasetResolverContext,
    pub(crate) features: FeatureStore,
    pub(crate) annotations: AnnotationStore,
    pub(crate) jobs: JobStore,
}

impl std::ops::Deref for JobCompatibilityContext {
    type Target = DatasetResolverContext;
    fn deref(&self) -> &Self::Target {
        &self.resolver
    }
}

/// Definition-specific stores are private to this named admission orchestrator; adding a plugin
/// does not widen unrelated route extraction or lifecycle capabilities.
#[derive(Clone)]
pub(crate) struct JobAdmissionContext {
    pub(crate) compatibility: JobCompatibilityContext,
    pub(crate) uploads: UploadStore,
    pub(crate) auth: AuthStore,
    pub(crate) annotation_snapshots: AnnotationSnapshotStore,
    pub(crate) model_catalog: ModelCatalog,
    pub(crate) movies: MovieStore,
}

impl std::ops::Deref for JobAdmissionContext {
    type Target = JobCompatibilityContext;
    fn deref(&self) -> &Self::Target {
        &self.compatibility
    }
}

/// Stateful compatibility preview. It may evaluate definition plugins but cannot persist a job.
#[derive(Clone)]
pub(crate) struct JobCompatibilityResolutionContext {
    pub(crate) admission: JobAdmissionContext,
}

impl std::ops::Deref for JobCompatibilityResolutionContext {
    type Target = JobAdmissionContext;
    fn deref(&self) -> &Self::Target {
        &self.admission
    }
}

#[derive(Clone)]
pub(crate) struct JobBatchContext {
    pub(crate) admission: JobAdmissionContext,
}

impl std::ops::Deref for JobBatchContext {
    type Target = JobAdmissionContext;
    fn deref(&self) -> &Self::Target {
        &self.admission
    }
}

#[derive(Clone)]
pub(crate) struct JobRetryContext {
    pub(crate) admission: JobAdmissionContext,
}

impl std::ops::Deref for JobRetryContext {
    type Target = JobAdmissionContext;
    fn deref(&self) -> &Self::Target {
        &self.admission
    }
}

#[derive(Clone)]
pub(crate) struct JobDraftContext {
    pub(crate) compatibility: JobCompatibilityResolutionContext,
    pub(crate) jobs: JobStore,
}

#[derive(Clone)]
pub(crate) struct JobDraftStoreContext {
    pub(crate) jobs: JobStore,
}

#[derive(Clone)]
pub(crate) struct JobControlContext {
    pub(crate) jobs: JobStore,
    pub(crate) auth: AuthStore,
}

#[derive(Clone)]
pub(crate) struct JobPreviewContext {
    pub(crate) jobs: JobStore,
    pub(crate) features: FeatureStore,
}
