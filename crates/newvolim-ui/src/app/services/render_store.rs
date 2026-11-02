//! Headless render lifecycle ownership, separate from scientific dataset state.

use std::{cell::RefCell, collections::HashMap, rc::Rc};

use crate::api::{PerPlane, SceneSettings};
use crate::lifecycle::{CancellationToken, RequestToken, ResourceLifecycle};
use crate::plane_loading::{
    PlaneLoadCommand, PlaneLoadCoordinator, PlaneLoadEffect, PlaneSubscriberId,
};
use crate::scene_requests::{
    SceneMutationCommand, SceneMutationCompletion, SceneMutationCoordinator, SceneMutationEffect,
};
use leptos::prelude::*;

use crate::app::{
    scene_mutation::{SceneMutation, SceneMutationTicket},
    CachedVolumeFrame, Socket, VolumeInteractionProfile, VolumeInteractionTelemetry,
    VolumePresentationKey, VolumeProfileKey, VolumeRequestStart, CHUNK_CACHE_WORDS,
    INTERACTION_SCALE_RANGE,
};

#[derive(Clone, Copy)]
pub(in crate::app) struct RenderStore {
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
    scene_mutations: StoredValue<SceneMutationCoordinator>,
    channel_tile_dirty: StoredValue<bool>,
    settings_inflight: StoredValue<bool>,
    settings_dirty: StoredValue<Option<SceneSettings>>,
    chunk_cache: StoredValue<Option<newvolim_residency::ChunkCache>>,
    volume_canvas: NodeRef<leptos::html::Canvas>,
    volume_server_canvas: NodeRef<leptos::html::Canvas>,
    volume_pane: NodeRef<leptos::html::Div>,
    ortho_panes: PerPlane<NodeRef<leptos::html::Div>>,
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
    InteractivePreviewFinished,
    InteractiveFrameScheduled,
    InteractiveFrameDispatched,
    ChannelTilesInvalidated,
    ChannelTilesSynchronized,
}

macro_rules! render_reads {
    ($(($read:ident, $field:ident, $ty:ty)),+ $(,)?) => {$(
        pub(in crate::app) fn $read(self) -> $ty { self.$field.get_value() }
    )+};
}

impl RenderStore {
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

    pub(in crate::app) fn request_volume(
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
        (browser_dirty, browser_dirty, bool),
        (socket_generation, socket_generation, u64),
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
        (channel_tile_dirty, channel_tile_dirty, bool),
        (settings_inflight, settings_inflight, bool),
        (settings_dirty, settings_dirty, Option<SceneSettings>),
        (
            chunk_cache,
            chunk_cache,
            Option<newvolim_residency::ChunkCache>
        )
    );

    pub(in crate::app) fn begin_socket_session(self) -> u64 {
        let next = self.socket_generation.get_value().wrapping_add(1);
        self.socket_generation.set_value(next);
        self.volume_last_presented_request.set_value(0);
        self.volume_wire_scene.set_value(None);
        next
    }

    pub(in crate::app) fn allocate_request_id(self) -> u64 {
        let id = self.next_request.get_value();
        self.next_request.set_value(id.wrapping_add(1).max(1));
        id
    }

    pub(in crate::app) fn allocate_scene_revision(self) -> u64 {
        let revision = self.next_volume_scene_revision.get_value();
        self.next_volume_scene_revision
            .set_value(revision.wrapping_add(1).max(1));
        revision
    }

    pub(in crate::app) fn begin_frame_decode(self) -> u64 {
        let generation = self.volume_decode_generation.get_value().wrapping_add(1);
        self.volume_decode_generation.set_value(generation);
        generation
    }

    pub(in crate::app) fn begin_interactive_preview(self, now_ms: f64) -> u64 {
        let generation = self.volume_preview_generation.get_value().wrapping_add(1);
        self.volume_input_started_ms.set_value(Some(now_ms));
        self.volume_preview.set_value(true);
        self.volume_preview_generation.set_value(generation);
        generation
    }

    pub(in crate::app) fn cancel_async_presentations(self) {
        self.volume_preview_generation
            .update_value(|v| *v = v.wrapping_add(1));
        self.socket_generation
            .update_value(|v| *v = v.wrapping_add(1));
        self.volume_preview.set_value(false);
    }

    pub(in crate::app) fn apply(self, command: RenderCommand) {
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
            RenderCommand::InteractivePreviewFinished => self.volume_preview.set_value(false),
            RenderCommand::InteractiveFrameScheduled => {
                self.volume_interactive_raf_pending.set_value(true)
            }
            RenderCommand::InteractiveFrameDispatched => {
                self.volume_interactive_raf_pending.set_value(false)
            }
            RenderCommand::ChannelTilesInvalidated => self.channel_tile_dirty.set_value(true),
            RenderCommand::ChannelTilesSynchronized => self.channel_tile_dirty.set_value(false),
        }
    }
}

impl RenderStore {
    pub(in crate::app) fn volume_presented_key(self) -> ReadSignal<Option<VolumePresentationKey>> {
        self.volume_presented_key.read_only()
    }
    pub(in crate::app) fn socket(self) -> Option<Rc<RefCell<Socket>>> {
        self.socket.get_value()
    }
    pub(in crate::app) fn volume_request_start(self) -> Option<VolumeRequestStart> {
        self.volume_request_start.get_value()
    }
    pub(in crate::app) fn volume_canvas(self) -> NodeRef<leptos::html::Canvas> {
        self.volume_canvas
    }
    pub(in crate::app) fn volume_server_canvas(self) -> NodeRef<leptos::html::Canvas> {
        self.volume_server_canvas
    }
    pub(in crate::app) fn volume_pane(self) -> NodeRef<leptos::html::Div> {
        self.volume_pane
    }
    pub(in crate::app) fn ortho_panes(self) -> PerPlane<NodeRef<leptos::html::Div>> {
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
            scene_mutations: StoredValue::new(SceneMutationCoordinator::default()),
            channel_tile_dirty: StoredValue::new(false),
            settings_inflight: StoredValue::new(false),
            settings_dirty: StoredValue::new(None),
            chunk_cache: StoredValue::new(Some(newvolim_residency::ChunkCache::new(
                CHUNK_CACHE_WORDS,
            ))),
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
        self.scene_mutations.update_value(|coordinator| {
            coordinator.apply(SceneMutationCommand::Reset);
        });
        self.channel_tile_dirty.set_value(false);
        self.settings_inflight.set_value(false);
        self.settings_dirty.set_value(None);
        self.chunk_cache
            .set_value(Some(newvolim_residency::ChunkCache::new(CHUNK_CACHE_WORDS)));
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
