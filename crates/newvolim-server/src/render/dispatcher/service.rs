use crate::render::dispatcher::pending::SUPERSEDED_MESSAGE;
use crate::render::frame::service::render_volume_frame;
#[cfg(test)]
use crate::{
    is_dataset_name, movie_job, portable_orthogonal_slice_pngs_for_view,
    render_local_zarr_orthogonal_at_png, PathBuf, RenderedOrthogonal,
};
use crate::{
    mpsc, scoped_blocking, Arc, CameraControls, FeatureStore, FrameJob, FrameSize, HashMap,
    HashSet, Instant, LocalSession, MarkerSet, ObjectOverlayRequest, PalaceNativeConfig,
    PalaceNativeService, Path, PendingJobs, PersistentRefineResult, PreparedSceneBuilder,
    PreparedScientificScene, RenderCompletion, RenderDispatchCommand, RenderOutput,
    RenderStageRelease, RenderView, RenderedFrame, RenderedRefinement, SelectedLabel3dRequest,
    SessionId, VolumeImageCodec, VolumeRenderIntent, VolumeRenderWork,
};
#[cfg(feature = "renderer-native")]
use crate::{palace_native_scalar_request, PALACE_REFINEMENT_BUDGET};
#[cfg(test)]
use newvolim_io::{read_array_info, read_dataset_metadata};

#[cfg(test)]
use crate::render::validation::dataset_xyz_extent;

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
