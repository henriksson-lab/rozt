//! HTTP transport for search status sources.

use axum::{
    extract::{Extension, Path as AxumPath, Query, State},
    http::StatusCode,
    Json,
};
use newvolim_api_contracts::endpoints::{SearchEventsQuery, SearchSnapshotQuery, SearchSourcePath};
use newvolim_search_status::api::{
    AnswerRequest, DecisionReceipt, EventPage, QuestionQueue, RegisterSourceRequest,
    SnapshotResponse, SourceList, SourceSummary, WithdrawRequest,
};

use super::store::{SearchStatusError, SearchStatusStore};
use crate::{
    auth_store::Identity, http::error::CanonicalApiError, server_services::scoped_blocking,
};

impl From<SearchStatusError> for CanonicalApiError {
    fn from(error: SearchStatusError) -> Self {
        let status = match &error {
            SearchStatusError::NotFound(_) => StatusCode::NOT_FOUND,
            SearchStatusError::Invalid(_) => StatusCode::BAD_REQUEST,
            SearchStatusError::Forbidden(_) => StatusCode::FORBIDDEN,
            SearchStatusError::Conflict(_) => StatusCode::CONFLICT,
            SearchStatusError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        CanonicalApiError::new(status, error.to_string())
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, SearchStatusError> + Send + 'static,
) -> Result<T, CanonicalApiError> {
    scoped_blocking(work)
        .await
        .map_err(|error| {
            CanonicalApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("search status read stopped: {error}"),
            )
        })?
        .map_err(CanonicalApiError::from)
}

pub(crate) async fn list_search_status_sources(
    State(store): State<SearchStatusStore>,
) -> Result<Json<SourceList>, CanonicalApiError> {
    blocking(move || store.list()).await.map(Json)
}

pub(crate) async fn register_search_status_source(
    State(store): State<SearchStatusStore>,
    Extension(_identity): Extension<Identity>,
    Json(request): Json<RegisterSourceRequest>,
) -> Result<(StatusCode, Json<SourceSummary>), CanonicalApiError> {
    blocking(move || store.register(request))
        .await
        .map(|s| (StatusCode::CREATED, Json(s)))
}

pub(crate) async fn get_search_status_snapshot(
    State(store): State<SearchStatusStore>,
    AxumPath(path): AxumPath<SearchSourcePath>,
    Query(query): Query<SearchSnapshotQuery>,
) -> Result<Json<SnapshotResponse>, CanonicalApiError> {
    blocking(move || store.snapshot(&path.id, query.run.as_deref()))
        .await
        .map(Json)
}

pub(crate) async fn get_search_status_events(
    State(store): State<SearchStatusStore>,
    AxumPath(path): AxumPath<SearchSourcePath>,
    Query(query): Query<SearchEventsQuery>,
) -> Result<Json<EventPage>, CanonicalApiError> {
    blocking(move || store.events(&path.id, &query.to_event_query()))
        .await
        .map(Json)
}

pub(crate) async fn get_search_status_questions(
    State(store): State<SearchStatusStore>,
    AxumPath(path): AxumPath<SearchSourcePath>,
) -> Result<Json<QuestionQueue>, CanonicalApiError> {
    blocking(move || store.questions(&path.id)).await.map(Json)
}

pub(crate) async fn answer_search_status_question(
    State(store): State<SearchStatusStore>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<SearchSourcePath>,
    Json(request): Json<AnswerRequest>,
) -> Result<(StatusCode, Json<DecisionReceipt>), CanonicalApiError> {
    blocking(move || store.answer(&path.id, &identity.0, request))
        .await
        .map(|r| (StatusCode::CREATED, Json(r)))
}

pub(crate) async fn withdraw_search_status_decision(
    State(store): State<SearchStatusStore>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<SearchSourcePath>,
    Json(request): Json<WithdrawRequest>,
) -> Result<(StatusCode, Json<DecisionReceipt>), CanonicalApiError> {
    blocking(move || store.withdraw(&path.id, &identity.0, request))
        .await
        .map(|r| (StatusCode::CREATED, Json(r)))
}
