// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use super::*;

#[derive(Clone, Default)]
pub(super) struct CatalogScanCoordinator {
    pub(super) status: Arc<RwLock<CatalogScanStatus>>,
    /// Serializes filesystem publication. Readers keep using the preceding immutable maps while
    /// a worker holds this gate.
    pub(super) gate: Arc<Mutex<()>>,
}

impl CatalogScanCoordinator {
    pub(super) fn status(&self) -> CatalogScanStatus {
        self.status
            .read()
            .map(|status| status.clone())
            .unwrap_or_default()
    }

    pub(super) fn initialize(&self, revision: u64, datasets: usize) {
        if let Ok(mut status) = self.status.write() {
            status.catalog_revision = revision;
            status.datasets = datasets;
            status.phase = "idle".into();
        }
    }
}
