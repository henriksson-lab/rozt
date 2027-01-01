#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct RenderedObjectCounts {
    pub(crate) shown: u64,
    pub(crate) total: u64,
}

pub(crate) struct RenderedFrameTelemetry {
    pub(crate) render_ms: f64,
    pub(crate) prepare_ms: f64,
    pub(crate) annotation_projection_ms: f64,
    pub(crate) native_timings: Option<palace_frame::PersistentRenderTimings>,
    pub(crate) portable_gpu_ms: f64,
    pub(crate) attachment_ms: f64,
    pub(crate) overlay_ms: f64,
    pub(crate) encode_ms: f64,
    pub(crate) queue_ms: f64,
    pub(crate) session_prepare_ms: f64,
    pub(crate) cache: RenderCacheTelemetry,
    pub(crate) portable_phases: PortablePhaseTelemetry,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct RenderCacheTelemetry {
    pub(crate) chunk_hits: u64,
    pub(crate) chunk_misses: u64,
    pub(crate) page_hits: u64,
    pub(crate) page_misses: u64,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct PortablePhaseTelemetry {
    pub(crate) pack_ms: f64,
    pub(crate) prepare_ms: f64,
    pub(crate) submit_wait_ms: f64,
    pub(crate) decode_ms: f64,
    pub(crate) passes: u64,
}
