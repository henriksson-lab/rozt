//! HTTP transport for fittings.

use axum::{
    extract::{Path as AxumPath, Query, State},
    http::StatusCode,
    Json,
};
use newvolim_api_contracts::domains::fittings::{
    ArrangementListQuery, FittingGetQuery, FittingListQuery, FittingPartPath, FittingPath, FittingWriteQuery,
};
use newvolim_fitting::{
    api::{ArrangementList, FittingList, WriteReceipt},
    Arrangement, Fitting, LinkSet,
};

use super::store::{FittingError, FittingStore};
use crate::{http::error::CanonicalApiError, server_services::scoped_blocking};

impl From<FittingError> for CanonicalApiError {
    fn from(error: FittingError) -> Self {
        let status = match &error {
            FittingError::NotFound(_) => StatusCode::NOT_FOUND,
            FittingError::Invalid(_) => StatusCode::BAD_REQUEST,
            FittingError::Conflict(_) => StatusCode::CONFLICT,
            FittingError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        CanonicalApiError::new(status, error.to_string())
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, FittingError> + Send + 'static,
) -> Result<T, CanonicalApiError> {
    scoped_blocking(work)
        .await
        .map_err(|error| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, format!("fitting work stopped: {error}")))?
        .map_err(CanonicalApiError::from)
}

pub(crate) async fn list_fittings(
    State(store): State<FittingStore>,
    Query(query): Query<FittingListQuery>,
) -> Result<Json<FittingList>, CanonicalApiError> {
    blocking(move || store.list(query.dataset.as_deref(), query.search.as_deref())).await.map(Json)
}

pub(crate) async fn get_fitting(
    State(store): State<FittingStore>,
    AxumPath(path): AxumPath<FittingPath>,
    Query(query): Query<FittingGetQuery>,
) -> Result<Json<Fitting>, CanonicalApiError> {
    blocking(move || store.get(&path.id, query.revision).map(|f| (*f).clone())).await.map(Json)
}

pub(crate) async fn put_fitting(
    State(store): State<FittingStore>,
    AxumPath(path): AxumPath<FittingPath>,
    Query(query): Query<FittingWriteQuery>,
    Json(fitting): Json<Fitting>,
) -> Result<Json<WriteReceipt>, CanonicalApiError> {
    blocking(move || store.put(&path.id, query.expected_revision, fitting)).await.map(Json)
}

pub(crate) async fn list_arrangements(
    State(store): State<FittingStore>,
    AxumPath(path): AxumPath<FittingPath>,
    Query(query): Query<ArrangementListQuery>,
) -> Result<Json<ArrangementList>, CanonicalApiError> {
    blocking(move || store.arrangements(&path.id, query.author)).await.map(Json)
}

pub(crate) async fn put_arrangement(
    State(store): State<FittingStore>,
    AxumPath(path): AxumPath<FittingPartPath>,
    Query(query): Query<FittingWriteQuery>,
    Json(arrangement): Json<Arrangement>,
) -> Result<Json<WriteReceipt>, CanonicalApiError> {
    blocking(move || store.put_arrangement(&path.id, &path.part, query.expected_revision, arrangement))
        .await
        .map(Json)
}

pub(crate) async fn delete_arrangement(
    State(store): State<FittingStore>,
    AxumPath(path): AxumPath<FittingPartPath>,
    Query(query): Query<FittingWriteQuery>,
) -> Result<Json<WriteReceipt>, CanonicalApiError> {
    blocking(move || store.delete_arrangement(&path.id, &path.part, query.expected_revision)).await.map(Json)
}

pub(crate) async fn put_link_set(
    State(store): State<FittingStore>,
    AxumPath(path): AxumPath<FittingPartPath>,
    Query(query): Query<FittingWriteQuery>,
    Json(set): Json<LinkSet>,
) -> Result<Json<WriteReceipt>, CanonicalApiError> {
    blocking(move || store.put_link_set(&path.id, &path.part, query.expected_revision, set)).await.map(Json)
}

pub(crate) async fn delete_link_set(
    State(store): State<FittingStore>,
    AxumPath(path): AxumPath<FittingPartPath>,
    Query(query): Query<FittingWriteQuery>,
) -> Result<Json<WriteReceipt>, CanonicalApiError> {
    blocking(move || store.delete_link_set(&path.id, &path.part, query.expected_revision)).await.map(Json)
}
