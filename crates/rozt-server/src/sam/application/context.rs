//! Narrow dependencies required by SAM application services.

use super::SamError;
use crate::{
    auth_store::AuditEventStore, catalog::service::CatalogQuery, features::store::FeatureStore,
    model_catalog::ModelCatalog, sam_mask_store::SamMaskStore, sam_worker::SamWorker,
    session_store::SessionStore,
};
use std::path::PathBuf;

#[derive(Clone)]
pub(crate) struct SamContext {
    catalog: CatalogQuery,
    pub(crate) sessions: SessionStore,
    pub(crate) features: FeatureStore,
    pub(crate) audit: AuditEventStore,
    pub(crate) model_catalog: ModelCatalog,
    pub(crate) worker: Option<SamWorker>,
    pub(crate) masks: SamMaskStore,
}

impl SamContext {
    pub(crate) fn new(
        catalog: CatalogQuery,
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
        self.catalog
            .resolve_dataset(locator)
            .map_err(|error| match error.kind {
                crate::catalog::service::CatalogAccessErrorKind::NotFound => {
                    SamError::not_found(error.into_message())
                }
                crate::catalog::service::CatalogAccessErrorKind::Internal => {
                    SamError::internal(error.into_message())
                }
            })
    }
}
