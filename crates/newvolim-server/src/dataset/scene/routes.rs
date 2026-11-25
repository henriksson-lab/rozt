use crate::dataset::context::DatasetSessionRouteState;
use crate::dataset::scene::application::{SceneApplication, SceneError, SceneErrorKind};
use crate::http::{error::CanonicalApiError, response::BinaryRouteResponse};
use axum::{
    extract::{Path as AxumPath, Query, State},
    http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode},
    Json,
};
use newvolim_api_contracts::domains::render as endpoints;
use newvolim_protocol::{
    SceneChunksRequest, ScenePlanRequest, SceneSettings, SourcePlaneChunksRequest,
};

fn application(state: &DatasetSessionRouteState) -> SceneApplication {
    SceneApplication::new(state.resolver.sessions(), state.source_chunks.clone())
}

fn application_error(error: SceneError) -> CanonicalApiError {
    let status = match error.kind {
        SceneErrorKind::Invalid => StatusCode::BAD_REQUEST,
        SceneErrorKind::Conflict => StatusCode::CONFLICT,
        SceneErrorKind::Overloaded => StatusCode::TOO_MANY_REQUESTS,
        SceneErrorKind::Unrenderable => StatusCode::UNPROCESSABLE_ENTITY,
        SceneErrorKind::Internal | SceneErrorKind::TaskFailed => StatusCode::INTERNAL_SERVER_ERROR,
    };
    if error.kind == SceneErrorKind::Unrenderable {
        CanonicalApiError::unrenderable(error.message)
    } else {
        CanonicalApiError::new(status, error.message)
    }
}

pub(crate) async fn dataset_settings(
    State(state): State<DatasetSessionRouteState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
) -> Result<Json<SceneSettings>, CanonicalApiError> {
    let root = state.resolver.resolve_dataset(&dataset)?;
    application(&state)
        .settings(dataset, root)
        .await
        .map(Json)
        .map_err(application_error)
}

pub(crate) async fn set_dataset_settings(
    State(state): State<DatasetSessionRouteState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Json(settings): Json<SceneSettings>,
) -> Result<Json<SceneSettings>, CanonicalApiError> {
    let root = state.resolver.resolve_dataset(&dataset)?;
    application(&state)
        .set_settings(dataset, root, settings)
        .await
        .map(Json)
        .map_err(application_error)
}

/// Client residency, step one: the plan for a camera — layers, channels, tags, owners,
/// transfers, step, the levels chosen (or those given as `levels=a,b`) — without pages or rays.
pub(crate) async fn browser_scene_plan(
    State(state): State<DatasetSessionRouteState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Json(body): Json<ScenePlanRequest>,
) -> Result<(HeaderMap, Json<newvolim_residency::ScenePlan>), CanonicalApiError> {
    body.validate_hash()
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    let request_hash = body.request_hash;
    let query = body.parameters;
    let root = state.resolver.resolve_dataset(&dataset)?;
    let expected_authorities = query.authorities.clone();
    let _dataset_read_leases = state
        .dataset_reads
        .acquire(expected_authorities.iter().map(|authority| {
            newvolim_protocol::DatasetId(authority.source.dataset_id.as_str().to_owned())
        }))
        .await
        .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?;
    application(&state)
        .scene_plan(dataset, root, query)
        .await
        .map_err(application_error)
        .and_then(|plan| Ok((scene_plan_etag(&request_hash)?, Json(plan))))
}

pub(crate) async fn browser_source_plan(
    State(state): State<DatasetSessionRouteState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Json(body): Json<ScenePlanRequest>,
) -> Result<(HeaderMap, Json<newvolim_residency::SourcePlan>), CanonicalApiError> {
    body.validate_hash()
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    let request_hash = body.request_hash;
    let query = body.parameters;
    let root = state.resolver.resolve_dataset(&dataset)?;
    let expected_authorities = query.authorities.clone();
    let _dataset_read_leases = state
        .dataset_reads
        .acquire(expected_authorities.iter().map(|authority| {
            newvolim_protocol::DatasetId(authority.source.dataset_id.as_str().to_owned())
        }))
        .await
        .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?;
    application(&state)
        .source_plan(dataset, root, query)
        .await
        .map_err(application_error)
        .and_then(|plan| Ok((scene_plan_etag(&request_hash)?, Json(plan))))
}

fn scene_plan_etag(request_hash: &str) -> Result<HeaderMap, CanonicalApiError> {
    let mut headers = HeaderMap::new();
    let value = HeaderValue::from_str(&format!("\"{request_hash}\""))
        .map_err(|error| CanonicalApiError::new(StatusCode::BAD_REQUEST, error.to_string()))?;
    headers.insert(header::ETAG, value);
    Ok(headers)
}

/// Client residency, step three: the words of the chunks the shader missed. The body names one
/// layer, level and source channel and the chunk grid coordinates; the reply is binary, in
/// request order: per chunk a `u32` word count, then the words, little-endian.
pub(crate) async fn browser_scene_chunks(
    State(state): State<DatasetSessionRouteState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Json(body): Json<SceneChunksRequest>,
) -> Result<BinaryRouteResponse<endpoints::PortableChunks>, CanonicalApiError> {
    let root = state.resolver.resolve_dataset(&dataset)?;
    let _dataset_read_leases = state
        .dataset_reads
        .acquire([
            newvolim_protocol::DatasetId(dataset.clone()),
            newvolim_protocol::DatasetId(body.source.dataset_id.as_str().to_owned()),
        ])
        .await
        .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?;
    let encoded = application(&state)
        .scene_chunks(dataset, root, body)
        .await
        .map_err(application_error)?;
    let server_timing = HeaderValue::try_from(format!(
        "wait;dur={:.3}, session;dur={:.3}, admit;dur={:.3}, prepare;dur={:.3}, budget;dur={:.3}, read;dur={:.3}",
        encoded.wait_ms,
        encoded.session_ms,
        encoded.admit_ms,
        encoded.prepare_ms,
        encoded.budget_ms,
        encoded.read_ms,
    ))
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not encode chunk timing header".to_owned(),
        )
    })?;
    BinaryRouteResponse::<endpoints::PortableChunks>::from_body_parts(
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/octet-stream"),
            ),
            (HeaderName::from_static("server-timing"), server_timing),
        ],
        encoded.body.into_body(),
    )
}

/// Native-width source chunks for the 2D compositor. One response has one scalar type and keeps
/// request order: `RZC1`, scalar tag, three reserved bytes, chunk count, then for every chunk an
/// element count followed by tightly packed little-endian elements.
pub(crate) async fn browser_source_chunks(
    State(state): State<DatasetSessionRouteState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Json(body): Json<SourcePlaneChunksRequest>,
) -> Result<BinaryRouteResponse<endpoints::PortableSourceChunks>, CanonicalApiError> {
    let root = state.resolver.resolve_dataset(&dataset)?;
    let _dataset_read_leases = state
        .dataset_reads
        .acquire([
            newvolim_protocol::DatasetId(dataset.clone()),
            newvolim_protocol::DatasetId(body.source.dataset_id.as_str().to_owned()),
        ])
        .await
        .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?;
    let encoded = application(&state)
        .source_chunks(dataset, root, body)
        .await
        .map_err(application_error)?;
    let server_timing = HeaderValue::try_from(format!(
        "source;dur={source_ms:.3}, encode;dur={encode_ms:.3}, chunks;desc=\"{}\"",
        encoded.chunk_count,
        source_ms = encoded.source_ms,
        encode_ms = encoded.encode_ms,
    ))
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not encode source timing header".to_owned(),
        )
    })?;
    let body = encoded.body.into_body();
    BinaryRouteResponse::<endpoints::PortableSourceChunks>::from_body_parts(
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/octet-stream"),
            ),
            (HeaderName::from_static("server-timing"), server_timing),
        ],
        body,
    )
}

pub(crate) async fn retire_source_stream(
    State(state): State<DatasetSessionRouteState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Query(query): Query<newvolim_protocol::RenderStreamRetireQuery>,
) -> Result<StatusCode, CanonicalApiError> {
    state.resolver.resolve_dataset(&dataset)?;
    application(&state)
        .retire_source_stream(query)
        .map_err(application_error)?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
pub(crate) fn parse_orientation_query(
    value: Option<&str>,
) -> Result<Option<[f32; 4]>, CanonicalApiError> {
    let Some(value) = value else { return Ok(None) };
    let components = value
        .split(',')
        .map(str::parse::<f32>)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| {
            (
                StatusCode::BAD_REQUEST,
                "orientation must be four finite XYZW numbers".to_owned(),
            )
        })?;
    let quaternion: [f32; 4] = components.try_into().map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            "orientation must have four XYZW components".to_owned(),
        )
    })?;
    if quaternion.iter().any(|component| !component.is_finite()) {
        return Err(CanonicalApiError::from((
            StatusCode::BAD_REQUEST,
            "orientation must be finite".to_owned(),
        )));
    }
    Ok(Some(quaternion))
}

#[cfg(test)]
pub(crate) fn parse_focus_query(
    value: Option<&str>,
) -> Result<Option<[f32; 3]>, CanonicalApiError> {
    let Some(value) = value else { return Ok(None) };
    let components = value
        .split(',')
        .map(str::parse::<f32>)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| {
            (
                StatusCode::BAD_REQUEST,
                "focusXyz must be three normalized XYZ numbers".to_owned(),
            )
        })?;
    let focus: [f32; 3] = components.try_into().map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            "focusXyz must have three XYZ components".to_owned(),
        )
    })?;
    if focus
        .iter()
        .any(|value| !value.is_finite() || !(0.0..=1.0).contains(value))
    {
        return Err(CanonicalApiError::from((
            StatusCode::BAD_REQUEST,
            "focusXyz must be within 0..=1".to_owned(),
        )));
    }
    Ok(Some(focus))
}
