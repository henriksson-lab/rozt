use newvolim_protocol::{
    CatalogScanMode, CatalogScanStatus, CollectionManifest, DatasetVersion, PlateDetail,
};

use crate::jobs::repository::domain::DatasetPublication;

#[derive(Clone)]
pub(crate) struct CatalogPublisher {
    commands: std::sync::Arc<dyn CatalogCommandPort>,
}

pub(super) type CatalogCommandFuture<T> = std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<T, CatalogCommandError>> + Send + 'static>,
>;

/// Application boundary for catalog mutations. Implementations adapt storage and transport
/// infrastructure, while callers and the service exchange only catalog commands and domain errors.
pub(super) trait CatalogCommandPort: Send + Sync {
    fn rescan(
        &self,
        invalidate_features: bool,
        full_audit: bool,
        mode: CatalogScanMode,
    ) -> CatalogCommandFuture<CatalogScanStatus>;
    fn publish(&self, publication: DatasetPublication) -> CatalogCommandFuture<CatalogScanStatus>;
    fn invalidate_dataset(&self, dataset: String) -> CatalogCommandFuture<DatasetVersion>;
    fn refresh_dataset_metadata(&self) -> CatalogCommandFuture<()>;
    fn plate_detail(&self, id: String) -> CatalogCommandFuture<Option<PlateDetail>>;
    fn schedule_rescan(&self, full: bool) -> CatalogCommandFuture<CatalogScanStatus>;
    fn refresh_collection(
        &self,
        id: newvolim_protocol::CollectionId,
    ) -> CatalogCommandFuture<Option<CollectionManifest>>;
}

#[derive(Clone, Copy, Debug)]
pub(super) enum CatalogCommandErrorKind {
    Invalid,
    NotFound,
    Conflict,
    Internal,
}

#[derive(Debug)]
pub(crate) struct CatalogCommandError {
    kind: CatalogCommandErrorKind,
    message: String,
}

impl CatalogCommandError {
    pub(super) fn new(kind: CatalogCommandErrorKind, message: String) -> Self {
        Self { kind, message }
    }

    pub(super) fn kind(&self) -> CatalogCommandErrorKind {
        self.kind
    }

    pub(crate) fn into_message(self) -> String {
        self.message
    }
}

impl From<(CatalogCommandErrorKind, String)> for CatalogCommandError {
    fn from((kind, message): (CatalogCommandErrorKind, String)) -> Self {
        Self::new(kind, message)
    }
}

impl CatalogPublisher {
    pub(super) fn new(commands: std::sync::Arc<dyn CatalogCommandPort>) -> Self {
        Self { commands }
    }

    pub(crate) async fn rescan_now(
        self,
        invalidate_features: bool,
        full_audit: bool,
        mode: CatalogScanMode,
    ) -> Result<CatalogScanStatus, CatalogCommandError> {
        self.commands
            .rescan(invalidate_features, full_audit, mode)
            .await
    }

    pub(crate) async fn publish(
        self,
        publication: DatasetPublication,
    ) -> Result<CatalogScanStatus, CatalogCommandError> {
        self.commands.publish(publication).await
    }

    pub(crate) async fn invalidate_dataset(
        &self,
        dataset: String,
    ) -> Result<DatasetVersion, CatalogCommandError> {
        self.commands.invalidate_dataset(dataset).await
    }

    pub(crate) async fn refresh_dataset_metadata(&self) -> Result<(), CatalogCommandError> {
        self.commands.refresh_dataset_metadata().await
    }

    pub(crate) async fn plate_detail(
        &self,
        id: String,
    ) -> Result<Option<PlateDetail>, CatalogCommandError> {
        self.commands.plate_detail(id).await
    }

    pub(crate) async fn schedule_rescan(
        &self,
        full: bool,
    ) -> Result<CatalogScanStatus, CatalogCommandError> {
        self.commands.schedule_rescan(full).await
    }

    pub(crate) async fn refresh_collection(
        &self,
        id: newvolim_protocol::CollectionId,
    ) -> Result<Option<CollectionManifest>, CatalogCommandError> {
        self.commands.refresh_collection(id).await
    }
}
