use axum::{
    body::Bytes,
    extract::{Extension, Path as AxumPath, Query, State},
    http::StatusCode,
    Json,
};
use newvolim_protocol::{UploadCreateRequest, UploadSessionSummary};

use crate::{
    auth_store::Identity, http::error::CanonicalApiError,
    jobs::application::context::JobApplicationContext, server_services::bounded_storage,
};

pub(crate) async fn create_upload(
    State(state): State<JobApplicationContext>,
    Extension(identity): Extension<Identity>,
    Json(request): Json<UploadCreateRequest>,
) -> Result<(StatusCode, Json<UploadSessionSummary>), CanonicalApiError> {
    let uploads = state.uploads.clone();
    let owner = identity.0;
    bounded_storage(move || uploads.create(&owner, request))
        .await
        .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?
        .map(|upload| (StatusCode::CREATED, Json(upload)))
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(crate) async fn get_upload(
    State(state): State<JobApplicationContext>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::UploadPath>,
) -> Result<Json<UploadSessionSummary>, CanonicalApiError> {
    let id = path.id;
    let uploads = state.uploads.clone();
    let owner = identity.0;
    bounded_storage(move || uploads.status(&id, &owner))
        .await
        .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::NOT_FOUND, message))
}

pub(crate) async fn append_upload(
    State(state): State<JobApplicationContext>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::UploadChunkPath>,
    Query(query): Query<newvolim_api_contracts::endpoints::UploadOffsetQuery>,
    bytes: Bytes,
) -> Result<Json<UploadSessionSummary>, CanonicalApiError> {
    let newvolim_api_contracts::endpoints::UploadChunkPath { id, index } = path;
    let uploads = state.uploads.clone();
    let owner = identity.0;
    bounded_storage(move || uploads.append(&id, &owner, index, query.offset, &bytes))
        .await
        .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::CONFLICT, message))
}

pub(crate) async fn complete_upload(
    State(state): State<JobApplicationContext>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::UploadPath>,
) -> Result<Json<UploadSessionSummary>, CanonicalApiError> {
    let id = path.id;
    let uploads = state.uploads.clone();
    let owner = identity.0;
    bounded_storage(move || uploads.complete(&id, &owner))
        .await
        .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::CONFLICT, message))
}

pub(crate) async fn delete_upload(
    State(state): State<JobApplicationContext>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::UploadPath>,
) -> Result<StatusCode, CanonicalApiError> {
    let id = path.id;
    let uploads = state.uploads.clone();
    let owner = identity.0;
    bounded_storage(move || uploads.remove(&id, &owner))
        .await
        .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}
