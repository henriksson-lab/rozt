//! Narrow dependencies required by SAM application services.

use super::SamError;
use crate::{
    auth_store::AuditEventStore, catalog::service::CatalogSnapshotStore,
    features::store::FeatureStore, model_catalog::ModelCatalog, sam_mask_store::SamMaskStore,
    sam_worker::SamWorker, session_store::SessionStore,
};
use std::path::PathBuf;

#[derive(Clone)]
pub(crate) struct SamContext {
    catalog: CatalogSnapshotStore,
    pub(crate) sessions: SessionStore,
    pub(crate) features: FeatureStore,
    pub(crate) audit: AuditEventStore,
    pub(crate) model_catalog: ModelCatalog,
    pub(crate) worker: Option<SamWorker>,
    pub(crate) masks: SamMaskStore,
}

impl SamContext {
    pub(crate) fn new(
        catalog: CatalogSnapshotStore,
        sessions: SessionStore,
        features: FeatureStore,
        audit: AuditEventStore,
        model_catalog: ModelCatalog,
        worker: Option<SamWorker>,
        masks: SamMaskStore,
    ) -> Self {
        Self {
            catalog,
            sessions,
            features,
            audit,
            model_catalog,
            worker,
            masks,
        }
    }

    pub(crate) fn resolve_dataset(&self, locator: &str) -> Result<PathBuf, SamError> {
        let snapshot = self
            .catalog
            .read()
            .map_err(|_| SamError::internal("catalog snapshot lock failed"))?;
        let qualified = locator
            .split_once("::")
            .and_then(|(source_id, dataset_id)| {
                let id = newvolim_protocol::CanonicalDatasetId::new(dataset_id.to_owned()).ok()?;
                snapshot
                    .entries
                    .iter()
                    .any(|entry| {
                        entry.source_id == source_id
                            && snapshot.identity.legacy_routes.get(&entry.name) == Some(&id)
                    })
                    .then_some(id)
            });
        let id = qualified
            .or_else(|| snapshot.identity.legacy_routes.get(locator).cloned())
            .or_else(|| {
                newvolim_protocol::CanonicalDatasetId::new(locator.to_owned())
                    .ok()
                    .filter(|id| snapshot.identity.by_id.contains_key(id))
            })
            .ok_or_else(|| {
                SamError::not_found("unknown configured dataset identity or legacy name")
            })?;
        snapshot
            .identity
            .by_id
            .get(&id)
            .map(|(_, image_root, _)| image_root.clone())
            .ok_or_else(|| SamError::not_found("unknown configured dataset identity"))
    }
}
