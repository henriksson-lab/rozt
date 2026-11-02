use newvolim_protocol::{
    CatalogCreateDirectoryRequest, CatalogDirectoryList, CatalogMoveDatasetsRequest,
    CatalogScanMode, CatalogScanStatus, DatasetList,
};

use crate::jobs::store::DatasetPublication;

#[derive(Clone)]
pub(crate) struct CatalogService {
    commands: std::sync::Arc<dyn CatalogCommandPort>,
}

pub(super) type CatalogCommandFuture<T> = std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<T, CatalogCommandError>> + Send + 'static>,
>;

/// Application boundary for catalog mutations. Implementations adapt storage and transport
/// infrastructure, while callers and the service exchange only catalog commands and domain errors.
pub(super) trait CatalogCommandPort: Send + Sync {
    fn create_directory(
        &self,
        request: CatalogCreateDirectoryRequest,
    ) -> CatalogCommandFuture<CatalogDirectoryList>;
    fn move_datasets(
        &self,
        request: CatalogMoveDatasetsRequest,
    ) -> CatalogCommandFuture<DatasetList>;
    fn rescan(
        &self,
        invalidate_features: bool,
        full_audit: bool,
        mode: CatalogScanMode,
    ) -> CatalogCommandFuture<CatalogScanStatus>;
    fn publish(&self, publication: DatasetPublication) -> CatalogCommandFuture<CatalogScanStatus>;
}

#[derive(Clone, Copy, Debug)]
pub(super) enum CatalogCommandErrorKind {
    Invalid,
    NotFound,
    Conflict,
    Unavailable,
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

impl CatalogService {
    pub(super) fn new(commands: std::sync::Arc<dyn CatalogCommandPort>) -> Self {
        Self { commands }
    }

    pub(crate) async fn create_directory(
        self,
        request: CatalogCreateDirectoryRequest,
    ) -> Result<CatalogDirectoryList, CatalogCommandError> {
        self.commands.create_directory(request).await
    }

    pub(crate) async fn move_datasets(
        self,
        request: CatalogMoveDatasetsRequest,
    ) -> Result<DatasetList, CatalogCommandError> {
        self.commands.move_datasets(request).await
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
}
