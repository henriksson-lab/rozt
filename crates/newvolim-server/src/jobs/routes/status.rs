use axum::{
    body::Body,
    extract::{Path as AxumPath, Query, State},
    http::{header, StatusCode},
    response::Response,
    Json,
};
use newvolim_protocol::{JobDetail, JobEventPage, JobLogSlice, JobRunProgress};
use tokio_util::io::ReaderStream;

use crate::http::{error::CanonicalApiError, response::BinaryRouteResponse};
use crate::jobs::{routes::context::JobStoreRouteState, store::owner::JobStore};
use newvolim_api_contracts::endpoints;
pub(crate) async fn job_detail(
    State(JobStoreRouteState { jobs }): State<JobStoreRouteState>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<Json<JobDetail>, CanonicalApiError> {
    let id = path.id;
    crate::jobs::application::store_service::JobApplicationStore::new(jobs)
        .detail(&id)
        .map(Json)
        .map_err(|message| CanonicalApiError::from((StatusCode::NOT_FOUND, message)))
}

pub(crate) async fn job_progress(
    State(JobStoreRouteState { jobs }): State<JobStoreRouteState>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<Json<Option<JobRunProgress>>, CanonicalApiError> {
    let id = path.id;
    crate::jobs::application::store_service::JobApplicationStore::new(jobs)
        .progress(&id)
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::NOT_FOUND, message))
}

pub(crate) async fn job_events(
    State(JobStoreRouteState { jobs }): State<JobStoreRouteState>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
    Query(query): Query<newvolim_api_contracts::endpoints::JobEventsQuery>,
) -> Result<Json<JobEventPage>, CanonicalApiError> {
    let id = path.id;
    crate::jobs::application::store_service::JobApplicationStore::new(jobs)
        .events(&id, query.since, query.limit)
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::NOT_FOUND, message))
}

pub(crate) async fn job_stdout(
    State(JobStoreRouteState { jobs }): State<JobStoreRouteState>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
    Query(query): Query<newvolim_api_contracts::endpoints::JobLogQuery>,
) -> Result<Json<JobLogSlice>, CanonicalApiError> {
    let id = path.id;
    job_log(&jobs, &id, "stdout", query).map(Json)
}

pub(crate) async fn job_stderr(
    State(JobStoreRouteState { jobs }): State<JobStoreRouteState>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
    Query(query): Query<newvolim_api_contracts::endpoints::JobLogQuery>,
) -> Result<Json<JobLogSlice>, CanonicalApiError> {
    let id = path.id;
    job_log(&jobs, &id, "stderr", query).map(Json)
}

fn job_log(
    jobs: &JobStore,
    id: &str,
    stream: &str,
    query: newvolim_api_contracts::endpoints::JobLogQuery,
) -> Result<JobLogSlice, CanonicalApiError> {
    crate::jobs::application::store_service::JobApplicationStore::new(jobs.clone())
        .log(id, stream, query.offset, query.limit)
        .map_err(|message| CanonicalApiError::new(StatusCode::NOT_FOUND, message))
}

pub(crate) async fn job_artifact(
    State(JobStoreRouteState { jobs }): State<JobStoreRouteState>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobArtifactPath>,
) -> Result<BinaryRouteResponse<endpoints::JobsArtifact>, CanonicalApiError> {
    let newvolim_api_contracts::endpoints::JobArtifactPath { id, name } = path;
    let path = crate::jobs::application::store_service::JobApplicationStore::new(jobs)
        .artifact_path(&id, &name)
        .map_err(|message| CanonicalApiError::new(StatusCode::NOT_FOUND, message))?;
    let file = tokio::fs::File::open(&path)
        .await
        .map_err(|error| CanonicalApiError::new(StatusCode::NOT_FOUND, error.to_string()))?;
    let length = file
        .metadata()
        .await
        .map_err(|error| {
            CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
        })?
        .len();
    let content_type = if name.ends_with(".mp4") {
        "video/mp4"
    } else if name.ends_with(".webm") {
        "video/webm"
    } else if name.ends_with(".png") {
        "image/png"
    } else if name.ends_with(".csv") {
        "text/csv; charset=utf-8"
    } else if name.ends_with(".json") {
        "application/json"
    } else {
        "application/octet-stream"
    };
    let response = Response::builder()
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CONTENT_LENGTH, length)
        .header(header::CONTENT_DISPOSITION, "attachment")
        .body(Body::from_stream(ReaderStream::new(file)))
        .map_err(|error| {
            CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
        })?;
    BinaryRouteResponse::<endpoints::JobsArtifact>::from_response(response)
}
