//! Render lifecycle ownership, separate from scientific dataset state.

use std::{cell::RefCell, collections::HashMap, rc::Rc};

use crate::api::{PerPlane, SceneSettings};
use crate::lifecycle::{CancellationSource, CancellationToken, RequestToken, ResourceLifecycle};
use leptos::prelude::*;

use super::{
    CachedVolumeFrame, ChannelEdit, RawChunkCache, RawLabelTileCache, RawSourcePlanCache, Socket,
    VolumeInteractionProfile, VolumeInteractionTelemetry, VolumePresentationKey, VolumeProfileKey,
    VolumeRequestStart, CHUNK_CACHE_WORDS, INTERACTION_SCALE_RANGE, RAW_CHUNK_CACHE_BYTES,
};

#[derive(Clone, Copy)]
pub(super) struct RenderStore {
    volume_lifecycle: StoredValue<ResourceLifecycle<VolumePresentationKey>>,
    browser_request: StoredValue<Option<(RequestToken, VolumePresentationKey)>>,
    volume_dirty: StoredValue<bool>,
    ortho_dirty: StoredValue<bool>,
    browser_dirty: StoredValue<bool>,
    socket: StoredValue<Option<Rc<RefCell<Socket>>>, LocalStorage>,
    socket_generation: StoredValue<u64>,
    next_request: StoredValue<u64>,
    volume_request_start: StoredValue<Option<VolumeRequestStart>, LocalStorage>,
    volume_input_started_ms: StoredValue<Option<f64>>,
    volume_last_presented_ms: StoredValue<Option<f64>>,
    volume_last_presented_request: StoredValue<u64>,
    volume_superseded_frames: StoredValue<u64>,
    volume_interactive_scale: StoredValue<f64>,
    volume_interaction_telemetry: StoredValue<Option<VolumeInteractionTelemetry>>,
    volume_interaction_profiles: StoredValue<HashMap<VolumeProfileKey, VolumeInteractionProfile>>,
    volume_wire_scene: StoredValue<Option<(u64, newvolim_protocol::VolumeScene)>>,
    next_volume_scene_revision: StoredValue<u64>,
    volume_presented_key: RwSignal<Option<VolumePresentationKey>>,
    volume_cached_frame: StoredValue<Option<CachedVolumeFrame>>,
    volume_decode_generation: StoredValue<u64>,
    volume_preview: StoredValue<bool>,
    volume_preview_generation: StoredValue<u64>,
    volume_interactive_raf_pending: StoredValue<bool>,
    channel_inflight: StoredValue<bool>,
    channel_dirty: StoredValue<Option<ChannelEdit>>,
    channel_tile_dirty: StoredValue<bool>,
    settings_inflight: StoredValue<bool>,
    settings_dirty: StoredValue<Option<SceneSettings>>,
    chunk_cache: StoredValue<Option<newvolim_residency::ChunkCache>>,
    raw_chunk_cache: StoredValue<RawChunkCache, LocalStorage>,
    label_tile_cache: StoredValue<RawLabelTileCache, LocalStorage>,
    source_plan_cache: StoredValue<RawSourcePlanCache, LocalStorage>,
    volume_canvas: NodeRef<leptos::html::Canvas>,
    volume_server_canvas: NodeRef<leptos::html::Canvas>,
    volume_pane: NodeRef<leptos::html::Div>,
    ortho_panes: PerPlane<NodeRef<leptos::html::Div>>,
}

/// Exhaustive lifecycle transitions accepted by the render owner.  Callers describe an event;
/// they cannot select a field or smuggle an arbitrary mutation closure into the store.
pub(super) enum RenderCommand {
    SettingsQueued(SceneSettings),
    SettingsWriteStarted,
    SettingsWriteFinished,
    SettingsQueueDrained,
    OrthoSynchronized,
    SocketAttached(Rc<RefCell<Socket>>),
    SocketDetached,
    SocketSceneCleared,
    SocketSceneInstalled(u64, newvolim_protocol::VolumeScene),
    LifecycleReset,
    LifecyclePresenting(RequestToken, VolumePresentationKey),
    LifecycleRefining(RequestToken, VolumePresentationKey),
    LifecycleFailed(RequestToken, VolumePresentationKey, String),
    BrowserInvalidated,
    BrowserRequestStarted(RequestToken, VolumePresentationKey),
    BrowserRequestFinished,
    VolumeInvalidated,
    VolumeSchedulingStarted,
    RequestTrackingStarted(VolumeRequestStart),
    RequestTrackingFinished,
    PresentedRequestAdvanced(u64),
    PresentedKeyChanged(Option<VolumePresentationKey>),
    CachedFrameChanged(Option<CachedVolumeFrame>),
    FramePresentedAt(f64),
    SupersededFrameObserved,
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
    InteractivePreviewStarted(f64),
    InteractivePreviewFinished,
    InteractiveFrameScheduled,
    InteractiveFrameDispatched,
    ChannelQueued(ChannelEdit),
    ChannelWriteStarted,
    ChannelWriteFinished,
    ChannelQueueDrained,
    ChannelTilesInvalidated,
    ChannelTilesSynchronized,
}

macro_rules! render_reads {
    ($(($read:ident, $field:ident, $ty:ty)),+ $(,)?) => {$(
        pub(super) fn $read(self) -> $ty { self.$field.get_value() }
    )+};
}

impl RenderStore {
    pub(super) fn request_volume(
        self,
        key: VolumePresentationKey,
        backend: &'static str,
    ) -> RequestToken {
        let mut token = None;
        self.volume_lifecycle
            .update_value(|lifecycle| token = Some(lifecycle.request(key, backend)));
        token.expect("volume lifecycle owner must be live while its session is live")
    }
    render_reads!(
        (
            volume_lifecycle,
            volume_lifecycle,
            ResourceLifecycle<VolumePresentationKey>
        ),
        (
            browser_request,
            browser_request,
            Option<(RequestToken, VolumePresentationKey)>
        ),
        (volume_dirty, volume_dirty, bool),
        (ortho_dirty, ortho_dirty, bool),
        (browser_dirty, browser_dirty, bool),
        (socket_generation, socket_generation, u64),
        (next_request, next_request, u64),
        (
            volume_input_started_ms,
            volume_input_started_ms,
            Option<f64>
        ),
        (
            volume_last_presented_ms,
            volume_last_presented_ms,
            Option<f64>
        ),
        (
            volume_last_presented_request,
            volume_last_presented_request,
            u64
        ),
        (volume_superseded_frames, volume_superseded_frames, u64),
        (volume_interactive_scale, volume_interactive_scale, f64),
        (
            volume_interaction_telemetry,
            volume_interaction_telemetry,
            Option<VolumeInteractionTelemetry>
        ),
        (
            volume_interaction_profiles,
            volume_interaction_profiles,
            HashMap<VolumeProfileKey, VolumeInteractionProfile>
        ),
        (
            volume_wire_scene,
            volume_wire_scene,
            Option<(u64, newvolim_protocol::VolumeScene)>
        ),
        (next_volume_scene_revision, next_volume_scene_revision, u64),
        (
            volume_cached_frame,
            volume_cached_frame,
            Option<CachedVolumeFrame>
        ),
        (volume_decode_generation, volume_decode_generation, u64),
        (volume_preview, volume_preview, bool),
        (volume_preview_generation, volume_preview_generation, u64),
        (
            volume_interactive_raf_pending,
            volume_interactive_raf_pending,
            bool
        ),
        (channel_inflight, channel_inflight, bool),
        (channel_dirty, channel_dirty, Option<ChannelEdit>),
        (channel_tile_dirty, channel_tile_dirty, bool),
        (settings_inflight, settings_inflight, bool),
        (settings_dirty, settings_dirty, Option<SceneSettings>),
        (
            chunk_cache,
            chunk_cache,
            Option<newvolim_residency::ChunkCache>
        )
    );

    pub(super) fn begin_socket_session(self) -> u64 {
        let next = self.socket_generation.get_value().wrapping_add(1);
        self.socket_generation.set_value(next);
        self.volume_last_presented_request.set_value(0);
        self.volume_wire_scene.set_value(None);
        next
    }

    pub(super) fn allocate_request_id(self) -> u64 {
        let id = self.next_request.get_value();
        self.next_request.set_value(id.wrapping_add(1).max(1));
        id
    }

    pub(super) fn allocate_scene_revision(self) -> u64 {
        let revision = self.next_volume_scene_revision.get_value();
        self.next_volume_scene_revision
            .set_value(revision.wrapping_add(1).max(1));
        revision
    }

    pub(super) fn begin_frame_decode(self) -> u64 {
        let generation = self.volume_decode_generation.get_value().wrapping_add(1);
        self.volume_decode_generation.set_value(generation);
        generation
    }

    pub(super) fn begin_interactive_preview(self, now_ms: f64) -> u64 {
        let generation = self.volume_preview_generation.get_value().wrapping_add(1);
        self.volume_input_started_ms.set_value(Some(now_ms));
        self.volume_preview.set_value(true);
        self.volume_preview_generation.set_value(generation);
        generation
    }

    pub(super) fn cancel_async_presentations(self) {
        self.volume_preview_generation
            .update_value(|v| *v = v.wrapping_add(1));
        self.socket_generation
            .update_value(|v| *v = v.wrapping_add(1));
        self.volume_preview.set_value(false);
    }

    pub(super) fn apply(self, command: RenderCommand) {
        match command {
            RenderCommand::SettingsQueued(v) => self.settings_dirty.set_value(Some(v)),
            RenderCommand::SettingsWriteStarted => self.settings_inflight.set_value(true),
            RenderCommand::SettingsWriteFinished => self.settings_inflight.set_value(false),
            RenderCommand::SettingsQueueDrained => self.settings_dirty.set_value(None),
            RenderCommand::OrthoSynchronized => self.ortho_dirty.set_value(false),
            RenderCommand::SocketAttached(v) => self.socket.set_value(Some(v)),
            RenderCommand::SocketDetached => self.socket.set_value(None),
            RenderCommand::SocketSceneCleared => self.volume_wire_scene.set_value(None),
            RenderCommand::SocketSceneInstalled(revision, scene) => {
                self.volume_wire_scene.set_value(Some((revision, scene)))
            }
            RenderCommand::LifecycleReset => {
                self.volume_lifecycle.update_value(ResourceLifecycle::reset)
            }
            RenderCommand::LifecyclePresenting(token, key) => {
                self.volume_lifecycle.update_value(|v| {
                    v.presenting(token, &key);
                });
            }
            RenderCommand::LifecycleRefining(token, key) => {
                self.volume_lifecycle.update_value(|v| {
                    v.refining(token, &key);
                });
            }
            RenderCommand::LifecycleFailed(token, key, error) => {
                self.volume_lifecycle.update_value(|v| {
                    v.fail(token, &key, error);
                });
            }
            RenderCommand::BrowserInvalidated => self.browser_dirty.set_value(true),
            RenderCommand::BrowserRequestStarted(token, key) => {
                self.browser_request.set_value(Some((token, key)));
                self.browser_dirty.set_value(false);
            }
            RenderCommand::BrowserRequestFinished => self.browser_request.set_value(None),
            RenderCommand::VolumeInvalidated => self.volume_dirty.set_value(true),
            RenderCommand::VolumeSchedulingStarted => self.volume_dirty.set_value(false),
            RenderCommand::RequestTrackingStarted(v) => {
                self.volume_request_start.set_value(Some(v))
            }
            RenderCommand::RequestTrackingFinished => self.volume_request_start.set_value(None),
            RenderCommand::PresentedRequestAdvanced(v) => {
                self.volume_last_presented_request.set_value(v)
            }
            RenderCommand::PresentedKeyChanged(v) => self.volume_presented_key.set(v),
            RenderCommand::CachedFrameChanged(v) => self.volume_cached_frame.set_value(v),
            RenderCommand::FramePresentedAt(v) => self.volume_last_presented_ms.set_value(Some(v)),
            RenderCommand::SupersededFrameObserved => self
                .volume_superseded_frames
                .update_value(|v| *v = v.saturating_add(1)),
            RenderCommand::InteractionProfileSelected { scale, telemetry } => {
                self.volume_interactive_scale.set_value(scale);
                self.volume_interaction_telemetry.set_value(telemetry);
            }
            RenderCommand::SettledInputStarted => self.volume_input_started_ms.set_value(None),
            RenderCommand::InteractionProfileSampled {
                key,
                profile,
                scale,
                telemetry,
            } => {
                self.volume_interaction_profiles.update_value(|profiles| {
                    profiles.insert(key, profile);
                });
                self.volume_interactive_scale.set_value(scale);
                self.volume_interaction_telemetry.set_value(Some(telemetry));
            }
            RenderCommand::SettledProfileSampled { key, wall_ms } => {
                self.volume_interaction_profiles.update_value(|profiles| {
                    let profile = profiles.entry(key).or_insert(VolumeInteractionProfile {
                        scale: INTERACTION_SCALE_RANGE.0,
                        telemetry: None,
                        settled_ms: None,
                    });
                    profile.settled_ms = Some(
                        profile
                            .settled_ms
                            .map_or(wall_ms, |old| old * 0.7 + wall_ms * 0.3),
                    );
                })
            }
            RenderCommand::InteractivePreviewStarted(v) => {
                self.volume_input_started_ms.set_value(Some(v));
                self.volume_preview.set_value(true);
            }
            RenderCommand::InteractivePreviewFinished => self.volume_preview.set_value(false),
            RenderCommand::InteractiveFrameScheduled => {
                self.volume_interactive_raf_pending.set_value(true)
            }
            RenderCommand::InteractiveFrameDispatched => {
                self.volume_interactive_raf_pending.set_value(false)
            }
            RenderCommand::ChannelQueued(v) => self.channel_dirty.set_value(Some(v)),
            RenderCommand::ChannelWriteStarted => self.channel_inflight.set_value(true),
            RenderCommand::ChannelWriteFinished => self.channel_inflight.set_value(false),
            RenderCommand::ChannelQueueDrained => self.channel_dirty.set_value(None),
            RenderCommand::ChannelTilesInvalidated => self.channel_tile_dirty.set_value(true),
            RenderCommand::ChannelTilesSynchronized => self.channel_tile_dirty.set_value(false),
        }
    }
}

impl RenderStore {
    pub(super) fn volume_presented_key(self) -> ReadSignal<Option<VolumePresentationKey>> {
        self.volume_presented_key.read_only()
    }
    pub(super) fn socket(self) -> Option<Rc<RefCell<Socket>>> {
        self.socket.get_value()
    }
    pub(super) fn volume_request_start(self) -> Option<VolumeRequestStart> {
        self.volume_request_start.get_value()
    }
    pub(super) fn raw_chunk_cache(self) -> RawChunkCache {
        self.raw_chunk_cache.get_value()
    }
    pub(super) fn label_tile_cache(self) -> RawLabelTileCache {
        self.label_tile_cache.get_value()
    }
    pub(super) fn source_plan_cache(self) -> RawSourcePlanCache {
        self.source_plan_cache.get_value()
    }
    pub(super) fn volume_canvas(self) -> NodeRef<leptos::html::Canvas> {
        self.volume_canvas
    }
    pub(super) fn volume_server_canvas(self) -> NodeRef<leptos::html::Canvas> {
        self.volume_server_canvas
    }
    pub(super) fn volume_pane(self) -> NodeRef<leptos::html::Div> {
        self.volume_pane
    }
    pub(super) fn ortho_panes(self) -> PerPlane<NodeRef<leptos::html::Div>> {
        self.ortho_panes
    }
    pub fn new() -> Self {
        Self {
            volume_lifecycle: StoredValue::new(ResourceLifecycle::default()),
            browser_request: StoredValue::new(None),
            volume_dirty: StoredValue::new(false),
            ortho_dirty: StoredValue::new(false),
            browser_dirty: StoredValue::new(false),
            socket: StoredValue::new_local(None),
            socket_generation: StoredValue::new(0),
            next_request: StoredValue::new(1),
            volume_request_start: StoredValue::new_local(None),
            volume_input_started_ms: StoredValue::new(None),
            volume_last_presented_ms: StoredValue::new(None),
            volume_last_presented_request: StoredValue::new(0),
            volume_superseded_frames: StoredValue::new(0),
            volume_interactive_scale: StoredValue::new(INTERACTION_SCALE_RANGE.0),
            volume_interaction_telemetry: StoredValue::new(None),
            volume_interaction_profiles: StoredValue::new(HashMap::new()),
            volume_wire_scene: StoredValue::new(None),
            next_volume_scene_revision: StoredValue::new(1),
            volume_presented_key: RwSignal::new(None),
            volume_cached_frame: StoredValue::new(None),
            volume_decode_generation: StoredValue::new(0),
            volume_preview: StoredValue::new(false),
            volume_preview_generation: StoredValue::new(0),
            volume_interactive_raf_pending: StoredValue::new(false),
            channel_inflight: StoredValue::new(false),
            channel_dirty: StoredValue::new(None),
            channel_tile_dirty: StoredValue::new(false),
            settings_inflight: StoredValue::new(false),
            settings_dirty: StoredValue::new(None),
            chunk_cache: StoredValue::new(Some(newvolim_residency::ChunkCache::new(
                CHUNK_CACHE_WORDS,
            ))),
            raw_chunk_cache: StoredValue::new_local(RawChunkCache::new(RAW_CHUNK_CACHE_BYTES)),
            label_tile_cache: StoredValue::new_local(RawLabelTileCache::default()),
            source_plan_cache: StoredValue::new_local(RawSourcePlanCache::default()),
            volume_canvas: NodeRef::new(),
            volume_server_canvas: NodeRef::new(),
            volume_pane: NodeRef::new(),
            ortho_panes: PerPlane::from_fn(|_| NodeRef::new()),
        }
    }

    /// Rebind all decoded/rendered resources to a new server authority.
    ///
    /// Cache keys intentionally remain compact dataset-local identities. Replacing the complete
    /// cache bundle here makes it impossible to reuse data from a previous origin accidentally.
    pub fn reset_authority(self) {
        self.socket_generation
            .update_value(|generation| *generation = generation.wrapping_add(1));
        if let Some(socket) = self.socket.get_value() {
            let _ = socket.borrow().ws.close();
        }
        self.socket.set_value(None);
        self.volume_lifecycle.update_value(ResourceLifecycle::reset);
        self.volume_decode_generation
            .update_value(|generation| *generation = generation.wrapping_add(1));
        self.volume_preview_generation
            .update_value(|generation| *generation = generation.wrapping_add(1));
        self.browser_request.set_value(None);
        self.volume_dirty.set_value(false);
        self.ortho_dirty.set_value(false);
        self.browser_dirty.set_value(false);
        self.volume_wire_scene.set_value(None);
        self.volume_presented_key.set(None);
        self.volume_cached_frame.set_value(None);
        self.volume_request_start.set_value(None);
        self.volume_preview.set_value(false);
        self.volume_interactive_raf_pending.set_value(false);
        self.channel_inflight.set_value(false);
        self.channel_dirty.set_value(None);
        self.channel_tile_dirty.set_value(false);
        self.settings_inflight.set_value(false);
        self.settings_dirty.set_value(None);
        self.chunk_cache
            .set_value(Some(newvolim_residency::ChunkCache::new(CHUNK_CACHE_WORDS)));
        self.raw_chunk_cache
            .set_value(RawChunkCache::new(RAW_CHUNK_CACHE_BYTES));
        self.label_tile_cache
            .set_value(RawLabelTileCache::default());
        self.source_plan_cache
            .set_value(RawSourcePlanCache::default());
    }
}

pub(super) struct PaneRenderSession<I: Clone + Eq + Send + Sync + 'static> {
    lifecycle: StoredValue<ResourceLifecycle<I>>,
    cancellation: StoredValue<Option<CancellationSource>, LocalStorage>,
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
            lifecycle: StoredValue::new(ResourceLifecycle::default()),
            cancellation: StoredValue::new_local(None),
        }
    }

    pub fn begin(self) -> CancellationToken {
        let source = CancellationSource::new();
        self.cancellation.update_value(|current| {
            if let Some(previous) = current.replace(source.clone()) {
                previous.cancel();
            }
        });
        source.token()
    }

    pub fn request(self, identity: I, backend: &'static str) -> RequestToken {
        self.lifecycle
            .try_update_value(|lifecycle| lifecycle.request(identity, backend))
            .expect("pane lifecycle exists while its component is mounted")
    }

    pub fn accepts(self, token: RequestToken, identity: &I) -> bool {
        self.lifecycle
            .try_get_value()
            .is_some_and(|lifecycle| lifecycle.accepts(token, identity))
    }

    pub fn presenting(self, token: RequestToken, identity: &I) {
        self.lifecycle.update_value(|lifecycle| {
            lifecycle.presenting(token, identity);
        });
    }

    pub fn refining(self, token: RequestToken, identity: &I) {
        self.lifecycle.update_value(|lifecycle| {
            lifecycle.refining(token, identity);
        });
    }

    pub fn fail(self, token: RequestToken, identity: &I, error: String) {
        self.lifecycle.update_value(|lifecycle| {
            lifecycle.fail(token, identity, error);
        });
    }

    pub fn cancel(self) {
        self.cancellation.update_value(|current| {
            if let Some(source) = current.take() {
                source.cancel();
            }
        });
    }
}
