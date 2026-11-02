//! Read-only bounded source-grid vessel tracing.

mod application;
mod source_reader;

use crate::{
    app_state::AppState, http::error::CanonicalApiError, server_services::scoped_blocking,
};
use application::{run, PreviewRequest};
use axum::{
    extract::{Path as AxumPath, State},
    http::StatusCode,
    Json,
};
use newvolim_protocol::TraceGraphData;

/// Thin HTTP adapter. Source decoding, validation, and numerical tracing live in `application`.
pub(crate) async fn preview(
    State(state): State<AppState>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::DatasetPath>,
    Json(body): Json<PreviewRequest>,
) -> Result<Json<TraceGraphData>, CanonicalApiError> {
    let dataset = path.dataset;
    let root = state.resolve_dataset(&dataset)?;
    let revision = state
        .sessions
        .revision_for(&dataset, &root)
        .map_err(|error| CanonicalApiError::new(StatusCode::BAD_REQUEST, error))?;
    if revision != body.source_revision {
        return Err(CanonicalApiError::from((
            StatusCode::CONFLICT,
            "source revision changed; refresh endpoints before tracing".into(),
        )));
    }
    let graph = scoped_blocking(move || run(&root, &dataset, body))
        .await
        .map_err(|error| {
            CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
        })?
        .map_err(|error| CanonicalApiError::new(StatusCode::BAD_REQUEST, error))?;
    Ok(Json(graph))
}
