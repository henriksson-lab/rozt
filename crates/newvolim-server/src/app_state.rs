//! Application state and immutable service wiring.

use std::{
    path::PathBuf,
    sync::{atomic::AtomicU64, Arc},
};

use tokio::sync::mpsc;

use crate::{
    annotation_snapshot_store::AnnotationSnapshotStore,
    annotation_store::owner::AnnotationStore,
    auth_store::{AuditEventStore, AuthStore, AuthenticationService, LoginWorkLimiter},
    catalog::{
        application::CatalogPublisher,
        config::RegistryConfig,
        coordinator::CatalogScanCoordinator,
        model::LiveCatalogSnapshot,
        service::{CatalogAccessError, CatalogQuery, CatalogSnapshotStore},
    },
    collections::store::CollectionCatalog,
    features::store::FeatureStore,
    jobs::store::owner::JobStore,
    model_catalog::ModelCatalog,
    movie_store::MovieStore,
    render::{dispatcher::model::RenderDispatchCommand, source_chunks::SourceChunkService},
    sam_mask_store::SamMaskStore,
    server_services::BlockingWorkLimiter,
    session_store::SessionStore,
    upload_store::UploadStore,
    views::store::ViewStore,
};

#[derive(Clone)]
pub(super) struct AppState {
    /// Shared immutable catalog projection for all query-only consumers.
    #[cfg(not(test))]
    pub(super) catalog_query: CatalogQuery,
    #[cfg(not(test))]
    pub(super) catalog_publisher: CatalogPublisher,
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
    #[cfg(feature = "job-sam")]
    pub(super) sam: Option<crate::sam_worker::SamWorker>,
    pub(super) sam_masks: SamMaskStore,
    pub(super) annotation_snapshots: AnnotationSnapshotStore,
    pub(super) movies: MovieStore,
    pub(super) views: ViewStore,
    pub(super) search_status: crate::search_status::SearchStatusStore,
    pub(super) fittings: crate::fittings::FittingStore,
    pub(super) render_queue: mpsc::Sender<RenderDispatchCommand>,
    pub(super) source_chunks: SourceChunkService,
    pub(super) blocking_work: BlockingWorkLimiter,
    pub(super) next_session_id: Arc<AtomicU64>,
}

impl AppState {
    pub(super) fn catalog_query(&self) -> CatalogQuery {
        #[cfg(not(test))]
        {
            self.catalog_query.clone()
        }
        #[cfg(test)]
        {
            CatalogQuery::new(
                self.catalog.clone(),
                self.catalog_scan.clone(),
                self.registry_config.clone(),
                self.sessions.clone(),
            )
        }
    }

    pub(super) fn catalog_publisher(&self) -> CatalogPublisher {
        #[cfg(not(test))]
        {
            self.catalog_publisher.clone()
        }
        #[cfg(test)]
        {
            crate::catalog::command_adapter::CatalogCommandAdapter::publisher(
                crate::catalog::lifecycle::context::CatalogContext::new(
                    self.catalog.clone(),
                    self.catalog_scan.clone(),
                    self.registry_config.clone(),
                    self.sessions.clone(),
                    self.annotations.clone(),
                    self.features.clone(),
                ),
            )
        }
    }
}

impl axum::extract::FromRef<AppState> for crate::fittings::FittingStore {
    fn from_ref(state: &AppState) -> Self {
        state.fittings.clone()
    }
}

impl axum::extract::FromRef<AppState> for crate::search_status::SearchStatusStore {
    fn from_ref(state: &AppState) -> Self {
        state.search_status.clone()
    }
}

/// Authority available to catalog transports and catalog lifecycle commands.
///
/// This deliberately contains no jobs, uploads, authentication, model, SAM, movie, view, or
/// render authority. Catalog mutation needs annotation and feature stores only to reconcile
/// dataset-scoped sidecars when the immutable catalog generation changes.
#[derive(Clone)]
pub(super) struct CatalogRouteState {
    pub(super) query: CatalogQuery,
    pub(super) publisher: CatalogPublisher,
    pub(super) catalog_scan: CatalogScanCoordinator,
    pub(super) registry_config: RegistryConfig,
}

impl axum::extract::FromRef<AppState> for CatalogRouteState {
    fn from_ref(state: &AppState) -> Self {
        Self::from(state)
    }
}

impl From<&AppState> for CatalogRouteState {
    fn from(state: &AppState) -> Self {
        Self {
            query: state.catalog_query(),
            publisher: state.catalog_publisher(),
            catalog_scan: state.catalog_scan.clone(),
            registry_config: state.registry_config.clone(),
        }
    }
}

/// Query-only catalog transport state. It cannot publish or install a generation.
#[derive(Clone)]
pub(super) struct CatalogQueryRouteState {
    pub(super) query: CatalogQuery,
}

impl axum::extract::FromRef<AppState> for CatalogQueryRouteState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            query: state.catalog_query(),
        }
    }
}

impl CatalogQueryRouteState {
    pub(super) fn catalog_snapshot(&self) -> Result<Arc<LiveCatalogSnapshot>, CatalogAccessError> {
        self.query.snapshot()
    }

    pub(super) fn dataset_list(
        &self,
    ) -> Result<newvolim_protocol::DatasetList, CatalogAccessError> {
        self.query.dataset_list()
    }

    pub(super) fn dataset_list_for(
        &self,
        locator: impl AsRef<str>,
    ) -> Result<newvolim_protocol::DatasetList, CatalogAccessError> {
        self.query.dataset_list_for(locator)
    }

    pub(super) fn resolve_source_revision(
        &self,
        locator: impl AsRef<str>,
    ) -> Result<String, CatalogAccessError> {
        self.query.resolve_source_revision(locator)
    }
}

impl CatalogRouteState {
    pub(super) fn catalog_snapshot(&self) -> Result<Arc<LiveCatalogSnapshot>, CatalogAccessError> {
        self.query.snapshot()
    }

    pub(super) fn collection_catalog(&self) -> Result<CollectionCatalog, CatalogAccessError> {
        self.query.collections()
    }

    pub(super) fn dataset_list(
        &self,
    ) -> Result<newvolim_protocol::DatasetList, CatalogAccessError> {
        self.query.dataset_list()
    }
}

#[derive(Clone)]
pub(super) struct AuthRouteState {
    pub(super) authentication: AuthenticationService,
    pub(super) login_work: LoginWorkLimiter,
}

impl axum::extract::FromRef<AppState> for AuthRouteState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            authentication: state.auth.authentication(),
            login_work: state.auth.login_work_limiter(),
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
    query: CatalogQuery,
    pub(super) sessions: SessionStore,
}

impl axum::extract::FromRef<AppState> for CollectionRouteState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            query: state.catalog_query(),
            sessions: state.sessions.clone(),
        }
    }
}

impl CollectionRouteState {
    pub(super) fn collection_catalog(&self) -> Result<CollectionCatalog, CatalogAccessError> {
        self.query.collections()
    }

    pub(super) fn resolve_dataset(&self, locator: &str) -> Result<PathBuf, CatalogAccessError> {
        self.query.resolve_dataset(locator)
    }

    pub(super) fn resolve_features(&self, locator: &str) -> Result<PathBuf, CatalogAccessError> {
        self.query.resolve_features(locator)
    }
}

#[derive(Clone)]
pub(super) struct AnnotationSnapshotRouteState {
    query: CatalogQuery,
    pub(super) sessions: SessionStore,
    pub(super) annotation_snapshots: AnnotationSnapshotStore,
    pub(super) sam_masks: SamMaskStore,
    pub(super) audit: AuditEventStore,
}

#[derive(Clone)]
pub(super) struct SavedViewRouteState {
    query: CatalogQuery,
    pub(super) sessions: SessionStore,
    pub(super) audit: AuditEventStore,
    pub(super) annotations: AnnotationStore,
    pub(super) features: FeatureStore,
    pub(super) movies: MovieStore,
    pub(super) views: ViewStore,
}

impl axum::extract::FromRef<AppState> for SavedViewRouteState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            query: state.catalog_query(),
            sessions: state.sessions.clone(),
            audit: state.auth.audit_events(),
            annotations: state.annotations.clone(),
            features: state.features.clone(),
            movies: state.movies.clone(),
            views: state.views.clone(),
        }
    }
}

impl SavedViewRouteState {
    pub(super) fn catalog_snapshot(&self) -> Result<Arc<LiveCatalogSnapshot>, CatalogAccessError> {
        self.query.snapshot()
    }

    pub(super) fn resolve_dataset(&self, locator: &str) -> Result<PathBuf, CatalogAccessError> {
        self.query.resolve_dataset(locator)
    }

    pub(super) fn resolve_features(&self, locator: &str) -> Result<PathBuf, CatalogAccessError> {
        self.query.resolve_features(locator)
    }
}

impl axum::extract::FromRef<AppState> for AnnotationSnapshotRouteState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            query: state.catalog_query(),
            sessions: state.sessions.clone(),
            annotation_snapshots: state.annotation_snapshots.clone(),
            sam_masks: state.sam_masks.clone(),
            audit: state.auth.audit_events(),
        }
    }
}

impl AnnotationSnapshotRouteState {
    pub(super) fn resolve_dataset(&self, locator: &str) -> Result<PathBuf, CatalogAccessError> {
        self.query.resolve_dataset(locator)
    }
}
