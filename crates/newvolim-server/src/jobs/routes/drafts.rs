use axum::{
    extract::{Extension, Path as AxumPath, State},
    http::StatusCode,
    Json,
};
use newvolim_protocol::{CreateJobLaunchDraftRequest, JobLaunchDraft, PatchJobLaunchDraftRequest};

use crate::{
    auth_store::Identity,
    http::error::CanonicalApiError,
    jobs::application::{
        context::{JobDraftContext, JobDraftStoreContext},
        drafts::{self, DraftError, DraftErrorKind},
    },
};

fn draft_error_to_api(error: DraftError) -> CanonicalApiError {
    let status = match error.kind {
        DraftErrorKind::Invalid => StatusCode::BAD_REQUEST,
        DraftErrorKind::NotFound => StatusCode::NOT_FOUND,
        DraftErrorKind::Conflict => StatusCode::CONFLICT,
        DraftErrorKind::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        DraftErrorKind::Internal => StatusCode::INTERNAL_SERVER_ERROR,
    };
    CanonicalApiError::new(status, error.message)
}

pub(crate) async fn create_job_launch_draft(
    State(state): State<JobDraftContext>,
    Extension(identity): Extension<Identity>,
    Json(request): Json<CreateJobLaunchDraftRequest>,
) -> Result<(StatusCode, Json<JobLaunchDraft>), CanonicalApiError> {
    drafts::create_draft(state, identity.0, request)
        .await
        .map(|draft| (StatusCode::CREATED, Json(draft)))
        .map_err(draft_error_to_api)
}

pub(crate) async fn get_job_launch_draft(
    State(state): State<JobDraftStoreContext>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::domains::jobs::JobPath>,
) -> Result<Json<JobLaunchDraft>, CanonicalApiError> {
    drafts::get_draft(&state, &identity.0, &path.id)
        .map(Json)
        .map_err(draft_error_to_api)
}

pub(crate) async fn patch_job_launch_draft(
    State(state): State<JobDraftContext>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::domains::jobs::JobPath>,
    Json(patch): Json<PatchJobLaunchDraftRequest>,
) -> Result<Json<JobLaunchDraft>, CanonicalApiError> {
    drafts::patch_draft(state, identity.0, path.id, patch)
        .await
        .map(Json)
        .map_err(draft_error_to_api)
}

pub(crate) async fn delete_job_launch_draft(
    State(state): State<JobDraftStoreContext>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::domains::jobs::JobPath>,
) -> Result<StatusCode, CanonicalApiError> {
    drafts::delete_draft(state, identity.0, path.id)
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(draft_error_to_api)
}
