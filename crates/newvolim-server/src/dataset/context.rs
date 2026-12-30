//! Dataset-scoped route capabilities.
//!
//! Axum extracts these bundles instead of the server composition root. Each bundle contains the
//! canonical dataset resolver plus only the application authority used by that route family.

use std::{path::PathBuf, sync::Arc};

use crate::{
    annotation_store::owner::AnnotationStore,
    app_state::AppState,
    catalog::{
        model::LiveCatalogSnapshot,
        service::{CatalogAccessError, CatalogQuery},
    },
    features::store::FeatureStore,
    jobs::dataset_capabilities::{DatasetChangePublisher, DatasetReadLeaseService},
    render::source_chunks::SourceChunkService,
    session_store::SessionStore,
};

#[derive(Clone)]
pub(crate) struct DatasetResolver {
    query: CatalogQuery,
    sessions: SessionStore,
}

impl DatasetResolver {
    fn from_app(state: &AppState) -> Self {
        Self {
            query: state.catalog_query(),
            sessions: state.sessions.clone(),
        }
    }

    pub(super) fn local_source_roots(&self) -> &[PathBuf] {
        self.query.local_source_roots()
    }

    pub(super) fn sessions(&self) -> SessionStore {
        self.sessions.clone()
    }

    pub(super) fn catalog_snapshot(&self) -> Result<Arc<LiveCatalogSnapshot>, CatalogAccessError> {
        self.query.snapshot()
    }

    pub(super) fn resolve_dataset(&self, locator: &str) -> Result<PathBuf, CatalogAccessError> {
        self.query.resolve_dataset(locator)
    }

    pub(super) fn resolve_source_revision(
        &self,
        locator: &str,
    ) -> Result<String, CatalogAccessError> {
        self.query.resolve_source_revision(locator)
    }

    pub(super) fn resolve_features(&self, locator: &str) -> Result<PathBuf, CatalogAccessError> {
        self.query.resolve_features(locator)
    }

    pub(super) fn resolve_canonical_dataset_record(
        &self,
        locator: &str,
    ) -> Result<(newvolim_protocol::CanonicalDatasetId, String, PathBuf), CatalogAccessError> {
        self.query.resolve_canonical_dataset_record(locator)
    }
}

#[derive(Clone)]
pub(crate) struct DatasetFeatureRouteState {
    pub(super) resolver: DatasetResolver,
    pub(super) features: FeatureStore,
}

#[derive(Clone)]
pub(crate) struct DatasetLabelRouteState {
    pub(super) resolver: DatasetResolver,
    pub(super) features: FeatureStore,
    pub(super) dataset_reads: DatasetReadLeaseService,
}

impl axum::extract::FromRef<AppState> for DatasetLabelRouteState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            resolver: DatasetResolver::from_app(state),
            features: state.features.clone(),
            dataset_reads: state.jobs.dataset_read_leases(),
        }
    }
}

#[derive(Clone)]
pub(crate) struct DatasetGatingRouteState {
    pub(super) resolver: DatasetResolver,
    pub(super) features: FeatureStore,
    pub(super) dataset_changes: DatasetChangePublisher,
}

impl axum::extract::FromRef<AppState> for DatasetGatingRouteState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            resolver: DatasetResolver::from_app(state),
            features: state.features.clone(),
            dataset_changes: state.jobs.dataset_changes(),
        }
    }
}

impl axum::extract::FromRef<AppState> for DatasetFeatureRouteState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            resolver: DatasetResolver::from_app(state),
            features: state.features.clone(),
        }
    }
}

#[derive(Clone)]
pub(crate) struct DatasetAnnotationRouteState {
    pub(super) resolver: DatasetResolver,
    pub(super) annotations: AnnotationStore,
}

impl axum::extract::FromRef<AppState> for DatasetAnnotationRouteState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            resolver: DatasetResolver::from_app(state),
            annotations: state.annotations.clone(),
        }
    }
}

#[derive(Clone)]
pub(crate) struct DatasetImageGroupRouteState {
    pub(super) resolver: DatasetResolver,
    pub(super) features: FeatureStore,
}

impl axum::extract::FromRef<AppState> for DatasetImageGroupRouteState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            resolver: DatasetResolver::from_app(state),
            features: state.features.clone(),
        }
    }
}

#[derive(Clone)]
pub(crate) struct DatasetProofreadingRouteState {
    pub(super) resolver: DatasetResolver,
    pub(super) features: FeatureStore,
    pub(super) dataset_changes: DatasetChangePublisher,
}

impl axum::extract::FromRef<AppState> for DatasetProofreadingRouteState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            resolver: DatasetResolver::from_app(state),
            features: state.features.clone(),
            dataset_changes: state.jobs.dataset_changes(),
        }
    }
}

#[derive(Clone)]
pub(crate) struct DatasetSessionRouteState {
    pub(super) resolver: DatasetResolver,
    pub(super) dataset_reads: DatasetReadLeaseService,
    pub(super) source_chunks: SourceChunkService,
}

impl axum::extract::FromRef<AppState> for DatasetSessionRouteState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            resolver: DatasetResolver::from_app(state),
            dataset_reads: state.jobs.dataset_read_leases(),
            source_chunks: state.source_chunks.clone(),
        }
    }
}
