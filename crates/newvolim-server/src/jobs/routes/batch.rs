//! HTTP adapters for transactional multi-job admission.

use axum::{
    extract::{Extension, Path as AxumPath, State},
    http::StatusCode,
    Json,
};
use newvolim_protocol::{JobBatchSubmission, JobBatchSubmissionResult, JobBatchSummary};

use crate::auth_store::Identity;
use crate::http::error::CanonicalApiError;
use crate::jobs::application::batch::{
    cancel_job_batch as cancel_batch, submit_job_batch as submit_batch, summarize_batch,
    BatchError, BatchErrorKind,
};
use crate::jobs::application::context::JobResolutionContext;
use crate::jobs::routes::context::JobStoreRouteState;

fn batch_error_to_api(error: BatchError) -> CanonicalApiError {
    let status = match error.kind {
        BatchErrorKind::Invalid => StatusCode::BAD_REQUEST,
        BatchErrorKind::Conflict => StatusCode::CONFLICT,
        BatchErrorKind::NotFound => StatusCode::NOT_FOUND,
        BatchErrorKind::Capacity => StatusCode::TOO_MANY_REQUESTS,
        BatchErrorKind::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        BatchErrorKind::Unsupported => StatusCode::NOT_IMPLEMENTED,
        BatchErrorKind::Internal => StatusCode::INTERNAL_SERVER_ERROR,
    };
    CanonicalApiError::new(status, error.message)
}

pub(crate) async fn submit_job_batch(
    State(state): State<JobResolutionContext>,
    Extension(identity): Extension<Identity>,
    Json(submission): Json<JobBatchSubmission>,
) -> Result<(StatusCode, Json<JobBatchSubmissionResult>), CanonicalApiError> {
    submit_batch(state, identity.0, submission)
        .await
        .map(|result| (StatusCode::ACCEPTED, Json(result)))
        .map_err(batch_error_to_api)
}

pub(crate) async fn job_batch_summary(
    State(JobStoreRouteState { jobs }): State<JobStoreRouteState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<Json<JobBatchSummary>, CanonicalApiError> {
    summarize_batch(&jobs, &identity.0, &path.id)
        .map(Json)
        .map_err(batch_error_to_api)
}

pub(crate) async fn cancel_job_batch(
    State(JobStoreRouteState { jobs }): State<JobStoreRouteState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<Json<JobBatchSummary>, CanonicalApiError> {
    cancel_batch(&jobs, &identity.0, &path.id)
        .await
        .map(Json)
        .map_err(batch_error_to_api)
}
