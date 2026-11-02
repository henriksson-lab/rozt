use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use newvolim_render::AnnotationPrimitiveBatch;
use newvolim_scene::{AnnotationId, Scene};

/// Canonical annotation records and every revision-derived renderer/index projection.
///
/// `Scene` currently stores both image layers and annotations, so it lives here to keep the
/// annotation record set authoritative. `LayerSceneState` receives narrow scene borrows for image
/// presentation changes; it never owns or duplicates annotation records.
#[derive(Clone, Debug, Default)]
pub(in crate::session) struct AnnotationSceneState {
    pub(in crate::session) scene: Scene,
    pub(in crate::session) next_id: u64,
    pub(in crate::session) landmark_ids: Arc<HashSet<AnnotationId>>,
    pub(in crate::session) graph_volume_modes: Arc<HashMap<AnnotationId, bool>>,
    pub(in crate::session) source_ids: Arc<HashMap<AnnotationId, u64>>,
    pub(in crate::session) instance_owners:
        Arc<HashMap<AnnotationId, newvolim_protocol::ImageAnnotationOwner>>,
    /// Source-semantic projections that intentionally bypass per-geometry `Scene` staging.
    /// They are immutable and merged with ordinary scene annotations only when a revision binds.
    pub(in crate::session) authored_overlays: Arc<AnnotationPrimitiveBatch>,
    pub(in crate::session) overlays: Arc<AnnotationPrimitiveBatch>,
    pub(in crate::session) native_world: Option<palace_frame::NativeWorldAnnotationPacket>,
    pub(in crate::session) portable_world:
        Option<palace_core::gpu::world_annotation::WorldAnnotationPacket>,
    pub(in crate::session) defer_portable_fusion: bool,
    pub(in crate::session) prepared_overlay:
        Option<Arc<palace_core::gpu::scene_overlay::SceneOverlayPacket>>,
}

impl AnnotationSceneState {
    pub(in crate::session) fn reset_for_dataset(&mut self) {
        *self = Self::default();
    }
}
