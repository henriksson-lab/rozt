//! Per-WebSocket render authority. Transport code owns bytes; this owner owns generations,
//! retained scenes, cancellation, and refinement continuation.

use crate::render::{
    admission::{RenderAdmissionError, RenderAdmissionErrorKind, RenderRouteState},
    dispatcher::model::{RenderDispatchCommand, SessionId},
    encoding::RenderedFrame,
    frame::model::{PreparedScientificScene, RenderOutput, VolumeRenderWork},
};
use newvolim_protocol::{
    FrameProgress, FrameRequest, FrameSocketBinaryCommand, LayerSourceAuthority, RenderView,
    VolumeRenderIntent,
};
use std::{
    collections::HashMap,
    sync::{Arc, OnceLock},
    time::Duration,
};
use tokio::sync::mpsc;

const MAX_REFINEMENT_PASSES: u16 = 128;
const REFINEMENT_CHECKPOINT_MS: f64 = 600.0;
const MAX_RETAINED_VOLUME_SCENES: usize = 8;
const DEFAULT_SLICE_AXIS: u32 = 2;
const PALACE_REFINEMENT_IDLE: Duration = Duration::from_millis(120);

#[cfg(test)]
pub(crate) const fn socket_completion_is_current(completed: u64, current: u64) -> bool {
    completed == current
}

#[derive(Clone)]
struct InstalledVolumeScene {
    scene: newvolim_protocol::VolumeScene,
    prepared: Arc<OnceLock<PreparedScientificScene>>,
}

pub(crate) struct SocketRenderTask {
    pub(crate) generation: u64,
    pub(crate) request: FrameRequest,
    pub(crate) preview_sent: bool,
    pub(crate) refinement_passes: u16,
    pub(crate) refinement: RefinementTelemetry,
    pub(crate) work: VolumeRenderWork,
    pub(crate) prepared_scene: Arc<OnceLock<PreparedScientificScene>>,
    pub(crate) source_authorities: Vec<LayerSourceAuthority>,
    pub(crate) delay: Option<Duration>,
}

pub(crate) type SocketRenderSpawner = Arc<
    dyn Fn(
            SocketRenderTask,
            mpsc::UnboundedSender<SocketRenderCompletion>,
        ) -> tokio::task::JoinHandle<()>
        + Send
        + Sync,
>;

pub(crate) struct SocketRenderCompletion {
    pub(crate) generation: u64,
    pub(crate) request: FrameRequest,
    pub(crate) preview_sent: bool,
    pub(crate) refinement_passes: u16,
    pub(crate) refinement: RefinementTelemetry,
    pub(crate) work: VolumeRenderWork,
    pub(crate) prepared_scene: Arc<OnceLock<PreparedScientificScene>>,
    pub(crate) source_authorities: Vec<LayerSourceAuthority>,
    pub(crate) result: Result<RenderOutput, RenderAdmissionError>,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct RefinementTelemetry {
    pub(crate) passes: u16,
    pub(crate) render_ms: f64,
    pub(crate) gpu_ms: f64,
    pub(crate) queue_ms: f64,
    pub(crate) since_present_ms: f64,
}

pub(crate) enum SocketPresentation {
    Error {
        request_id: Option<u64>,
        error: RenderAdmissionError,
    },
    Frame {
        request: FrameRequest,
        rendered: RenderedFrame,
        progress: FrameProgress,
        refinement: RefinementTelemetry,
        _presentation_lease: Vec<crate::jobs::admission::leases::DatasetLeaseGuard>,
    },
}

#[derive(Default)]
pub(crate) struct SocketAction {
    pub(crate) presentation: Option<SocketPresentation>,
    continuation: Option<SocketRenderTask>,
}

impl SocketAction {
    fn present(presentation: SocketPresentation) -> Self {
        Self {
            presentation: Some(presentation),
            continuation: None,
        }
    }
    fn continuing(
        presentation: Option<SocketPresentation>,
        continuation: SocketRenderTask,
    ) -> Self {
        Self {
            presentation,
            continuation: Some(continuation),
        }
    }
}

pub(crate) struct SocketRenderSession {
    state: RenderRouteState,
    session_id: SessionId,
    spawn_render: SocketRenderSpawner,
    completed: mpsc::UnboundedSender<SocketRenderCompletion>,
    generation: u64,
    active: Option<tokio::task::JoinHandle<()>>,
    scenes: HashMap<u64, InstalledVolumeScene>,
}

impl SocketRenderSession {
    pub(crate) fn new(
        state: RenderRouteState,
        session_id: SessionId,
        spawn_render: SocketRenderSpawner,
    ) -> (Self, mpsc::UnboundedReceiver<SocketRenderCompletion>) {
        let (completed, receiver) = mpsc::unbounded_channel();
        (
            Self {
                state,
                session_id,
                spawn_render,
                completed,
                generation: 0,
                active: None,
                scenes: HashMap::new(),
            },
            receiver,
        )
    }

    pub(crate) async fn handle_binary(
        &mut self,
        command: FrameSocketBinaryCommand,
    ) -> SocketAction {
        match command {
            FrameSocketBinaryCommand::SetVolumeScene(message) => {
                match self.scene_is_current(&message.scene) {
                    Err(error) => return Self::error(None, error),
                    Ok(false) => {
                        return Self::message(
                            None,
                            RenderAdmissionErrorKind::Conflict,
                            "volume scene dataset publication changed; reload the scene",
                        )
                    }
                    Ok(true) => {}
                }
                if let Some(existing) = self.scenes.get(&message.scene_revision) {
                    if existing.scene != message.scene {
                        return Self::message(
                            None,
                            RenderAdmissionErrorKind::Conflict,
                            "volume scene revision was reused with different state",
                        );
                    }
                } else {
                    while self.scenes.len() >= MAX_RETAINED_VOLUME_SCENES {
                        let Some(oldest) = self.scenes.keys().copied().min() else {
                            break;
                        };
                        self.scenes.remove(&oldest);
                    }
                    self.scenes.insert(
                        message.scene_revision,
                        InstalledVolumeScene {
                            scene: message.scene,
                            prepared: Arc::new(OnceLock::new()),
                        },
                    );
                }
                SocketAction::default()
            }
            FrameSocketBinaryCommand::RetireVolumeScene(message) => {
                self.scenes.remove(&message.scene_revision);
                SocketAction::default()
            }
            FrameSocketBinaryCommand::RenderVolume(camera) => {
                let Some(installed) = self.scenes.get(&camera.scene_revision).cloned() else {
                    return Self::message(
                        Some(camera.request_id),
                        RenderAdmissionErrorKind::Conflict,
                        "unknown volume scene revision",
                    );
                };
                match self.scene_is_current(&installed.scene) {
                    Err(error) => return Self::error(Some(camera.request_id), error),
                    Ok(false) => {
                        self.scenes.remove(&camera.scene_revision);
                        return Self::message(
                            Some(camera.request_id),
                            RenderAdmissionErrorKind::Conflict,
                            "volume scene dataset publication changed; reinstall the scene",
                        );
                    }
                    Ok(true) => {}
                }
                let sources = installed.scene.sources.clone();
                let Some(primary) = sources.first() else {
                    return SocketAction::default();
                };
                let request = FrameRequest {
                    dataset: primary.source.dataset_id.as_str().to_owned(),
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
                self.generation = self.generation.wrapping_add(1);
                let work = if cfg!(feature = "renderer-native")
                    && request.render_intent == VolumeRenderIntent::Final
                {
                    VolumeRenderWork::Refine
                } else {
                    VolumeRenderWork::Present(request.render_intent)
                };
                self.replace(SocketRenderTask {
                    generation: self.generation,
                    request,
                    preview_sent: false,
                    refinement_passes: 0,
                    refinement: RefinementTelemetry::default(),
                    work,
                    prepared_scene: installed.prepared,
                    source_authorities: sources,
                    delay: None,
                })
                .await;
                SocketAction::default()
            }
        }
    }

    pub(crate) async fn handle_completion(
        &mut self,
        completion: SocketRenderCompletion,
    ) -> SocketAction {
        if completion.generation != self.generation {
            return SocketAction::default();
        }
        self.active = None;
        let request_id = completion.request.request_id;
        let presentation_lease = match self
            .validate_presentation(&completion.source_authorities)
            .await
        {
            Ok(lease) => lease,
            Err(error) => return Self::error(Some(request_id), error),
        };
        match completion.result {
            Ok(RenderOutput::Volume(rendered)) => {
                let final_frame = rendered.progress == "final";
                let interactive = matches!(
                    completion.work,
                    VolumeRenderWork::Present(VolumeRenderIntent::Interactive)
                );
                if final_frame || interactive {
                    return SocketAction::present(SocketPresentation::Frame {
                        request: completion.request,
                        rendered,
                        progress: if final_frame {
                            FrameProgress::Final
                        } else {
                            FrameProgress::Preview
                        },
                        refinement: completion.refinement,
                        _presentation_lease: presentation_lease,
                    });
                }
                let checkpoint = completion.preview_sent
                    && matches!(
                        completion.work,
                        VolumeRenderWork::Present(VolumeRenderIntent::Settled)
                    );
                let presentation =
                    (!completion.preview_sent || checkpoint).then_some(SocketPresentation::Frame {
                        request: completion.request.clone(),
                        rendered,
                        progress: FrameProgress::Refining,
                        refinement: completion.refinement,
                        _presentation_lease: presentation_lease,
                    });
                SocketAction::continuing(
                    presentation,
                    SocketRenderTask {
                        generation: self.generation,
                        request: completion.request,
                        preview_sent: true,
                        refinement_passes: completion.refinement_passes,
                        refinement: completion.refinement,
                        work: VolumeRenderWork::Refine,
                        prepared_scene: completion.prepared_scene,
                        source_authorities: completion.source_authorities,
                        delay: Some(PALACE_REFINEMENT_IDLE),
                    },
                )
            }
            Ok(RenderOutput::Refinement(refined)) => {
                let mut refinement = completion.refinement;
                refinement.passes = refinement.passes.saturating_add(1);
                refinement.render_ms += refined.render_ms;
                refinement.gpu_ms += refined.native_timings.resolve_readback_ms;
                refinement.queue_ms += refined.queue_ms;
                refinement.since_present_ms += refined.render_ms;
                if completion.refinement_passes >= MAX_REFINEMENT_PASSES {
                    return Self::message(
                        Some(request_id),
                        RenderAdmissionErrorKind::Internal,
                        "Palace did not converge within the bounded refinement pass limit",
                    );
                }
                let work = if refined.progress == "final"
                    || refinement.since_present_ms >= REFINEMENT_CHECKPOINT_MS
                {
                    refinement.since_present_ms = 0.0;
                    VolumeRenderWork::Present(VolumeRenderIntent::Settled)
                } else {
                    VolumeRenderWork::Refine
                };
                SocketAction::continuing(
                    None,
                    SocketRenderTask {
                        generation: self.generation,
                        request: completion.request,
                        preview_sent: true,
                        refinement_passes: completion.refinement_passes.saturating_add(1),
                        refinement,
                        work,
                        prepared_scene: completion.prepared_scene,
                        source_authorities: completion.source_authorities,
                        delay: None,
                    },
                )
            }
            #[cfg(test)]
            Ok(RenderOutput::Orthogonal(_)) => {
                unreachable!("orthogonal socket requests are rejected")
            }
            Err(_error)
                if completion.work == VolumeRenderWork::Refine
                    && completion.refinement_passes == 0
                    && completion.request.render_intent == VolumeRenderIntent::Final =>
            {
                SocketAction::continuing(
                    None,
                    SocketRenderTask {
                        generation: self.generation,
                        request: completion.request,
                        preview_sent: true,
                        refinement_passes: 0,
                        refinement: completion.refinement,
                        work: VolumeRenderWork::Present(VolumeRenderIntent::Settled),
                        prepared_scene: completion.prepared_scene,
                        source_authorities: completion.source_authorities,
                        delay: None,
                    },
                )
            }
            Err(error) => Self::error(Some(request_id), error),
        }
    }

    pub(crate) async fn resume(&mut self, action: SocketAction) {
        if let Some(task) = action.continuation {
            self.replace(task).await;
        }
    }

    pub(crate) async fn close(mut self) {
        if let Some(active) = self.active.take() {
            active.abort();
        }
        let _ = self
            .state
            .render_queue
            .send(RenderDispatchCommand::Close(self.session_id))
            .await;
    }

    async fn replace(&mut self, task: SocketRenderTask) {
        if let Some(previous) = self.active.take() {
            previous.abort();
            let _ = previous.await;
            let _ = self
                .state
                .render_queue
                .send(RenderDispatchCommand::CancelPending(self.session_id))
                .await;
        }
        self.active = Some((self.spawn_render)(task, self.completed.clone()));
    }

    fn scene_is_current(
        &self,
        scene: &newvolim_protocol::VolumeScene,
    ) -> Result<bool, RenderAdmissionError> {
        self.sources_are_current(&scene.sources)
    }

    fn sources_are_current(
        &self,
        sources: &[LayerSourceAuthority],
    ) -> Result<bool, RenderAdmissionError> {
        if sources.is_empty() {
            return Ok(false);
        }
        for expected in sources {
            let (dataset, _, root) = self
                .state
                .resolve_canonical_dataset_record(&expected.source.dataset_id)?;
            let (publication, revision) = self
                .state
                .sessions
                .source_authority(dataset.as_str(), &root)
                .map_err(|error| {
                    RenderAdmissionError::new(RenderAdmissionErrorKind::Internal, error)
                })?;
            if dataset != expected.source.dataset_id
                || publication != expected.source.publication
                || revision != expected.source.source_revision
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    async fn validate_presentation(
        &self,
        sources: &[LayerSourceAuthority],
    ) -> Result<Vec<crate::jobs::admission::leases::DatasetLeaseGuard>, RenderAdmissionError> {
        let lease = self
            .state
            .jobs
            .acquire_dataset_reads(sources.iter().map(|source| {
                newvolim_protocol::DatasetId(source.source.dataset_id.as_str().to_owned())
            }))
            .await
            .map_err(|message| {
                RenderAdmissionError::new(RenderAdmissionErrorKind::Unavailable, message)
            })?;
        if self.sources_are_current(sources)? {
            Ok(lease)
        } else {
            Err(RenderAdmissionError::new(
                RenderAdmissionErrorKind::Conflict,
                "volume source publication changed before presentation",
            ))
        }
    }

    fn error(request_id: Option<u64>, error: RenderAdmissionError) -> SocketAction {
        SocketAction::present(SocketPresentation::Error { request_id, error })
    }
    fn message(
        request_id: Option<u64>,
        kind: RenderAdmissionErrorKind,
        message: &str,
    ) -> SocketAction {
        Self::error(request_id, RenderAdmissionError::new(kind, message))
    }
}
