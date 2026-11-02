use std::sync::{Arc, OnceLock};

use newvolim_protocol::{FrameRequest, LayerSourceAuthority};

use crate::{
    http::error::CanonicalApiError,
    render::{
        completion::RenderOutput,
        model::{PreparedScientificScene, VolumeRenderWork},
    },
};

pub(crate) struct SocketRenderCompletion {
    pub(crate) generation: u64,
    pub(crate) request: FrameRequest,
    pub(crate) preview_sent: bool,
    pub(crate) refinement_passes: u16,
    pub(crate) refinement: RefinementTelemetry,
    pub(crate) work: VolumeRenderWork,
    pub(crate) prepared_scene: Arc<OnceLock<PreparedScientificScene>>,
    pub(crate) source_authorities: Vec<LayerSourceAuthority>,
    pub(crate) result: Result<RenderOutput, CanonicalApiError>,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct RefinementTelemetry {
    pub(crate) passes: u16,
    pub(crate) render_ms: f64,
    pub(crate) gpu_ms: f64,
    pub(crate) queue_ms: f64,
    /// Work since the last image sent to the browser. Long convergence publishes a checkpoint
    /// when this reaches the bounded interval; short convergence still emits only preview/final.
    pub(crate) since_present_ms: f64,
}
