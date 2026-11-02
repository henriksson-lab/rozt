use super::{AnnotationId, AnnotationOverlay, DatasetMetadata, DepthScale, HashMap, HashSet};
use std::{path::PathBuf, sync::Arc};

#[derive(Clone, Debug, Default)]
pub struct LocalSession {
    pub(super) dataset_root: Option<PathBuf>,
    pub(super) metadata: Option<DatasetMetadata>,
    pub(super) voxel_shape_xyz: Option<[u64; 3]>,
    pub(super) layer_scene: LayerSceneState,
    pub(super) next_annotation_id: u64,
    /// Scene annotation IDs originating from typed landmarks. Their semantic survives the
    /// QuPath-to-render conversion here so presentation may keep them visibly selectable
    /// without changing their stored coordinates or the sizing of ordinary annotations.
    // These maps belong to the immutable annotation revision, not to camera/display state.
    // A render clones `LocalSession` for isolation; keeping them behind `Arc` makes that clone
    // constant-time even for graphs expanded into tens of thousands of scene annotations.
    pub(super) landmark_annotation_ids: Arc<HashSet<AnnotationId>>,
    pub(super) graph_volume_modes: Arc<HashMap<AnnotationId, bool>>,
    pub(super) source_annotation_ids: Arc<HashMap<AnnotationId, u64>>,
    pub(super) instance_annotation_owners:
        Arc<HashMap<AnnotationId, newvolim_protocol::ImageAnnotationOwner>>,
    /// Camera-independent expanded geometry. Cloning a session shares this immutable packet;
    /// annotation edits replace it atomically in that clone. Camera motion must never repeat
    /// polygon triangulation or graph path expansion.
    pub(super) annotation_overlays: Arc<Vec<AnnotationOverlay>>,
    pub(super) world_graph_annotations: Option<palace_frame::NativeWorldAnnotationPacket>,
    pub(super) portable_world_annotations:
        Option<palace_core::gpu::world_annotation::WorldAnnotationPacket>,
    pub(super) defer_portable_annotation_fusion: bool,
    pub(super) prepared_scene_overlay:
        Option<Arc<palace_core::gpu::scene_overlay::SceneOverlayPacket>>,
    pub(super) depth_scale: DepthScale,
    /// Native decoded source chunks shared process-wide with Blockflow consumers. Portable words
    /// are derived only at the renderer boundary; source precision and channel identity remain
    /// available to model jobs.
    pub(super) chunk_runtime: ChunkRuntime,
}

mod chunk_runtime;
mod layer_scene;
mod layers_timeline;
mod ray_context;
mod renderer_context;

pub(in crate::session) use chunk_runtime::ChunkRuntime;
pub(in crate::session) use layer_scene::LayerSceneState;
