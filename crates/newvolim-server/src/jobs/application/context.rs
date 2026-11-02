//! Cohesive authority for job transports and job application services.

use std::{path::PathBuf, sync::Arc};

use crate::{
    annotation_snapshot_store::AnnotationSnapshotStore,
    annotation_store::owner::AnnotationStore,
    app_state::AppState,
    auth_store::AuthStore,
    catalog::{
        config::RegistryConfig,
        coordinator::CatalogScanCoordinator,
        model::LiveCatalogSnapshot,
        service::{CatalogAccess, CatalogSnapshotStore},
    },
    features::store::FeatureStore,
    http::error::CanonicalApiError,
    jobs::store::owner::JobStore,
    model_catalog::ModelCatalog,
    movie_store::MovieStore,
    session_store::SessionStore,
    upload_store::UploadStore,
};

#[derive(Clone)]
pub(crate) struct JobRouteState {
    catalog: CatalogSnapshotStore,
    catalog_scan: CatalogScanCoordinator,
    registry_config: RegistryConfig,
    pub(crate) sessions: SessionStore,
    pub(crate) features: FeatureStore,
    pub(crate) jobs: JobStore,
    pub(crate) uploads: UploadStore,
    pub(crate) auth: AuthStore,
    pub(crate) annotations: AnnotationStore,
    pub(crate) annotation_snapshots: AnnotationSnapshotStore,
    pub(crate) model_catalog: ModelCatalog,
    pub(crate) movies: MovieStore,
}

impl axum::extract::FromRef<AppState> for JobRouteState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            catalog: state.catalog.clone(),
            catalog_scan: state.catalog_scan.clone(),
            registry_config: state.registry_config.clone(),
            sessions: state.sessions.clone(),
            features: state.features.clone(),
            jobs: state.jobs.clone(),
            uploads: state.uploads.clone(),
            auth: state.auth.clone(),
            annotations: state.annotations.clone(),
            annotation_snapshots: state.annotation_snapshots.clone(),
            model_catalog: state.model_catalog.clone(),
            movies: state.movies.clone(),
        }
    }
}

impl JobRouteState {
    fn catalog_access(&self) -> CatalogAccess<'_> {
        CatalogAccess::new(
            &self.catalog,
            &self.catalog_scan,
            &self.registry_config,
            &self.sessions,
        )
    }

    pub(crate) fn catalog_snapshot(&self) -> Result<Arc<LiveCatalogSnapshot>, CanonicalApiError> {
        self.catalog_access().snapshot()
    }

    pub(crate) fn dataset_list(&self) -> Result<newvolim_protocol::DatasetList, CanonicalApiError> {
        self.catalog_access().dataset_list()
    }

    pub(crate) fn resolve_canonical_dataset_record(
        &self,
        locator: impl AsRef<str>,
    ) -> Result<(newvolim_protocol::CanonicalDatasetId, String, PathBuf), CanonicalApiError> {
        self.catalog_access()
            .resolve_canonical_dataset_record(locator)
    }

    pub(crate) fn resolve_dataset_record(
        &self,
        locator: impl AsRef<str>,
    ) -> Result<(newvolim_protocol::DatasetId, String, PathBuf), CanonicalApiError> {
        self.catalog_access().resolve_dataset_record(locator)
    }

    pub(crate) fn resolve_dataset(
        &self,
        locator: impl AsRef<str>,
    ) -> Result<PathBuf, CanonicalApiError> {
        self.catalog_access().resolve_dataset(locator)
    }

    pub(crate) fn resolve_features(
        &self,
        locator: impl AsRef<str>,
    ) -> Result<PathBuf, CanonicalApiError> {
        self.catalog_access().resolve_features(locator)
    }
}
