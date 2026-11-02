use super::super::{DatasetPixels, LayerId, LocalSession, PortableRendererContext, SessionError};
use super::ChunkRuntime;

impl LocalSession {
    pub fn with_dataset_pixels(pixels: DatasetPixels) -> Self {
        Self {
            chunk_runtime: ChunkRuntime::new(pixels, PortableRendererContext::default()),
            ..Self::default()
        }
    }

    pub fn with_dataset_pixels_and_renderer(
        pixels: DatasetPixels,
        portable_renderer: PortableRendererContext,
    ) -> Self {
        Self {
            chunk_runtime: ChunkRuntime::new(pixels, portable_renderer),
            ..Self::default()
        }
    }

    pub fn dataset_pixels(&self) -> DatasetPixels {
        self.chunk_runtime.cloned_pixels()
    }

    /// Complete immutable source identity for cache and chunk-request boundaries.  Layer IDs are
    /// scene-local and may be reused after a tab rebuild, so the authored instance ID and pinned
    /// publication are both part of the identity.
    pub fn source_identity(
        &self,
        layer_id: LayerId,
        timepoint: u32,
    ) -> Result<newvolim_protocol::SourceIdentity, SessionError> {
        let source = self.layer_scene.datasets.get(&layer_id).ok_or_else(|| {
            SessionError::LayerSource(format!("scene has no image layer {}", layer_id.0))
        })?;
        Ok(newvolim_protocol::SourceIdentity {
            dataset_id: newvolim_protocol::CanonicalDatasetId::new(source.dataset_id.clone())
                .map_err(|message| SessionError::LayerSource(message.to_owned()))?,
            publication: source.publication,
            source_revision: source.source_revision.clone(),
            layer_instance: source.instance_id.clone(),
            timepoint,
        })
    }

    /// One WGPU device shared by every portable route of this server context.
    ///
    /// Acquisition is expensive, and the demand loop re-renders until it converges, so acquiring
    /// per call multiplied that cost by the number of passes — and an annotated frame paid it
    /// again for the composite.
    ///
    /// The device is deliberately owned by a dropped application context, not by a process-wide
    /// static. A static is never dropped, which leaves the graphics driver's background threads alive at
    /// `exit()`; on this host that faults in the driver's `[vkps] Update` thread on roughly a
    /// third of runs. A twenty-line probe confirmed the cause directly: dropping a device before
    /// exit crashed 0/20 times, leaking one crashed 8/20. Application-context ownership shares
    /// the device across tabs and datasets while guaranteeing it is destroyed before the process
    /// tears down.
    ///
    /// A failed acquisition is cached as a failure rather than retried. An eligible adapter does
    /// not normally appear part-way through a session, and retrying per frame would pay the full
    /// acquisition cost on every frame of exactly the host that most needs its CPU fallback to be
    /// cheap.
    #[cfg(feature = "gpu-runtime")]
    pub fn portable_device(&self) -> Option<&(wgpu::Device, wgpu::Queue)> {
        self.chunk_runtime.renderer().device()
    }

    #[cfg(feature = "gpu-runtime")]
    pub fn portable_recorder(&self) -> Option<&palace_wgpu::WgpuRuntimeRecorder> {
        self.chunk_runtime.renderer().recorder()
    }

    #[cfg(feature = "gpu-runtime")]
    pub fn portable_gpu_total_ms(&self) -> f64 {
        self.portable_recorder()
            .map_or(0.0, palace_wgpu::WgpuRuntimeRecorder::scene_gpu_total_ms)
    }

    #[cfg(feature = "gpu-runtime")]
    pub fn portable_host_phase_totals(&self) -> palace_wgpu::SceneHostPhaseSnapshot {
        self.portable_recorder().map_or_else(
            palace_wgpu::SceneHostPhaseSnapshot::default,
            palace_wgpu::WgpuRuntimeRecorder::scene_host_phase_totals,
        )
    }
}
