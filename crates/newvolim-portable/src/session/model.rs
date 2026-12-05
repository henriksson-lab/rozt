mod state;

pub(in crate::session) use state::{
    default_publication, load_deformation_sidecar, next_deformation_revision,
    CachePublicationProof, LayerDataset,
};
pub use state::{
    DepthScale, NativeDisplacement, PalaceNativeScalarChannel, PalacePhysicalRay, SessionSummary,
    PORTABLE_DEVICE_ACQUISITIONS,
};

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
    /// World-space vector segments drawn on top of 3D frames (`TopOverlay`), per view session.
    pub(super) top_overlay: Option<std::sync::Arc<newvolim_protocol::TopOverlay>>,
}

mod annotation_scene;
mod instance_annotation_primitives;
pub use instance_annotation_primitives::InstanceAnnotationPrimitives;
mod chunk_runtime;
mod dataset_source;
mod error;
mod layer_scene;
pub(in crate::session) mod mesh_assets;

pub(in crate::session) use annotation_scene::AnnotationSceneState;
pub(in crate::session) use chunk_runtime::ChunkRuntime;
pub(in crate::session) use dataset_source::DatasetSourceState;
pub use error::SessionError;
pub(in crate::session) use layer_scene::LayerSceneState;
