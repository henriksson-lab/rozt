//! Source chunk addressing, decoding, and portable render admission.

mod io;
mod plans;
mod session;

pub use io::DatasetPixels;
pub(in crate::session) use io::LocalArrayReaderPool;

use super::model::{AnnotationSceneState, ChunkRuntime, DatasetSourceState, LayerSceneState};

/// Read-only request context for chunk planning, decoding, and admission. References are explicit
/// so chunk algorithms cannot mutate session state or acquire a catch-all LocalSession facade.
pub(in crate::session) struct ChunkSessionView<'a> {
    pub(in crate::session) dataset: &'a DatasetSourceState,
    pub(in crate::session) layers: &'a LayerSceneState,
    pub(in crate::session) annotations: &'a AnnotationSceneState,
    pub(in crate::session) runtime: &'a ChunkRuntime,
}
