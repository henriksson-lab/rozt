//! HTTP adapters for job lifecycle operations and review previews.

use axum::{
    extract::{Extension, Path as AxumPath, Query, State},
    http::{header, HeaderValue, StatusCode},
    Json,
};
use newvolim_protocol::{JobLabelPreviewSummary, JobSummary, LabelTileQuery, OrthogonalPlane};

use crate::auth_store::Identity;
use crate::http::{error::CanonicalApiError, response::BinaryRouteResponse};
use crate::jobs::application::context::{
    JobControlContext, JobPreviewContext, JobResolutionContext,
};
use crate::jobs::application::operations::{
    clear_completed_jobs as clear_completed, clear_job as clear_one, label_preview_plane_tile,
    label_preview_summary, label_preview_xy_tile, mutate_job, retry_job as retry, JobMutation,
    OperationsError, OperationsErrorKind,
};
use newvolim_api_contracts::endpoints;

fn operation_error_to_api(error: OperationsError) -> CanonicalApiError {
    let status = match error.kind {
        OperationsErrorKind::Invalid => StatusCode::BAD_REQUEST,
        OperationsErrorKind::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        OperationsErrorKind::Internal => StatusCode::INTERNAL_SERVER_ERROR,
    };
    CanonicalApiError::new(status, error.message)
}

async fn mutation(
    state: JobControlContext,
    identity: Identity,
    id: String,
    mutation: JobMutation,
) -> Result<Json<JobSummary>, CanonicalApiError> {
    mutate_job(&state, identity.0, id, mutation)
        .await
        .map(Json)
        .map_err(operation_error_to_api)
}

macro_rules! mutation_route {
    ($name:ident, $mutation:expr) => {
        pub(crate) async fn $name(
            State(state): State<JobControlContext>,
            Extension(identity): Extension<Identity>,
            AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
        ) -> Result<Json<JobSummary>, CanonicalApiError> {
            mutation(state, identity, path.id, $mutation).await
        }
    };
}

mutation_route!(cancel_job, JobMutation::Cancel);
mutation_route!(pause_job, JobMutation::Pause);
mutation_route!(resume_job, JobMutation::Resume);
mutation_route!(approve_job_review, JobMutation::ApproveReview);
mutation_route!(reject_job_review, JobMutation::RejectReview);
mutation_route!(retry_job_cleanup, JobMutation::RetryCleanup);

pub(crate) async fn job_label_preview(
    State(state): State<JobPreviewContext>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<Json<JobLabelPreviewSummary>, CanonicalApiError> {
    label_preview_summary(&state, path.id)
        .await
        .map(Json)
        .map_err(operation_error_to_api)
}

fn png_response<R: newvolim_api_contracts::RouteContract<Response = Vec<u8>>>(
    png: Vec<u8>,
) -> Result<BinaryRouteResponse<R>, CanonicalApiError> {
    BinaryRouteResponse::<R>::from_parts(
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("image/png")),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
        png,
    )
}

pub(crate) async fn job_label_preview_tile(
    State(state): State<JobPreviewContext>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPreviewTilePath>,
    Query(query): Query<LabelTileQuery>,
) -> Result<BinaryRouteResponse<endpoints::JobsPreviewTile>, CanonicalApiError> {
    let png = label_preview_xy_tile(&state, path.id, path.level, path.tile_x, path.tile_y, query)
        .await
        .map_err(operation_error_to_api)?;
    png_response(png)
}

pub(crate) async fn job_label_preview_plane_tile(
    State(state): State<JobPreviewContext>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPreviewPlaneTilePath>,
    Query(query): Query<LabelTileQuery>,
) -> Result<BinaryRouteResponse<endpoints::JobsPreviewPlaneTile>, CanonicalApiError> {
    let plane = OrthogonalPlane::from_route_token(&path.plane).ok_or_else(|| {
        CanonicalApiError::new(
            StatusCode::BAD_REQUEST,
            "plane must be xy, xz, or yz".to_owned(),
        )
    })?;
    let png = label_preview_plane_tile(
        &state,
        path.id,
        plane,
        path.level,
        path.cut,
        path.tile_u,
        path.tile_v,
        query,
    )
    .await
    .map_err(operation_error_to_api)?;
    png_response(png)
}

pub(crate) async fn retry_job(
    State(state): State<JobResolutionContext>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<(StatusCode, Json<JobSummary>), CanonicalApiError> {
    retry(state, identity.0, path.id)
        .await
        .map(|job| (StatusCode::ACCEPTED, Json(job)))
        .map_err(operation_error_to_api)
}

pub(crate) async fn clear_job(
    State(state): State<JobControlContext>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<StatusCode, CanonicalApiError> {
    clear_one(&state, identity.0, path.id)
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(operation_error_to_api)
}

pub(crate) async fn clear_completed_jobs(
    State(state): State<JobControlContext>,
    Extension(identity): Extension<Identity>,
) -> Result<Json<Vec<String>>, CanonicalApiError> {
    clear_completed(&state, identity.0)
        .await
        .map(Json)
        .map_err(operation_error_to_api)
}
