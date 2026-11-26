//! Per-WebSocket render authority. Transport code owns bytes; this owner owns generations,
//! retained scenes, cancellation, and refinement continuation.

use crate::render::{
    admission::{RenderAdmissionError, RenderAdmissionErrorKind, RenderRouteState},
    dispatcher::model::{RenderDispatchCommand, SessionId},
    encoding::{FrameConvergence, RenderedFrame},
    frame::model::{PreparedScientificScene, RenderOutput, VolumeRenderWork},
};
use newvolim_portable::session::LocalSession;
use newvolim_protocol::{
    FrameProgress, FrameRequest, FrameSocketBinaryCommand, LayerSourceAuthority, RenderView,
    VolumeRenderIntent,
};
use std::{
    collections::HashMap,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
use tokio::sync::mpsc;

/// A scene may compose up to `MAX_ENABLED_IMAGE_CHANNELS` sources, each streaming its own
/// bricks during refinement, so the bound is generous.
const MAX_REFINEMENT_PASSES: u16 = 512;
const MAX_RETAINED_VOLUME_SCENES: usize = 8;
const DEFAULT_SLICE_AXIS: u32 = 2;
const PALACE_REFINEMENT_IDLE: Duration = Duration::from_millis(120);
/// While a settled/final request refines server-side, present the partial image at most this
/// often, so a long refinement (many sources, slow device) shows progress instead of the last
/// drag preview. Each present is one bounded settled pass plus a lossless encode.
const PROGRESSIVE_FRAME_INTERVAL: Duration = Duration::from_millis(400);

const fn refinement_continuation_work(convergence: FrameConvergence) -> VolumeRenderWork {
    if convergence.is_final() {
        VolumeRenderWork::Present(VolumeRenderIntent::Settled)
    } else {
        VolumeRenderWork::Refine
    }
}

fn emit_nonfinal_preview(preview_sent: bool, progressive_due: bool) -> bool {
    !preview_sent || progressive_due
}

/// A progress image may cost at most 1/N of the wall time between images, so on a slow device
/// (where one present takes hundreds of ms) progress frames thin out instead of halving the
/// refinement rate.
const PROGRESSIVE_FRAME_COST_FACTOR: u32 = 5;

/// Whether enough wall time passed since the last image (or since refinement started) to
/// present the current partial refinement.
fn progressive_frame_due(
    last_frame_at: Option<Instant>,
    last_present_cost: Duration,
    now: Instant,
) -> bool {
    let interval =
        PROGRESSIVE_FRAME_INTERVAL.max(last_present_cost * PROGRESSIVE_FRAME_COST_FACTOR);
    last_frame_at.is_some_and(|at| now.duration_since(at) >= interval)
}

#[cfg(test)]
pub(crate) const fn socket_completion_is_active(completed: u64, active: u64) -> bool {
    completed == active
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ScheduleDecision {
    Start,
    RetainActiveAndReplacePending,
    PreemptActive,
}

const fn schedule_decision(
    active: Option<VolumeRenderWork>,
    incoming: VolumeRenderWork,
) -> ScheduleDecision {
    match (active, incoming) {
        (None, _) => ScheduleDecision::Start,
        (Some(VolumeRenderWork::Present(VolumeRenderIntent::Interactive)), _) => {
            ScheduleDecision::RetainActiveAndReplacePending
        }
        (_, VolumeRenderWork::Present(VolumeRenderIntent::Interactive)) => {
            ScheduleDecision::PreemptActive
        }
        (Some(_), _) => ScheduleDecision::PreemptActive,
    }
}

#[derive(Clone)]
struct InstalledVolumeScene {
    scene: newvolim_protocol::VolumeScene,
    captured_session: Arc<LocalSession>,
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
    pub(crate) captured_session: Arc<LocalSession>,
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
    pub(crate) captured_session: Arc<LocalSession>,
    pub(crate) result: Result<RenderOutput, RenderAdmissionError>,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct RefinementTelemetry {
    pub(crate) passes: u16,
    pub(crate) render_ms: f64,
    pub(crate) gpu_ms: f64,
    pub(crate) queue_ms: f64,
    pub(crate) since_present_ms: f64,
    /// Wall clock of the last image sent for this request, or of the first refinement pass.
    pub(crate) last_frame_at: Option<Instant>,
    /// The pending present was scheduled for progress, not because refinement converged;
    /// holds when it was scheduled.
    pub(crate) progressive_present: Option<Instant>,
    /// Wall time the last progress present took, from scheduling to completion.
    pub(crate) last_present_cost: Duration,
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
    active: Option<ActiveSocketRender>,
    /// Exactly one newest camera waits behind the useful interactive frame already in flight.
    /// Replacing this slot prevents both encode storms and starvation during pointer bursts.
    pending: Option<SocketRenderTask>,
    scenes: HashMap<u64, InstalledVolumeScene>,
}

struct ActiveSocketRender {
    generation: u64,
    work: VolumeRenderWork,
    handle: tokio::task::JoinHandle<()>,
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
                pending: None,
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
                    let Some(primary) = message.scene.sources.first() else {
                        return Self::message(
                            None,
                            RenderAdmissionErrorKind::Invalid,
                            "volume scene requires a primary source",
                        );
                    };
                    let (dataset, _, root) = match self
                        .state
                        .resolve_canonical_dataset_record(&primary.source.dataset_id)
                    {
                        Ok(resolved) => resolved,
                        Err(error) => return Self::error(None, error.into()),
                    };
                    let captured_session = match self
                        .state
                        .sessions
                        .session_for(dataset.as_str(), &root)
                    {
                        Ok(session) => session,
                        Err(error) => {
                            return Self::message(None, RenderAdmissionErrorKind::Invalid, &error)
                        }
                    };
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
                            captured_session: Arc::new(captured_session),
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
                    interactive_quality: if !camera.lossy_interactive {
                        0
                    } else if camera.interactive_quality == 0 {
                        78
                    } else {
                        camera.interactive_quality
                    },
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
                self.schedule(SocketRenderTask {
                    generation: self.generation,
                    request,
                    preview_sent: false,
                    refinement_passes: 0,
                    refinement: RefinementTelemetry::default(),
                    work,
                    prepared_scene: installed.prepared,
                    source_authorities: sources,
                    captured_session: installed.captured_session,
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
        let Some(active) = self.active.take() else {
            return SocketAction::default();
        };
        if completion.generation != active.generation {
            self.active = Some(active);
            return SocketAction::default();
        }
        let pending = self.pending.take();
        let request_id = completion.request.request_id;
        let mut action = match completion.result {
            Ok(RenderOutput::Volume(rendered)) => {
                let final_frame = rendered.convergence.is_final();
                let interactive = matches!(
                    completion.work,
                    VolumeRenderWork::Present(VolumeRenderIntent::Interactive)
                );
                if final_frame || interactive {
                    SocketAction::present(SocketPresentation::Frame {
                        request: completion.request,
                        rendered,
                        progress: if final_frame {
                            FrameProgress::Final
                        } else {
                            FrameProgress::Preview
                        },
                        refinement: completion.refinement,
                    })
                } else {
                    // The client deliberately holds the first preview until the final frame.
                    // Sending periodic refining checkpoints therefore consumed encode/wire/decode
                    // bandwidth only to be discarded. Publish one preview, keep refinement on the
                    // server, and send the next image only when convergence is final.
                    let mut refinement = completion.refinement;
                    let progressive = refinement.progressive_present.take().is_some_and(|at| {
                        refinement.last_present_cost = at.elapsed();
                        true
                    });
                    let presentation = emit_nonfinal_preview(completion.preview_sent, progressive)
                        .then(|| {
                            refinement.last_frame_at = Some(Instant::now());
                            SocketPresentation::Frame {
                                request: completion.request.clone(),
                                rendered,
                                progress: FrameProgress::Refining,
                                refinement: completion.refinement,
                            }
                        });
                    SocketAction::continuing(
                        presentation,
                        SocketRenderTask {
                            generation: completion.generation,
                            request: completion.request,
                            preview_sent: true,
                            refinement_passes: completion.refinement_passes,
                            refinement,
                            work: VolumeRenderWork::Refine,
                            prepared_scene: completion.prepared_scene,
                            source_authorities: completion.source_authorities,
                            captured_session: completion.captured_session,
                            // A progress image must not slow the refinement it reports on.
                            delay: (!progressive).then_some(PALACE_REFINEMENT_IDLE),
                        },
                    )
                }
            }
            Ok(RenderOutput::Refinement(refined)) => {
                debug_assert_eq!(
                    refined.backend,
                    crate::render::encoding::RenderBackendIdentity::PalaceVulkan
                );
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
                let now = Instant::now();
                let mut work = refinement_continuation_work(refined.convergence);
                if work == VolumeRenderWork::Refine {
                    if progressive_frame_due(
                        refinement.last_frame_at,
                        refinement.last_present_cost,
                        now,
                    ) {
                        work = VolumeRenderWork::Present(VolumeRenderIntent::Settled);
                        refinement.progressive_present = Some(now);
                    } else if refinement.last_frame_at.is_none() {
                        refinement.last_frame_at = Some(now);
                    }
                }
                SocketAction::continuing(
                    None,
                    SocketRenderTask {
                        generation: completion.generation,
                        request: completion.request,
                        preview_sent: true,
                        refinement_passes: completion.refinement_passes.saturating_add(1),
                        refinement,
                        work,
                        prepared_scene: completion.prepared_scene,
                        source_authorities: completion.source_authorities,
                        captured_session: completion.captured_session,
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
                        generation: completion.generation,
                        request: completion.request,
                        preview_sent: true,
                        // Count the fallback as a pass: with 0, a non-final fallback render
                        // followed by another failed first refinement looped here silently,
                        // with no frame and no error.
                        refinement_passes: 1,
                        refinement: completion.refinement,
                        work: VolumeRenderWork::Present(VolumeRenderIntent::Settled),
                        prepared_scene: completion.prepared_scene,
                        source_authorities: completion.source_authorities,
                        captured_session: completion.captured_session,
                        delay: None,
                    },
                )
            }
            Err(error) => Self::error(Some(request_id), error),
        };
        if let Some(pending) = pending {
            // A failed superseded pose is not user-visible; the newest pose is already admitted.
            if matches!(action.presentation, Some(SocketPresentation::Error { .. })) {
                action.presentation = None;
            }
            action.continuation = Some(pending);
        }
        action
    }

    pub(crate) async fn resume(&mut self, action: SocketAction) {
        if let Some(task) = action.continuation {
            self.schedule(task).await;
        }
    }

    pub(crate) async fn close(mut self) {
        if let Some(active) = self.active.take() {
            active.handle.abort();
        }
        self.pending = None;
        let _ = self
            .state
            .render_queue
            .send(RenderDispatchCommand::Close(self.session_id))
            .await;
    }

    async fn schedule(&mut self, task: SocketRenderTask) {
        match schedule_decision(self.active.as_ref().map(|active| active.work), task.work) {
            ScheduleDecision::Start => self.start(task),
            ScheduleDecision::RetainActiveAndReplacePending => self.pending = Some(task),
            ScheduleDecision::PreemptActive => {
                let previous = self
                    .active
                    .take()
                    .expect("schedule decision has active render");
                previous.handle.abort();
                let _ = previous.handle.await;
                self.pending = None;
                let _ = self
                    .state
                    .render_queue
                    .send(RenderDispatchCommand::CancelPending(self.session_id))
                    .await;
                self.start(task);
            }
        }
    }

    fn start(&mut self, task: SocketRenderTask) {
        let generation = task.generation;
        let work = task.work;
        let handle = (self.spawn_render)(task, self.completed.clone());
        self.active = Some(ActiveSocketRender {
            generation,
            work,
            handle,
        });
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

#[cfg(test)]
mod cadence_tests {
    use super::{
        emit_nonfinal_preview, progressive_frame_due, refinement_continuation_work, schedule_decision,
        ScheduleDecision,
    };
    use crate::render::encoding::FrameConvergence;
    use crate::render::frame::model::VolumeRenderWork;
    use newvolim_protocol::VolumeRenderIntent;
    use std::time::Duration;

    #[test]
    fn sixty_camera_burst_presents_useful_monotonic_frames_and_newest_final() {
        let interactive = VolumeRenderWork::Present(VolumeRenderIntent::Interactive);
        let final_work = VolumeRenderWork::Present(VolumeRenderIntent::Final);
        let mut active = None;
        let mut pending = None;
        let mut presented = Vec::new();

        for request_id in 1_u64..=60 {
            match schedule_decision(active.map(|(_, work)| work), interactive) {
                ScheduleDecision::Start => active = Some((request_id, interactive)),
                ScheduleDecision::RetainActiveAndReplacePending => {
                    pending = Some((request_id, interactive));
                }
                ScheduleDecision::PreemptActive => active = Some((request_id, interactive)),
            }
        }
        let completed = active.take().expect("first camera is in flight");
        presented.push(completed.0);
        active = pending.take();

        let completed = active.take().expect("newest camera follows first preview");
        presented.push(completed.0);
        assert_eq!(schedule_decision(None, final_work), ScheduleDecision::Start);
        active = Some((61, final_work));
        presented.push(active.take().unwrap().0);

        assert_eq!(presented, vec![1, 60, 61]);
        assert!(presented.windows(2).all(|ids| ids[0] < ids[1]));
        assert!(presented.len() < 61, "intermediate poses must be coalesced");
    }

    #[test]
    fn refinement_stays_server_side_after_first_preview_until_convergence() {
        assert!(emit_nonfinal_preview(false, false));
        assert!(!emit_nonfinal_preview(true, false));
        assert!(emit_nonfinal_preview(true, true));
        let start = std::time::Instant::now();
        let later = start + Duration::from_millis(500);
        assert!(!progressive_frame_due(None, Duration::ZERO, later));
        assert!(progressive_frame_due(Some(start), Duration::ZERO, later));
        assert!(!progressive_frame_due(Some(start), Duration::from_millis(200), later));
        assert!(progressive_frame_due(
            Some(start),
            Duration::from_millis(200),
            start + Duration::from_millis(1000)
        ));
        assert_eq!(
            refinement_continuation_work(FrameConvergence::Preview),
            VolumeRenderWork::Refine
        );
        assert_eq!(
            refinement_continuation_work(FrameConvergence::Final),
            VolumeRenderWork::Present(VolumeRenderIntent::Settled)
        );
    }
}
