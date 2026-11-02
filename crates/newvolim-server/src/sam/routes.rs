use super::application::{
    accept, preview, propagation, work_areas, SamContext, SamError, SamErrorKind,
};
use crate::{
    app_state::AppState,
    auth_store::Identity,
    http::{error::CanonicalApiError, response::BinaryRouteResponse},
};
use axum::{
    extract::{Extension, Path as AxumPath, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    Json,
};
use bytes::Bytes;
use newvolim_api_contracts::endpoints;
use newvolim_protocol::{
    decode_sam_mask_patch, encode_sam_preview_binary, SamAcceptRequest, SamAcceptResponse,
    SamMaskSessionCreate, SamMaskSessionState, SamPreviewRequest, SamPropagationCommitRequest,
    SamPropagationCorrection, SamPropagationRequest, SamPropagationStatus, SamWorkArea,
    SamWorkAreaCreate, SamWorkAreaUpdate, SAM_MASK_PATCH_CONTENT_TYPE,
    SAM_PREVIEW_BINARY_CONTENT_TYPE,
};

fn sam_application_error(error: SamError) -> CanonicalApiError {
    let status = match error.kind() {
        SamErrorKind::BadRequest => StatusCode::BAD_REQUEST,
        SamErrorKind::NotFound => StatusCode::NOT_FOUND,
        SamErrorKind::Conflict => StatusCode::CONFLICT,
        SamErrorKind::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        SamErrorKind::Internal => StatusCode::INTERNAL_SERVER_ERROR,
    };
    CanonicalApiError::new(status, error.into_message())
}

/// Deterministic phase-1 predictor. It exercises the complete prompt transport and stale-revision
/// handling without coupling the editor to a model runtime. The real SAM worker implements this
/// same contract and replaces this predictor when a checkpoint is configured.
pub(crate) async fn list_sam_work_areas(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(dataset): AxumPath<String>,
) -> Result<Json<Vec<SamWorkArea>>, CanonicalApiError> {
    work_areas::list(&SamContext::from_state(&state), &identity.0, &dataset)
        .map(Json)
        .map_err(sam_application_error)
}

pub(crate) async fn create_sam_work_area(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(dataset): AxumPath<String>,
    Json(request): Json<SamWorkAreaCreate>,
) -> Result<(StatusCode, Json<SamWorkArea>), CanonicalApiError> {
    work_areas::create(
        &SamContext::from_state(&state),
        identity.0,
        dataset,
        request,
    )
    .map(|area| (StatusCode::CREATED, Json(area)))
    .map_err(sam_application_error)
}

pub(crate) async fn get_sam_work_area(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
) -> Result<Json<SamWorkArea>, CanonicalApiError> {
    work_areas::get(&SamContext::from_state(&state), &identity.0, &dataset, &id)
        .map(Json)
        .map_err(sam_application_error)
}

pub(crate) async fn update_sam_work_area(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
    Json(request): Json<SamWorkAreaUpdate>,
) -> Result<Json<SamWorkArea>, CanonicalApiError> {
    work_areas::update(
        &SamContext::from_state(&state),
        &identity.0,
        &dataset,
        &id,
        request,
    )
    .map(Json)
    .map_err(sam_application_error)
}

pub(crate) async fn delete_sam_work_area(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
) -> Result<StatusCode, CanonicalApiError> {
    work_areas::delete_work_area(&SamContext::from_state(&state), &identity.0, &dataset, &id)
        .map_err(sam_application_error)?;
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn get_sam_work_area_preview(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
) -> Result<BinaryRouteResponse<endpoints::SamWorkAreaPreview>, CanonicalApiError> {
    let bytes = work_areas::preview(&SamContext::from_state(&state), &identity.0, &dataset, &id)
        .map_err(sam_application_error)?;
    BinaryRouteResponse::<endpoints::SamWorkAreaPreview>::from_parts(
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static(SAM_PREVIEW_BINARY_CONTENT_TYPE),
        )],
        bytes,
    )
}

pub(crate) async fn clear_sam_work_area(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
) -> Result<Json<SamWorkArea>, CanonicalApiError> {
    work_areas::clear(&SamContext::from_state(&state), &identity.0, &dataset, &id)
        .map(Json)
        .map_err(sam_application_error)
}

pub(crate) async fn create_sam_mask_session(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(dataset): AxumPath<String>,
    Json(request): Json<SamMaskSessionCreate>,
) -> Result<(StatusCode, Json<SamMaskSessionState>), CanonicalApiError> {
    work_areas::create_mask_session(
        &SamContext::from_state(&state),
        identity.0,
        dataset,
        request,
    )
    .map(|session| (StatusCode::CREATED, Json(session)))
    .map_err(sam_application_error)
}

pub(crate) async fn patch_sam_mask_session(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<SamMaskSessionState>, CanonicalApiError> {
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    if content_type != SAM_MASK_PATCH_CONTENT_TYPE {
        return Err(CanonicalApiError::from((
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            format!("SAM mask patches require {SAM_MASK_PATCH_CONTENT_TYPE}"),
        )));
    }
    let patch = decode_sam_mask_patch(&body)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    work_areas::patch_mask_session(
        &SamContext::from_state(&state),
        &identity.0,
        &dataset,
        &id,
        patch,
    )
    .map(Json)
    .map_err(sam_application_error)
}

pub(crate) async fn delete_sam_mask_session(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
) -> Result<StatusCode, CanonicalApiError> {
    work_areas::delete_mask_session(&SamContext::from_state(&state), &identity.0, &dataset, &id)
        .map_err(sam_application_error)?;
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn sam_preview(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(dataset): AxumPath<String>,
    Json(request): Json<SamPreviewRequest>,
) -> Result<BinaryRouteResponse<endpoints::SamPreview>, CanonicalApiError> {
    let response = preview::compute(
        &SamContext::from_state(&state),
        &identity.0,
        &dataset,
        request,
    )
    .await
    .map_err(sam_application_error)?;
    let bytes = encode_sam_preview_binary(&response).map_err(|message| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("could not encode SAM preview: {message}"),
        )
    })?;
    BinaryRouteResponse::<endpoints::SamPreview>::from_parts(
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static(SAM_PREVIEW_BINARY_CONTENT_TYPE),
        )],
        bytes,
    )
}

pub(crate) async fn sam_start_propagation(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(dataset): AxumPath<String>,
    Json(request): Json<SamPropagationRequest>,
) -> Result<(StatusCode, Json<SamPropagationStatus>), CanonicalApiError> {
    propagation::start(
        &SamContext::from_state(&state),
        identity.0,
        dataset,
        request,
    )
    .await
    .map(|status| (StatusCode::ACCEPTED, Json(status)))
    .map_err(sam_application_error)
}

pub(crate) async fn sam_propagation_status(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
) -> Result<Json<SamPropagationStatus>, CanonicalApiError> {
    propagation::status(&SamContext::from_state(&state), &identity.0, &dataset, &id)
        .map(Json)
        .map_err(sam_application_error)
}

pub(crate) async fn sam_propagation_slice(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id, z)): AxumPath<(String, String, u32)>,
) -> Result<BinaryRouteResponse<endpoints::SamPropagationSlice>, CanonicalApiError> {
    let response = propagation::slice(
        &SamContext::from_state(&state),
        &identity.0,
        &dataset,
        &id,
        z,
    )
    .map_err(sam_application_error)?;
    let bytes = encode_sam_preview_binary(&response).map_err(|message| {
        CanonicalApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("could not encode SAM propagation slice: {message}"),
        )
    })?;
    BinaryRouteResponse::<endpoints::SamPropagationSlice>::from_parts(
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static(SAM_PREVIEW_BINARY_CONTENT_TYPE),
        )],
        bytes,
    )
}

pub(crate) async fn sam_correct_propagation(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
    Json(correction): Json<SamPropagationCorrection>,
) -> Result<Json<SamPropagationStatus>, CanonicalApiError> {
    propagation::correct(
        &SamContext::from_state(&state),
        identity.0,
        dataset,
        id,
        correction,
    )
    .await
    .map(Json)
    .map_err(sam_application_error)
}

pub(crate) async fn sam_commit_propagation(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
    Json(request): Json<SamPropagationCommitRequest>,
) -> Result<Json<SamAcceptResponse>, CanonicalApiError> {
    propagation::commit(
        &SamContext::from_state(&state),
        identity.0,
        dataset,
        id,
        request,
    )
    .await
    .map(Json)
    .map_err(sam_application_error)
}

pub(crate) async fn sam_cancel_propagation(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
) -> Result<Json<SamPropagationStatus>, CanonicalApiError> {
    propagation::cancel(&SamContext::from_state(&state), &identity.0, &dataset, &id)
        .map(Json)
        .map_err(sam_application_error)
}
pub(crate) async fn sam_accept(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(dataset): AxumPath<String>,
    Json(request): Json<SamAcceptRequest>,
) -> Result<Json<SamAcceptResponse>, CanonicalApiError> {
    accept::accept(
        &SamContext::from_state(&state),
        identity.0,
        dataset,
        request,
    )
    .await
    .map(Json)
    .map_err(sam_application_error)
}
