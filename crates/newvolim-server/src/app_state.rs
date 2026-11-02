//! Application state and immutable service wiring.

use std::{
    path::PathBuf,
    sync::{atomic::AtomicU64, Arc},
};

use tokio::sync::mpsc;

use crate::{
    annotation_snapshot_store::AnnotationSnapshotStore,
    annotation_store::owner::AnnotationStore,
    auth_store::AuthStore,
    catalog::{
        config::RegistryConfig,
        coordinator::CatalogScanCoordinator,
        model::LiveCatalogSnapshot,
        service::{CatalogAccess, CatalogSnapshotStore},
    },
    collections::store::CollectionCatalog,
    features::store::FeatureStore,
    http::error::CanonicalApiError,
    jobs::store::owner::JobStore,
    model_catalog::ModelCatalog,
    movie_store::MovieStore,
    render::dispatcher::model::RenderDispatchCommand,
    sam_mask_store::SamMaskStore,
    sam_worker::SamWorker,
    session_store::SessionStore,
    upload_store::UploadStore,
    views::store::ViewStore,
};

#[derive(Clone)]
pub(super) struct AppState {
    /// One immutable generation shared by catalog commands and read projections.
    pub(super) catalog: CatalogSnapshotStore,
    pub(super) catalog_scan: CatalogScanCoordinator,
    pub(super) registry_config: RegistryConfig,
    pub(super) sessions: SessionStore,
    pub(super) annotations: AnnotationStore,
    pub(super) features: FeatureStore,
    pub(super) jobs: JobStore,
    pub(super) uploads: UploadStore,
    pub(super) auth: AuthStore,
    pub(super) model_catalog: ModelCatalog,
    pub(super) sam: Option<SamWorker>,
    pub(super) sam_masks: SamMaskStore,
    pub(super) annotation_snapshots: AnnotationSnapshotStore,
    pub(super) movies: MovieStore,
    pub(super) views: ViewStore,
    pub(super) render_queue: mpsc::Sender<RenderDispatchCommand>,
    pub(super) next_session_id: Arc<AtomicU64>,
}

/// Authority available to catalog transports and catalog lifecycle commands.
///
/// This deliberately contains no jobs, uploads, authentication, model, SAM, movie, view, or
/// render authority. Catalog mutation needs annotation and feature stores only to reconcile
/// dataset-scoped sidecars when the immutable catalog generation changes.
#[derive(Clone)]
pub(super) struct CatalogRouteState {
    pub(super) catalog: CatalogSnapshotStore,
    pub(super) catalog_scan: CatalogScanCoordinator,
    pub(super) registry_config: RegistryConfig,
    pub(super) sessions: SessionStore,
    pub(super) annotations: AnnotationStore,
    pub(super) features: FeatureStore,
}

impl axum::extract::FromRef<AppState> for CatalogRouteState {
    fn from_ref(state: &AppState) -> Self {
        Self::from(state)
    }
}

impl From<&AppState> for CatalogRouteState {
    fn from(state: &AppState) -> Self {
        Self {
            catalog: state.catalog.clone(),
            catalog_scan: state.catalog_scan.clone(),
            registry_config: state.registry_config.clone(),
            sessions: state.sessions.clone(),
            annotations: state.annotations.clone(),
            features: state.features.clone(),
        }
    }
}

impl CatalogRouteState {
    fn catalog_access(&self) -> CatalogAccess<'_> {
        CatalogAccess::new(
            &self.catalog,
            &self.catalog_scan,
            &self.registry_config,
            &self.sessions,
        )
    }

    pub(super) fn catalog_snapshot(&self) -> Result<Arc<LiveCatalogSnapshot>, CanonicalApiError> {
        self.catalog_access().snapshot()
    }

    pub(super) fn collection_catalog(&self) -> Result<CollectionCatalog, CanonicalApiError> {
        self.catalog_access().collections()
    }

    pub(super) fn dataset_list(&self) -> Result<newvolim_protocol::DatasetList, CanonicalApiError> {
        self.catalog_access().dataset_list()
    }
}

#[derive(Clone)]
pub(super) struct AuthRouteState {
    pub(super) auth: AuthStore,
}

impl axum::extract::FromRef<AppState> for AuthRouteState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            auth: state.auth.clone(),
        }
    }
}

#[derive(Clone)]
pub(super) struct ModelRouteState {
    pub(super) model_catalog: ModelCatalog,
}

impl axum::extract::FromRef<AppState> for ModelRouteState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            model_catalog: state.model_catalog.clone(),
        }
    }
}

#[derive(Clone)]
pub(super) struct CollectionRouteState {
    catalog: CatalogSnapshotStore,
    catalog_scan: CatalogScanCoordinator,
    registry_config: RegistryConfig,
    pub(super) sessions: SessionStore,
}

impl axum::extract::FromRef<AppState> for CollectionRouteState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            catalog: state.catalog.clone(),
            catalog_scan: state.catalog_scan.clone(),
            registry_config: state.registry_config.clone(),
            sessions: state.sessions.clone(),
        }
    }
}

impl CollectionRouteState {
    fn catalog_access(&self) -> CatalogAccess<'_> {
        CatalogAccess::new(
            &self.catalog,
            &self.catalog_scan,
            &self.registry_config,
            &self.sessions,
        )
    }

    pub(super) fn collection_catalog(&self) -> Result<CollectionCatalog, CanonicalApiError> {
        self.catalog_access().collections()
    }

    pub(super) fn resolve_dataset(&self, locator: &str) -> Result<PathBuf, CanonicalApiError> {
        self.catalog_access().resolve_dataset(locator)
    }

    pub(super) fn resolve_features(&self, locator: &str) -> Result<PathBuf, CanonicalApiError> {
        self.catalog_access().resolve_features(locator)
    }
}

#[derive(Clone)]
pub(super) struct AnnotationSnapshotRouteState {
    catalog: CatalogSnapshotStore,
    catalog_scan: CatalogScanCoordinator,
    registry_config: RegistryConfig,
    pub(super) sessions: SessionStore,
    pub(super) annotation_snapshots: AnnotationSnapshotStore,
    pub(super) sam_masks: SamMaskStore,
    pub(super) auth: AuthStore,
}

#[derive(Clone)]
pub(super) struct SavedViewRouteState {
    catalog: CatalogSnapshotStore,
    catalog_scan: CatalogScanCoordinator,
    registry_config: RegistryConfig,
    pub(super) sessions: SessionStore,
    pub(super) auth: AuthStore,
    pub(super) annotations: AnnotationStore,
    pub(super) features: FeatureStore,
    pub(super) movies: MovieStore,
    pub(super) views: ViewStore,
}

impl axum::extract::FromRef<AppState> for SavedViewRouteState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            catalog: state.catalog.clone(),
            catalog_scan: state.catalog_scan.clone(),
            registry_config: state.registry_config.clone(),
            sessions: state.sessions.clone(),
            auth: state.auth.clone(),
            annotations: state.annotations.clone(),
            features: state.features.clone(),
            movies: state.movies.clone(),
            views: state.views.clone(),
        }
    }
}

impl SavedViewRouteState {
    fn catalog_access(&self) -> CatalogAccess<'_> {
        CatalogAccess::new(
            &self.catalog,
            &self.catalog_scan,
            &self.registry_config,
            &self.sessions,
        )
    }

    pub(super) fn catalog_snapshot(&self) -> Result<Arc<LiveCatalogSnapshot>, CanonicalApiError> {
        self.catalog_access().snapshot()
    }

    pub(super) fn resolve_dataset(&self, locator: &str) -> Result<PathBuf, CanonicalApiError> {
        self.catalog_access().resolve_dataset(locator)
    }

    pub(super) fn resolve_features(&self, locator: &str) -> Result<PathBuf, CanonicalApiError> {
        self.catalog_access().resolve_features(locator)
    }
}

impl axum::extract::FromRef<AppState> for AnnotationSnapshotRouteState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            catalog: state.catalog.clone(),
            catalog_scan: state.catalog_scan.clone(),
            registry_config: state.registry_config.clone(),
            sessions: state.sessions.clone(),
            annotation_snapshots: state.annotation_snapshots.clone(),
            sam_masks: state.sam_masks.clone(),
            auth: state.auth.clone(),
        }
    }
}

impl AnnotationSnapshotRouteState {
    fn catalog_access(&self) -> CatalogAccess<'_> {
        CatalogAccess::new(
            &self.catalog,
            &self.catalog_scan,
            &self.registry_config,
            &self.sessions,
        )
    }

    pub(super) fn resolve_dataset(&self, locator: &str) -> Result<PathBuf, CanonicalApiError> {
        self.catalog_access().resolve_dataset(locator)
    }
}

impl AppState {
    fn catalog_access(&self) -> CatalogAccess<'_> {
        CatalogAccess::new(
            &self.catalog,
            &self.catalog_scan,
            &self.registry_config,
            &self.sessions,
        )
    }

    pub(super) fn catalog_snapshot(&self) -> Result<Arc<LiveCatalogSnapshot>, CanonicalApiError> {
        self.catalog_access().snapshot()
    }

    pub(super) fn install_catalog(
        &self,
        snapshot: LiveCatalogSnapshot,
    ) -> Result<(), CanonicalApiError> {
        self.catalog_access().install(snapshot)
    }

    pub(super) fn collection_catalog(&self) -> Result<CollectionCatalog, CanonicalApiError> {
        self.catalog_access().collections()
    }

    pub(super) fn resolve_canonical_dataset_record(
        &self,
        locator: impl AsRef<str>,
    ) -> Result<(newvolim_protocol::CanonicalDatasetId, String, PathBuf), CanonicalApiError> {
        self.catalog_access()
            .resolve_canonical_dataset_record(locator)
    }

    pub(super) fn resolve_dataset_record(
        &self,
        locator: impl AsRef<str>,
    ) -> Result<(newvolim_protocol::DatasetId, String, PathBuf), CanonicalApiError> {
        self.catalog_access().resolve_dataset_record(locator)
    }

    pub(super) fn resolve_dataset(
        &self,
        locator: impl AsRef<str>,
    ) -> Result<PathBuf, CanonicalApiError> {
        self.catalog_access().resolve_dataset(locator)
    }

    pub(super) fn resolve_features(
        &self,
        locator: impl AsRef<str>,
    ) -> Result<PathBuf, CanonicalApiError> {
        self.catalog_access().resolve_features(locator)
    }

    pub(super) fn dataset_list(&self) -> Result<newvolim_protocol::DatasetList, CanonicalApiError> {
        self.catalog_access().dataset_list()
    }
}
