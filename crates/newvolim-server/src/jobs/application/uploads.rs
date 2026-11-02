//! Typed upload commands. HTTP routes adapt transport values and map these errors only.

use bytes::Bytes;
use newvolim_protocol::{UploadCreateRequest, UploadSessionSummary};

use crate::{server_services::BlockingWorkLimiter, upload_store::UploadStore};

#[derive(Clone)]
pub(crate) struct UploadApplicationContext {
    uploads: UploadStore,
    blocking_work: BlockingWorkLimiter,
}

impl UploadApplicationContext {
    pub(crate) fn new(uploads: UploadStore, blocking_work: BlockingWorkLimiter) -> Self {
        Self {
            uploads,
            blocking_work,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum UploadErrorKind {
    Invalid,
    NotFound,
    Conflict,
    Unavailable,
}

#[derive(Debug)]
pub(crate) struct UploadError {
    pub(crate) kind: UploadErrorKind,
    pub(crate) message: String,
}

impl UploadError {
    fn new(kind: UploadErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

async fn durable<T: Send + 'static>(
    blocking_work: BlockingWorkLimiter,
    operation: impl FnOnce() -> Result<T, String> + Send + 'static,
    store_error: UploadErrorKind,
) -> Result<T, UploadError> {
    blocking_work
        .run(operation)
        .await
        .map_err(|message| UploadError::new(UploadErrorKind::Unavailable, message))?
        .map_err(|message| UploadError::new(store_error, message))
}

pub(crate) async fn create(
    state: UploadApplicationContext,
    owner: String,
    request: UploadCreateRequest,
) -> Result<UploadSessionSummary, UploadError> {
    let blocking_work = state.blocking_work.clone();
    durable(
        blocking_work,
        move || state.uploads.create(&owner, request),
        UploadErrorKind::Invalid,
    )
    .await
}

pub(crate) async fn status(
    state: UploadApplicationContext,
    owner: String,
    id: String,
) -> Result<UploadSessionSummary, UploadError> {
    let blocking_work = state.blocking_work.clone();
    durable(
        blocking_work,
        move || state.uploads.status(&id, &owner),
        UploadErrorKind::NotFound,
    )
    .await
}

pub(crate) async fn append(
    state: UploadApplicationContext,
    owner: String,
    id: String,
    index: usize,
    offset: u64,
    bytes: Bytes,
) -> Result<UploadSessionSummary, UploadError> {
    let blocking_work = state.blocking_work.clone();
    durable(
        blocking_work,
        move || state.uploads.append(&id, &owner, index, offset, &bytes),
        UploadErrorKind::Conflict,
    )
    .await
}

pub(crate) async fn complete(
    state: UploadApplicationContext,
    owner: String,
    id: String,
) -> Result<UploadSessionSummary, UploadError> {
    let blocking_work = state.blocking_work.clone();
    durable(
        blocking_work,
        move || state.uploads.complete(&id, &owner),
        UploadErrorKind::Conflict,
    )
    .await
}

pub(crate) async fn remove(
    state: UploadApplicationContext,
    owner: String,
    id: String,
) -> Result<(), UploadError> {
    let blocking_work = state.blocking_work.clone();
    durable(
        blocking_work,
        move || state.uploads.remove(&id, &owner),
        UploadErrorKind::Invalid,
    )
    .await
}
