use axum::{
    extract::{Extension, Path as AxumPath, State},
    http::StatusCode,
    Json,
};
use newvolim_protocol::{
    CreateJobLaunchDraftRequest, JobCompatibilityRequest, JobLaunchDraft,
    PatchJobLaunchDraftRequest,
};

use crate::{
    auth_store::Identity,
    http::error::CanonicalApiError,
    jobs::{application::context::JobResolutionContext, routes::context::JobStoreRouteState},
    server_services::bounded_storage,
};

use crate::jobs::application::compatibility::{
    pin_current_dataset_versions, CompatibilityError, CompatibilityErrorKind,
};
use crate::jobs::application::resolution::resolve_compatibility;

fn compatibility_error_to_api(error: CompatibilityError) -> CanonicalApiError {
    let status = match error.kind {
        CompatibilityErrorKind::Invalid => StatusCode::BAD_REQUEST,
        CompatibilityErrorKind::Conflict => StatusCode::CONFLICT,
        CompatibilityErrorKind::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        CompatibilityErrorKind::Internal => StatusCode::INTERNAL_SERVER_ERROR,
    };
    CanonicalApiError::new(status, error.message)
}

pub(crate) async fn create_job_launch_draft(
    State(state): State<JobResolutionContext>,
    Extension(identity): Extension<Identity>,
    Json(mut request): Json<CreateJobLaunchDraftRequest>,
) -> Result<(StatusCode, Json<JobLaunchDraft>), CanonicalApiError> {
    pin_current_dataset_versions(&state, &mut request.inputs)
        .map_err(compatibility_error_to_api)?;
    let compatibility = resolve_compatibility(
        state.clone(),
        &identity.0,
        &JobCompatibilityRequest {
            definition_id: request.definition_id.clone(),
            definition_version: request.definition_version,
            inputs: request.inputs.clone(),
            payload: request.payload.clone(),
        },
    )
    .await
    .map_err(compatibility_error_to_api)?;
    let jobs = state.jobs.clone();
    let owner = identity.0;
    bounded_storage(move || {
        crate::jobs::application::batch_store::JobBatchStore::from_store(&jobs).create_launch_draft(
            &owner,
            request,
            compatibility,
        )
    })
    .await
    .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?
    .map(|draft| (StatusCode::CREATED, Json(draft)))
    .map_err(|message| CanonicalApiError::from((StatusCode::BAD_REQUEST, message)))
}

pub(crate) async fn get_job_launch_draft(
    State(JobStoreRouteState { jobs }): State<JobStoreRouteState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<Json<JobLaunchDraft>, CanonicalApiError> {
    let id = path.id;
    crate::jobs::application::batch_store::JobBatchStore::from_store(&jobs)
        .launch_draft(&identity.0, &id)
        .map(Json)
        .map_err(|message| CanonicalApiError::from((StatusCode::NOT_FOUND, message)))
}

pub(crate) async fn patch_job_launch_draft(
    State(state): State<JobResolutionContext>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
    Json(patch): Json<PatchJobLaunchDraftRequest>,
) -> Result<Json<JobLaunchDraft>, CanonicalApiError> {
    let id = path.id;
    let current = crate::jobs::application::batch_store::JobBatchStore::from_store(&state.jobs)
        .launch_draft(&identity.0, &id)
        .map_err(|message| CanonicalApiError::new(StatusCode::NOT_FOUND, message))?;
    let compatibility = resolve_compatibility(
        state.clone(),
        &identity.0,
        &JobCompatibilityRequest {
            definition_id: current.definition_id.clone(),
            definition_version: current.definition_version,
            inputs: patch
                .inputs
                .clone()
                .unwrap_or_else(|| current.inputs.clone()),
            payload: patch
                .payload
                .clone()
                .unwrap_or_else(|| current.payload.clone()),
        },
    )
    .await
    .map_err(compatibility_error_to_api)?;
    let jobs = state.jobs.clone();
    let owner = identity.0;
    bounded_storage(move || {
        crate::jobs::application::batch_store::JobBatchStore::from_store(&jobs).patch_launch_draft(
            &owner,
            &id,
            patch,
            compatibility,
        )
    })
    .await
    .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?
    .map(Json)
    .map_err(|message| CanonicalApiError::from((StatusCode::CONFLICT, message)))
}

pub(crate) async fn delete_job_launch_draft(
    State(JobStoreRouteState { jobs }): State<JobStoreRouteState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<StatusCode, CanonicalApiError> {
    let id = path.id;
    let owner = identity.0;
    bounded_storage(move || {
        crate::jobs::application::batch_store::JobBatchStore::from_store(&jobs)
            .delete_launch_draft(&owner, &id)
    })
    .await
    .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?
    .map(|()| StatusCode::NO_CONTENT)
    .map_err(|message| CanonicalApiError::new(StatusCode::NOT_FOUND, message))
}
