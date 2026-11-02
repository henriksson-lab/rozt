#[cfg(test)]
use crate::catalog::model::is_dataset_name;
use crate::http::limits::MAX_SOCKET_REQUEST_BYTES;
use crate::render::context::REQUEST_VIEW_SCOPE;
use crate::render::dispatcher::pending::PENDING_SESSION_LIMIT_MESSAGE;
use crate::render::dispatcher::pending::SUPERSEDED_MESSAGE;
use crate::render::model::{
    FrameAdmission, FrameJob, FrameRenderRequest, FrameSceneAuthority, RenderedFrame,
    DEFAULT_SLICE_AXIS,
};
use crate::render::validation::validate_render_extent;
use crate::{
    app_state::AppState,
    dataset::image_group::{apply_channel_edit, apply_layer_visibility},
    http::{error::CanonicalApiError, response::BinaryRouteResponse},
    render::{
        context::current_view_scope,
        model::{
            InstalledVolumeScene, PreparedScientificScene, RenderDispatchCommand, RenderOutput,
            SessionId, VolumeRenderWork, PALACE_REFINEMENT_IDLE,
        },
        socket_state::{RefinementTelemetry, SocketRenderCompletion},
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
use newvolim_api_contracts::endpoints;
use newvolim_portable::render_budget::is_unrenderable;
use newvolim_protocol::{
    BinaryVolumeFrame, FrameCacheTelemetry, FrameProgress, FrameRenderer, FrameRequest,
    FrameSocketControlReply, FrameSocketRequest as SocketRequest, FrameTimings, RenderView,
    VolumeRenderIntent,
};
use palace_frame::{CameraControls, FrameSize};
#[cfg(test)]
use std::path::PathBuf;
use std::{
    collections::HashMap,
    sync::{atomic::Ordering, Arc},
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, oneshot};

fn volume_renderer_available() -> bool {
    newvolim_render::RendererRegistry::builtin()
        .descriptors()
        .iter()
        .any(|descriptor| descriptor.backend != newvolim_render::planner::RenderBackend::EmptyScene)
}

#[cfg(all(
    test,
    not(any(feature = "renderer-native", feature = "renderer-portable"))
))]
#[test]
fn feature_minimal_server_reports_volume_renderer_unavailable() {
    assert!(!volume_renderer_available());
}

pub(crate) async fn render_frame(
    State(state): State<AppState>,
    Json(request): Json<FrameRequest>,
) -> Result<BinaryRouteResponse<endpoints::RenderFrame>, CanonicalApiError> {
    if !volume_renderer_available() {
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
    let rendered = enqueue_render(&state, session_id, request).await?;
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

/// Shares admission, extent, source authorization, and renderer controls across HTTP and
/// WebSocket transports. The dispatcher's response is final today; the protocol makes that
/// explicit so later preview/refining messages do not alter a client's frame contract.
pub(crate) async fn enqueue_render(
    state: &AppState,
    session_id: SessionId,
    request: FrameRequest,
) -> Result<RenderOutput, CanonicalApiError> {
    let intent = request.render_intent;
    enqueue_render_work(
        state,
        session_id,
        request,
        VolumeRenderWork::Present(intent),
        None,
        None,
    )
    .await
}

async fn enqueue_render_work(
    state: &AppState,
    session_id: SessionId,
    request: FrameRequest,
    render_work: VolumeRenderWork,
    prepared_scene: Option<Arc<std::sync::OnceLock<PreparedScientificScene>>>,
    expected_sources: Option<&[newvolim_protocol::LayerSourceAuthority]>,
) -> Result<RenderOutput, CanonicalApiError> {
    let session_started = Instant::now();
    validate_render_extent(request.width, request.height, request.view)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    if request.slice_axis > 2 {
        return Err(CanonicalApiError::from((
            StatusCode::BAD_REQUEST,
            "sliceAxis must be 0, 1, or 2".to_owned(),
        )));
    }
    let size = FrameSize::new(request.width, request.height)
        .map_err(|error| CanonicalApiError::new(StatusCode::BAD_REQUEST, error.to_string()))?;
    let controls = CameraControls {
        orbit_delta: [request.orbit_x, request.orbit_y],
        zoom: request.zoom,
        orientation: request.orientation,
        focus_xyz: request.focus_xyz,
    };
    let slice_zooms = request.slice_zooms.unwrap_or([f64::from(request.zoom); 3]);
    let controls = match request.view {
        RenderView::Volume => controls
            .validate()
            .map_err(|error| CanonicalApiError::new(StatusCode::BAD_REQUEST, error.to_string()))?,
        RenderView::Orthogonal => {
            if slice_zooms
                .iter()
                .any(|zoom| !zoom.is_finite() || *zoom < 0.25)
            {
                return Err(CanonicalApiError::from((
                    StatusCode::BAD_REQUEST,
                    "2D zoom must be finite and at least 0.25".to_owned(),
                )));
            }
            if controls.focus_xyz.is_some_and(|focus| {
                focus
                    .iter()
                    .any(|value| !value.is_finite() || !(0.0..=1.0).contains(value))
            }) {
                return Err(CanonicalApiError::from((
                    StatusCode::BAD_REQUEST,
                    "2D focus must be normalized to finite values in 0..=1".to_owned(),
                )));
            }
            controls
        }
    };
    #[cfg(test)]
    let crosshair = request_crosshair(&request)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    #[cfg(not(test))]
    request_crosshair(&request)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    let root = state.resolve_dataset(&request.dataset)?;
    let feature_root = state.resolve_features(&request.dataset)?;
    let mut dataset_read_leases = state
        .jobs
        .acquire_dataset_reads([newvolim_protocol::DatasetId(request.dataset.clone())])
        .await
        .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?;
    let captured = state
        .sessions
        .session_for(&request.dataset, &root)
        .map_err(|e| CanonicalApiError::new(StatusCode::BAD_REQUEST, e))?;
    let layer_sources = captured.layer_channels();
    let additional = layer_sources
        .iter()
        .map(|layer| newvolim_protocol::DatasetId(layer.dataset_id.clone()))
        .filter(|dataset| dataset.0 != request.dataset)
        .collect::<Vec<_>>();
    dataset_read_leases.extend(
        state
            .jobs
            .acquire_dataset_reads(additional)
            .await
            .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?,
    );
    // The preliminary session snapshot tells us which secondary datasets need leases. A writer
    // may have completed while those leases were being acquired, so validate every captured layer
    // under the complete lease set before admitting any source IO.
    for layer in &layer_sources {
        let canonical = newvolim_protocol::CanonicalDatasetId::new(layer.dataset_id.clone())
            .map_err(|message| CanonicalApiError::new(StatusCode::CONFLICT, message.to_owned()))?;
        let (dataset, _, layer_root) = state.resolve_canonical_dataset_record(&canonical)?;
        let (publication, revision) = state
            .sessions
            .source_authority(dataset.as_str(), &layer_root)
            .map_err(|message| {
                CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message)
            })?;
        if publication != layer.publication || revision != layer.source_revision {
            return Err(CanonicalApiError::new(
                StatusCode::CONFLICT,
                format!(
                    "image layer {} changed before render admission",
                    layer.instance_id
                ),
            ));
        }
    }
    if let Some(expected) = expected_sources {
        let actual = layer_sources
            .iter()
            .filter(|layer| layer.visible)
            .map(|layer| {
                captured
                    .source_identity(
                        newvolim_scene::LayerId(layer.layer_id),
                        captured.timepoint(),
                    )
                    .map(|source| newvolim_protocol::LayerSourceAuthority {
                        layer_id: layer.layer_id,
                        source,
                    })
                    .map_err(|error| {
                        CanonicalApiError::new(StatusCode::CONFLICT, error.to_string())
                    })
            })
            .collect::<Result<Vec<_>, _>>()?;
        if actual != expected {
            return Err(CanonicalApiError::from((
                StatusCode::CONFLICT,
                "volume scene layer publications changed before render admission".to_owned(),
            )));
        }
    }
    let captured_session = Some(captured);
    let session_prepare_ms = session_started.elapsed().as_secs_f64() * 1_000.0;
    let (response, response_receiver) = oneshot::channel();
    state
        .render_queue
        .try_send(RenderDispatchCommand::Render(FrameJob {
            admission: FrameAdmission {
                admitted_at: Instant::now(),
                request_generation: request.request_id,
                session_id,
                response,
            },
            scene: FrameSceneAuthority {
                session_prepare_ms,
                captured_session,
                _dataset_read_leases: dataset_read_leases,
                prepared_scene,
                sessions: state.sessions.clone(),
                annotations: state.annotations.clone(),
                annotation_roots: state.catalog_snapshot()?.overlays.clone(),
                features: state.features.clone(),
                object_overlays: request.object_overlays,
                selected_label_overlays: request.selected_label_overlays,
                instance_overlays: request.instance_overlays,
                movie_scene: request.movie_scene,
                root,
                feature_root,
            },
            request: FrameRenderRequest {
                size,
                controls,
                render_work,
                wants_depth: request.depth,
                lossy_interactive: request.lossy_interactive,
                view: request.view,
                #[cfg(test)]
                crosshair,
                #[cfg(test)]
                slice_zooms,
            },
        }))
        .map_err(|error| match error {
            mpsc::error::TrySendError::Full(_) => (
                StatusCode::TOO_MANY_REQUESTS,
                "render admission queue is full; retry the newest view".to_owned(),
            ),
            mpsc::error::TrySendError::Closed(_) => (
                StatusCode::SERVICE_UNAVAILABLE,
                "renderer is shutting down".to_owned(),
            ),
        })?;
    let rendered = response_receiver
        .await
        .map_err(|_| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "renderer stopped before completing the request".to_owned(),
            )
        })?
        .map_err(|error| {
            let status = if error == SUPERSEDED_MESSAGE {
                StatusCode::CONFLICT
            } else if error == PENDING_SESSION_LIMIT_MESSAGE {
                StatusCode::TOO_MANY_REQUESTS
            } else if is_unrenderable(&error) {
                StatusCode::UNPROCESSABLE_ENTITY
            } else {
                StatusCode::INTERNAL_SERVER_ERROR
            };
            (status, error)
        })?;

    Ok(rendered)
}

/// Crosshair coordinates are meaningful only for orthogonal views. Accepting a partial tuple
/// would silently substitute the centre slice for a user-selected location, so the wire format
/// is deliberately all-or-nothing.
pub(crate) fn request_crosshair(request: &FrameRequest) -> Result<Option<[u32; 3]>, String> {
    match (request.view, request.x, request.y, request.z) {
        (RenderView::Volume, None, None, None) => Ok(None),
        (RenderView::Volume, _, _, _) => {
            Err("volume frame requests must not include crosshair coordinates".to_owned())
        }
        (RenderView::Orthogonal, None, None, None) => Ok(None),
        (RenderView::Orthogonal, Some(x), Some(y), Some(z)) => Ok(Some([x, y, z])),
        (RenderView::Orthogonal, _, _, _) => Err(
            "orthogonal frame requests must provide all of x, y, and z or omit all three"
                .to_owned(),
        ),
    }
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
    State(state): State<AppState>,
) -> Response {
    if !volume_renderer_available() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(newvolim_protocol::ApiProblem::new(
                "unavailableCapability",
                "server capability `volume-renderer` is not installed",
            )),
        )
            .into_response();
    }
    let session_id = SessionId::Socket(state.next_session_id.fetch_add(1, Ordering::Relaxed));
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

fn spawn_socket_render(
    state: AppState,
    session_id: SessionId,
    generation: u64,
    request: FrameRequest,
    preview_sent: bool,
    refinement_passes: u16,
    refinement: RefinementTelemetry,
    work: VolumeRenderWork,
    prepared_scene: Arc<std::sync::OnceLock<PreparedScientificScene>>,
    source_authorities: Vec<newvolim_protocol::LayerSourceAuthority>,
    delay: Option<Duration>,
    completed: mpsc::UnboundedSender<SocketRenderCompletion>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if let Some(delay) = delay {
            tokio::time::sleep(delay).await;
        }
        let result = enqueue_render_work(
            &state,
            session_id,
            request.clone(),
            work,
            Some(prepared_scene.clone()),
            Some(&source_authorities),
        )
        .await;
        let _ = completed.send(SocketRenderCompletion {
            generation,
            request,
            preview_sent,
            refinement_passes,
            refinement,
            work,
            prepared_scene,
            source_authorities,
            result,
        });
    })
}

/// Replace one socket waiter as a single operation. Aborting a Tokio handle alone detaches work
/// already admitted to the dispatcher; cancelling its pending job first also releases captured
/// dataset leases and scene state before the next camera request is spawned.
async fn replace_socket_render(
    active: &mut Option<tokio::task::JoinHandle<()>>,
    queue: &mpsc::Sender<RenderDispatchCommand>,
    session_id: SessionId,
    spawn: impl FnOnce() -> tokio::task::JoinHandle<()>,
) {
    if let Some(previous) = active.take() {
        previous.abort();
        // Await cancellation so the old waiter cannot enqueue after CancelPending. The dispatcher
        // command then either drops its already-queued FrameJob (and leases) or is a no-op because
        // the bounded Palace pass had already started.
        let _ = previous.await;
        let _ = queue
            .send(RenderDispatchCommand::CancelPending(session_id))
            .await;
    }
    *active = Some(spawn());
}

async fn send_socket_volume(
    socket: &mut WebSocket,
    request: &FrameRequest,
    mut rendered: RenderedFrame,
    progress: &'static str,
    refinement: RefinementTelemetry,
) -> Result<(), axum::Error> {
    if !request.depth {
        rendered.payload.depth = None;
    }
    let codec = rendered.payload.codec;
    let progress = match progress {
        "preview" => FrameProgress::Preview,
        "refining" => FrameProgress::Refining,
        "final" => FrameProgress::Final,
        other => {
            return Err(axum::Error::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("unsupported volume frame progress {other}"),
            )));
        }
    };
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

/// Revalidate a scene against the gated publication authority used by session/cache installation.
/// Installation is not a permanent lease: managed jobs may publish while a socket remains open.
fn volume_scene_authority_matches(
    state: &AppState,
    scene: &newvolim_protocol::VolumeScene,
) -> Result<bool, CanonicalApiError> {
    if scene.sources.is_empty() {
        return Ok(false);
    }
    for authority in &scene.sources {
        let (dataset_id, _, root) =
            state.resolve_canonical_dataset_record(&authority.source.dataset_id)?;
        let (publication, source_revision) = state
            .sessions
            .source_authority(dataset_id.as_str(), &root)
            .map_err(|error| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        if dataset_id != authority.source.dataset_id
            || publication != authority.source.publication
            || source_revision != authority.source.source_revision
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Socket presentation is latest-only. Keeping this decision as one predicate prevents a future
/// transport optimization from publishing a stale result while the browser applies a different
/// request-history policy.
pub(crate) const fn socket_completion_is_current(
    completed_generation: u64,
    current_generation: u64,
) -> bool {
    completed_generation == current_generation
}

/// Receive camera changes while Palace is refining. One settled request may produce a first
/// `refining` image and one `final` image; intermediate passes stay on the GPU. A newer request
/// aborts this socket's waiter immediately, enters the global newest-per-session queue, and the
/// bounded active Palace pass remains the only unavoidable cancellation latency.
async fn serve_frame_socket(mut socket: WebSocket, state: AppState, session_id: SessionId) {
    const MAX_REFINEMENT_PASSES: u16 = 128;
    const REFINEMENT_CHECKPOINT_MS: f64 = 600.0;
    const MAX_RETAINED_VOLUME_SCENES: usize = 8;
    let (completed_tx, mut completed_rx) = mpsc::unbounded_channel();
    let mut generation = 0_u64;
    let mut active: Option<tokio::task::JoinHandle<()>> = None;
    // Scene revisions are immutable for this socket. Camera messages refer to them by number and
    // therefore never repeat dataset/layer/overlay state on pointer motion.
    let mut volume_scenes = HashMap::<u64, InstalledVolumeScene>::new();

    loop {
        tokio::select! {
        message = crate::http::websocket::receive_ws::<endpoints::FrameSocket>(
            &mut socket,
            MAX_SOCKET_REQUEST_BYTES,
        ) => {
            let Some(message) = message else { break };
            let request = match message {
                Ok(crate::http::websocket::InboundWebSocket::Text(request)) => request,
                Ok(crate::http::websocket::InboundWebSocket::Binary(
                    newvolim_protocol::FrameSocketBinaryCommand::SetVolumeScene(message),
                )) => {
                    let authority_matches = match volume_scene_authority_matches(&state, &message.scene) {
                        Ok(matches) => matches,
                        Err(error) => {
                            let (status, message) = error.into_parts();
                            if send_socket_error(&mut socket, None, status, &message)
                                .await
                                .is_err()
                            {
                                break;
                            }
                            continue;
                        }
                    };
                    if !authority_matches {
                        if send_socket_error(
                            &mut socket,
                            None,
                            StatusCode::CONFLICT,
                            "volume scene dataset publication changed; reload the scene",
                        )
                        .await
                        .is_err()
                        {
                            break;
                        }
                        continue;
                    }
                    if let Some(existing) = volume_scenes.get(&message.scene_revision) {
                        if existing.scene != message.scene
                            && send_socket_error(
                                &mut socket,
                                None,
                                StatusCode::CONFLICT,
                                "volume scene revision was reused with different state",
                            )
                            .await
                            .is_err()
                        {
                            break;
                        }
                    } else {
                        while volume_scenes.len() >= MAX_RETAINED_VOLUME_SCENES {
                            let Some(oldest) = volume_scenes.keys().copied().min() else {
                                break;
                            };
                            volume_scenes.remove(&oldest);
                        }
                        volume_scenes.insert(
                            message.scene_revision,
                            InstalledVolumeScene {
                                scene: message.scene,
                                prepared: Arc::new(std::sync::OnceLock::new()),
                            },
                        );
                    }
                    continue;
                }
                Ok(crate::http::websocket::InboundWebSocket::Binary(
                    newvolim_protocol::FrameSocketBinaryCommand::RetireVolumeScene(message),
                )) => {
                    volume_scenes.remove(&message.scene_revision);
                    continue;
                }
                Ok(crate::http::websocket::InboundWebSocket::Binary(
                    newvolim_protocol::FrameSocketBinaryCommand::RenderVolume(camera),
                )) => {
                    let Some(installed) = volume_scenes.get(&camera.scene_revision).cloned() else {
                        if send_socket_error(
                            &mut socket,
                            Some(camera.request_id),
                            StatusCode::CONFLICT,
                            "unknown volume scene revision",
                        )
                        .await
                        .is_err()
                        {
                            break;
                        }
                        continue;
                    };
                    let authority_matches = match volume_scene_authority_matches(&state, &installed.scene) {
                        Ok(matches) => matches,
                        Err(error) => {
                            let (status, message) = error.into_parts();
                            if send_socket_error(
                                &mut socket,
                                Some(camera.request_id),
                                status,
                                &message,
                            )
                            .await
                            .is_err()
                            {
                                break;
                            }
                            continue;
                        }
                    };
                    if !authority_matches {
                        volume_scenes.remove(&camera.scene_revision);
                        if send_socket_error(
                            &mut socket,
                            Some(camera.request_id),
                            StatusCode::CONFLICT,
                            "volume scene dataset publication changed; reinstall the scene",
                        )
                        .await
                        .is_err()
                        {
                            break;
                        }
                        continue;
                    }
                    let source_authorities = installed.scene.sources.clone();
                    let Some(primary_source) = source_authorities.first() else {
                        continue;
                    };
                    let request = FrameRequest {
                        dataset: primary_source.source.dataset_id.as_str().to_owned(),
                        render_client: newvolim_protocol::RenderClientId::new(
                            std::num::NonZeroU64::MIN,
                        ),
                        render_stream: newvolim_protocol::RenderStreamId::VOLUME,
                        width: camera.width,
                        height: camera.height,
                        orbit_x: 0,
                        orbit_y: 0,
                        zoom: camera.zoom,
                        focus_xyz: camera.focus_xyz,
                        orientation: Some(camera.orientation),
                        request_id: camera.request_id,
                        view_generation: camera.view_generation,
                        scene_revision: camera.scene_revision,
                        view: RenderView::Volume,
                        render_intent: camera.render_intent,
                        depth: camera.depth,
                        lossy_interactive: camera.lossy_interactive,
                        x: None,
                        y: None,
                        z: None,
                        slice_axis: DEFAULT_SLICE_AXIS,
                        slice_zooms: None,
                        object_overlays: installed.scene.object_overlays,
                        selected_label_overlays: installed.scene.selected_label_overlays,
                        movie_scene: installed.scene.movie_scene,
                        instance_overlays: installed.scene.instance_overlays,
                    };
                    generation = generation.wrapping_add(1);
                    let work = if cfg!(feature = "renderer-native")
                        && request.render_intent == VolumeRenderIntent::Final
                    {
                        VolumeRenderWork::Refine
                    } else {
                        VolumeRenderWork::Present(request.render_intent)
                    };
                    replace_socket_render(&mut active, &state.render_queue, session_id, || spawn_socket_render(
                        state.clone(),
                        session_id,
                        generation,
                        request,
                        false,
                        0,
                        RefinementTelemetry::default(),
                        work,
                        installed.prepared,
                        source_authorities,
                        None,
                        completed_tx.clone(),
                    )).await;
                    continue;
                }
                Ok(crate::http::websocket::InboundWebSocket::Closed) => break,
                Ok(crate::http::websocket::InboundWebSocket::Control) => continue,
                Err(error) => {
                    if send_socket_error(&mut socket, None, StatusCode::BAD_REQUEST, &error)
                        .await
                        .is_err()
                    {
                        break;
                    }
                    continue;
                }
            };
            match request {
                SocketRequest::Channel(edit) => {
                    let request_id = edit.request_id;
                    let dataset = edit.dataset.clone();
                    match apply_channel_edit(&state, edit.dataset, edit.edit).await {
                        Ok(layers) => {
                            let reply = FrameSocketControlReply::Channels {
                                request_id,
                                dataset,
                                layers,
                            };
                            if crate::http::websocket::send_ws_text::<endpoints::FrameSocket>(
                                &mut socket,
                                &reply,
                            )
                            .await
                            .is_err()
                            {
                                break;
                            }
                        }
                        Err(error) => {
                            let (status, message) = error.into_parts();
                            if send_socket_error(
                                &mut socket,
                                Some(request_id),
                                status,
                                &message,
                            )
                            .await
                            .is_err()
                            {
                                break;
                            }
                        }
                    }
                }
                SocketRequest::Visibility(edit) => {
                    let request_id = edit.request_id;
                    let dataset = edit.dataset.clone();
                    match apply_layer_visibility(&state, edit.dataset, edit.layer_id, edit.visible)
                        .await
                    {
                        Ok(layers) => {
                            let reply = FrameSocketControlReply::Channels {
                                request_id,
                                dataset,
                                layers,
                            };
                            if crate::http::websocket::send_ws_text::<endpoints::FrameSocket>(
                                &mut socket,
                                &reply,
                            )
                            .await
                            .is_err()
                            {
                                break;
                            }
                        }
                        Err(error) => {
                            let (status, message) = error.into_parts();
                            if send_socket_error(
                                &mut socket,
                                Some(request_id),
                                status,
                                &message,
                            )
                            .await
                            .is_err()
                            {
                                break;
                            }
                        }
                    }
                }
                SocketRequest::Frame(request) => {
                    if send_socket_error(
                        &mut socket,
                        Some(request.request_id),
                        StatusCode::BAD_REQUEST,
                        "JSON frame requests were removed; use SetVolumeScene and RenderVolume binary messages",
                    )
                    .await
                    .is_err()
                    {
                        break;
                    }
                }
            }
        }
        Some(completion) = completed_rx.recv() => {
            if !socket_completion_is_current(completion.generation, generation) {
                // A completion owns the request identity captured when it was admitted. Once a
                // newer generation exists it is never published under the socket's current
                // presentation history: the queued newest request is the sole authority. This
                // makes server completion and browser acceptance the same latest-wins rule.
                continue;
            }
            active = None;
            let request_id = completion.request.request_id;
            // Rendering held a job-system dataset read lease through source IO and encoding.
            // Reacquire it for the authority check + socket write so a publication in the small
            // handoff gap can only make this completion conflict, never become visible as current.
            let presentation_sources = completion.source_authorities.clone();
            let _presentation_lease = match state
                .jobs
                .acquire_dataset_reads(presentation_sources.iter().map(|source| {
                    newvolim_protocol::DatasetId(source.source.dataset_id.as_str().to_owned())
                }))
                .await
            {
                Ok(lease) => lease,
                Err(message) => {
                    if send_socket_error(
                        &mut socket,
                        Some(request_id),
                        StatusCode::SERVICE_UNAVAILABLE,
                        &message,
                    )
                    .await
                    .is_err()
                    {
                        break;
                    }
                    continue;
                }
            };
            let current_authority = presentation_sources.iter().try_fold(
                true,
                |all_match, expected| {
                    state
                        .resolve_canonical_dataset_record(&expected.source.dataset_id)
                        .and_then(|(dataset, _, root)| {
                            state
                                .sessions
                                .source_authority(dataset.as_str(), &root)
                                .map(|(publication, source_revision)| {
                                    all_match
                                        && dataset == expected.source.dataset_id
                                        && publication == expected.source.publication
                                        && source_revision == expected.source.source_revision
                                })
                                .map_err(|message| {
                                    CanonicalApiError::new(
                                        StatusCode::INTERNAL_SERVER_ERROR,
                                        message,
                                    )
                                })
                        })
                },
            );
            match current_authority {
                Ok(true) => {}
                Ok(false) => {
                    if send_socket_error(
                        &mut socket,
                        Some(request_id),
                        StatusCode::CONFLICT,
                        "volume source publication changed before presentation",
                    )
                    .await
                    .is_err()
                    {
                        break;
                    }
                    continue;
                }
                Err(error) => {
                    let (status, message) = error.into_parts();
                    if send_socket_error(&mut socket, Some(request_id), status, &message)
                        .await
                        .is_err()
                    {
                        break;
                    }
                    continue;
                }
            }
            match completion.result {
                Ok(RenderOutput::Volume(rendered)) => {
                    let final_frame = rendered.progress == "final";
                    let interactive = matches!(
                        completion.work,
                        VolumeRenderWork::Present(VolumeRenderIntent::Interactive)
                    );
                    if final_frame || interactive {
                        let progress = if final_frame { "final" } else { "preview" };
                        if send_socket_volume(
                            &mut socket,
                            &completion.request,
                            rendered,
                            progress,
                            completion.refinement,
                        )
                            .await
                            .is_err()
                        {
                            break;
                        }
                    } else {
                        let checkpoint = completion.preview_sent
                            && matches!(
                                completion.work,
                                VolumeRenderWork::Present(VolumeRenderIntent::Settled)
                            );
                        if (!completion.preview_sent || checkpoint)
                            && send_socket_volume(
                                &mut socket,
                                &completion.request,
                                rendered,
                                "refining",
                                completion.refinement,
                            )
                            .await
                            .is_err()
                        {
                            break;
                        }
                        replace_socket_render(&mut active, &state.render_queue, session_id, || spawn_socket_render(
                            state.clone(),
                            session_id,
                            generation,
                            completion.request,
                            true,
                            completion.refinement_passes,
                            completion.refinement,
                            VolumeRenderWork::Refine,
                            completion.prepared_scene,
                            completion.source_authorities,
                            Some(PALACE_REFINEMENT_IDLE),
                            completed_tx.clone(),
                        )).await;
                    }
                }
                Ok(RenderOutput::Refinement(refined)) => {
                    let mut refinement = completion.refinement;
                    refinement.passes = refinement.passes.saturating_add(1);
                    refinement.render_ms += refined.render_ms;
                    refinement.gpu_ms += refined.native_timings.resolve_readback_ms;
                    refinement.queue_ms += refined.queue_ms;
                    refinement.since_present_ms += refined.render_ms;
                    let _renderer = refined.renderer;
                    if completion.refinement_passes >= MAX_REFINEMENT_PASSES {
                        if send_socket_error(
                            &mut socket,
                            Some(request_id),
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "Palace did not converge within the bounded refinement pass limit",
                        )
                        .await
                        .is_err()
                        {
                            break;
                        }
                    } else {
                        let work = if refined.progress == "final"
                            || refinement.since_present_ms >= REFINEMENT_CHECKPOINT_MS
                        {
                            refinement.since_present_ms = 0.0;
                            VolumeRenderWork::Present(VolumeRenderIntent::Settled)
                        } else {
                            VolumeRenderWork::Refine
                        };
                        replace_socket_render(&mut active, &state.render_queue, session_id, || spawn_socket_render(
                            state.clone(),
                            session_id,
                            generation,
                            completion.request,
                            true,
                            completion.refinement_passes.saturating_add(1),
                            refinement,
                            work,
                            completion.prepared_scene,
                            completion.source_authorities,
                            None,
                            completed_tx.clone(),
                        )).await;
                    }
                }
                #[cfg(test)]
                Ok(RenderOutput::Orthogonal(_)) => {
                    unreachable!("orthogonal socket requests are rejected")
                }
                Err(error) => {
                    let (status, message) = error.into_parts();
                    if completion.work == VolumeRenderWork::Refine
                        && completion.refinement_passes == 0
                        && completion.request.render_intent == VolumeRenderIntent::Final
                    {
                        replace_socket_render(&mut active, &state.render_queue, session_id, || spawn_socket_render(
                            state.clone(),
                            session_id,
                            generation,
                            completion.request,
                            true,
                            0,
                            completion.refinement,
                            VolumeRenderWork::Present(VolumeRenderIntent::Settled),
                            completion.prepared_scene,
                            completion.source_authorities,
                            None,
                            completed_tx.clone(),
                        )).await;
                        continue;
                    }
                    if send_socket_error(&mut socket, Some(request_id), status, &message)
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            }
        }
        else => break,
        }
    }
    if let Some(active) = active {
        active.abort();
    }
    // Session ids are never reused. Explicitly retire this socket's ordering state and pending
    // frame instead of relying on an LRU heuristic in the long-lived renderer task.
    let _ = state
        .render_queue
        .send(RenderDispatchCommand::Close(session_id))
        .await;
}

async fn send_socket_error(
    socket: &mut WebSocket,
    request_id: Option<u64>,
    status: StatusCode,
    message: &str,
) -> Result<(), axum::Error> {
    let error = FrameSocketControlReply::Error {
        request_id,
        status: status.as_u16(),
        message: message.to_owned(),
        code: if is_unrenderable(message) {
            Some("unrenderable".to_owned())
        } else if message == SUPERSEDED_MESSAGE {
            Some("superseded".to_owned())
        } else {
            None
        },
    };
    crate::http::websocket::send_ws_text::<endpoints::FrameSocket>(socket, &error).await
}
