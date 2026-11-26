//! Headless render lifecycle ownership, separate from scientific dataset state.

use crate::volume_presentation::{
    DecodeTicket, FrameAdmissionOrder, FramePresentationOrder, FrameRequestHistory,
};

use std::{cell::RefCell, collections::HashMap, rc::Rc};

use crate::lifecycle::{CancellationToken, RequestToken, ResourceLifecycle};
use crate::plane_loading::{
    PlaneLoadCommand, PlaneLoadCoordinator, PlaneLoadEffect, PlaneSubscriberId,
};
use crate::scene_requests::{
    SceneMutationCommand, SceneMutationCompletion, SceneMutationCoordinator, SceneMutationEffect,
};
use leptos::prelude::*;
use newvolim_protocol::{PerPlane, SceneSettings};

use crate::app::core::render_identity::{VolumePresentationKey, VolumeProfileKey};
use crate::app::core::render_policy::INTERACTION_SCALE_RANGE;
use crate::app::services::socket::Socket;
use crate::scene_requests::{SceneMutation, SceneMutationTicket};

/// Words of the browser's raw source-chunk cache (3D residency and warped 2D boxes), retained
/// across camera moves. Sized by the client cache profile (`rozt.cacheProfile`).
pub(in crate::app) fn chunk_cache_words() -> usize {
    #[cfg(target_arch = "wasm32")]
    {
        crate::client_cache_budget::block_cache_words()
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        64 * 1024 * 1024
    }
}

#[derive(Clone)]
pub(in crate::app) struct CachedVolumeFrame {
    pub(in crate::app) color: std::sync::Arc<[u8]>,
    pub(in crate::app) codec: newvolim_protocol::FrameCodec,
    pub(in crate::app) width: u32,
    pub(in crate::app) height: u32,
    pub(in crate::app) presentation_key: VolumePresentationKey,
    pub(in crate::app) markers: Option<(u64, u64)>,
    pub(in crate::app) progress: newvolim_protocol::FrameProgress,
}

pub(in crate::app) enum VolumeFramePresentation {
    Drawn { decode_ms: f64, draw_ms: f64 },
    Superseded,
    CanvasPending,
}

#[derive(Clone, Debug)]
pub(in crate::app) struct VolumeRequestStart {
    pub(in crate::app) request_id: u64,
    pub(in crate::app) lifecycle_token: RequestToken,
    pub(in crate::app) owner_token: CancellationToken,
    pub(in crate::app) presentation_key: VolumePresentationKey,
    pub(in crate::app) output_size: [u32; 2],
    pub(in crate::app) input_started_ms: f64,
    pub(in crate::app) started_ms: f64,
    pub(in crate::app) interactive: bool,
    pub(in crate::app) scale: f64,
    pub(in crate::app) profile_key: VolumeProfileKey,
}

#[derive(Clone, Copy, Debug)]
pub(in crate::app) struct VolumeInteractionTelemetry {
    pub(in crate::app) wall_ms: f64,
    pub(in crate::app) server_ms: f64,
    pub(in crate::app) delivery_ms: f64,
    pub(in crate::app) scale: f64,
    pub(in crate::app) wire_bytes: u64,
    pub(in crate::app) encode_ms: f64,
    pub(in crate::app) throughput_mbps: f64,
    pub(in crate::app) codec: newvolim_protocol::FrameCodec,
}

#[derive(Clone, Copy, Debug)]
pub(in crate::app) struct VolumeInteractionProfile {
    pub(in crate::app) scale: f64,
    pub(in crate::app) telemetry: Option<VolumeInteractionTelemetry>,
    pub(in crate::app) settled_ms: Option<f64>,
    pub(in crate::app) lossy_quality: Option<u8>,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(in crate::app) enum VolumeFrameDisposition {
    Presented,
    Superseded,
    Discarded,
    Cached,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(in crate::app) enum VolumeTransportMessageKind {
    VolumeFrame,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(in crate::app) struct VolumeTransportKey {
    pub(in crate::app) kind: VolumeTransportMessageKind,
    pub(in crate::app) codec: newvolim_protocol::FrameCodec,
    pub(in crate::app) progress: newvolim_protocol::FrameProgress,
    pub(in crate::app) disposition: VolumeFrameDisposition,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(in crate::app) struct VolumeTransportBucket {
    pub(in crate::app) frames: u64,
    pub(in crate::app) bytes: u64,
}

#[derive(Clone, Copy, Debug)]
pub(in crate::app) struct VolumeTransportObservation {
    pub(in crate::app) key: VolumeTransportKey,
    pub(in crate::app) bytes: u64,
    pub(in crate::app) received_ms: f64,
}

#[derive(Clone, Debug, Default)]
pub(in crate::app) struct VolumeTransportTelemetry {
    pub(in crate::app) first_received_ms: Option<f64>,
    pub(in crate::app) last_received_ms: Option<f64>,
    pub(in crate::app) total_bytes: u64,
    pub(in crate::app) buckets: HashMap<VolumeTransportKey, VolumeTransportBucket>,
}

impl VolumeTransportTelemetry {
    fn observe(&mut self, observation: VolumeTransportObservation) {
        self.first_received_ms = Some(
            self.first_received_ms
                .map_or(observation.received_ms, |old| {
                    old.min(observation.received_ms)
                }),
        );
        self.last_received_ms = Some(
            self.last_received_ms
                .map_or(observation.received_ms, |old| {
                    old.max(observation.received_ms)
                }),
        );
        self.total_bytes = self.total_bytes.saturating_add(observation.bytes);
        let bucket = self.buckets.entry(observation.key).or_default();
        bucket.frames = bucket.frames.saturating_add(1);
        bucket.bytes = bucket.bytes.saturating_add(observation.bytes);
    }

    pub(in crate::app) fn effective_mbps(&self) -> f64 {
        let elapsed = self
            .first_received_ms
            .zip(self.last_received_ms)
            .map_or(0.0, |(first, last)| (last - first).max(0.0));
        if elapsed < 1.0 {
            0.0
        } else {
            self.total_bytes as f64 * 8.0 / elapsed / 1_000.0
        }
    }
}

/// Refining frames of the newest request are shown: the server rate-limits them, and they are
/// the only sign of progress during a long settled refinement. A refining frame of an older
/// request is shown only when nothing was presented for its key yet.
pub(in crate::app) fn should_present_server_volume_frame(
    progress: newvolim_protocol::FrameProgress,
    first_frame_for_key: bool,
    latest_request: bool,
) -> bool {
    matches!(
        progress,
        newvolim_protocol::FrameProgress::Preview | newvolim_protocol::FrameProgress::Final
    ) || first_frame_for_key
        || latest_request
}

#[derive(Clone, Copy)]
pub(in crate::app) struct VolumeTransportState {
    lifecycle: StoredValue<ResourceLifecycle<VolumePresentationKey>>,
    browser_request: StoredValue<Option<(RequestToken, VolumePresentationKey)>>,
    socket: StoredValue<Option<Rc<RefCell<Socket>>>, LocalStorage>,
    generation: StoredValue<u64>,
    next_request: StoredValue<u64>,
    request_start: StoredValue<Option<VolumeRequestStart>, LocalStorage>,
    request_history: StoredValue<FrameRequestHistory<VolumeRequestStart>, LocalStorage>,
    frame_admission: StoredValue<FrameAdmissionOrder>,
    wire_scene: StoredValue<
        Option<crate::volume_presentation::InstalledScene<newvolim_protocol::VolumeScene>>,
    >,
    next_scene_revision: StoredValue<u64>,
    source_recovery_attempts: StoredValue<u8>,
}

impl VolumeTransportState {
    fn new() -> Self {
        Self {
            lifecycle: StoredValue::new(ResourceLifecycle::default()),
            browser_request: StoredValue::new(None),
            socket: StoredValue::new_local(None),
            generation: StoredValue::new(0),
            next_request: StoredValue::new(1),
            request_start: StoredValue::new_local(None),
            request_history: StoredValue::new_local(FrameRequestHistory::default()),
            frame_admission: StoredValue::new(FrameAdmissionOrder::default()),
            wire_scene: StoredValue::new(None),
            next_scene_revision: StoredValue::new(1),
            source_recovery_attempts: StoredValue::new(0),
        }
    }

    pub(in crate::app) fn request(
        self,
        key: VolumePresentationKey,
        backend: &'static str,
    ) -> RequestToken {
        let mut token = None;
        self.lifecycle
            .update_value(|lifecycle| token = Some(lifecycle.request(key, backend)));
        token.expect("volume lifecycle owner must be live while its session is live")
    }

    pub(in crate::app) fn begin_session(self) -> u64 {
        let next = self.generation.get_value().wrapping_add(1);
        self.generation.set_value(next);
        self.frame_admission
            .set_value(FrameAdmissionOrder::default());
        self.request_history
            .update_value(FrameRequestHistory::clear);
        self.wire_scene.set_value(None);
        next
    }

    pub(in crate::app) fn allocate_request_id(self) -> u64 {
        let id = self.next_request.get_value();
        self.next_request.set_value(id.wrapping_add(1).max(1));
        id
    }

    pub(in crate::app) fn allocate_scene_revision(self) -> u64 {
        let revision = self.next_scene_revision.get_value();
        self.next_scene_revision
            .set_value(revision.wrapping_add(1).max(1));
        revision
    }

    pub(in crate::app) fn socket(self) -> Option<Rc<RefCell<Socket>>> {
        self.socket.get_value()
    }
    pub(in crate::app) fn generation(self) -> u64 {
        self.generation.get_value()
    }
    pub(in crate::app) fn lifecycle(self) -> ResourceLifecycle<VolumePresentationKey> {
        self.lifecycle.get_value()
    }
    pub(in crate::app) fn browser_request(self) -> Option<(RequestToken, VolumePresentationKey)> {
        self.browser_request.get_value()
    }
    pub(in crate::app) fn request_start(self) -> Option<VolumeRequestStart> {
        self.request_start.get_value()
    }
    pub(in crate::app) fn admit_frame(
        self,
        id: u64,
        progress: newvolim_protocol::FrameProgress,
    ) -> bool {
        let mut accepted = false;
        self.frame_admission
            .update_value(|order| accepted = order.admit(id, progress));
        accepted
    }
    pub(in crate::app) fn request_for_frame(self, id: u64) -> Option<VolumeRequestStart> {
        self.request_history
            .with_value(|history| history.get(id).cloned())
    }
    pub(in crate::app) fn source_recovery_attempts(self) -> u8 {
        self.source_recovery_attempts.get_value()
    }
    pub(in crate::app) fn wire_scene_revision(self) -> Option<u64> {
        self.wire_scene
            .with_value(|scene| scene.as_ref().map(|scene| scene.revision))
    }
    pub(in crate::app) fn wire_scene(self) -> Option<(u64, newvolim_protocol::VolumeScene)> {
        self.wire_scene.with_value(|scene| {
            scene
                .as_ref()
                .map(|scene| (scene.revision, scene.scene.clone()))
        })
    }
    pub(in crate::app) fn wire_scene_matches(
        self,
        scene: &newvolim_protocol::VolumeScene,
        refresh_revision: u64,
    ) -> bool {
        self.wire_scene.with_value(|installed| {
            installed
                .as_ref()
                .is_some_and(|installed| installed.matches(scene, refresh_revision))
        })
    }
}

#[derive(Clone, Copy)]
pub(in crate::app) struct VolumePresentationState {
    presented_key: RwSignal<Option<VolumePresentationKey>>,
    cached_frame: StoredValue<Option<CachedVolumeFrame>>,
    decode_order: StoredValue<FramePresentationOrder>,
    preview: StoredValue<bool>,
    preview_generation: StoredValue<u64>,
    interactive_raf_pending: StoredValue<bool>,
}

impl VolumePresentationState {
    fn new() -> Self {
        Self {
            presented_key: RwSignal::new(None),
            cached_frame: StoredValue::new(None),
            decode_order: StoredValue::new(FramePresentationOrder::default()),
            preview: StoredValue::new(false),
            preview_generation: StoredValue::new(0),
            interactive_raf_pending: StoredValue::new(false),
        }
    }

    pub(in crate::app) fn begin_decode(self) -> DecodeTicket {
        let mut ticket = None;
        self.decode_order
            .update_value(|order| ticket = Some(order.begin()));
        ticket.expect("live decode owner")
    }

    pub(in crate::app) fn accept_decode(self, ticket: DecodeTicket) -> bool {
        let mut accepted = false;
        self.decode_order
            .update_value(|order| accepted = order.commit(ticket));
        accepted
    }

    pub(in crate::app) fn cancel_async(self) {
        self.decode_order
            .update_value(FramePresentationOrder::reset);
        self.preview_generation
            .update_value(|value| *value = value.wrapping_add(1));
        self.preview.set_value(false);
    }

    pub(in crate::app) fn presented_key(self) -> ReadSignal<Option<VolumePresentationKey>> {
        self.presented_key.read_only()
    }
    pub(in crate::app) fn cached_frame(self) -> Option<CachedVolumeFrame> {
        self.cached_frame.get_value()
    }
    pub(in crate::app) fn preview(self) -> bool {
        self.preview.get_value()
    }
    pub(in crate::app) fn preview_generation(self) -> u64 {
        self.preview_generation.get_value()
    }
    pub(in crate::app) fn interactive_raf_pending(self) -> bool {
        self.interactive_raf_pending.get_value()
    }
}

#[derive(Clone, Copy)]
pub(in crate::app) struct RenderInvalidationState {
    volume_dirty: StoredValue<bool>,
    ortho_dirty: StoredValue<bool>,
    browser_dirty: StoredValue<bool>,
    channel_tile_dirty: StoredValue<bool>,
    settings_inflight: StoredValue<bool>,
    settings_dirty: StoredValue<Option<SceneSettings>>,
    scene_mutations: StoredValue<SceneMutationCoordinator>,
    volume_refresh_revision: RwSignal<u64>,
}

impl RenderInvalidationState {
    fn new() -> Self {
        Self {
            volume_dirty: StoredValue::new(false),
            ortho_dirty: StoredValue::new(false),
            browser_dirty: StoredValue::new(false),
            channel_tile_dirty: StoredValue::new(false),
            settings_inflight: StoredValue::new(false),
            settings_dirty: StoredValue::new(None),
            scene_mutations: StoredValue::new(SceneMutationCoordinator::default()),
            volume_refresh_revision: RwSignal::new(0),
        }
    }

    pub(in crate::app) fn enqueue_scene_mutation(
        self,
        mutation: SceneMutation,
    ) -> Option<SceneMutationTicket> {
        self.scene_mutations
            .try_update_value(|coordinator| {
                match coordinator.apply(SceneMutationCommand::Enqueue(mutation)) {
                    SceneMutationEffect::Started(ticket) => ticket,
                    _ => unreachable!(),
                }
            })
            .flatten()
    }

    pub(in crate::app) fn complete_scene_mutation(
        self,
        revision: u64,
    ) -> Option<SceneMutationCompletion> {
        self.scene_mutations
            .try_update_value(|coordinator| {
                match coordinator.apply(SceneMutationCommand::Complete { revision }) {
                    SceneMutationEffect::Completed(completion) => completion,
                    _ => unreachable!(),
                }
            })
            .flatten()
    }

    pub(in crate::app) fn scene_mutation_busy(self) -> bool {
        self.scene_mutations
            .try_with_value(SceneMutationCoordinator::busy)
            .unwrap_or(false)
    }

    pub(in crate::app) fn volume_dirty(self) -> bool {
        self.volume_dirty.get_value()
    }
    pub(in crate::app) fn volume_refresh_revision(self) -> ReadSignal<u64> {
        self.volume_refresh_revision.read_only()
    }
    pub(in crate::app) fn browser_dirty(self) -> bool {
        self.browser_dirty.get_value()
    }
    pub(in crate::app) fn channel_tile_dirty(self) -> bool {
        self.channel_tile_dirty.get_value()
    }
    pub(in crate::app) fn settings_inflight(self) -> bool {
        self.settings_inflight.get_value()
    }
    pub(in crate::app) fn settings_dirty(self) -> Option<SceneSettings> {
        self.settings_dirty.get_value()
    }
}

#[derive(Clone, Copy)]
pub(in crate::app) struct InteractionTelemetry {
    input_started_ms: StoredValue<Option<f64>>,
    last_presented_ms: StoredValue<Option<f64>>,
    superseded_frames: StoredValue<u64>,
    interactive_scale: StoredValue<f64>,
    telemetry: StoredValue<Option<VolumeInteractionTelemetry>>,
    profiles: StoredValue<HashMap<VolumeProfileKey, VolumeInteractionProfile>>,
    transport: StoredValue<VolumeTransportTelemetry>,
}

impl InteractionTelemetry {
    fn new() -> Self {
        Self {
            input_started_ms: StoredValue::new(None),
            last_presented_ms: StoredValue::new(None),
            superseded_frames: StoredValue::new(0),
            interactive_scale: StoredValue::new(INTERACTION_SCALE_RANGE.0),
            telemetry: StoredValue::new(None),
            profiles: StoredValue::new(HashMap::new()),
            transport: StoredValue::new(VolumeTransportTelemetry::default()),
        }
    }

    pub(in crate::app) fn input_started_ms(self) -> Option<f64> {
        self.input_started_ms.get_value()
    }
    pub(in crate::app) fn last_presented_ms(self) -> Option<f64> {
        self.last_presented_ms.get_value()
    }
    pub(in crate::app) fn superseded_frames(self) -> u64 {
        self.superseded_frames.get_value()
    }
    pub(in crate::app) fn interactive_scale(self) -> f64 {
        self.interactive_scale.get_value()
    }
    pub(in crate::app) fn telemetry(self) -> Option<VolumeInteractionTelemetry> {
        self.telemetry.get_value()
    }
    pub(in crate::app) fn profiles(self) -> HashMap<VolumeProfileKey, VolumeInteractionProfile> {
        self.profiles.get_value()
    }
    pub(in crate::app) fn transport(self) -> VolumeTransportTelemetry {
        self.transport.get_value()
    }
}

#[derive(Clone, Copy)]
pub(in crate::app) struct PresentationNodes {
    volume_canvas: RwSignal<Option<web_sys::HtmlCanvasElement>>,
    volume_server_canvas: RwSignal<Option<web_sys::HtmlCanvasElement>>,
    volume_pane: RwSignal<Option<web_sys::HtmlDivElement>>,
    ortho_panes: PerPlane<NodeRef<leptos::html::Div>>,
}

impl PresentationNodes {
    fn new() -> Self {
        Self {
            volume_canvas: RwSignal::new(None),
            volume_server_canvas: RwSignal::new(None),
            volume_pane: RwSignal::new(None),
            ortho_panes: PerPlane::from_fn(|_| NodeRef::new()),
        }
    }

    pub(in crate::app) fn volume_canvas(self) -> ReadSignal<Option<web_sys::HtmlCanvasElement>> {
        self.volume_canvas.read_only()
    }
    pub(in crate::app) fn volume_server_canvas(
        self,
    ) -> ReadSignal<Option<web_sys::HtmlCanvasElement>> {
        self.volume_server_canvas.read_only()
    }
    pub(in crate::app) fn volume_pane(self) -> ReadSignal<Option<web_sys::HtmlDivElement>> {
        self.volume_pane.read_only()
    }
    pub(in crate::app) fn publish_volume_canvas(self, canvas: Option<web_sys::HtmlCanvasElement>) {
        self.volume_canvas.set(canvas);
    }
    pub(in crate::app) fn publish_volume_server_canvas(
        self,
        canvas: Option<web_sys::HtmlCanvasElement>,
    ) {
        self.volume_server_canvas.set(canvas);
    }
    pub(in crate::app) fn publish_volume_pane(self, pane: Option<web_sys::HtmlDivElement>) {
        self.volume_pane.set(pane);
    }
    pub(in crate::app) fn ortho_panes(self) -> PerPlane<NodeRef<leptos::html::Div>> {
        self.ortho_panes
    }
}

#[derive(Clone, Copy)]
pub(in crate::app) struct RenderStore {
    transport: VolumeTransportState,
    presentation: VolumePresentationState,
    invalidation: RenderInvalidationState,
    interaction: InteractionTelemetry,
    nodes: PresentationNodes,
    chunk_cache: StoredValue<Option<newvolim_residency::ChunkCache>>,
    browser_status: RwSignal<BrowserRendererStatus>,
    browser_presented_key: RwSignal<Option<VolumePresentationKey>>,
}

/// Durable, typed account of the browser-volume path. The generic resource lifecycle is replaced
/// immediately by the server fallback after a WebGPU failure, so it cannot explain why the
/// renderer changed. This status deliberately survives that fallback until the next browser
/// attempt or dataset authority reset.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::app) enum BrowserRendererStatus {
    Idle,
    Requested,
    Presented,
    Failed { unrenderable: bool, message: String },
}

/// Exhaustive lifecycle transitions accepted by the render owner.  Callers describe an event;
/// they cannot select a field or smuggle an arbitrary mutation closure into the store.
pub(in crate::app) enum RenderCommand {
    SettingsQueued(SceneSettings),
    SettingsWriteStarted,
    SettingsWriteFinished,
    SettingsQueueDrained,
    OrthoSynchronized,
    SocketAttached(Rc<RefCell<Socket>>),
    SocketDetached,
    SocketSceneCleared,
    VolumeSourcesRejected,
    SocketSceneInstalled(u64, newvolim_protocol::VolumeScene),
    LifecycleReset,
    LifecyclePresenting(RequestToken, VolumePresentationKey),
    LifecycleRefining(RequestToken, VolumePresentationKey),
    LifecycleFailed(RequestToken, VolumePresentationKey, String),
    BrowserInvalidated,
    BrowserRequestStarted(RequestToken, VolumePresentationKey),
    BrowserRequestFinished,
    BrowserRequestPresented(VolumePresentationKey),
    BrowserRequestFailed {
        unrenderable: bool,
        message: String,
    },
    VolumeInvalidated,
    VolumeRefreshRequested,
    VolumeSchedulingStarted,
    VolumeDemandSatisfied,
    RequestTrackingStarted(VolumeRequestStart),
    RequestTrackingFinished,
    FrameAdmissionReset,
    /// A newly mounted canvas is a fresh presentation target. Retain the cached scientific frame,
    /// but retire request/decode ownership tied to the detached target so cache replay and a new
    /// request cannot deadlock behind an orphaned refinement.
    PresentationTargetRemounted,
    PresentedKeyChanged(Option<VolumePresentationKey>),
    CachedFrameChanged(Option<CachedVolumeFrame>),
    FramePresentedAt(f64),
    SupersededFrameObserved,
    FrameTransportObserved(VolumeTransportObservation),
    InteractionProfileSelected {
        scale: f64,
        telemetry: Option<VolumeInteractionTelemetry>,
    },
    SettledInputStarted,
    InteractionProfileSampled {
        key: VolumeProfileKey,
        profile: VolumeInteractionProfile,
        scale: f64,
        telemetry: VolumeInteractionTelemetry,
    },
    SettledProfileSampled {
        key: VolumeProfileKey,
        wall_ms: f64,
    },
    InteractivePreviewFinished,
    InteractiveFrameScheduled,
    InteractiveFrameDispatched,
    ChannelTilesInvalidated,
    ChannelTilesSynchronized,
}

impl RenderStore {
    pub(in crate::app) fn transport(self) -> VolumeTransportState {
        self.transport
    }
    pub(in crate::app) fn presentation(self) -> VolumePresentationState {
        self.presentation
    }
    pub(in crate::app) fn invalidation(self) -> RenderInvalidationState {
        self.invalidation
    }
    pub(in crate::app) fn interaction(self) -> InteractionTelemetry {
        self.interaction
    }
    pub(in crate::app) fn nodes(self) -> PresentationNodes {
        self.nodes
    }
    pub(in crate::app) fn chunk_cache(self) -> Option<newvolim_residency::ChunkCache> {
        self.chunk_cache.get_value()
    }
    pub(in crate::app) fn browser_presented_key(self) -> ReadSignal<Option<VolumePresentationKey>> {
        self.browser_presented_key.read_only()
    }
    pub(in crate::app) fn browser_status(self) -> ReadSignal<BrowserRendererStatus> {
        self.browser_status.read_only()
    }

    pub(in crate::app) fn begin_interactive_preview(self, now_ms: f64) -> u64 {
        let generation = self
            .presentation
            .preview_generation
            .get_value()
            .wrapping_add(1);
        self.interaction.input_started_ms.set_value(Some(now_ms));
        self.presentation.preview.set_value(true);
        self.presentation.preview_generation.set_value(generation);
        generation
    }

    pub(in crate::app) fn cancel_async_presentations(self) {
        self.presentation.cancel_async();
        self.transport
            .generation
            .update_value(|value| *value = value.wrapping_add(1));
    }

    /// Keep a received frame owned until decode/presentation finishes. Releasing at receipt
    /// lets layout effects manufacture another full-resolution request during image decoding.
    pub(in crate::app) fn finish_frame_decode(
        self,
        start: Option<&VolumeRequestStart>,
        progress: newvolim_protocol::FrameProgress,
    ) -> bool {
        let Some(start) = start else {
            return false;
        };
        if progress == newvolim_protocol::FrameProgress::Refining
            || self
                .transport
                .request_start()
                .is_none_or(|latest| latest.request_id != start.request_id)
            || !self
                .transport
                .lifecycle()
                .accepts(start.lifecycle_token, &start.presentation_key)
        {
            return false;
        }
        self.apply(RenderCommand::RequestTrackingFinished);
        true
    }

    pub(in crate::app) fn apply(self, command: RenderCommand) {
        match command {
            RenderCommand::SettingsQueued(v) => self.invalidation.settings_dirty.set_value(Some(v)),
            RenderCommand::SettingsWriteStarted => {
                self.invalidation.settings_inflight.set_value(true)
            }
            RenderCommand::SettingsWriteFinished => {
                self.invalidation.settings_inflight.set_value(false)
            }
            RenderCommand::SettingsQueueDrained => self.invalidation.settings_dirty.set_value(None),
            RenderCommand::OrthoSynchronized => self.invalidation.ortho_dirty.set_value(false),
            RenderCommand::SocketAttached(v) => self.transport.socket.set_value(Some(v)),
            RenderCommand::SocketDetached => self.transport.socket.set_value(None),
            RenderCommand::SocketSceneCleared => self.transport.wire_scene.set_value(None),
            RenderCommand::VolumeSourcesRejected => {
                self.transport
                    .lifecycle
                    .update_value(ResourceLifecycle::reset);
                self.transport.request_start.set_value(None);
                self.transport.wire_scene.set_value(None);
                self.invalidation.volume_dirty.set_value(true);
                self.transport
                    .source_recovery_attempts
                    .update_value(|attempts| *attempts = attempts.saturating_add(1));
            }
            RenderCommand::SocketSceneInstalled(revision, scene) => self
                .transport
                .wire_scene
                .set_value(Some(crate::volume_presentation::InstalledScene {
                    revision,
                    scene,
                    refresh_revision: self.invalidation.volume_refresh_revision.get_untracked(),
                })),
            RenderCommand::LifecycleReset => self
                .transport
                .lifecycle
                .update_value(ResourceLifecycle::reset),
            RenderCommand::LifecyclePresenting(token, key) => {
                self.transport.lifecycle.update_value(|v| {
                    if v.presenting(token, &key) {
                        self.transport.source_recovery_attempts.set_value(0);
                    }
                });
            }
            RenderCommand::LifecycleRefining(token, key) => {
                self.transport.lifecycle.update_value(|v| {
                    v.refining(token, &key);
                });
            }
            RenderCommand::LifecycleFailed(token, key, error) => {
                self.transport.lifecycle.update_value(|v| {
                    v.fail(token, &key, error);
                });
            }
            RenderCommand::BrowserInvalidated => self.invalidation.browser_dirty.set_value(true),
            RenderCommand::BrowserRequestStarted(token, key) => {
                self.transport.browser_request.set_value(Some((token, key)));
                self.invalidation.browser_dirty.set_value(false);
                self.browser_status.set(BrowserRendererStatus::Requested);
            }
            RenderCommand::BrowserRequestFinished => self.transport.browser_request.set_value(None),
            RenderCommand::BrowserRequestPresented(key) => {
                self.browser_presented_key.set(Some(key));
                self.browser_status.set(BrowserRendererStatus::Presented)
            }
            RenderCommand::BrowserRequestFailed {
                unrenderable,
                message,
            } => self.browser_status.set(BrowserRendererStatus::Failed {
                unrenderable,
                message,
            }),
            RenderCommand::VolumeInvalidated => self.invalidation.volume_dirty.set_value(true),
            RenderCommand::VolumeRefreshRequested => {
                self.invalidation.volume_dirty.set_value(true);
                self.invalidation
                    .volume_refresh_revision
                    .update(|revision| *revision = revision.wrapping_add(1));
            }
            RenderCommand::VolumeSchedulingStarted | RenderCommand::VolumeDemandSatisfied => {
                self.invalidation.volume_dirty.set_value(false)
            }
            RenderCommand::RequestTrackingStarted(v) => {
                self.transport
                    .request_history
                    .update_value(|history| history.insert(v.request_id, v.clone()));
                self.transport.request_start.set_value(Some(v))
            }
            RenderCommand::RequestTrackingFinished => self.transport.request_start.set_value(None),
            RenderCommand::FrameAdmissionReset => self
                .transport
                .frame_admission
                .set_value(FrameAdmissionOrder::default()),
            RenderCommand::PresentationTargetRemounted => {
                self.transport
                    .lifecycle
                    .update_value(ResourceLifecycle::reset);
                self.transport.request_start.set_value(None);
                self.presentation
                    .decode_order
                    .update_value(FramePresentationOrder::reset);
                self.presentation.presented_key.set(None);
                self.invalidation.volume_dirty.set_value(true);
            }
            RenderCommand::PresentedKeyChanged(v) => self.presentation.presented_key.set(v),
            RenderCommand::CachedFrameChanged(v) => self.presentation.cached_frame.set_value(v),
            RenderCommand::FramePresentedAt(v) => {
                self.interaction.last_presented_ms.set_value(Some(v))
            }
            RenderCommand::SupersededFrameObserved => self
                .interaction
                .superseded_frames
                .update_value(|v| *v = v.saturating_add(1)),
            RenderCommand::FrameTransportObserved(observation) => self
                .interaction
                .transport
                .update_value(|telemetry| telemetry.observe(observation)),
            RenderCommand::InteractionProfileSelected { scale, telemetry } => {
                self.interaction.interactive_scale.set_value(scale);
                self.interaction.telemetry.set_value(telemetry);
            }
            RenderCommand::SettledInputStarted => self.interaction.input_started_ms.set_value(None),
            RenderCommand::InteractionProfileSampled {
                key,
                profile,
                scale,
                telemetry,
            } => {
                self.interaction.profiles.update_value(|profiles| {
                    profiles.insert(key, profile);
                });
                self.interaction.interactive_scale.set_value(scale);
                self.interaction.telemetry.set_value(Some(telemetry));
            }
            RenderCommand::SettledProfileSampled { key, wall_ms } => {
                self.interaction.profiles.update_value(|profiles| {
                    let profile = profiles.entry(key).or_insert(VolumeInteractionProfile {
                        scale: INTERACTION_SCALE_RANGE.0,
                        telemetry: None,
                        settled_ms: None,
                        lossy_quality: None,
                    });
                    profile.settled_ms = Some(
                        profile
                            .settled_ms
                            .map_or(wall_ms, |old| old * 0.7 + wall_ms * 0.3),
                    );
                })
            }
            RenderCommand::InteractivePreviewFinished => self.presentation.preview.set_value(false),
            RenderCommand::InteractiveFrameScheduled => {
                self.presentation.interactive_raf_pending.set_value(true)
            }
            RenderCommand::InteractiveFrameDispatched => {
                self.presentation.interactive_raf_pending.set_value(false)
            }
            RenderCommand::ChannelTilesInvalidated => {
                self.invalidation.channel_tile_dirty.set_value(true)
            }
            RenderCommand::ChannelTilesSynchronized => {
                self.invalidation.channel_tile_dirty.set_value(false)
            }
        }
    }
}

impl RenderStore {
    pub fn new() -> Self {
        Self {
            transport: VolumeTransportState::new(),
            presentation: VolumePresentationState::new(),
            invalidation: RenderInvalidationState::new(),
            interaction: InteractionTelemetry::new(),
            nodes: PresentationNodes::new(),
            chunk_cache: StoredValue::new(Some(newvolim_residency::ChunkCache::new(
                chunk_cache_words(),
            ))),
            browser_status: RwSignal::new(BrowserRendererStatus::Idle),
            browser_presented_key: RwSignal::new(None),
        }
    }

    /// Rebind all decoded/rendered resources to a new server authority.
    ///
    /// Cache keys intentionally remain compact dataset-local identities. Replacing the complete
    /// cache bundle here makes it impossible to reuse data from a previous origin accidentally.
    pub fn reset_authority(self) {
        self.transport
            .generation
            .update_value(|generation| *generation = generation.wrapping_add(1));
        if let Some(socket) = self.transport.socket.get_value() {
            let _ = socket.borrow().ws.close();
        }
        self.transport.socket.set_value(None);
        self.transport
            .lifecycle
            .update_value(ResourceLifecycle::reset);
        self.presentation
            .decode_order
            .update_value(FramePresentationOrder::reset);
        self.transport
            .request_history
            .update_value(FrameRequestHistory::clear);
        self.presentation
            .preview_generation
            .update_value(|generation| *generation = generation.wrapping_add(1));
        self.transport.source_recovery_attempts.set_value(0);
        self.transport.browser_request.set_value(None);
        self.browser_status.set(BrowserRendererStatus::Idle);
        self.browser_presented_key.set(None);
        self.invalidation.volume_dirty.set_value(false);
        self.invalidation.volume_refresh_revision.set(0);
        self.invalidation.ortho_dirty.set_value(false);
        self.invalidation.browser_dirty.set_value(false);
        self.transport.wire_scene.set_value(None);
        self.presentation.presented_key.set(None);
        self.presentation.cached_frame.set_value(None);
        self.transport.request_start.set_value(None);
        self.presentation.preview.set_value(false);
        self.presentation.interactive_raf_pending.set_value(false);
        self.interaction
            .transport
            .set_value(VolumeTransportTelemetry::default());
        self.invalidation
            .scene_mutations
            .update_value(|coordinator| {
                coordinator.apply(SceneMutationCommand::Reset);
            });
        self.invalidation.channel_tile_dirty.set_value(false);
        self.invalidation.settings_inflight.set_value(false);
        self.invalidation.settings_dirty.set_value(None);
        self.chunk_cache
            .set_value(Some(newvolim_residency::ChunkCache::new(chunk_cache_words())));
    }
}

pub(in crate::app) struct PaneRenderSession<I: Clone + Eq + Send + Sync + 'static> {
    requests: StoredValue<PlaneLoadCoordinator<I>, LocalStorage>,
}

impl<I: Clone + Eq + Send + Sync + 'static> Copy for PaneRenderSession<I> {}

impl<I: Clone + Eq + Send + Sync + 'static> Clone for PaneRenderSession<I> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<I: Clone + Eq + Send + Sync + 'static> PaneRenderSession<I> {
    pub fn new() -> Self {
        Self {
            requests: StoredValue::new_local(PlaneLoadCoordinator::default()),
        }
    }

    pub fn begin(self) -> CancellationToken {
        self.requests
            .try_update_value(|requests| {
                requests.apply(PlaneLoadCommand::ReplaceLease {
                    subscriber: PlaneSubscriberId(1),
                })
            })
            .and_then(|effect| match effect {
                PlaneLoadEffect::Lease(token) => Some(token),
                _ => None,
            })
            .expect("pane request owner exists while its component is mounted")
    }

    pub fn request(self, identity: I, backend: &'static str) -> RequestToken {
        self.requests
            .try_update_value(|requests| {
                requests.apply(PlaneLoadCommand::Request {
                    subscriber: PlaneSubscriberId(1),
                    key: identity,
                    backend,
                })
            })
            .and_then(|effect| match effect {
                PlaneLoadEffect::Requested(token) => Some(token),
                _ => None,
            })
            .expect("pane request owner exists while its component is mounted")
    }

    pub fn accepts(self, token: RequestToken, identity: &I) -> bool {
        self.requests
            .try_with_value(|requests| requests.accepts(PlaneSubscriberId(1), token, identity))
            .unwrap_or(false)
    }

    pub fn presenting(self, token: RequestToken, identity: &I) {
        self.requests.update_value(|requests| {
            requests.apply(PlaneLoadCommand::Presenting {
                subscriber: PlaneSubscriberId(1),
                token,
                key: identity.clone(),
            });
        });
    }

    pub fn refining(self, token: RequestToken, identity: &I) {
        self.requests.update_value(|requests| {
            requests.apply(PlaneLoadCommand::Refining {
                subscriber: PlaneSubscriberId(1),
                token,
                key: identity.clone(),
            });
        });
    }

    pub fn fail(self, token: RequestToken, identity: &I, error: String) {
        self.requests.update_value(|requests| {
            requests.apply(PlaneLoadCommand::Failed {
                subscriber: PlaneSubscriberId(1),
                token,
                key: identity.clone(),
                error,
            });
        });
    }

    pub fn cancel(self) {
        self.requests.update_value(|requests| {
            requests.apply(PlaneLoadCommand::Release {
                subscriber: PlaneSubscriberId(1),
            });
        });
    }
}

#[cfg(test)]
mod bandwidth_tests {
    use super::{
        VolumeFrameDisposition, VolumeTransportKey, VolumeTransportMessageKind,
        VolumeTransportObservation, VolumeTransportTelemetry,
    };
    use newvolim_protocol::{FrameCodec, FrameProgress};

    fn observation(
        disposition: VolumeFrameDisposition,
        bytes: u64,
        received_ms: f64,
    ) -> VolumeTransportObservation {
        VolumeTransportObservation {
            key: VolumeTransportKey {
                kind: VolumeTransportMessageKind::VolumeFrame,
                codec: FrameCodec::LosslessWebp,
                progress: FrameProgress::Preview,
                disposition,
            },
            bytes,
            received_ms,
        }
    }

    #[test]
    fn transport_telemetry_keeps_dispositions_and_effective_rate_typed() {
        let mut telemetry = VolumeTransportTelemetry::default();
        telemetry.observe(observation(VolumeFrameDisposition::Presented, 1_000, 10.0));
        telemetry.observe(observation(VolumeFrameDisposition::Discarded, 500, 20.0));
        assert_eq!(telemetry.total_bytes, 1_500);
        assert_eq!(telemetry.buckets.len(), 2);
        assert!((telemetry.effective_mbps() - 1.2).abs() < 0.001);
    }
}
