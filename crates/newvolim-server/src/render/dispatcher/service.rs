use crate::render::dispatcher::model::{FrameJob, RenderDispatchCommand, SessionId};
use crate::render::dispatcher::pending::SUPERSEDED_MESSAGE;
#[cfg(feature = "renderer-native")]
use crate::render::encoding::palace_native_scalar_request;
use crate::render::encoding::{RenderedFrame, RenderedFramePayload, VolumeImageCodec};
use crate::render::frame::model::{
    FrameRenderFailure, FrameRenderFailureKind, FrameSceneAuthority, PreparedScientificScene,
    RenderOutput, RenderedRefinement, VolumeRenderWork,
};
use crate::render::frame::service::render_volume_frame;
use crate::render::telemetry::{RenderedFrameTelemetry, RenderedObjectCounts};
#[cfg(test)]
use crate::{movie_job, render::frame::model::RenderedOrthogonal};
use crate::{
    render::{
        completion::{RenderCompletion, RenderStageRelease},
        dispatcher::pending::PendingJobs,
        frame::prepared_scene::PreparedSceneBuilder,
        native::service::{PalaceNativeConfig, PalaceNativeService},
    },
    server_services::scoped_blocking,
};
#[cfg(test)]
use newvolim_portable::render::{
    error::{PortableRenderFailure, PortableRenderFailureKind},
    slices::portable_orthogonal_slice_pngs_for_view,
};
use newvolim_portable::session::LocalSession;
use newvolim_protocol::{RenderView, VolumeRenderIntent};
#[cfg(test)]
use palace_frame::render_local_zarr_orthogonal_at_png;
use palace_frame::{CameraControls, FrameSize, PersistentRefineResult};
use std::{
    collections::{HashMap, HashSet},
    time::Instant,
};
use tokio::sync::mpsc;

#[cfg(feature = "renderer-native")]
const PALACE_REFINEMENT_BUDGET: std::time::Duration = std::time::Duration::from_millis(50);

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
                    let latest = latest_request.entry(job.session_id()).or_insert(job.request_generation());
                    if job.request_generation() < *latest {
                        job.reject(FrameRenderFailureKind::Conflict, SUPERSEDED_MESSAGE);
                        continue;
                    }
                    *latest = (*latest).max(job.request_generation());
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

fn prepare_volume_scene(scene: &FrameSceneAuthority) -> Result<PreparedScientificScene, String> {
    PreparedSceneBuilder {
        sessions: &scene.sessions,
        annotations: &scene.annotations,
        annotation_roots: &scene.annotation_roots,
        features: &scene.features,
    }
    .prepare(
        scene.captured_session.as_deref().cloned(),
        &scene.feature_root,
        scene.movie_scene.as_ref(),
        &scene.object_overlays,
        &scene.selected_label_overlays,
        &scene.instance_overlays,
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
        let FrameJob {
            admission,
            scene,
            request,
        } = job;
        let queue_ms = admission.admitted_at.elapsed().as_secs_f64() * 1_000.0;
        let started = Instant::now();
        let result = match request.view {
            RenderView::Volume if request.render_work == VolumeRenderWork::Refine => {
                let session = scene
                    .prepared_scene
                    .as_ref()
                    .and_then(|cell| cell.get())
                    .and_then(|prepared| prepared.session.as_ref())
                    .or_else(|| scene.captured_session.as_deref());
                {
                    refine_volume_frame(
                        session,
                        request.size,
                        request.controls,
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
                            _source_read_leases: scene.source_read_leases.clone(),
                        })
                    })
                    .map_err(FrameRenderFailure::internal)
                }
            }
            RenderView::Volume => {
                let prepare_started = Instant::now();
                let prepared = if let Some(cell) = &scene.prepared_scene {
                    if let Some(prepared) = cell.get() {
                        Ok(prepared.clone())
                    } else {
                        match prepare_volume_scene(&scene) {
                            Ok(prepared) => {
                                let _ = cell.set(prepared.clone());
                                Ok(prepared)
                            }
                            Err(error) => Err(error),
                        }
                    }
                } else {
                    prepare_volume_scene(&scene)
                };
                prepared
                    .map_err(FrameRenderFailure::internal)
                    .and_then(|prepared| {
                        let prepare_ms = prepare_started.elapsed().as_secs_f64() * 1_000.0;
                        render_volume_frame(
                            prepared.session.as_ref(),
                            &scene.root,
                            request.size,
                            request.controls,
                            &prepared.markers,
                            palace_native.as_ref(),
                            match request.render_work {
                                VolumeRenderWork::Present(intent) => intent,
                                VolumeRenderWork::Refine => unreachable!(),
                            },
                            request.wants_depth,
                            match request.render_work {
                                VolumeRenderWork::Present(VolumeRenderIntent::Interactive)
                                    if request.lossy_interactive =>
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
                            payload: RenderedFramePayload {
                                color: frame.png,
                                mime_type: frame.mime_type,
                                codec: frame.codec.wire_codec(),
                                depth: frame.ray_distance_pfm,
                            },
                            objects: RenderedObjectCounts {
                                shown: objects_shown,
                                total: objects_total,
                            },
                            renderer: frame.renderer,
                            progress: if frame.renderer == "palace-vulkan-preview" {
                                "preview"
                            } else {
                                "final"
                            },
                            _source_read_leases: scene.source_read_leases.clone(),
                            telemetry: RenderedFrameTelemetry {
                                render_ms: started.elapsed().as_secs_f64() * 1_000.0,
                                prepare_ms,
                                annotation_projection_ms: frame.annotation_projection_ms,
                                native_timings: frame.native_timings,
                                portable_gpu_ms: frame.portable_gpu_ms,
                                attachment_ms: frame.attachment_ms,
                                overlay_ms: frame.overlay_ms,
                                encode_ms: frame.encode_ms,
                                queue_ms,
                                session_prepare_ms: scene.session_prepare_ms,
                                cache: frame.cache,
                                portable_phases: frame.portable_phases,
                            },
                        })
                    })
            }
            #[cfg(test)]
            RenderView::Orthogonal => {
                // Select a level from pane size and 2D zoom, then slice the whole base layer on
                // the CPU. Palace's Vulkan slicer remains the fallback for unsupported stores.
                let session = scene
                    .captured_session
                    .as_deref()
                    .cloned()
                    .ok_or_else(|| "frame has no captured image recipe".to_owned())
                    .and_then(|mut session| {
                        if let Some(movie_scene) = &scene.movie_scene {
                            movie_job::apply_scene(&mut session, movie_scene)?;
                        }
                        Ok(session)
                    });
                let portable =
                    session
                        .map_err(PortableRenderFailure::internal)
                        .and_then(|session| {
                            portable_orthogonal_slice_pngs_for_view(
                                &session,
                                request.crosshair,
                                [request.size.width, request.size.height],
                                request.slice_zooms,
                                request.controls.focus_xyz,
                            )
                        });
                match portable {
                    Ok((png, slices)) => Ok(RenderOutput::Orthogonal(RenderedOrthogonal {
                        png,
                        voxel_shape_xyz: slices.voxel_shape_xyz,
                        crosshair_xyz: slices.crosshair_xyz,
                        viewport: true,
                        _source_read_leases: scene.source_read_leases.clone(),
                        render_ms: started.elapsed().as_secs_f64() * 1_000.0,
                    })),
                    // Over the per-view decode budget: the Vulkan slicer would read even more.
                    Err(portable_error)
                        if portable_error.kind() == PortableRenderFailureKind::Unrenderable
                            || scene.captured_session.as_deref().is_some_and(
                                newvolim_portable::comparison_slice::needs_common_frame,
                            ) =>
                    {
                        Err(FrameRenderFailure::new(
                            FrameRenderFailureKind::Unrenderable,
                            portable_error.to_string(),
                        ))
                    }
                    Err(portable_error) => dataset_xyz_extent(&scene.root)
                        .map_err(FrameRenderFailure::internal)
                        .and_then(|shape| {
                            let requested = request
                                .crosshair
                                .unwrap_or(std::array::from_fn(|axis| shape[axis] / 2));
                            let crosshair =
                                std::array::from_fn(|axis| requested[axis].min(shape[axis] - 1));
                            render_local_zarr_orthogonal_at_png(
                                scene.root,
                                request.size,
                                [crosshair[2], crosshair[1], crosshair[0]],
                            )
                            .map_err(|error| {
                                FrameRenderFailure::internal(format!(
                                    "{error} (portable slices: {portable_error})"
                                ))
                            })
                            .map(|png| {
                                RenderOutput::Orthogonal(RenderedOrthogonal {
                                    png,
                                    voxel_shape_xyz: shape,
                                    crosshair_xyz: crosshair,
                                    viewport: false,
                                    _source_read_leases: scene.source_read_leases.clone(),
                                    render_ms: started.elapsed().as_secs_f64() * 1_000.0,
                                })
                            })
                        }),
                }
            }
            #[cfg(not(test))]
            RenderView::Orthogonal => Err(FrameRenderFailure::internal(
                "orthogonal socket rendering was retired; 2D panes use raw source chunks",
            )),
        };
        let _ = completed_tx.send(RenderCompletion {
            dispatch_id,
            response: admission.response,
            result,
        });
    });
}
