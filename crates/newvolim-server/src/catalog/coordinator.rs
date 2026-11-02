use std::sync::{Arc, Mutex, RwLock};

use newvolim_protocol::CatalogScanStatus;

#[derive(Clone, Default)]
pub(crate) struct CatalogScanCoordinator {
    pub(crate) status: Arc<RwLock<CatalogScanStatus>>,
    /// Serializes filesystem publication. Readers keep using the preceding immutable maps while
    /// a worker holds this gate.
    pub(crate) gate: Arc<Mutex<()>>,
}

impl CatalogScanCoordinator {
    pub(crate) fn status(&self) -> CatalogScanStatus {
        self.status
            .read()
            .map(|status| status.clone())
            .unwrap_or_default()
    }

    pub(crate) fn initialize(&self, revision: u64, datasets: usize) {
        if let Ok(mut status) = self.status.write() {
            status.catalog_revision = revision;
            status.datasets = datasets as u64;
            status.phase = "idle".into();
        }
    }
}
