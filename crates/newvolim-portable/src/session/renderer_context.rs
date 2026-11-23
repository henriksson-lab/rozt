use std::sync::{atomic::Ordering, Arc, OnceLock};

use super::model::PORTABLE_DEVICE_ACQUISITIONS;

/// Process-owned portable GPU state shared by every dataset and tab session of one server.
///
/// This is an ordinary owned value, not a leaked static: application teardown drops WGPU before
/// the driver exits, while cloned contexts let adapter acquisition, compiled pipelines and GPU
/// page uploads survive dataset/session boundaries. A standalone `LocalSession::default()` keeps
/// an independent context so command-line tools and tests retain deterministic lifetime.
#[derive(Clone, Debug, Default)]
pub struct PortableRendererContext {
    pub(super) mesh_resources: Arc<std::sync::Mutex<super::mesh_resources::MeshResourceCache>>,
    pub(super) device: Arc<OnceLock<Option<(wgpu::Device, wgpu::Queue)>>>,
    pub(super) recorder: Arc<OnceLock<Option<palace_wgpu::WgpuRuntimeRecorder>>>,
}

// Native image-derived meshes can exceed WebGPU's minimum 128 MiB binding.
// Request only the two larger buffer limits this renderer uses, bounded to 1 GiB
// and to the actual adapter. Other portable limits/features remain unchanged.
fn mesh_buffer_limits(supported: &wgpu::Limits) -> wgpu::Limits {
    let mut limits = wgpu::Limits::default();
    let target = (1_u64 << 30)
        .min(u64::from(supported.max_storage_buffer_binding_size))
        .min(supported.max_buffer_size);
    limits.max_storage_buffer_binding_size = target;
    limits.max_buffer_size = limits
        .max_buffer_size
        .max(target)
        .min(supported.max_buffer_size);
    limits
}

impl PortableRendererContext {
    pub fn device(&self) -> Option<&(wgpu::Device, wgpu::Queue)> {
        self.device
            .get_or_init(|| {
                PORTABLE_DEVICE_ACQUISITIONS.fetch_add(1, Ordering::Relaxed);
                let instance =
                    wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
                let adapter = pollster::block_on(
                    instance.request_adapter(&wgpu::RequestAdapterOptions::default()),
                )
                .ok()?;
                let timestamp_features = wgpu::Features::TIMESTAMP_QUERY
                    | wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS;
                let required_features = if adapter.features().contains(timestamp_features) {
                    timestamp_features
                } else {
                    wgpu::Features::empty()
                };
                pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                    required_features,
                    required_limits: mesh_buffer_limits(&adapter.limits()),
                    ..Default::default()
                }))
                .ok()
            })
            .as_ref()
    }

    /// One portable Palace recorder shared by every route, dataset and tab in this context.
    ///
    /// The recorder owns cloned WGPU handles (the handles refer to the same underlying device)
    /// and retains compiled pipelines. A failed device acquisition is already cached by
    /// [`Self::device`], and the corresponding recorder failure is cached here too.
    pub fn recorder(&self) -> Option<&palace_wgpu::WgpuRuntimeRecorder> {
        self.recorder
            .get_or_init(|| {
                let (device, queue) = self.device()?;
                Some(palace_wgpu::WgpuRuntimeRecorder::new(
                    device.clone(),
                    queue.clone(),
                ))
            })
            .as_ref()
    }

    /// Acquire the optional adapter and compile fixed frame pipelines during server startup.
    /// Returns false on hosts where the portable CPU fallback must remain active.
    pub fn prewarm(&self) -> bool {
        let Some(recorder) = self.recorder() else {
            return false;
        };
        recorder.prepare_frame_pipelines();
        true
    }
}

#[cfg(test)]
mod mesh_limit_tests {
    use super::mesh_buffer_limits;
    #[test]
    fn mesh_buffers_remain_adapter_bounded_and_capped() {
        let baseline = wgpu::Limits::default();
        let small = mesh_buffer_limits(&baseline);
        assert_eq!(
            small.max_storage_buffer_binding_size,
            baseline.max_storage_buffer_binding_size
        );
        assert_eq!(small.max_buffer_size, baseline.max_buffer_size);
        let mut roomy = baseline.clone();
        roomy.max_storage_buffer_binding_size = 2_000_000_000;
        roomy.max_buffer_size = 2_000_000_000;
        let selected = mesh_buffer_limits(&roomy);
        assert_eq!(selected.max_storage_buffer_binding_size, 1 << 30);
        assert_eq!(selected.max_buffer_size, 1 << 30);
        assert_eq!(
            selected.max_compute_workgroups_per_dimension,
            baseline.max_compute_workgroups_per_dimension
        );
    }
}
