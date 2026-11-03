use axum::{extract::Extension, extract::State, http::StatusCode, Json};
use newvolim_protocol::{JobSubmission, JobSummary};

use crate::{
    auth_store::Identity, http::error::CanonicalApiError,
    jobs::application::context::JobAdmissionContext,
};

use crate::jobs::admission::service::submit_job_impl;
use crate::jobs::admission_error::{JobAdmissionError, JobAdmissionErrorKind};

pub(crate) async fn submit_job(
    State(state): State<JobAdmissionContext>,
    Extension(identity): Extension<Identity>,
    Json(request): Json<JobSubmission>,
) -> Result<(StatusCode, Json<JobSummary>), CanonicalApiError> {
    submit_job_impl(state, identity.0, request, false, None)
        .await
        .map(|summary| (StatusCode::ACCEPTED, Json(summary)))
        .map_err(job_admission_error_to_api)
}

pub(crate) fn job_admission_error_to_api(error: JobAdmissionError) -> CanonicalApiError {
    let (kind, message) = error.into_parts();
    let status = match kind {
        JobAdmissionErrorKind::Invalid => StatusCode::BAD_REQUEST,
        JobAdmissionErrorKind::Conflict => StatusCode::CONFLICT,
        JobAdmissionErrorKind::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        JobAdmissionErrorKind::Internal => StatusCode::INTERNAL_SERVER_ERROR,
    };
    CanonicalApiError::new(status, message)
}
