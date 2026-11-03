#[cfg(test)]
use crate::catalog::model::is_dataset_name;
use crate::http::limits::MAX_SOCKET_REQUEST_BYTES;
use crate::render::admission::{
    enqueue_render, enqueue_render_work, RenderAdmissionError, RenderAdmissionErrorKind,
};
use crate::render::context::REQUEST_VIEW_SCOPE;
use crate::render::encoding::RenderedFrame;
use crate::{
    http::{error::CanonicalApiError, response::BinaryRouteResponse},
    render::{
        admission::RenderRouteState,
        context::current_view_scope,
        dispatcher::model::SessionId,
        frame::model::RenderOutput,
        socket_state::{
            RefinementTelemetry, SocketAction, SocketPresentation, SocketRenderCompletion,
            SocketRenderSession, SocketRenderSpawner,
        },
    },
};
use axum::{
    extract::{
        ws::{WebSocket, WebSocketUpgrade},
        State,
    },
    http::{header, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use newvolim_api_contracts::domains::render as endpoints;
use newvolim_protocol::{
    BinaryVolumeFrame, FrameCacheTelemetry, FrameProgress, FrameRenderer, FrameRequest,
    FrameSocketControlReply, FrameSocketRequest as SocketRequest, FrameTimings, RenderView,
};
use std::sync::Arc;
#[cfg(test)]
use std::{collections::HashMap, path::PathBuf};

impl axum::extract::FromRef<crate::app_state::AppState> for RenderRouteState {
    fn from_ref(state: &crate::app_state::AppState) -> Self {
        Self {
            catalog_query: state.catalog_query(),
            sessions: state.sessions.clone(),
            annotations: state.annotations.clone(),
            features: state.features.clone(),
            extensions: state.features.render_extensions(),
            dataset_reads: state.jobs.dataset_read_leases(),
            render_queue: state.render_queue.clone(),
            next_session_id: state.next_session_id.clone(),
        }
    }
}

fn volume_renderer_available(extensions: &newvolim_render::RenderExtensions) -> bool {
    extensions
        .renderers()
        .descriptors()
        .iter()
        .any(|descriptor| descriptor.backend != newvolim_render::planner::RenderBackend::EmptyScene)
}

fn render_error_status(kind: RenderAdmissionErrorKind) -> StatusCode {
    match kind {
        RenderAdmissionErrorKind::Invalid => StatusCode::BAD_REQUEST,
        RenderAdmissionErrorKind::NotFound => StatusCode::NOT_FOUND,
        RenderAdmissionErrorKind::Conflict => StatusCode::CONFLICT,
        RenderAdmissionErrorKind::Capacity => StatusCode::TOO_MANY_REQUESTS,
        RenderAdmissionErrorKind::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        RenderAdmissionErrorKind::Unrenderable => StatusCode::UNPROCESSABLE_ENTITY,
        RenderAdmissionErrorKind::Internal => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

fn render_error_to_api(error: RenderAdmissionError) -> CanonicalApiError {
    if error.kind == RenderAdmissionErrorKind::Unrenderable {
        CanonicalApiError::unrenderable(error.message)
    } else {
        CanonicalApiError::new(render_error_status(error.kind), error.message)
    }
}

#[cfg(all(
    test,
    not(any(feature = "renderer-native", feature = "renderer-portable"))
))]
#[test]
fn feature_minimal_server_reports_volume_renderer_unavailable() {
    assert!(!volume_renderer_available(
        newvolim_render::RenderExtensions::builtin()
    ));
}

pub(crate) async fn render_frame(
    State(state): State<RenderRouteState>,
    Json(request): Json<FrameRequest>,
) -> Result<BinaryRouteResponse<endpoints::RenderFrame>, CanonicalApiError> {
    if !volume_renderer_available(state.extensions.as_ref()) {
        return Err(CanonicalApiError::unavailable_capability("volume-renderer"));
    }
    if request.view != RenderView::Volume {
        return Err(CanonicalApiError::from((
            StatusCode::BAD_REQUEST,
            "HTTP /v1/frame returns one volume image; use WebSocket for orthogonal frames".into(),
        )));
    }
    let scope = current_view_scope().ok_or_else(|| {
        CanonicalApiError::from((
            StatusCode::BAD_REQUEST,
            "volume frames require a server-issued view session".to_owned(),
        ))
    })?;
    let session_id = uuid::Uuid::parse_str(scope.as_str())
        .map(|id| SessionId::View(id.as_u128(), request.render_client, request.render_stream))
        .map_err(|_| {
            CanonicalApiError::from((
                StatusCode::BAD_REQUEST,
                "view-session identity is not a canonical UUID".to_owned(),
            ))
        })?;
    let rendered = enqueue_render(&state, session_id, request)
        .await
        .map_err(render_error_to_api)?;
    let RenderOutput::Volume(rendered) = rendered else {
        unreachable!("volume HTTP request cannot produce slices")
    };
    let native_timing = rendered
        .telemetry
        .native_timings
        .map_or_else(String::new, |timings| {
        format!(
            ", prepare;dur={:.3}, annotation_projection;dur={:.3}, source;dur={:.3};desc=\"{}\", graph;dur={:.3}, overlay_prepare;dur={:.3}, annotation_project_bin_gpu;dur={:.3}, annotation_raster_gpu;dur={:.3}, annotation_resolve_gpu;dur={:.3}, gpu_resolve_readback;dur={:.3}, attachments;dur={:.3}, overlays;dur={:.3}, encode;dur={:.3}",
            rendered.telemetry.prepare_ms,
            rendered.telemetry.annotation_projection_ms,
            timings.source_ms,
            if timings.source_cache_hit { "cache-hit" } else { "opened" },
            timings.frame_graph_ms,
            timings.overlay_prepare_ms,
            timings.annotation_project_bin_gpu_ms,
            timings.annotation_raster_gpu_ms,
            timings.annotation_resolve_gpu_ms,
            timings.resolve_readback_ms,
            rendered.telemetry.attachment_ms,
            rendered.telemetry.overlay_ms,
            rendered.telemetry.encode_ms,
        )
    });
    let server_timing = HeaderValue::try_from(format!(
        "render;dur={:.3}, session;dur={:.3}, queue;dur={:.3}, gpu_worker;dur={:.3}, route;desc=\"{}\", objects;desc=\"{}/{}\"{}",
        rendered.telemetry.render_ms,
        rendered.telemetry.session_prepare_ms,
        rendered.telemetry.queue_ms,
        rendered.telemetry.portable_gpu_ms,
        rendered.renderer,
        rendered.objects.shown,
        rendered.objects.total,
        native_timing,
    ))
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not encode render timing header".to_owned(),
        )
    })?;
    BinaryRouteResponse::<endpoints::RenderFrame>::from_parts(
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static(rendered.payload.mime_type),
            ),
            (
                header::HeaderName::from_static("server-timing"),
                server_timing,
            ),
        ],
        rendered.payload.color,
    )
}

#[cfg(test)]
pub(crate) fn resolve_frame_dataset(
    datasets: &HashMap<String, PathBuf>,
    dataset: &str,
) -> Result<PathBuf, CanonicalApiError> {
    if !is_dataset_name(dataset) {
        return Err(CanonicalApiError::from((
            StatusCode::BAD_REQUEST,
            "frame dataset name is invalid".to_owned(),
        )));
    }
    datasets.get(dataset).cloned().ok_or_else(|| {
        CanonicalApiError::from((
            StatusCode::NOT_FOUND,
            "unknown configured frame dataset".to_owned(),
        ))
    })
}

pub(crate) async fn frame_socket(
    upgrade: WebSocketUpgrade,
    State(state): State<RenderRouteState>,
) -> Response {
    if !volume_renderer_available(state.extensions.as_ref()) {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(newvolim_protocol::ApiProblem::new(
                "unavailableCapability",
                "server capability `volume-renderer` is not installed",
            )),
        )
            .into_response();
    }
    let session_id = SessionId::Socket(state.next_socket_session_id());
    let Some(scope) = current_view_scope() else {
        return (
            StatusCode::BAD_REQUEST,
            "frame socket requires a server-issued view session",
        )
            .into_response();
    };
    upgrade
        .on_upgrade(move |socket| {
            REQUEST_VIEW_SCOPE.scope(Some(scope), serve_frame_socket(socket, state, session_id))
        })
        .into_response()
}

async fn send_socket_volume(
    socket: &mut WebSocket,
    request: &FrameRequest,
    mut rendered: RenderedFrame,
    progress: FrameProgress,
    refinement: RefinementTelemetry,
) -> Result<(), axum::Error> {
    if !request.depth {
        rendered.payload.depth = None;
    }
    let codec = rendered.payload.codec;
    let renderer = if rendered.renderer.starts_with("palace-vulkan") {
        FrameRenderer::PalaceVulkan
    } else if rendered.renderer.starts_with("portable") {
        FrameRenderer::Portable
    } else {
        FrameRenderer::VulkanFallback
    };
    let frame = BinaryVolumeFrame {
        request_id: request.request_id,
        view_generation: request.view_generation,
        scene_revision: request.scene_revision,
        width: request.width,
        height: request.height,
        codec,
        progress,
        renderer,
        timings: FrameTimings {
            render_ms: rendered.telemetry.render_ms as f32,
            session_ms: rendered.telemetry.session_prepare_ms as f32,
            scene_prepare_ms: rendered.telemetry.prepare_ms as f32,
            annotation_projection_ms: rendered.telemetry.annotation_projection_ms as f32,
            queue_ms: rendered.telemetry.queue_ms as f32,
            gpu_ms: rendered.telemetry.portable_gpu_ms as f32,
            resolve_ms: rendered
                .telemetry
                .native_timings
                .map_or(0.0, |timings| timings.resolve_readback_ms) as f32,
            source_ms: rendered
                .telemetry
                .native_timings
                .map_or(0.0, |timings| timings.source_ms) as f32,
            frame_graph_ms: rendered
                .telemetry
                .native_timings
                .map_or(0.0, |timings| timings.frame_graph_ms) as f32,
            overlay_prepare_ms: rendered
                .telemetry
                .native_timings
                .map_or(0.0, |timings| timings.overlay_prepare_ms)
                as f32,
            annotation_project_bin_gpu_ms: rendered
                .telemetry
                .native_timings
                .map_or(0.0, |timings| timings.annotation_project_bin_gpu_ms)
                as f32,
            annotation_raster_gpu_ms: rendered
                .telemetry
                .native_timings
                .map_or(0.0, |timings| timings.annotation_raster_gpu_ms)
                as f32,
            annotation_resolve_gpu_ms: rendered
                .telemetry
                .native_timings
                .map_or(0.0, |timings| timings.annotation_resolve_gpu_ms)
                as f32,
            route_ms: rendered.telemetry.attachment_ms as f32,
            overlay_ms: rendered.telemetry.overlay_ms as f32,
            encode_ms: rendered.telemetry.encode_ms as f32,
            refinement_ms: refinement.render_ms as f32,
            refinement_gpu_ms: refinement.gpu_ms as f32,
            refinement_queue_ms: refinement.queue_ms as f32,
            package_ms: 0.0,
            portable_pack_ms: rendered.telemetry.portable_phases.pack_ms as f32,
            portable_prepare_ms: rendered.telemetry.portable_phases.prepare_ms as f32,
            portable_submit_wait_ms: rendered.telemetry.portable_phases.submit_wait_ms as f32,
            portable_decode_ms: rendered.telemetry.portable_phases.decode_ms as f32,
        },
        cache: FrameCacheTelemetry {
            chunk_hits: rendered.telemetry.cache.chunk_hits,
            chunk_misses: rendered.telemetry.cache.chunk_misses,
            page_hits: rendered.telemetry.cache.page_hits,
            page_misses: rendered.telemetry.cache.page_misses,
        },
        portable_passes: u32::try_from(rendered.telemetry.portable_phases.passes)
            .unwrap_or(u32::MAX),
        refinement_passes: refinement.passes,
        objects_shown: (rendered.objects.total > 0).then_some(rendered.objects.shown),
        objects_total: (rendered.objects.total > 0).then_some(rendered.objects.total),
        color: rendered.payload.color,
        depth: rendered.payload.depth,
    };
    crate::http::websocket::send_ws_binary::<endpoints::FrameSocket>(socket, &frame).await
}

/// Receive camera changes while Palace is refining. One settled request may produce a first
/// `refining` image and one `final` image; intermediate passes stay on the GPU. A newer request
/// aborts this socket's waiter immediately, enters the global newest-per-session queue, and the
/// bounded active Palace pass remains the only unavoidable cancellation latency.
async fn present_socket_action(
    socket: &mut WebSocket,
    session: &mut SocketRenderSession,
    mut action: SocketAction,
) -> bool {
    let sent = match action.presentation.take() {
        None => true,
        Some(SocketPresentation::Error { request_id, error }) => {
            let status = render_error_status(error.kind);
            let code = match error.kind {
                RenderAdmissionErrorKind::Unrenderable => Some("unrenderable"),
                RenderAdmissionErrorKind::Conflict => Some("superseded"),
                _ => None,
            };
            send_socket_error(socket, request_id, status, &error.message, code)
                .await
                .is_ok()
        }
        Some(SocketPresentation::Frame {
            request,
            rendered,
            progress,
            refinement,
        }) => send_socket_volume(socket, &request, rendered, progress, refinement)
            .await
            .is_ok(),
    };
    if sent {
        session.resume(action).await;
    }
    sent
}

/// Decode and encode the WebSocket contract. Generation, scene retention, cancellation, and
/// refinement decisions are delegated to the single socket-session authority.
async fn serve_frame_socket(mut socket: WebSocket, state: RenderRouteState, session_id: SessionId) {
    let render_state = state.clone();
    let spawn_render: SocketRenderSpawner = Arc::new(move |task, completed| {
        let state = render_state.clone();
        tokio::spawn(async move {
            if let Some(delay) = task.delay {
                tokio::time::sleep(delay).await;
            }
            let result = enqueue_render_work(
                &state,
                session_id,
                task.request.clone(),
                task.work,
                Some(task.prepared_scene.clone()),
                Some(&task.source_authorities),
                Some(task.captured_session.clone()),
            )
            .await;
            let _ = completed.send(SocketRenderCompletion {
                generation: task.generation,
                request: task.request,
                preview_sent: task.preview_sent,
                refinement_passes: task.refinement_passes,
                refinement: task.refinement,
                work: task.work,
                prepared_scene: task.prepared_scene,
                source_authorities: task.source_authorities,
                captured_session: task.captured_session,
                result,
            });
        })
    });
    let (mut session, mut completions) =
        SocketRenderSession::new(state.clone(), session_id, spawn_render);

    loop {
        tokio::select! {
            message = crate::http::websocket::receive_ws::<endpoints::FrameSocket>(
                &mut socket,
                MAX_SOCKET_REQUEST_BYTES,
            ) => {
                let Some(message) = message else { break };
                match message {
                    Ok(crate::http::websocket::InboundWebSocket::Binary(command)) => {
                        let action = session.handle_binary(command).await;
                        if !present_socket_action(&mut socket, &mut session, action).await {
                            break;
                        }
                    }
                    Ok(crate::http::websocket::InboundWebSocket::Text(request)) => {
                        let result = match request {
                            SocketRequest::Channel(edit) => {
                                let request_id = edit.request_id;
                                let dataset = edit.dataset.clone();
                                    state.apply_channel_edit(edit.dataset, edit.edit)
                                    .await
                                    .map(|layers| FrameSocketControlReply::Channels {
                                        request_id,
                                        dataset,
                                        layers,
                                    })
                                    .map_err(render_error_to_api)
                                    .map_err(|error| (Some(request_id), error))
                            }
                            SocketRequest::Visibility(edit) => {
                                let request_id = edit.request_id;
                                let dataset = edit.dataset.clone();
                                    state.apply_layer_visibility(
                                    edit.dataset,
                                    edit.layer_id,
                                    edit.visible,
                                )
                                .await
                                .map(|layers| FrameSocketControlReply::Channels {
                                    request_id,
                                    dataset,
                                    layers,
                                })
                                .map_err(render_error_to_api)
                                .map_err(|error| (Some(request_id), error))
                            }
                            SocketRequest::Frame(request) => Err((
                                Some(request.request_id),
                                CanonicalApiError::new(
                                    StatusCode::BAD_REQUEST,
                                    "JSON frame requests were removed; use SetVolumeScene and RenderVolume binary messages".into(),
                                ),
                            )),
                        };
                        let sent = match result {
                            Ok(reply) => crate::http::websocket::send_ws_text::<endpoints::FrameSocket>(
                                &mut socket,
                                &reply,
                            )
                            .await
                            .is_ok(),
                            Err((request_id, error)) => {
                                let (status, message) = error.into_parts();
                                send_socket_error(&mut socket, request_id, status, &message, None)
                                    .await
                                    .is_ok()
                            }
                        };
                        if !sent { break; }
                    }
                    Ok(crate::http::websocket::InboundWebSocket::Closed) => break,
                    Ok(crate::http::websocket::InboundWebSocket::Control) => {}
                    Err(error) => {
                        if send_socket_error(
                            &mut socket,
                            None,
                            StatusCode::BAD_REQUEST,
                            &error,
                            None,
                        )
                        .await
                        .is_err()
                        {
                            break;
                        }
                    }
                }
            }
            Some(completion) = completions.recv() => {
                let action = session.handle_completion(completion).await;
                if !present_socket_action(&mut socket, &mut session, action).await {
                    break;
                }
            }
            else => break,
        }
    }
    session.close().await;
}

async fn send_socket_error(
    socket: &mut WebSocket,
    request_id: Option<u64>,
    status: StatusCode,
    message: &str,
    code: Option<&str>,
) -> Result<(), axum::Error> {
    let error = FrameSocketControlReply::Error {
        request_id,
        status: status.as_u16(),
        message: message.to_owned(),
        code: code.map(str::to_owned),
    };
    crate::http::websocket::send_ws_text::<endpoints::FrameSocket>(socket, &error).await
}
