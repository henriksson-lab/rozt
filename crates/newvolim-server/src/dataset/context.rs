//! Dataset-scoped route capabilities.
//!
//! Axum extracts these bundles instead of the server composition root. Each bundle contains the
//! canonical dataset resolver plus only the application authority used by that route family.

use std::{path::PathBuf, sync::Arc};

use crate::{
    annotation_store::owner::AnnotationStore,
    app_state::AppState,
    catalog::{
        config::RegistryConfig,
        coordinator::CatalogScanCoordinator,
        model::LiveCatalogSnapshot,
        service::{CatalogAccess, CatalogSnapshotStore},
    },
    features::store::FeatureStore,
    http::error::CanonicalApiError,
    jobs::store::owner::JobStore,
    session_store::SessionStore,
};

#[derive(Clone)]
pub(super) struct DatasetResolver {
    catalog: CatalogSnapshotStore,
    catalog_scan: CatalogScanCoordinator,
    registry_config: RegistryConfig,
    sessions: SessionStore,
}

impl DatasetResolver {
    fn from_app(state: &AppState) -> Self {
        Self {
            catalog: state.catalog.clone(),
            catalog_scan: state.catalog_scan.clone(),
            registry_config: state.registry_config.clone(),
            sessions: state.sessions.clone(),
        }
    }

    fn catalog(&self) -> CatalogAccess<'_> {
        CatalogAccess::new(
            &self.catalog,
            &self.catalog_scan,
            &self.registry_config,
            &self.sessions,
        )
    }

    pub(super) fn sessions(&self) -> SessionStore {
        self.sessions.clone()
    }

    pub(super) fn catalog_snapshot(&self) -> Result<Arc<LiveCatalogSnapshot>, CanonicalApiError> {
        self.catalog().snapshot()
    }

    pub(super) fn resolve_dataset(&self, locator: &str) -> Result<PathBuf, CanonicalApiError> {
        self.catalog().resolve_dataset(locator)
    }

    pub(super) fn resolve_features(&self, locator: &str) -> Result<PathBuf, CanonicalApiError> {
        self.catalog().resolve_features(locator)
    }

    pub(super) fn resolve_canonical_dataset_record(
        &self,
        locator: &str,
    ) -> Result<(newvolim_protocol::CanonicalDatasetId, String, PathBuf), CanonicalApiError> {
        self.catalog().resolve_canonical_dataset_record(locator)
    }
}

#[derive(Clone)]
pub(super) struct DatasetFeatureRouteState {
    pub(super) resolver: DatasetResolver,
    pub(super) features: FeatureStore,
}

#[derive(Clone)]
pub(super) struct DatasetLabelRouteState {
    pub(super) resolver: DatasetResolver,
    pub(super) features: FeatureStore,
    pub(super) jobs: JobStore,
}

impl axum::extract::FromRef<AppState> for DatasetLabelRouteState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            resolver: DatasetResolver::from_app(state),
            features: state.features.clone(),
            jobs: state.jobs.clone(),
        }
    }
}

#[derive(Clone)]
pub(super) struct DatasetGatingRouteState {
    pub(super) resolver: DatasetResolver,
    pub(super) features: FeatureStore,
    pub(super) jobs: JobStore,
}

impl axum::extract::FromRef<AppState> for DatasetGatingRouteState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            resolver: DatasetResolver::from_app(state),
            features: state.features.clone(),
            jobs: state.jobs.clone(),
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
pub(super) struct DatasetAnnotationRouteState {
    pub(super) resolver: DatasetResolver,
    pub(super) annotations: AnnotationStore,
    pub(super) features: FeatureStore,
}

impl axum::extract::FromRef<AppState> for DatasetAnnotationRouteState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            resolver: DatasetResolver::from_app(state),
            annotations: state.annotations.clone(),
            features: state.features.clone(),
        }
    }
}

#[derive(Clone)]
pub(super) struct DatasetImageGroupRouteState {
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
pub(super) struct DatasetProofreadingRouteState {
    pub(super) resolver: DatasetResolver,
    pub(super) features: FeatureStore,
    pub(super) jobs: JobStore,
}

impl axum::extract::FromRef<AppState> for DatasetProofreadingRouteState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            resolver: DatasetResolver::from_app(state),
            features: state.features.clone(),
            jobs: state.jobs.clone(),
        }
    }
}

#[derive(Clone)]
pub(super) struct DatasetSessionRouteState {
    pub(super) resolver: DatasetResolver,
    pub(super) jobs: JobStore,
}

impl axum::extract::FromRef<AppState> for DatasetSessionRouteState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            resolver: DatasetResolver::from_app(state),
            jobs: state.jobs.clone(),
        }
    }
}
