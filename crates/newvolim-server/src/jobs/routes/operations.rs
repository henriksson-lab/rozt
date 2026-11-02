use axum::{
    extract::{Extension, Path as AxumPath, Query, State},
    http::{header, HeaderValue, StatusCode},
    Json,
};
use newvolim_protocol::{JobLabelPreviewSummary, JobSummary, LabelTileQuery, OrthogonalPlane};

use crate::auth_store::Identity;
use crate::dataset::imaging::XY_TILE_EDGE;
use crate::http::{error::CanonicalApiError, response::BinaryRouteResponse};
use crate::jobs::admission::resolve_submission;
use crate::server_services::{bounded_storage, scoped_blocking};
use crate::{endpoints, AppState};

async fn persisted_job_mutation<R, F>(
    state: &AppState,
    identity: Identity,
    subject: String,
    action: &'static str,
    mutation: F,
) -> Result<R, CanonicalApiError>
where
    R: Send + 'static,
    F: FnOnce() -> Result<R, String> + Send + 'static,
{
    let auth = state.auth.clone();
    let actor = identity.0;
    bounded_storage(move || {
        let result = mutation();
        if result.is_ok() {
            if let Err(message) = auth.audit(&actor, action, &subject) {
                eprintln!("{action} audit failed after commit: {message}");
            }
        }
        result
    })
    .await
    .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?
    .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(crate) async fn cancel_job(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<Json<JobSummary>, CanonicalApiError> {
    let id = path.id;
    let jobs = state.jobs.clone();
    let mutation_id = id.clone();
    let summary = persisted_job_mutation(&state, identity, id, "job.cancel", move || {
        jobs.coordinator().cancel(&mutation_id)
    })
    .await?;
    Ok(Json(summary))
}

pub(crate) async fn pause_job(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<Json<JobSummary>, CanonicalApiError> {
    let id = path.id;
    let jobs = state.jobs.clone();
    let mutation_id = id.clone();
    let summary = persisted_job_mutation(&state, identity, id, "job.pause", move || {
        jobs.coordinator().pause(&mutation_id)
    })
    .await?;
    Ok(Json(summary))
}

pub(crate) async fn resume_job(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<Json<JobSummary>, CanonicalApiError> {
    let id = path.id;
    let jobs = state.jobs.clone();
    let mutation_id = id.clone();
    let summary = persisted_job_mutation(&state, identity, id, "job.resume", move || {
        jobs.coordinator().resume(&mutation_id)
    })
    .await?;
    Ok(Json(summary))
}

pub(crate) async fn approve_job_review(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<Json<JobSummary>, CanonicalApiError> {
    let id = path.id;
    let jobs = state.jobs.clone();
    let mutation_id = id.clone();
    let summary = persisted_job_mutation(&state, identity, id, "job.review_approve", move || {
        jobs.coordinator().approve_review(&mutation_id)
    })
    .await?;
    Ok(Json(summary))
}

pub(crate) async fn reject_job_review(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<Json<JobSummary>, CanonicalApiError> {
    let id = path.id;
    let jobs = state.jobs.clone();
    let mutation_id = id.clone();
    let summary = persisted_job_mutation(&state, identity, id, "job.review_reject", move || {
        jobs.coordinator().reject_review(&mutation_id)
    })
    .await?;
    Ok(Json(summary))
}

pub(crate) async fn job_label_preview(
    State(state): State<AppState>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<Json<JobLabelPreviewSummary>, CanonicalApiError> {
    let id = path.id;
    let (staging, input_dataset) = state
        .jobs
        .coordinator()
        .review_label_staging(&id)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    let features = state.features.clone();
    let levels = scoped_blocking(move || features.staged_label_levels(&staging))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "job label preview discovery task failed".into(),
            )
        })?
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    let shape_xyz = levels.first().copied().ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "job label preview has no arrays".into(),
        )
    })?;
    Ok(Json(JobLabelPreviewSummary {
        job_id: id,
        input_dataset: newvolim_protocol::DatasetId(input_dataset),
        shape_xyz,
        levels,
    }))
}

pub(crate) async fn job_label_preview_tile(
    State(state): State<AppState>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPreviewTilePath>,
    Query(query): Query<LabelTileQuery>,
) -> Result<BinaryRouteResponse<endpoints::JobsPreviewTile>, CanonicalApiError> {
    let newvolim_api_contracts::endpoints::JobPreviewTilePath {
        id,
        level,
        tile_x,
        tile_y,
    } = path;
    let (staging, _) = state
        .jobs
        .review_label_staging(&id)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    let features = state.features.clone();
    let png = scoped_blocking(move || {
        features.staged_label_tile(
            &staging,
            level,
            tile_x,
            tile_y,
            XY_TILE_EDGE,
            query.outline,
            query.opacity,
            query.z,
        )
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "job label preview tile task failed".into(),
        )
    })?
    .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    BinaryRouteResponse::<endpoints::JobsPreviewTile>::from_parts(
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("image/png")),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
        png,
    )
}

pub(crate) async fn job_label_preview_plane_tile(
    State(state): State<AppState>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPreviewPlaneTilePath>,
    Query(query): Query<LabelTileQuery>,
) -> Result<BinaryRouteResponse<endpoints::JobsPreviewPlaneTile>, CanonicalApiError> {
    let newvolim_api_contracts::endpoints::JobPreviewPlaneTilePath {
        id,
        plane,
        level,
        cut,
        tile_u,
        tile_v,
    } = path;
    let plane = OrthogonalPlane::from_route_token(&plane).ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "plane must be xy, xz, or yz".to_owned(),
        )
    })?;
    let (staging, _) = state
        .jobs
        .review_label_staging(&id)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    let features = state.features.clone();
    let png = scoped_blocking(move || {
        features.staged_label_plane_tile(
            &staging,
            plane,
            level,
            cut,
            tile_u,
            tile_v,
            XY_TILE_EDGE,
            query.outline,
            query.opacity,
        )
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "job label preview plane tile task failed".into(),
        )
    })?
    .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    BinaryRouteResponse::<endpoints::JobsPreviewPlaneTile>::from_parts(
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("image/png")),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
        png,
    )
}

pub(crate) async fn retry_job_cleanup(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<Json<JobSummary>, CanonicalApiError> {
    let id = path.id;
    let jobs = state.jobs.clone();
    let mutation_id = id.clone();
    let summary = persisted_job_mutation(&state, identity, id, "job.retry_cleanup", move || {
        jobs.coordinator().retry_cleanup(&mutation_id)
    })
    .await?;
    Ok(Json(summary))
}

pub(crate) async fn retry_job(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<(StatusCode, Json<JobSummary>), CanonicalApiError> {
    let id = path.id;
    let (request, _, _legacy_additional_inputs) = state
        .jobs
        .coordinator()
        .retry_request(&id)
        .map_err(|message| CanonicalApiError::from((StatusCode::BAD_REQUEST, message)))?;
    // Compatibility-only V1 retry pins are intentionally ignored here.  Their dataset IDs remain
    // in the canonical payload, and the same definition evaluator used for new submissions
    // resolves fresh immutable pins and rejects changed/incompatible publications.
    let resolved = resolve_submission(state.clone(), &identity.0, request)
        .await
        .map_err(CanonicalApiError::from)?;
    let jobs = state.jobs.clone();
    let submitter = identity.0.clone();
    let retry_id = id.clone();
    let job = bounded_storage(move || {
        jobs.coordinator().submit(
            resolved.request,
            resolved.input_root,
            resolved.feature_root,
            resolved.additional_input_roots,
            resolved.additional_inputs,
            resolved.movie_annotations,
            submitter,
            Some(retry_id),
        )
    })
    .await
    .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?
    .map_err(|message| CanonicalApiError::from((StatusCode::BAD_REQUEST, message)))?;
    if let Err(message) = state.auth.audit(&job.submitter, "job.retry", &job.id) {
        eprintln!("job retry audit failed after commit: {message}");
    }
    Ok((StatusCode::ACCEPTED, Json(job)))
}

pub(crate) async fn clear_job(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<StatusCode, CanonicalApiError> {
    let id = path.id;
    let coordinator = state.jobs.coordinator();
    let auth = state.auth.clone();
    let owner = identity.0;
    let clear_id = id.clone();
    let completion = bounded_storage(move || {
        coordinator.clear_one(&clear_id, |transaction, details| {
            let detail = details
                .first()
                .ok_or_else(|| "clear transaction has no job".to_owned())?;
            auth.record_job_tombstone(transaction, detail, &owner)
        })
    })
    .await
    .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?
    .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    state
        .jobs
        .coordinator()
        .finish_clear_in_background(completion);
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn clear_completed_jobs(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
) -> Result<Json<Vec<String>>, CanonicalApiError> {
    let coordinator = state.jobs.coordinator();
    let auth = state.auth.clone();
    let owner = identity.0;
    let completion = bounded_storage(move || {
        coordinator.clear_completed(|transaction, planned| {
            auth.record_job_tombstones(transaction, planned, &owner)
        })
    })
    .await
    .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?
    .map_err(|message: String| {
        CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message)
    })?;
    let cleared = completion
        .cleared
        .iter()
        .map(|detail| detail.summary.id.clone())
        .collect();
    state
        .jobs
        .coordinator()
        .finish_clear_in_background(completion);
    Ok(Json(cleared))
}
