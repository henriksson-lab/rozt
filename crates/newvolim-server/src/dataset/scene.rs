use crate::app_state::AppState;
use crate::dataset::imaging::apply_tile_recipe;
use crate::http::{error::CanonicalApiError, response::BinaryRouteResponse};
use crate::render::validation::validate_render_extent;
use crate::scene_projection::scene_settings;
use crate::server_services::scoped_blocking;
use axum::{
    extract::{Path as AxumPath, Query, State},
    http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode},
    Json,
};
use newvolim_api_contracts::endpoints;
use newvolim_portable::{
    render_budget::is_unrenderable,
    routes::{demand_scene_plan_only, source_chunk_plan_only, NativePortableDrawRequest},
    session::LocalSession,
};
use newvolim_protocol::{
    encode_source_chunks_binary, RenderView, SceneChunksRequest, ScenePlanParameters,
    ScenePlanRequest, SceneSettings, SourceChunkScalar, SourcePlaneChunksRequest,
};
use std::time::Instant;

pub(crate) async fn dataset_settings(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
) -> Result<Json<SceneSettings>, CanonicalApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let session = scoped_blocking(move || state.sessions.session_for(&dataset, &root))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "session task failed".to_owned(),
            )
        })?
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    Ok(Json(scene_settings(&session)))
}

pub(crate) async fn set_dataset_settings(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Json(settings): Json<SceneSettings>,
) -> Result<Json<SceneSettings>, CanonicalApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let sessions = state.sessions.clone();
    scoped_blocking(move || sessions.set_settings(&dataset, &root, settings))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "settings task failed".to_owned(),
            )
        })?
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
        .map(Json)
        .map_err(Into::into)
}

fn validate_plan_authorities(
    session: &LocalSession,
    expected: &[newvolim_protocol::LayerSourceAuthority],
) -> Result<(), String> {
    let actual = session
        .layer_channels()
        .into_iter()
        .filter(|layer| layer.visible)
        .map(|layer| {
            Ok(newvolim_protocol::LayerSourceAuthority {
                layer_id: layer.layer_id,
                source: session
                    .source_identity(newvolim_scene::LayerId(layer.layer_id), session.timepoint())
                    .map_err(|error| error.to_string())?,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    if actual == expected {
        Ok(())
    } else {
        Err("scene layer authority changed; refresh the dataset before planning".into())
    }
}

/// Client residency, step one: the plan for a camera — layers, channels, tags, owners,
/// transfers, step, the levels chosen (or those given as `levels=a,b`) — without pages or rays.
pub(crate) async fn browser_scene_plan(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Json(body): Json<ScenePlanRequest>,
) -> Result<(HeaderMap, Json<newvolim_residency::ScenePlan>), CanonicalApiError> {
    body.validate_hash()
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    let request_hash = body.request_hash;
    let query = body.parameters;
    let (request, levels, excluded_channels, isosurfaces) = scene_plan_request(&query)?;
    let root = state.resolve_dataset(&dataset)?;
    let expected_authorities = query.authorities.clone();
    let _dataset_read_leases = state
        .jobs
        .acquire_dataset_reads(expected_authorities.iter().map(|authority| {
            newvolim_protocol::DatasetId(authority.source.dataset_id.as_str().to_owned())
        }))
        .await
        .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?;
    let sessions = state.sessions.clone();
    scoped_blocking(move || {
        let mut session = sessions.session_for(&dataset, &root)?;
        if let Some(timepoint) = query.timepoint {
            session
                .set_timepoint(timepoint)
                .map_err(|error| error.to_string())?;
        }
        apply_tile_recipe(&mut session, query.recipe.as_ref())?;
        exclude_volume_channels(&mut session, &excluded_channels)?;
        set_volume_isosurfaces(&mut session, &isosurfaces)?;
        validate_plan_authorities(&session, &expected_authorities)?;
        demand_scene_plan_only(&session, request, levels.as_deref())
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "plan task failed".to_owned(),
        )
    })?
    .map_err(|message| CanonicalApiError::new(scene_error_status(&message), message))
    .and_then(|plan| Ok((scene_plan_etag(&request_hash)?, Json(plan))))
}

pub(crate) async fn browser_source_plan(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Json(body): Json<ScenePlanRequest>,
) -> Result<(HeaderMap, Json<newvolim_residency::SourcePlan>), CanonicalApiError> {
    body.validate_hash()
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    let request_hash = body.request_hash;
    let query = body.parameters;
    let (request, levels, excluded_channels, isosurfaces) = scene_plan_request(&query)?;
    let levels = levels.ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "source-plan requires one explicit pyramid level per visible image".to_owned(),
        )
    })?;
    let root = state.resolve_dataset(&dataset)?;
    let expected_authorities = query.authorities.clone();
    let _dataset_read_leases = state
        .jobs
        .acquire_dataset_reads(expected_authorities.iter().map(|authority| {
            newvolim_protocol::DatasetId(authority.source.dataset_id.as_str().to_owned())
        }))
        .await
        .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?;
    let sessions = state.sessions.clone();
    scoped_blocking(move || {
        let mut session = sessions.session_for(&dataset, &root)?;
        if let Some(timepoint) = query.timepoint {
            session
                .set_timepoint(timepoint)
                .map_err(|error| error.to_string())?;
        }
        apply_tile_recipe(&mut session, query.recipe.as_ref())?;
        exclude_volume_channels(&mut session, &excluded_channels)?;
        set_volume_isosurfaces(&mut session, &isosurfaces)?;
        validate_plan_authorities(&session, &expected_authorities)?;
        source_chunk_plan_only(&session, request, &levels)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "source plan task failed".to_owned(),
        )
    })?
    .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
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
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Json(body): Json<SceneChunksRequest>,
) -> Result<BinaryRouteResponse<endpoints::PortableChunks>, CanonicalApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let _dataset_read_leases = state
        .jobs
        .acquire_dataset_reads([
            newvolim_protocol::DatasetId(dataset.clone()),
            newvolim_protocol::DatasetId(body.source.dataset_id.as_str().to_owned()),
        ])
        .await
        .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?;
    let sessions = state.sessions.clone();
    let batch = scoped_blocking(move || {
        let mut session = sessions.session_for(&dataset, &root)?;
        crate::render::source_chunks::read_words(&mut session, &body)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "chunks task failed".to_owned(),
        )
    })?
    .map_err(source_chunk_api_error)?;
    let mut bytes = Vec::new();
    for words in &batch.value {
        bytes.extend_from_slice(&(words.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&words_le_bytes(words));
    }
    let body = batch.into_bytes(bytes).into_body();
    BinaryRouteResponse::<endpoints::PortableChunks>::from_body_parts(
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/octet-stream"),
        )],
        body,
    )
}

/// Native-width source chunks for the 2D compositor. One response has one scalar type and keeps
/// request order: `RZC1`, scalar tag, three reserved bytes, chunk count, then for every chunk an
/// element count followed by tightly packed little-endian elements.
pub(crate) async fn browser_source_chunks(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Json(body): Json<SourcePlaneChunksRequest>,
) -> Result<BinaryRouteResponse<endpoints::PortableSourceChunks>, CanonicalApiError> {
    let started = Instant::now();
    let root = state.resolve_dataset(&dataset)?;
    let _dataset_read_leases = state
        .jobs
        .acquire_dataset_reads([
            newvolim_protocol::DatasetId(dataset.clone()),
            newvolim_protocol::DatasetId(body.source.dataset_id.as_str().to_owned()),
        ])
        .await
        .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?;
    let sessions = state.sessions.clone();
    let batch = scoped_blocking(move || {
        let mut session = sessions.session_for(&dataset, &root)?;
        crate::render::source_chunks::read_plane(&mut session, &body)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "source chunks task failed".to_owned(),
        )
    })?
    .map_err(source_chunk_api_error)?;
    let source_ms = started.elapsed().as_secs_f64() * 1_000.0;

    let encode_started = Instant::now();
    let scalar = SourceChunkScalar::try_from(batch.value.0 as u8)
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    let bytes = encode_source_chunks_binary(scalar, &batch.value.1)
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    let encode_ms = encode_started.elapsed().as_secs_f64() * 1_000.0;
    let server_timing = HeaderValue::try_from(format!(
        "source;dur={source_ms:.3}, encode;dur={encode_ms:.3}, chunks;desc=\"{}\"",
        batch.value.1.len()
    ))
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not encode source timing header".to_owned(),
        )
    })?;
    let body = batch.into_bytes(bytes).into_body();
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

fn source_chunk_api_error(
    error: crate::render::source_chunks::SourceChunkError,
) -> CanonicalApiError {
    let status = match &error {
        crate::render::source_chunks::SourceChunkError::Invalid(_) => StatusCode::BAD_REQUEST,
        crate::render::source_chunks::SourceChunkError::Superseded => StatusCode::CONFLICT,
        crate::render::source_chunks::SourceChunkError::Overloaded(_) => {
            StatusCode::TOO_MANY_REQUESTS
        }
        crate::render::source_chunks::SourceChunkError::Internal(_) => {
            StatusCode::INTERNAL_SERVER_ERROR
        }
    };
    CanonicalApiError::new(status, error.message().to_owned())
}

pub(crate) async fn retire_source_stream(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Query(query): Query<newvolim_protocol::RenderStreamRetireQuery>,
) -> Result<StatusCode, CanonicalApiError> {
    state.resolve_dataset(&dataset)?;
    crate::render::source_chunks::retire_stream(
        query.render_client,
        query.render_stream,
        query.through_generation,
    )
    .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok(StatusCode::NO_CONTENT)
}

/// A store that no route can draw is a property of the data, not of the request.
fn scene_error_status(message: &str) -> StatusCode {
    if is_unrenderable(message) {
        StatusCode::UNPROCESSABLE_ENTITY
    } else {
        StatusCode::BAD_REQUEST
    }
}

fn scene_plan_request(
    query: &ScenePlanParameters,
) -> Result<
    (
        NativePortableDrawRequest,
        Option<Vec<u32>>,
        Vec<(u64, usize)>,
        Vec<(u64, usize, f32)>,
    ),
    (StatusCode, String),
> {
    validate_render_extent(query.width, query.height, RenderView::Volume)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    let levels = query.levels.clone();
    let excluded_channels = query
        .excluded_channels
        .as_ref()
        .cloned()
        .unwrap_or_default();
    let isosurfaces = query.isosurfaces.as_ref().cloned().unwrap_or_default();
    if excluded_channels.len() > 1_024 {
        return Err((
            StatusCode::BAD_REQUEST,
            "excludedChannels has more than 1024 entries".to_owned(),
        ));
    }
    if isosurfaces.len() > 1_024 {
        return Err((
            StatusCode::BAD_REQUEST,
            "isosurfaces has more than 1024 entries".to_owned(),
        ));
    }
    if isosurfaces.iter().any(|(_, _, value)| !value.is_finite()) {
        return Err((
            StatusCode::BAD_REQUEST,
            "isosurface values must be finite".to_owned(),
        ));
    }
    Ok((
        NativePortableDrawRequest {
            origin_xyz: [0; 3],
            extent_xyz: [1; 3],
            width: query.width,
            height: query.height,
            orbit_x: query.orbit_x,
            orbit_y: query.orbit_y,
            zoom: query.zoom,
            orientation: query.orientation,
            focus_xyz: query.focus_xyz,
        },
        levels,
        excluded_channels,
        isosurfaces,
    ))
}

/// Apply a volume-only channel mask to a per-request session clone. Its scene is independent;
/// decoded chunks and packed pages remain shared with the dataset session.
fn exclude_volume_channels(
    session: &mut LocalSession,
    excluded: &[(u64, usize)],
) -> Result<(), String> {
    for &(layer_id, source_index) in excluded {
        let layers = session.layer_channels();
        let layer = layers
            .iter()
            .find(|layer| layer.layer_id == layer_id)
            .ok_or_else(|| format!("volume exclusion refers to absent layer {layer_id}"))?;
        let (channel_index, channel) = layer
            .channels
            .iter()
            .enumerate()
            .find(|(_, channel)| channel.source_index == source_index)
            .ok_or_else(|| {
                format!(
                    "volume exclusion refers to absent channel {source_index} in layer {layer_id}"
                )
            })?;
        session
            .set_channel_state(
                newvolim_scene::LayerId(layer_id),
                channel_index,
                newvolim_scene::ChannelState {
                    enabled: false,
                    color_srgb: channel.color_srgb,
                    window: newvolim_scene::ChannelWindow::new(
                        channel.window_start,
                        channel.window_end,
                    )
                    .map_err(|error| format!("excluded channel window: {error:?}"))?,
                    opacity: channel.opacity,
                    inverted: channel.inverted,
                    volume_mode: newvolim_scene::ChannelVolumeMode::Volume,
                    isosurface_value: ((channel.window_start + channel.window_end) * 0.5) as f32,
                },
            )
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn set_volume_isosurfaces(
    session: &mut LocalSession,
    isosurfaces: &[(u64, usize, f32)],
) -> Result<(), String> {
    for &(layer_id, source_index, isovalue) in isosurfaces {
        let layers = session.layer_channels();
        let layer = layers
            .iter()
            .find(|layer| layer.layer_id == layer_id)
            .ok_or_else(|| format!("isosurface refers to absent layer {layer_id}"))?;
        let (channel_index, channel) = layer
            .channels
            .iter()
            .enumerate()
            .find(|(_, channel)| channel.source_index == source_index)
            .ok_or_else(|| {
                format!("isosurface refers to absent channel {source_index} in layer {layer_id}")
            })?;
        session
            .set_channel_state(
                newvolim_scene::LayerId(layer_id),
                channel_index,
                newvolim_scene::ChannelState {
                    enabled: channel.enabled,
                    color_srgb: channel.color_srgb,
                    window: newvolim_scene::ChannelWindow::new(
                        channel.window_start,
                        channel.window_end,
                    )
                    .map_err(|error| format!("isosurface channel window: {error:?}"))?,
                    opacity: channel.opacity,
                    inverted: channel.inverted,
                    volume_mode: newvolim_scene::ChannelVolumeMode::Isosurface,
                    isosurface_value: isovalue,
                },
            )
            .map_err(|error| error.to_string())?;
    }
    Ok(())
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

fn words_le_bytes(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|word| word.to_le_bytes()).collect()
}
