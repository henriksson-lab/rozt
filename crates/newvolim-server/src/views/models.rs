//! Segmentation model administration transport.

use crate::{
    app_state::ModelRouteState,
    http::{error::CanonicalApiError, response::BinaryRouteResponse},
};
use axum::{
    extract::{Path as AxumPath, State},
    http::{header, HeaderValue, StatusCode},
    Json,
};
use newvolim_api_contracts::domains::jobs as endpoints;
use newvolim_protocol::{ModelAliasRequest, ModelArchiveRequest, SegmentationModelRevision};

pub(crate) async fn list_models(
    State(state): State<ModelRouteState>,
) -> Result<Json<Vec<SegmentationModelRevision>>, CanonicalApiError> {
    state
        .model_catalog
        .list()
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))
}

pub(crate) async fn set_model_alias(
    State(state): State<ModelRouteState>,
    Json(request): Json<ModelAliasRequest>,
) -> Result<Json<Vec<SegmentationModelRevision>>, CanonicalApiError> {
    state
        .model_catalog
        .set_alias(&request.alias, &request.revision_id)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    list_models(State(state)).await
}

pub(crate) async fn set_model_archived(
    State(state): State<ModelRouteState>,
    AxumPath(path): AxumPath<endpoints::ModelRevisionPath>,
    Json(request): Json<ModelArchiveRequest>,
) -> Result<Json<Vec<SegmentationModelRevision>>, CanonicalApiError> {
    state
        .model_catalog
        .set_archived(&path.model_id, &path.revision_id, request.archived)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    list_models(State(state)).await
}

pub(crate) async fn get_model_preview_artifact(
    State(state): State<ModelRouteState>,
    AxumPath(path): AxumPath<endpoints::ModelArtifactPath>,
) -> Result<BinaryRouteResponse<endpoints::ModelsPreviewArtifact>, CanonicalApiError> {
    if !matches!(
        path.role.as_str(),
        "evaluationTargetPreview" | "evaluationParentPreview" | "evaluationCandidatePreview"
    ) {
        return Err(CanonicalApiError::new(
            StatusCode::NOT_FOUND,
            "model preview artifact not found".into(),
        ));
    }
    let (media_type, bytes) = state
        .model_catalog
        .artifact(&path.model_id, &path.revision_id, &path.role)
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?
        .ok_or_else(|| {
            CanonicalApiError::new(
                StatusCode::NOT_FOUND,
                "model preview artifact not found".into(),
            )
        })?;
    let content_type = HeaderValue::from_str(&media_type).map_err(|_| {
        CanonicalApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "invalid artifact media type".into(),
        )
    })?;
    BinaryRouteResponse::<endpoints::ModelsPreviewArtifact>::from_parts(
        [(header::CONTENT_TYPE, content_type)],
        bytes,
    )
}
