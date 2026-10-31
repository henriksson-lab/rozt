//! Render lifecycle ownership, separate from scientific dataset state.

use std::{cell::RefCell, collections::HashMap, rc::Rc};

use crate::lifecycle::{CancellationSource, CancellationToken, RequestToken, ResourceLifecycle};
use leptos::prelude::*;

use super::{
    CachedVolumeFrame, ChannelEdit, PerPlane, RawChunkCache, RawLabelTileCache, RawSourcePlanCache,
    SceneSettings, Socket, VolumeInteractionProfile, VolumeInteractionTelemetry,
    VolumeRequestStart, CHUNK_CACHE_WORDS, INTERACTION_SCALE_RANGE, RAW_CHUNK_CACHE_BYTES,
};

#[derive(Clone, Copy)]
pub(super) struct RenderStore {
    pub volume_lifecycle: StoredValue<ResourceLifecycle<String>>,
    pub browser_request: StoredValue<Option<(RequestToken, String)>>,
    pub volume_dirty: StoredValue<bool>,
    pub ortho_dirty: StoredValue<bool>,
    pub browser_dirty: StoredValue<bool>,
    pub socket: StoredValue<Option<Rc<RefCell<Socket>>>, LocalStorage>,
    pub socket_generation: StoredValue<u64>,
    pub next_request: StoredValue<u64>,
    pub volume_request_start: StoredValue<Option<VolumeRequestStart>>,
    pub volume_input_started_ms: StoredValue<Option<f64>>,
    pub volume_last_presented_ms: StoredValue<Option<f64>>,
    pub volume_last_presented_request: StoredValue<u64>,
    pub volume_superseded_frames: StoredValue<u64>,
    pub volume_interactive_scale: StoredValue<f64>,
    pub volume_interaction_telemetry: StoredValue<Option<VolumeInteractionTelemetry>>,
    pub volume_interaction_profiles: StoredValue<HashMap<String, VolumeInteractionProfile>>,
    pub volume_wire_scene: StoredValue<Option<(u64, newvolim_protocol::VolumeScene)>>,
    pub next_volume_scene_revision: StoredValue<u64>,
    pub volume_presented_key: RwSignal<Option<String>>,
    pub volume_cached_frame: StoredValue<Option<CachedVolumeFrame>>,
    pub volume_decode_generation: StoredValue<u64>,
    pub volume_preview: StoredValue<bool>,
    pub volume_preview_generation: StoredValue<u64>,
    pub volume_interactive_raf_pending: StoredValue<bool>,
    pub channel_inflight: StoredValue<bool>,
    pub channel_dirty: StoredValue<Option<ChannelEdit>>,
    pub channel_tile_dirty: StoredValue<bool>,
    pub settings_inflight: StoredValue<bool>,
    pub settings_dirty: StoredValue<Option<SceneSettings>>,
    pub chunk_cache: StoredValue<Option<newvolim_residency::ChunkCache>>,
    pub raw_chunk_cache: StoredValue<RawChunkCache, LocalStorage>,
    pub label_tile_cache: StoredValue<Rc<RefCell<RawLabelTileCache>>, LocalStorage>,
    pub source_plan_cache: StoredValue<Rc<RefCell<RawSourcePlanCache>>, LocalStorage>,
    pub volume_canvas: NodeRef<leptos::html::Canvas>,
    pub volume_server_canvas: NodeRef<leptos::html::Canvas>,
    pub volume_pane: NodeRef<leptos::html::Div>,
    pub ortho_panes: PerPlane<NodeRef<leptos::html::Div>>,
}

impl RenderStore {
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
            volume_request_start: StoredValue::new(None),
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
            label_tile_cache: StoredValue::new_local(Rc::new(RefCell::new(
                RawLabelTileCache::default(),
            ))),
            source_plan_cache: StoredValue::new_local(Rc::new(RefCell::new(
                RawSourcePlanCache::default(),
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
            .set_value(Rc::new(RefCell::new(RawLabelTileCache::default())));
        self.source_plan_cache
            .set_value(Rc::new(RefCell::new(RawSourcePlanCache::default())));
    }
}

pub(super) struct PaneRenderSession<I: Send + Sync + 'static> {
    pub lifecycle: StoredValue<ResourceLifecycle<I>>,
    cancellation: StoredValue<Option<CancellationSource>, LocalStorage>,
}

impl<I: Send + Sync + 'static> Copy for PaneRenderSession<I> {}

impl<I: Send + Sync + 'static> Clone for PaneRenderSession<I> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<I: Send + Sync + 'static> PaneRenderSession<I> {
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

    pub fn cancel(self) {
        self.cancellation.update_value(|current| {
            if let Some(source) = current.take() {
                source.cancel();
            }
        });
    }
}
