use axum::{
    body::Bytes,
    extract::{Extension, Path as AxumPath, Query, State},
    http::StatusCode,
    Json,
};
use newvolim_protocol::{UploadCreateRequest, UploadSessionSummary};

use crate::{
    auth_store::Identity,
    http::error::CanonicalApiError,
    jobs::application::uploads::{self, UploadApplicationContext, UploadError, UploadErrorKind},
};

pub(crate) async fn create_upload(
    State(state): State<UploadApplicationContext>,
    Extension(identity): Extension<Identity>,
    Json(request): Json<UploadCreateRequest>,
) -> Result<(StatusCode, Json<UploadSessionSummary>), CanonicalApiError> {
    uploads::create(state, identity.0, request)
        .await
        .map(|upload| (StatusCode::CREATED, Json(upload)))
        .map_err(upload_error_to_api)
}

pub(crate) async fn get_upload(
    State(state): State<UploadApplicationContext>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::domains::jobs::UploadPath>,
) -> Result<Json<UploadSessionSummary>, CanonicalApiError> {
    uploads::status(state, identity.0, path.id)
        .await
        .map(Json)
        .map_err(upload_error_to_api)
}

pub(crate) async fn append_upload(
    State(state): State<UploadApplicationContext>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::domains::jobs::UploadChunkPath>,
    Query(query): Query<newvolim_api_contracts::domains::jobs::UploadOffsetQuery>,
    bytes: Bytes,
) -> Result<Json<UploadSessionSummary>, CanonicalApiError> {
    let newvolim_api_contracts::domains::jobs::UploadChunkPath { id, index } = path;
    uploads::append(state, identity.0, id, index, query.offset, bytes)
        .await
        .map(Json)
        .map_err(upload_error_to_api)
}

pub(crate) async fn complete_upload(
    State(state): State<UploadApplicationContext>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::domains::jobs::UploadPath>,
) -> Result<Json<UploadSessionSummary>, CanonicalApiError> {
    uploads::complete(state, identity.0, path.id)
        .await
        .map(Json)
        .map_err(upload_error_to_api)
}

pub(crate) async fn delete_upload(
    State(state): State<UploadApplicationContext>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::domains::jobs::UploadPath>,
) -> Result<StatusCode, CanonicalApiError> {
    uploads::remove(state, identity.0, path.id)
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(upload_error_to_api)
}

fn upload_error_to_api(error: UploadError) -> CanonicalApiError {
    let status = match error.kind {
        UploadErrorKind::Invalid => StatusCode::BAD_REQUEST,
        UploadErrorKind::NotFound => StatusCode::NOT_FOUND,
        UploadErrorKind::Conflict => StatusCode::CONFLICT,
        UploadErrorKind::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
    };
    CanonicalApiError::new(status, error.message)
}
