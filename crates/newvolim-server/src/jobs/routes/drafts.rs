use axum::{
    extract::{Extension, Path as AxumPath, State},
    http::StatusCode,
    Json,
};
use newvolim_protocol::{
    CreateJobLaunchDraftRequest, JobCompatibilityRequest, JobInputSelection, JobLaunchDraft,
    PatchJobLaunchDraftRequest,
};

use crate::{auth_store::Identity, bounded_storage, http::error::CanonicalApiError, AppState};

use super::compatibility::resolve_compatibility;

pub(crate) async fn create_job_launch_draft(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    Json(mut request): Json<CreateJobLaunchDraftRequest>,
) -> Result<(StatusCode, Json<JobLaunchDraft>), CanonicalApiError> {
    pin_current_dataset_versions(&state, &mut request.inputs)?;
    let compatibility = resolve_compatibility(
        state.clone(),
        &identity,
        &JobCompatibilityRequest {
            definition_id: request.definition_id.clone(),
            definition_version: request.definition_version,
            inputs: request.inputs.clone(),
            payload: request.payload.clone(),
        },
    )
    .await?;
    let jobs = state.jobs.clone();
    let owner = identity.0;
    bounded_storage(move || jobs.create_launch_draft(&owner, request, compatibility))
        .await
        .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?
        .map(|draft| (StatusCode::CREATED, Json(draft)))
        .map_err(|message| CanonicalApiError::from((StatusCode::BAD_REQUEST, message)))
}

/// Zero is a client-side request to resolve the current publication generation. Persist and
/// submit only concrete versions so a draft cannot silently float to newer pixels.
pub(super) fn pin_current_dataset_versions(
    state: &AppState,
    inputs: &mut JobInputSelection,
) -> Result<(), CanonicalApiError> {
    let JobInputSelection::Datasets { datasets } = inputs else {
        return Ok(());
    };
    for input in datasets.iter_mut() {
        input.dataset_id = state.resolve_dataset_record(&input.dataset_id)?.0;
    }
    let versions = state
        .sessions
        .dataset_versions
        .versions_for(datasets.iter().map(|input| input.dataset_id.0.as_str()))
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    for input in datasets {
        if input.expected_version.is_none() {
            input.expected_version = Some(versions[&input.dataset_id.0]);
        }
    }
    Ok(())
}

pub(crate) async fn get_job_launch_draft(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<Json<JobLaunchDraft>, CanonicalApiError> {
    let id = path.id;
    state
        .jobs
        .launch_draft(&identity.0, &id)
        .map(Json)
        .map_err(|message| CanonicalApiError::from((StatusCode::NOT_FOUND, message)))
}

pub(crate) async fn patch_job_launch_draft(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
    Json(patch): Json<PatchJobLaunchDraftRequest>,
) -> Result<Json<JobLaunchDraft>, CanonicalApiError> {
    let id = path.id;
    let current = state
        .jobs
        .launch_draft(&identity.0, &id)
        .map_err(|message| CanonicalApiError::new(StatusCode::NOT_FOUND, message))?;
    let compatibility = resolve_compatibility(
        state.clone(),
        &identity,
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
    .await?;
    let jobs = state.jobs.clone();
    let owner = identity.0;
    bounded_storage(move || jobs.patch_launch_draft(&owner, &id, patch, compatibility))
        .await
        .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?
        .map(Json)
        .map_err(|message| CanonicalApiError::from((StatusCode::CONFLICT, message)))
}

pub(crate) async fn delete_job_launch_draft(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<StatusCode, CanonicalApiError> {
    let id = path.id;
    let jobs = state.jobs.clone();
    let owner = identity.0;
    bounded_storage(move || jobs.delete_launch_draft(&owner, &id))
        .await
        .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(|message| CanonicalApiError::new(StatusCode::NOT_FOUND, message))
}
