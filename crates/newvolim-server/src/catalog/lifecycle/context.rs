//! Catalog scan, publication, restoration, and snapshot lifecycle ownership.

use std::sync::Arc;

use crate::annotation_store::owner::AnnotationStore;
use crate::app_state::CatalogRouteState;
use crate::catalog::application::{CatalogCommandError, CatalogCommandErrorKind};
use crate::catalog::coordinator::CatalogScanCoordinator;
use crate::catalog::identity_index::CatalogIdentityIndex;
use crate::catalog::service::CatalogSnapshotStore;
use crate::catalog::{config::RegistryConfig, model::LiveCatalogSnapshot};
use crate::features::store::FeatureStore;
use crate::session_store::SessionStore;

#[derive(Clone)]
pub(crate) struct CatalogContext {
    pub(super) catalog: CatalogSnapshotStore,
    pub(crate) catalog_scan: CatalogScanCoordinator,
    pub(crate) registry_config: RegistryConfig,
    pub(super) sessions: SessionStore,
    pub(super) annotations: AnnotationStore,
    pub(super) features: FeatureStore,
}

impl CatalogContext {
    pub(crate) fn from_state(state: &CatalogRouteState) -> Self {
        Self {
            catalog: state.catalog.clone(),
            catalog_scan: state.catalog_scan.clone(),
            registry_config: state.registry_config.clone(),
            sessions: state.sessions.clone(),
            annotations: state.annotations.clone(),
            features: state.features.clone(),
        }
    }

    pub(crate) fn snapshot(&self) -> Result<Arc<LiveCatalogSnapshot>, CatalogCommandError> {
        self.catalog
            .read()
            .map(|snapshot| snapshot.clone())
            .map_err(|_| {
                CatalogCommandError::new(
                    CatalogCommandErrorKind::Internal,
                    "catalog snapshot lock failed".into(),
                )
            })
    }

    pub(crate) fn install(
        &self,
        mut snapshot: LiveCatalogSnapshot,
    ) -> Result<(), CatalogCommandError> {
        snapshot.identity = CatalogIdentityIndex::build(&snapshot.datasets, &snapshot.overlays)
            .map_err(|message| {
                CatalogCommandError::new(CatalogCommandErrorKind::Internal, message)
            })?;
        *self.catalog.write().map_err(|_| {
            CatalogCommandError::new(
                CatalogCommandErrorKind::Internal,
                "catalog snapshot lock failed".into(),
            )
        })? = Arc::new(snapshot);
        Ok(())
    }
}
