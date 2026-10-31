// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use super::*;

pub(super) async fn render_frame(
    State(state): State<AppState>,
    Json(request): Json<FrameRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    if request.view != RenderView::Volume {
        return Err((
            StatusCode::BAD_REQUEST,
            "HTTP /v1/frame returns one volume image; use WebSocket for orthogonal frames".into(),
        ));
    }
    // Stateless HTTP callers share the anonymous session. WebSocket connections receive a
    // unique server-assigned session below, which prevents cross-connection supersession.
    let rendered = enqueue_render(&state, SessionId(0), request).await?;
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
    Ok((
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
    ))
}

/// Shares admission, extent, source authorization, and renderer controls across HTTP and
/// WebSocket transports. The dispatcher's response is final today; the protocol makes that
/// explicit so later preview/refining messages do not alter a client's frame contract.
pub(super) async fn enqueue_render(
    state: &AppState,
    session_id: SessionId,
    request: FrameRequest,
) -> Result<RenderOutput, (StatusCode, String)> {
    let intent = request.render_intent;
    enqueue_render_work(
        state,
        session_id,
        request,
        VolumeRenderWork::Present(intent),
        None,
    )
    .await
}

async fn enqueue_render_work(
    state: &AppState,
    session_id: SessionId,
    request: FrameRequest,
    render_work: VolumeRenderWork,
    prepared_scene: Option<Arc<std::sync::OnceLock<Result<PreparedScientificScene, String>>>>,
) -> Result<RenderOutput, (StatusCode, String)> {
    let session_started = Instant::now();
    validate_render_extent(request.width, request.height, request.view)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    if request.slice_axis > 2 {
        return Err((
            StatusCode::BAD_REQUEST,
            "sliceAxis must be 0, 1, or 2".to_owned(),
        ));
    }
    let size = FrameSize::new(request.width, request.height)
        .map_err(|error| (StatusCode::BAD_REQUEST, error.to_string()))?;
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
            .map_err(|error| (StatusCode::BAD_REQUEST, error.to_string()))?,
        RenderView::Orthogonal => {
            if slice_zooms
                .iter()
                .any(|zoom| !zoom.is_finite() || *zoom < 0.25)
            {
                return Err((
                    StatusCode::BAD_REQUEST,
                    "2D zoom must be finite and at least 0.25".to_owned(),
                ));
            }
            if controls.focus_xyz.is_some_and(|focus| {
                focus
                    .iter()
                    .any(|value| !value.is_finite() || !(0.0..=1.0).contains(value))
            }) {
                return Err((
                    StatusCode::BAD_REQUEST,
                    "2D focus must be normalized to finite values in 0..=1".to_owned(),
                ));
            }
            controls
        }
    };
    let crosshair =
        request_crosshair(&request).map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    let root = state.resolve_dataset(&request.dataset)?;
    let feature_root = state.resolve_features(&request.dataset)?;
    let captured_session = Some(
        state
            .sessions
            .session_for(&request.dataset, &root)
            .map_err(|e| (StatusCode::BAD_REQUEST, e))?,
    );
    let session_prepare_ms = session_started.elapsed().as_secs_f64() * 1_000.0;
    let (response, response_receiver) = oneshot::channel();
    state
        .render_queue
        .try_send(RenderDispatchCommand::Render(FrameJob {
            admitted_at: Instant::now(),
            request_generation: request.request_id,
            session_prepare_ms,
            captured_session,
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
            crosshair,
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
pub(super) fn request_crosshair(request: &FrameRequest) -> Result<Option<[u32; 3]>, String> {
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

pub(super) fn resolve_frame_dataset(
    datasets: &HashMap<String, PathBuf>,
    dataset: &str,
) -> Result<PathBuf, (StatusCode, String)> {
    if !is_dataset_name(dataset) {
        return Err((
            StatusCode::BAD_REQUEST,
            "frame dataset name is invalid".to_owned(),
        ));
    }
    datasets.get(dataset).cloned().ok_or_else(|| {
        (
            StatusCode::NOT_FOUND,
            "unknown configured frame dataset".to_owned(),
        )
    })
}

pub(super) async fn frame_socket(
    upgrade: WebSocketUpgrade,
    State(state): State<AppState>,
) -> impl IntoResponse {
    let session_id = SessionId(state.next_session_id.fetch_add(1, Ordering::Relaxed));
    let scope = current_view_scope();
    upgrade.on_upgrade(move |socket| {
        REQUEST_VIEW_SCOPE.scope(scope, serve_frame_socket(socket, state, session_id))
    })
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
    prepared_scene: Arc<std::sync::OnceLock<Result<PreparedScientificScene, String>>>,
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
            result,
        });
    })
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
    let bytes = frame.encode().map_err(|message| {
        axum::Error::new(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            message,
        ))
    })?;
    socket.send(Message::Binary(bytes.into())).await
}

/// Receive camera changes while Palace is refining. One settled request may produce a first
/// `refining` image and one `final` image; intermediate passes stay on the GPU. A newer request
/// aborts this socket's waiter immediately, enters the global newest-per-session queue, and the
/// bounded active Palace pass remains the only unavoidable cancellation latency.
async fn serve_frame_socket(mut socket: WebSocket, state: AppState, session_id: SessionId) {
    const MAX_REFINEMENT_PASSES: u16 = 128;
    const REFINEMENT_CHECKPOINT_MS: f64 = 600.0;
    let (completed_tx, mut completed_rx) = mpsc::unbounded_channel();
    let mut generation = 0_u64;
    let mut last_presented_generation = 0_u64;
    let mut active: Option<tokio::task::JoinHandle<()>> = None;
    // Scene revisions are immutable for this socket. Camera messages refer to them by number and
    // therefore never repeat dataset/layer/overlay state on pointer motion.
    let mut volume_scenes = HashMap::<u64, InstalledVolumeScene>::new();

    loop {
        tokio::select! {
        message = socket.recv() => {
        let Some(message) = message else { break };
        let message = match message {
            Ok(Message::Text(text)) => {
                if text.len() > MAX_SOCKET_REQUEST_BYTES {
                    if send_socket_error(
                        &mut socket,
                        None,
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "frame request is too large",
                    )
                    .await
                    .is_err()
                    {
                        break;
                    }
                    continue;
                }
                text
            }
            Ok(Message::Binary(bytes)) => {
                let kind = bytes.get(6).copied();
                if kind == Some(2) {
                    match newvolim_protocol::BinarySetVolumeScene::decode(&bytes) {
                        Ok(message) => {
                            if let Some(existing) = volume_scenes.get(&message.scene_revision) {
                                if existing.scene != message.scene {
                                    if send_socket_error(
                                        &mut socket,
                                        None,
                                        StatusCode::CONFLICT,
                                        "volume scene revision was reused with different state",
                                    ).await.is_err() { break; }
                                }
                            } else {
                                volume_scenes.insert(message.scene_revision, InstalledVolumeScene {
                                    scene: message.scene,
                                    prepared: Arc::new(std::sync::OnceLock::new()),
                                });
                            }
                            continue;
                        }
                        Err(error) => {
                            eprintln!("binary SetVolumeScene rejected: {error}");
                            if send_socket_error(&mut socket, None, StatusCode::BAD_REQUEST, &error)
                                .await.is_err() { break; }
                            continue;
                        }
                    }
                }
                if kind == Some(3) {
                    let camera = match newvolim_protocol::BinaryRenderVolume::decode(&bytes) {
                        Ok(camera) => camera,
                        Err(error) => {
                            if send_socket_error(&mut socket, None, StatusCode::BAD_REQUEST, &error)
                                .await.is_err() { break; }
                            continue;
                        }
                    };
                    let Some(installed) = volume_scenes.get(&camera.scene_revision).cloned() else {
                        eprintln!(
                            "binary RenderVolume references unknown scene revision {}; installed revisions: {:?}",
                            camera.scene_revision,
                            volume_scenes.keys().collect::<Vec<_>>()
                        );
                        if send_socket_error(
                            &mut socket,
                            Some(camera.request_id),
                            StatusCode::CONFLICT,
                            "unknown volume scene revision",
                        ).await.is_err() { break; }
                        continue;
                    };
                    let request = FrameRequest {
                        dataset: installed.scene.dataset,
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
                    let work = if request.render_intent == VolumeRenderIntent::Final {
                        VolumeRenderWork::Refine
                    } else {
                        VolumeRenderWork::Present(request.render_intent)
                    };
                    active = Some(spawn_socket_render(
                        state.clone(), session_id, generation, request, false, 0,
                        RefinementTelemetry::default(), work, installed.prepared, None,
                        completed_tx.clone(),
                    ));
                    continue;
                }
                if send_socket_error(
                    &mut socket,
                    None,
                    StatusCode::BAD_REQUEST,
                    "unknown binary frame message",
                ).await.is_err() { break; }
                continue;
            }
            Ok(Message::Close(_)) => break,
            Ok(_) => {
                if send_socket_error(
                    &mut socket,
                    None,
                    StatusCode::BAD_REQUEST,
                    "frame request must be JSON text",
                )
                .await
                .is_err()
                {
                    break;
                }
                continue;
            }
            Err(_) => break,
        };
        match serde_json::from_str::<SocketRequest>(&message) {
            Ok(SocketRequest::Channel(edit)) => {
                let request_id = edit.request_id;
                let dataset = edit.dataset.clone();
                let reply = match apply_channel_edit(&state, edit.dataset, edit.edit).await {
                    Ok(layers) => serde_json::to_string(&FrameSocketControlReply::Channels {
                        request_id,
                        dataset,
                        layers,
                    })
                    .expect("FrameSocketControlReply is serializable"),
                    Err((status, message)) => {
                        if send_socket_error(&mut socket, Some(request_id), status, &message)
                            .await
                            .is_err()
                        {
                            break;
                        }
                        continue;
                    }
                };
                if socket.send(Message::Text(reply.into())).await.is_err() {
                    break;
                }
                continue;
            }
            Ok(SocketRequest::Visibility(edit)) => {
                let request_id = edit.request_id;
                let dataset = edit.dataset.clone();
                let reply =
                    match apply_layer_visibility(&state, edit.dataset, edit.layer_id, edit.visible)
                        .await
                    {
                        Ok(layers) => serde_json::to_string(&FrameSocketControlReply::Channels {
                            request_id,
                            dataset,
                            layers,
                        })
                        .expect("FrameSocketControlReply is serializable"),
                        Err((status, message)) => {
                            if send_socket_error(&mut socket, Some(request_id), status, &message)
                                .await
                                .is_err()
                            {
                                break;
                            }
                            continue;
                        }
                    };
                if socket.send(Message::Text(reply.into())).await.is_err() {
                    break;
                }
                continue;
            }
            Ok(SocketRequest::Frame(request)) => {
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
                continue;
            }
            Err(error) => {
                if send_socket_error(
                    &mut socket,
                    None,
                    StatusCode::BAD_REQUEST,
                    &format!("invalid frame request: {error}"),
                )
                .await
                .is_err()
                {
                    break;
                }
                continue;
            }
        }
        }
        Some(completion) = completed_rx.recv() => {
            if completion.generation != generation {
                // A moving camera can submit faster than one Palace pass. The global queue still
                // keeps only the newest pending pose, but an already-running interactive pass is
                // useful: publish it as the next monotonic animation frame instead of throwing it
                // away and starving presentation until pointer input slows down.
                if completion.generation > last_presented_generation
                    && matches!(completion.work, VolumeRenderWork::Present(VolumeRenderIntent::Interactive))
                {
                    if let Ok(RenderOutput::Volume(rendered)) = completion.result {
                        if send_socket_volume(
                            &mut socket,
                            &completion.request,
                            rendered,
                            "preview",
                            completion.refinement,
                        ).await.is_err() {
                            break;
                        }
                        last_presented_generation = completion.generation;
                    }
                }
                continue;
            }
            active = None;
            let request_id = completion.request.request_id;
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
                        last_presented_generation = completion.generation;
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
                        active = Some(spawn_socket_render(
                            state.clone(),
                            session_id,
                            generation,
                            completion.request,
                            true,
                            completion.refinement_passes,
                            completion.refinement,
                            VolumeRenderWork::Refine,
                            completion.prepared_scene,
                            Some(PALACE_REFINEMENT_IDLE),
                            completed_tx.clone(),
                        ));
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
                        active = Some(spawn_socket_render(
                            state.clone(),
                            session_id,
                            generation,
                            completion.request,
                            true,
                            completion.refinement_passes.saturating_add(1),
                            refinement,
                            work,
                            completion.prepared_scene,
                            None,
                            completed_tx.clone(),
                        ));
                    }
                }
                Ok(RenderOutput::Orthogonal(_)) => unreachable!("orthogonal socket requests are rejected"),
                Err((status, message)) => {
                    if completion.work == VolumeRenderWork::Refine
                        && completion.refinement_passes == 0
                        && completion.request.render_intent == VolumeRenderIntent::Final
                    {
                        active = Some(spawn_socket_render(
                            state.clone(),
                            session_id,
                            generation,
                            completion.request,
                            true,
                            0,
                            completion.refinement,
                            VolumeRenderWork::Present(VolumeRenderIntent::Settled),
                            completion.prepared_scene,
                            None,
                            completed_tx.clone(),
                        ));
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
    socket
        .send(Message::Text(
            serde_json::to_string(&error)
                .expect("FrameSocketControlReply is serializable")
                .into(),
        ))
        .await
}

pub(super) const SUPERSEDED_MESSAGE: &str = "superseded by a newer frame request";

pub(super) const SESSION_CLOSED_MESSAGE: &str = "frame session closed";

/// Owns the Palace admission boundary. Exactly one job may be in its serialized GPU stage, while
/// one preceding job may finish CPU overlays/encoding concurrently. Pending work remains
/// latest-only per session and interactive presentation outranks background refinement.
pub(super) async fn render_dispatcher(
    mut jobs: mpsc::Receiver<RenderDispatchCommand>,
    palace_config: PalaceNativeConfig,
) {
    let (completed_tx, mut completed_rx) = mpsc::unbounded_channel::<RenderCompletion>();
    let (stage_tx, mut stage_rx) = mpsc::unbounded_channel::<u64>();
    let palace_native = match PalaceNativeService::start(palace_config) {
        Ok(service) => Some(service),
        Err(error) => {
            eprintln!("Palace Vulkan worker unavailable: {error}");
            None
        }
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
                        admit_pending(&mut pending, job);
                    }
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

pub(super) fn close_render_session(
    latest_request: &mut HashMap<SessionId, u64>,
    pending: &mut PendingJobs,
    session_id: SessionId,
) {
    latest_request.remove(&session_id);
    pending.close(session_id);
}

/// The 3D detection markers for a frame: every requested overlay over the session's level-zero
/// spacing, decimated to the default budget.
pub(super) fn session_object_markers(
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
    let session = session.ok_or("Palace refinement has no captured image recipe")?;
    let (_native_root, transfers) = palace_native_scalar_request(session)
        .ok_or("Palace refinement scene no longer satisfies native capability")?;
    palace_native
        .ok_or("Palace Vulkan worker is unavailable")?
        .refine(size, controls, transfers, PALACE_REFINEMENT_BUDGET)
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
                    .and_then(|prepared| prepared.as_ref().ok())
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
                    cell.get_or_init(|| prepare_volume_scene(&job)).clone()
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
                let calibration = session
                    .as_ref()
                    .ok()
                    .and_then(|session| session.spatial_calibration().ok())
                    .unwrap_or(([1.0; 3], [None, None, None]));
                let time = session
                    .as_ref()
                    .ok()
                    .map(|session| (session.timepoint(), session.timepoint_count()))
                    .unwrap_or((0, 1));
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
                        pyramid_levels: Some(slices.levels),
                        viewport: true,
                        pyramid_shapes_xyz: slices.pyramid_shapes_xyz,
                        voxel_spacing_xyz: calibration.0,
                        spatial_units_xyz: calibration.1.clone(),
                        timepoint: time.0,
                        timepoint_count: time.1,
                        queue_ms,
                        session_prepare_ms: job.session_prepare_ms,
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
                                pyramid_levels: None,
                                viewport: false,
                                pyramid_shapes_xyz: Vec::new(),
                                voxel_spacing_xyz: calibration.0,
                                spatial_units_xyz: calibration.1.clone(),
                                timepoint: time.0,
                                timepoint_count: time.1,
                                queue_ms,
                                session_prepare_ms: job.session_prepare_ms,
                                render_ms: started.elapsed().as_secs_f64() * 1_000.0,
                            })
                        })
                    }),
                }
            }
        };
        let _ = completed_tx.send(RenderCompletion {
            dispatch_id,
            response: job.response,
            result,
        });
    });
}

pub(super) fn dataset_xyz_extent(root: &Path) -> Result<[u32; 3], String> {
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

/// Admit a frame as the one newest pending request for its session. Existing sessions retain
/// their FIFO turn; a new session is rejected once the fixed cross-client queue is full.
pub(super) fn admit_pending(pending: &mut PendingJobs, job: FrameJob) {
    let session_id = job.session_id;
    if let Some(existing) = pending.by_session.get(&session_id) {
        if job.request_generation < existing.request_generation {
            let _ = job.response.send(Err(SUPERSEDED_MESSAGE.to_owned()));
            return;
        }
        // Background convergence may never displace an already queued presentation. Conversely,
        // any fresh camera presentation replaces refinement immediately.
        if job.render_work == VolumeRenderWork::Refine
            && existing.render_work != VolumeRenderWork::Refine
        {
            let _ = job.response.send(Err(SUPERSEDED_MESSAGE.to_owned()));
            return;
        }
    }
    if let Some(replaced) = pending.by_session.remove(&session_id) {
        pending.by_session.insert(session_id, job);
        let _ = replaced.response.send(Err(SUPERSEDED_MESSAGE.to_owned()));
    } else if pending.by_session.len() < MAX_PENDING_SESSIONS {
        pending.by_session.insert(session_id, job);
        pending.order.push_back(session_id);
    } else {
        let _ = job
            .response
            .send(Err(PENDING_SESSION_LIMIT_MESSAGE.to_owned()));
    }
}

pub(super) fn validate_frame_extent(width: u32, height: u32) -> Result<(), String> {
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
pub(super) fn validate_render_extent(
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
