//! Source chunk addressing, decoding, and portable render admission.

mod content;
mod io;
mod model;
mod occupancy;
mod plans;
mod session;

pub use content::DatasetLevelContent;
pub use io::DatasetPixels;
pub use occupancy::chunk_occupancy;
pub(in crate::session) use model::portable_words;
#[cfg(test)]
pub(in crate::session) use model::{
    assemble_portable_xyz_tiles, linear_chunk_index, portable_native_bytes_xyz, portable_words_xyz,
};
pub(crate) use model::{portable_dtype_width, portable_scalar_type};
pub use model::{
    ChunkTransportBudget, LoadedLocalChunk, LocalChunkAddress, LocalLayerChunkPlan,
    LocalLayerRenderRequest, NativeChunkScalar, SpatialChunkRegion,
};

use super::model::{AnnotationSceneState, ChunkRuntime, DatasetSourceState, LayerSceneState};

/// Read-only request context for chunk planning, decoding, and admission. References are explicit
/// so chunk algorithms cannot mutate session state or acquire a catch-all LocalSession facade.
pub(in crate::session) struct ChunkSessionView<'a> {
    pub(in crate::session) dataset: &'a DatasetSourceState,
    pub(in crate::session) layers: &'a LayerSceneState,
    pub(in crate::session) annotations: &'a AnnotationSceneState,
    pub(in crate::session) runtime: &'a ChunkRuntime,
}
