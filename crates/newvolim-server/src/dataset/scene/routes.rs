use crate::dataset::context::DatasetSessionRouteState;
use crate::dataset::scene::application::{
    ContentSourceChunks, SceneApplication, SceneError, SceneErrorKind,
};
use crate::http::{error::CanonicalApiError, response::BinaryRouteResponse};
use axum::{
    extract::{Path as AxumPath, Query, State},
    http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode},
    Json,
};
use newvolim_api_contracts::domains::render as endpoints;
use newvolim_protocol::{
    is_content_revision_token, OrthogonalPlane, SceneChunksRequest, ScenePlanRequest,
    SceneSettings, SourceContentChunkList, SourceContentChunksQuery, SourcePlaneChunksRequest,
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

/// Long-lived browser caching for content-addressed replies. `private`: datasets may require a
/// login, so shared caches must not keep them; the browser cache is shared by tabs and views.
pub(crate) const CONTENT_CACHE_CONTROL: &str = "private, max-age=31536000, immutable";

/// Strong validator of a content-addressed reply. The URL names immutable content and the reply
/// is a pure function of it, so a digest of the canonical key identifies the bytes.
pub(crate) fn content_chunks_etag(
    path: &endpoints::DatasetSourceContentChunksPath,
    list: &SourceContentChunkList,
    slab: Option<newvolim_protocol::SourceSlabRange>,
) -> String {
    use sha2::{Digest, Sha256};
    let query = list.to_query();
    let mut digest = Sha256::new();
    digest.update(b"rozt.source-content-chunks/v1\0");
    for field in [
        path.dataset.as_str(),
        path.revision.as_str(),
        &path.level.to_string(),
        &path.channel.to_string(),
        &path.timepoint.to_string(),
        path.plane.as_str(),
        &path.cut.to_string(),
        query.chunks.as_deref().unwrap_or(""),
        query.regions.as_deref().unwrap_or(""),
        &slab.map(|slab| slab.token()).unwrap_or_default(),
    ] {
        digest.update((field.len() as u64).to_le_bytes());
        digest.update(field.as_bytes());
    }
    format!("\"sc1-{:x}\"", digest.finalize())
}

/// Whether an `If-None-Match` header names `etag` (or is `*`). Weak comparison, as RFC 9110
/// requires for this header.
pub(crate) fn if_none_match_hits(headers: &HeaderMap, etag: &str) -> bool {
    let bare = etag.trim_start_matches("W/");
    headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .any(|candidate| candidate == "*" || candidate.trim_start_matches("W/") == bare)
}

/// Stateless, content-addressed source-plane chunks for the 2D compositor: the same RZC1 reply as
/// [`browser_source_chunks`], keyed only by canonical dataset, content revision, level, channel,
/// array timepoint, plane, cut and chunk list. No view session, layer instance, publication
/// counter or render stream takes part, so the browser HTTP cache can share replies across tabs,
/// views and image instances. A stale revision is 409, a non-canonical dataset spelling 404.
pub(crate) async fn browser_source_content_chunks(
    State(state): State<DatasetSessionRouteState>,
    AxumPath(path): AxumPath<endpoints::DatasetSourceContentChunksPath>,
    Query(query): Query<SourceContentChunksQuery>,
    headers: HeaderMap,
) -> Result<BinaryRouteResponse<endpoints::PortableSourceContentChunks>, CanonicalApiError> {
    let started = std::time::Instant::now();
    let plane = OrthogonalPlane::from_route_token(&path.plane).ok_or_else(|| {
        CanonicalApiError::new(
            StatusCode::BAD_REQUEST,
            "plane must be xy, xz, or yz".into(),
        )
    })?;
    if !is_content_revision_token(&path.revision) {
        return Err(CanonicalApiError::new(
            StatusCode::BAD_REQUEST,
            "content revision is not a revision token".into(),
        ));
    }
    let list = SourceContentChunkList::from_query(&query)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    let slab = query
        .slab
        .as_deref()
        .map(newvolim_protocol::SourceSlabRange::parse)
        .transpose()
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    let (dataset_id, _, root) = state
        .resolver
        .resolve_canonical_dataset_record(&path.dataset)?;
    if dataset_id.as_str() != path.dataset {
        // One dataset, one URL: an alias would split the browser cache.
        return Err(CanonicalApiError::new(
            StatusCode::NOT_FOUND,
            "content routes name datasets by canonical ID".into(),
        ));
    }
    // Hold the read lease across the revision check and the read, so a publication cannot swap
    // the array between them.
    let _dataset_read_leases = state
        .dataset_reads
        .acquire([newvolim_protocol::DatasetId(dataset_id.as_str().to_owned())])
        .await
        .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?;
    let resolve_started = std::time::Instant::now();
    let source_revision = {
        let sessions = state.resolver.sessions();
        let dataset = dataset_id.as_str().to_owned();
        let root = root.clone();
        crate::server_services::scoped_blocking(move || sessions.revision_for(&dataset, &root))
            .await
            .map_err(|_| {
                CanonicalApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "source revision task failed".into(),
                )
            })?
            .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?
    };
    let content_revision = newvolim_protocol::source_content_revision(&source_revision);
    if content_revision != path.revision {
        return Err(CanonicalApiError::new(
            StatusCode::CONFLICT,
            "content revision is not the dataset's current revision; replan".into(),
        ));
    }
    let revision_ms = resolve_started.elapsed().as_secs_f64() * 1_000.0;
    let etag = content_chunks_etag(&path, &list, slab);
    let etag_value = HeaderValue::from_str(&etag).map_err(|error| {
        CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
    })?;
    let content_headers = |mut response: axum::response::Response| {
        let headers = response.headers_mut();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/octet-stream"),
        );
        headers.insert(header::ETAG, etag_value.clone());
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static(CONTENT_CACHE_CONTROL),
        );
        response
            .extensions_mut()
            .insert(crate::http::response::ContentAddressedResponse);
        response
    };
    if if_none_match_hits(&headers, &etag) {
        let mut response = axum::response::Response::new(axum::body::Body::empty());
        *response.status_mut() = StatusCode::NOT_MODIFIED;
        return BinaryRouteResponse::from_response(content_headers(response));
    }
    let encoded = application(&state)
        .content_source_chunks(ContentSourceChunks {
            dataset_id: dataset_id.as_str().to_owned(),
            root,
            source_revision,
            content_revision,
            level: path.level,
            channel: path.channel,
            timepoint: path.timepoint,
            plane,
            cut: path.cut,
            list,
            slab,
        })
        .await
        .map_err(application_error)?;
    let server_timing = HeaderValue::try_from(format!(
        "revision;dur={revision_ms:.3}, source;dur={source_ms:.3}, encode;dur={encode_ms:.3}, total;dur={total_ms:.3}, chunks;desc=\"{}\"",
        encoded.chunk_count,
        source_ms = encoded.source_ms,
        encode_ms = encoded.encode_ms,
        total_ms = started.elapsed().as_secs_f64() * 1_000.0,
    ))
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not encode source timing header".to_owned(),
        )
    })?;
    let mut response = axum::response::Response::new(encoded.body.into_body());
    response
        .headers_mut()
        .insert(HeaderName::from_static("server-timing"), server_timing);
    BinaryRouteResponse::from_response(content_headers(response))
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
