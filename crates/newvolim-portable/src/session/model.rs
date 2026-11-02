use super::DepthScale;

#[derive(Clone, Debug, Default)]
pub struct LocalSession {
    pub(super) dataset_source: DatasetSourceState,
    pub(super) layer_scene: LayerSceneState,
    pub(super) annotation_scene: AnnotationSceneState,
    pub(super) depth_scale: DepthScale,
    /// Native decoded source chunks shared process-wide with Blockflow consumers. Portable words
    /// are derived only at the renderer boundary; source precision and channel identity remain
    /// available to model jobs.
    pub(super) chunk_runtime: ChunkRuntime,
}

mod annotation_scene;
mod chunk_runtime;
mod dataset_source;
mod layer_scene;
mod layers_timeline;
mod ray_context;
mod renderer_context;

pub(in crate::session) use annotation_scene::AnnotationSceneState;
pub(in crate::session) use chunk_runtime::ChunkRuntime;
pub(in crate::session) use dataset_source::DatasetSourceState;
pub(in crate::session) use layer_scene::LayerSceneState;
