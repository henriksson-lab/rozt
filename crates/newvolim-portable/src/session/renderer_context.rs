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
    pub(super) device: Arc<OnceLock<Option<(wgpu::Device, wgpu::Queue)>>>,
    pub(super) recorder: Arc<OnceLock<Option<palace_wgpu::WgpuRuntimeRecorder>>>,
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
                    required_limits: wgpu::Limits::default(),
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
