use crate::render::dispatcher::pending::PENDING_SESSION_LIMIT_MESSAGE;
use crate::render::dispatcher::pending::SUPERSEDED_MESSAGE;
use crate::{
    apply_channel_edit, apply_layer_visibility, default_slice_axis, SocketRequest,
    MAX_SOCKET_REQUEST_BYTES, PALACE_REFINEMENT_IDLE, REQUEST_VIEW_SCOPE,
};
use crate::{
    current_view_scope, endpoints, header, is_unrenderable, mpsc, oneshot, render_volume_frame,
    scoped_blocking, AppState, Arc, BinaryRouteResponse, BinaryVolumeFrame, CameraControls,
    CanonicalApiError, Duration, FeatureStore, FrameCacheTelemetry, FrameJob, FrameProgress,
    FrameRenderer, FrameRequest, FrameSize, FrameSocketControlReply, FrameTimings, HashMap,
    HashSet, HeaderValue, InstalledVolumeScene, Instant, Json, LocalSession, MarkerSet,
    ObjectOverlayRequest, Ordering, PalaceNativeConfig, PalaceNativeService, Path, PendingJobs,
    PersistentRefineResult, PreparedSceneBuilder, PreparedScientificScene, RefinementTelemetry,
    RenderCompletion, RenderDispatchCommand, RenderOutput, RenderStageRelease, RenderView,
    RenderedFrame, RenderedRefinement, Response, SelectedLabel3dRequest, SessionId,
    SocketRenderCompletion, State, StatusCode, VolumeImageCodec, VolumeRenderIntent,
    VolumeRenderWork, WebSocket, WebSocketUpgrade, MAX_FRAME_PIXELS,
};
#[cfg(test)]
use crate::{
    is_dataset_name, movie_job, portable_orthogonal_slice_pngs_for_view,
    render_local_zarr_orthogonal_at_png, PathBuf, RenderedOrthogonal,
};
#[cfg(feature = "renderer-native")]
use crate::{palace_native_scalar_request, PALACE_REFINEMENT_BUDGET};
use axum::response::IntoResponse;
#[cfg(test)]
use newvolim_io::{read_array_info, read_dataset_metadata};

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
    let native_timing = rendered.native_timings.map_or_else(String::new, |timings| {
        format!(
            ", prepare;dur={:.3}, annotation_projection;dur={:.3}, source;dur={:.3};desc=\"{}\", graph;dur={:.3}, overlay_prepare;dur={:.3}, annotation_project_bin_gpu;dur={:.3}, annotation_raster_gpu;dur={:.3}, annotation_resolve_gpu;dur={:.3}, gpu_resolve_readback;dur={:.3}, attachments;dur={:.3}, overlays;dur={:.3}, encode;dur={:.3}",
            rendered.prepare_ms,
            rendered.annotation_projection_ms,
            timings.source_ms,
            if timings.source_cache_hit { "cache-hit" } else { "opened" },
            timings.frame_graph_ms,
            timings.overlay_prepare_ms,
            timings.annotation_project_bin_gpu_ms,
            timings.annotation_raster_gpu_ms,
            timings.annotation_resolve_gpu_ms,
            timings.resolve_readback_ms,
            rendered.attachment_ms,
            rendered.overlay_ms,
            rendered.encode_ms,
        )
    });
    let server_timing = HeaderValue::try_from(format!(
        "render;dur={:.3}, session;dur={:.3}, queue;dur={:.3}, gpu_worker;dur={:.3}, route;desc=\"{}\", objects;desc=\"{}/{}\"{}",
        rendered.render_ms,
        rendered.session_prepare_ms,
        rendered.queue_ms,
        rendered.portable_gpu_ms,
        rendered.renderer,
        rendered.objects_shown,
        rendered.objects_total,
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
                HeaderValue::from_static(rendered.mime_type),
            ),
            (
                header::HeaderName::from_static("server-timing"),
                server_timing,
            ),
        ],
        rendered.png,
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
            admitted_at: Instant::now(),
            request_generation: request.request_id,
            session_prepare_ms,
            captured_session,
            _dataset_read_leases: dataset_read_leases,
            prepared_scene,
            session_id,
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
            response,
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
        rendered.ray_distance_pfm = None;
    }
    let codec = rendered.codec;
    let progress = match progress {
        "preview" => FrameProgress::Preview,
        "refining" => FrameProgress::Refining,
        "final" => FrameProgress::Final,
        other => {
            return Err(axum::Error::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("unsupported volume frame progress {other}"),
            )))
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
            render_ms: rendered.render_ms as f32,
            session_ms: rendered.session_prepare_ms as f32,
            scene_prepare_ms: rendered.prepare_ms as f32,
            annotation_projection_ms: rendered.annotation_projection_ms as f32,
            queue_ms: rendered.queue_ms as f32,
            gpu_ms: rendered.portable_gpu_ms as f32,
            resolve_ms: rendered
                .native_timings
                .map_or(0.0, |timings| timings.resolve_readback_ms) as f32,
            source_ms: rendered
                .native_timings
                .map_or(0.0, |timings| timings.source_ms) as f32,
            frame_graph_ms: rendered
                .native_timings
                .map_or(0.0, |timings| timings.frame_graph_ms) as f32,
            overlay_prepare_ms: rendered
                .native_timings
                .map_or(0.0, |timings| timings.overlay_prepare_ms)
                as f32,
            annotation_project_bin_gpu_ms: rendered
                .native_timings
                .map_or(0.0, |timings| timings.annotation_project_bin_gpu_ms)
                as f32,
            annotation_raster_gpu_ms: rendered
                .native_timings
                .map_or(0.0, |timings| timings.annotation_raster_gpu_ms)
                as f32,
            annotation_resolve_gpu_ms: rendered
                .native_timings
                .map_or(0.0, |timings| timings.annotation_resolve_gpu_ms)
                as f32,
            route_ms: rendered.attachment_ms as f32,
            overlay_ms: rendered.overlay_ms as f32,
            encode_ms: rendered.encode_ms as f32,
            refinement_ms: refinement.render_ms as f32,
            refinement_gpu_ms: refinement.gpu_ms as f32,
            refinement_queue_ms: refinement.queue_ms as f32,
            package_ms: 0.0,
            portable_pack_ms: rendered.portable_phases.pack_ms as f32,
            portable_prepare_ms: rendered.portable_phases.prepare_ms as f32,
            portable_submit_wait_ms: rendered.portable_phases.submit_wait_ms as f32,
            portable_decode_ms: rendered.portable_phases.decode_ms as f32,
        },
        cache: FrameCacheTelemetry {
            chunk_hits: rendered.cache.chunk_hits,
            chunk_misses: rendered.cache.chunk_misses,
            page_hits: rendered.cache.page_hits,
            page_misses: rendered.cache.page_misses,
        },
        portable_passes: u32::try_from(rendered.portable_phases.passes).unwrap_or(u32::MAX),
        refinement_passes: refinement.passes,
        objects_shown: (rendered.objects_total > 0).then_some(rendered.objects_shown),
        objects_total: (rendered.objects_total > 0).then_some(rendered.objects_total),
        color: rendered.png,
        depth: rendered.ray_distance_pfm,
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
                        slice_axis: default_slice_axis(),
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

/// Owns the Palace admission boundary. Exactly one job may be in its serialized GPU stage, while
/// one preceding job may finish CPU overlays/encoding concurrently. Pending work remains
/// latest-only per session and interactive presentation outranks background refinement.
pub(crate) async fn render_dispatcher(
    mut jobs: mpsc::Receiver<RenderDispatchCommand>,
    palace_config: PalaceNativeConfig,
) {
    let (completed_tx, mut completed_rx) = mpsc::unbounded_channel::<RenderCompletion>();
    let (stage_tx, mut stage_rx) = mpsc::unbounded_channel::<u64>();
    #[cfg(feature = "renderer-native")]
    let palace_native = match PalaceNativeService::start(palace_config) {
        Ok(service) => Some(service),
        Err(error) => {
            eprintln!("Palace Vulkan worker unavailable: {error}");
            None
        }
    };
    #[cfg(not(feature = "renderer-native"))]
    let palace_native = {
        let _ = palace_config;
        None::<PalaceNativeService>
    };
    let mut pending = PendingJobs::default();
    let mut gpu_owner = None::<u64>;
    let mut running = HashSet::<u64>::new();
    let mut latest_request = HashMap::<SessionId, u64>::new();
    let mut next_dispatch_id = 1_u64;
    let mut input_open = true;

    loop {
        if gpu_owner.is_none() && running.len() < 2 {
            if let Some(job) = pending.take_next() {
                let dispatch_id = next_dispatch_id;
                next_dispatch_id = next_dispatch_id.wrapping_add(1).max(1);
                running.insert(dispatch_id);
                gpu_owner = Some(dispatch_id);
                start_render(
                    dispatch_id,
                    job,
                    &completed_tx,
                    &stage_tx,
                    palace_native.clone(),
                );
                continue;
            }
        }
        if !input_open && running.is_empty() {
            break;
        }
        tokio::select! {
            command = jobs.recv(), if input_open => match command {
                Some(RenderDispatchCommand::Render(job)) => {
                    let latest = latest_request.entry(job.session_id).or_insert(job.request_generation);
                    if job.request_generation < *latest {
                        let _ = job.response.send(Err(SUPERSEDED_MESSAGE.to_owned()));
                        continue;
                    }
                    *latest = (*latest).max(job.request_generation);
                    if gpu_owner.is_none() && running.len() < 2 {
                    let dispatch_id = next_dispatch_id;
                    next_dispatch_id = next_dispatch_id.wrapping_add(1).max(1);
                    running.insert(dispatch_id);
                    gpu_owner = Some(dispatch_id);
                    start_render(
                        dispatch_id,
                        job,
                        &completed_tx,
                        &stage_tx,
                        palace_native.clone(),
                    );
                    } else {
                        pending.admit(job);
                    }
                }
                Some(RenderDispatchCommand::CancelPending(session_id)) => {
                    pending.cancel(session_id);
                }
                Some(RenderDispatchCommand::Close(session_id)) => {
                    close_render_session(&mut latest_request, &mut pending, session_id);
                }
                None => input_open = false,
            },
            Some(dispatch_id) = stage_rx.recv() => {
                if gpu_owner == Some(dispatch_id) {
                    gpu_owner = None;
                }
            }
            Some(completion) = completed_rx.recv() => {
                running.remove(&completion.dispatch_id);
                if gpu_owner == Some(completion.dispatch_id) {
                    gpu_owner = None;
                }
                let _ = completion.response.send(completion.result);
            }
            else => break,
        }
    }
}

pub(crate) fn close_render_session(
    latest_request: &mut HashMap<SessionId, u64>,
    pending: &mut PendingJobs,
    session_id: SessionId,
) {
    latest_request.remove(&session_id);
    pending.close(session_id);
}

/// The 3D detection markers for a frame: every requested overlay over the session's level-zero
/// spacing, decimated to the default budget.
pub(crate) fn session_object_markers(
    session: &LocalSession,
    features: &FeatureStore,
    root: &Path,
    overlays: &[ObjectOverlayRequest],
    selected_labels: &[SelectedLabel3dRequest],
) -> Result<Arc<MarkerSet>, String> {
    if overlays.is_empty() && selected_labels.is_empty() {
        return Ok(Arc::new(MarkerSet::default()));
    }
    let spacing = session
        .portable_level_spacings()
        .map_err(|error| error.to_string())?
        .into_iter()
        .next()
        .ok_or("object markers need level-zero spacing")?;
    features.scene_markers(
        root,
        overlays,
        selected_labels,
        spacing.map(f64::from),
        newvolim_protocol::DEFAULT_3D_OBJECT_BUDGET,
    )
}

fn refine_volume_frame(
    session: Option<&LocalSession>,
    size: FrameSize,
    controls: CameraControls,
    palace_native: Option<&PalaceNativeService>,
) -> Result<PersistentRefineResult, String> {
    #[cfg(not(feature = "renderer-native"))]
    {
        let _ = (session, size, controls, palace_native);
        Err("native Palace refinement is not installed in this server build".into())
    }
    #[cfg(feature = "renderer-native")]
    {
        let session = session.ok_or("Palace refinement has no captured image recipe")?;
        let (_native_root, transfers) = palace_native_scalar_request(session)
            .ok_or("Palace refinement scene no longer satisfies native capability")?;
        palace_native
            .ok_or("Palace Vulkan worker is unavailable")?
            .refine(size, controls, transfers, PALACE_REFINEMENT_BUDGET)
    }
}

fn prepare_volume_scene(job: &FrameJob) -> Result<PreparedScientificScene, String> {
    PreparedSceneBuilder {
        sessions: &job.sessions,
        annotations: &job.annotations,
        annotation_roots: &job.annotation_roots,
        features: &job.features,
    }
    .prepare(
        job.captured_session.clone(),
        &job.feature_root,
        job.movie_scene.as_ref(),
        &job.object_overlays,
        &job.selected_label_overlays,
        &job.instance_overlays,
    )
}

fn start_render(
    dispatch_id: u64,
    job: FrameJob,
    completed_tx: &mpsc::UnboundedSender<RenderCompletion>,
    stage_tx: &mpsc::UnboundedSender<u64>,
    palace_native: Option<PalaceNativeService>,
) {
    let completed_tx = completed_tx.clone();
    let mut stage = RenderStageRelease {
        dispatch_id,
        sender: stage_tx.clone(),
        released: false,
    };
    scoped_blocking(move || {
        let queue_ms = job.admitted_at.elapsed().as_secs_f64() * 1_000.0;
        let started = Instant::now();
        let result = match job.view {
            RenderView::Volume if job.render_work == VolumeRenderWork::Refine => {
                let session = job
                    .prepared_scene
                    .as_ref()
                    .and_then(|cell| cell.get())
                    .map(|prepared| prepared.session.clone())
                    .unwrap_or_else(|| job.captured_session.clone());
                {
                    refine_volume_frame(
                        session.as_ref(),
                        job.size,
                        job.controls,
                        palace_native.as_ref(),
                    )
                    .map(|refined| {
                        stage.release();
                        let is_final = refined.is_final();
                        RenderOutput::Refinement(RenderedRefinement {
                            render_ms: started.elapsed().as_secs_f64() * 1_000.0,
                            renderer: if is_final {
                                "palace-vulkan-refine-final"
                            } else {
                                "palace-vulkan-refine-preview"
                            },
                            progress: if is_final { "final" } else { "preview" },
                            native_timings: refined.timings,
                            queue_ms,
                        })
                    })
                }
            }
            RenderView::Volume => {
                let prepare_started = Instant::now();
                let prepared = if let Some(cell) = &job.prepared_scene {
                    if let Some(prepared) = cell.get() {
                        Ok(prepared.clone())
                    } else {
                        match prepare_volume_scene(&job) {
                            Ok(prepared) => {
                                let _ = cell.set(prepared.clone());
                                Ok(prepared)
                            }
                            Err(error) => Err(error),
                        }
                    }
                } else {
                    prepare_volume_scene(&job)
                };
                prepared
                    .and_then(|prepared| {
                        let prepare_ms = prepare_started.elapsed().as_secs_f64() * 1_000.0;
                        render_volume_frame(
                            prepared.session.as_ref(),
                            &job.root,
                            job.size,
                            job.controls,
                            &prepared.markers,
                            palace_native.as_ref(),
                            match job.render_work {
                                VolumeRenderWork::Present(intent) => intent,
                                VolumeRenderWork::Refine => unreachable!(),
                            },
                            job.wants_depth,
                            match job.render_work {
                                VolumeRenderWork::Present(VolumeRenderIntent::Interactive)
                                    if job.lossy_interactive =>
                                {
                                    VolumeImageCodec::LossyWebp
                                }
                                VolumeRenderWork::Present(VolumeRenderIntent::Interactive) => {
                                    VolumeImageCodec::LosslessWebp
                                }
                                VolumeRenderWork::Present(
                                    VolumeRenderIntent::Settled | VolumeRenderIntent::Final,
                                ) => VolumeImageCodec::LosslessWebp,
                                VolumeRenderWork::Refine => unreachable!(),
                            },
                            &mut stage,
                        )
                        .map(|frame| {
                            (
                                frame,
                                prepared.markers.shown(),
                                prepared.markers.total(),
                                prepare_ms,
                            )
                        })
                    })
                    .map(|(frame, objects_shown, objects_total, prepare_ms)| {
                        RenderOutput::Volume(RenderedFrame {
                            png: frame.png,
                            mime_type: frame.mime_type,
                            codec: frame.codec.wire_codec(),
                            ray_distance_pfm: frame.ray_distance_pfm,
                            render_ms: started.elapsed().as_secs_f64() * 1_000.0,
                            objects_shown,
                            objects_total,
                            renderer: frame.renderer,
                            progress: if frame.renderer == "palace-vulkan-preview" {
                                "preview"
                            } else {
                                "final"
                            },
                            prepare_ms,
                            annotation_projection_ms: frame.annotation_projection_ms,
                            native_timings: frame.native_timings,
                            portable_gpu_ms: frame.portable_gpu_ms,
                            attachment_ms: frame.attachment_ms,
                            overlay_ms: frame.overlay_ms,
                            encode_ms: frame.encode_ms,
                            queue_ms,
                            session_prepare_ms: job.session_prepare_ms,
                            cache: frame.cache,
                            portable_phases: frame.portable_phases,
                        })
                    })
            }
            #[cfg(test)]
            RenderView::Orthogonal => {
                // Select a level from pane size and 2D zoom, then slice the whole base layer on
                // the CPU. Palace's Vulkan slicer remains the fallback for unsupported stores.
                let session = job
                    .captured_session
                    .clone()
                    .ok_or_else(|| "frame has no captured image recipe".to_owned())
                    .and_then(|mut session| {
                        if let Some(scene) = &job.movie_scene {
                            movie_job::apply_scene(&mut session, scene)?;
                        }
                        Ok(session)
                    });
                let portable = session.and_then(|session| {
                    portable_orthogonal_slice_pngs_for_view(
                        &session,
                        job.crosshair,
                        [job.size.width, job.size.height],
                        job.slice_zooms,
                        job.controls.focus_xyz,
                    )
                });
                match portable {
                    Ok((png, slices)) => Ok(RenderOutput::Orthogonal(RenderedOrthogonal {
                        png,
                        voxel_shape_xyz: slices.voxel_shape_xyz,
                        crosshair_xyz: slices.crosshair_xyz,
                        viewport: true,
                        render_ms: started.elapsed().as_secs_f64() * 1_000.0,
                    })),
                    // Over the per-view decode budget: the Vulkan slicer would read even more.
                    Err(portable_error)
                        if is_unrenderable(&portable_error)
                            || job.captured_session.as_ref().is_some_and(
                                newvolim_portable::comparison_slice::needs_common_frame,
                            ) =>
                    {
                        Err(portable_error)
                    }
                    Err(portable_error) => dataset_xyz_extent(&job.root).and_then(|shape| {
                        let requested = job
                            .crosshair
                            .unwrap_or(std::array::from_fn(|axis| shape[axis] / 2));
                        let crosshair =
                            std::array::from_fn(|axis| requested[axis].min(shape[axis] - 1));
                        render_local_zarr_orthogonal_at_png(
                            job.root,
                            job.size,
                            [crosshair[2], crosshair[1], crosshair[0]],
                        )
                        .map_err(|error| format!("{error} (portable slices: {portable_error})"))
                        .map(|png| {
                            RenderOutput::Orthogonal(RenderedOrthogonal {
                                png,
                                voxel_shape_xyz: shape,
                                crosshair_xyz: crosshair,
                                viewport: false,
                                render_ms: started.elapsed().as_secs_f64() * 1_000.0,
                            })
                        })
                    }),
                }
            }
            #[cfg(not(test))]
            RenderView::Orthogonal => Err(
                "orthogonal socket rendering was retired; 2D panes use raw source chunks".into(),
            ),
        };
        let _ = completed_tx.send(RenderCompletion {
            dispatch_id,
            response: job.response,
            result,
        });
    });
}

#[cfg(test)]
pub(crate) fn dataset_xyz_extent(root: &Path) -> Result<[u32; 3], String> {
    let metadata = read_dataset_metadata(root).map_err(|error| error.to_string())?;
    let multiscale = metadata
        .multiscales
        .first()
        .ok_or_else(|| "dataset has no OME-NGFF multiscale".to_owned())?;
    let level = multiscale
        .datasets
        .first()
        .ok_or_else(|| "multiscale has no dataset level".to_owned())?;
    let array = read_array_info(root, &level.path).map_err(|error| error.to_string())?;
    let mut xyz = [0_u32; 3];
    for (output_axis, name) in ["x", "y", "z"].into_iter().enumerate() {
        let input_axis = multiscale
            .axes
            .iter()
            .position(|axis| axis.name.eq_ignore_ascii_case(name));
        if name == "z" && input_axis.is_none() {
            xyz[output_axis] = 1;
            continue;
        }
        let input_axis = input_axis.ok_or_else(|| format!("multiscale is missing {name} axis"))?;
        xyz[output_axis] = array
            .shape
            .get(input_axis)
            .copied()
            .and_then(|value| u32::try_from(value).ok())
            .filter(|&value| value != 0)
            .ok_or_else(|| format!("{name} axis does not have a nonzero u32 extent"))?;
    }
    Ok(xyz)
}

pub(crate) fn validate_frame_extent(width: u32, height: u32) -> Result<(), String> {
    let pixels = u64::from(width) * u64::from(height);
    if pixels > MAX_FRAME_PIXELS {
        return Err(format!(
            "requested frame is {pixels} pixels; limit is {MAX_FRAME_PIXELS}"
        ));
    }
    Ok(())
}

/// Bound aggregate renderer output before a request enters the single Palace queue. An
/// orthogonal reply contains three independently allocated PNG frames, so treating it as one
/// frame would let a client bypass the same memory/backpressure limit applied to volume views.
pub(crate) fn validate_render_extent(
    width: u32,
    height: u32,
    view: RenderView,
) -> Result<(), String> {
    if view == RenderView::Volume {
        return validate_frame_extent(width, height);
    }
    let multiplier = match view {
        RenderView::Volume => 1,
        RenderView::Orthogonal => 3,
    };
    let pixels = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|pixels| pixels.checked_mul(multiplier))
        .ok_or_else(|| {
            "requested frame dimensions overflow the aggregate pixel budget".to_owned()
        })?;
    if pixels > MAX_FRAME_PIXELS {
        return Err(format!(
            "requested {view:?} output is {pixels} pixels; aggregate limit is {MAX_FRAME_PIXELS}"
        ));
    }
    Ok(())
}
