#[derive(Clone, Debug)]
pub(crate) struct PalaceNativeConfig {
    pub(crate) cpu_cache_bytes: usize,
    pub(crate) gpu_cache_bytes: u64,
    /// Ceiling for the GPU cache when a scene with many sources needs more than
    /// `gpu_cache_bytes` (the worker grows the cache with the scene's source count); equal to
    /// `gpu_cache_bytes` disables growth.
    pub(crate) gpu_cache_max_bytes: u64,
    pub(crate) cached_datasets: usize,
    pub(crate) devices: Vec<usize>,
}

impl Default for PalaceNativeConfig {
    fn default() -> Self {
        Self {
            cpu_cache_bytes: 512 * 1024 * 1024,
            gpu_cache_bytes: 512 * 1024 * 1024,
            gpu_cache_max_bytes: 512 * 1024 * 1024,
            cached_datasets: 32,
            devices: vec![0],
        }
    }
}

/// GPU cache for a scene with `sources` sources: ~160 MiB per source (measured: 1 GiB did not fit
/// nine displaced pieces, 4 GiB fitted 32), never below the configured base, capped by the
/// configured ceiling.
pub(crate) fn gpu_cache_for_sources(sources: usize, base: u64, ceiling: u64) -> u64 {
    const PER_SOURCE: u64 = 160 * 1024 * 1024;
    (sources as u64).saturating_mul(PER_SOURCE).max(base).min(ceiling.max(base))
}

/// Drop a renderer that failed or panicked. Its runtime may still hold in-flight tasks with
/// write handles that will never be completed; tolerate those, and contain any panic.
#[cfg(feature = "renderer-native")]
fn discard_renderer(renderer: &mut Result<PersistentFrameRenderer, String>) {
    let old = std::mem::replace(renderer, Err("Palace renderer is being rebuilt".into()));
    let dropped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        palace_core::storage::abandoning(move || drop(old));
    }));
    if dropped.is_err() {
        eprintln!("Palace renderer teardown panicked; its resources were abandoned");
    }
}

#[cfg(feature = "renderer-native")]
use palace_frame::{
    CameraControls, FrameSize, NativeMaskVolume, NativeProjectedMarker, PersistentFrameRenderer,
    PersistentRefineResult, PersistentRenderResult, ProgressiveFramePolicy, ScalarTransfer,
    ScalarVolumeSource,
};
#[cfg(feature = "renderer-native")]
use std::{collections::HashMap, path::PathBuf, sync::Arc, time::Duration};

#[cfg(feature = "renderer-native")]
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct NativeContentRevision {
    sources: Vec<ScalarVolumeSource>,
    label_revisions: Vec<u64>,
    world_revision: Option<u64>,
}

#[cfg(feature = "renderer-native")]
impl NativeContentRevision {
    fn new(
        transfers: &[(ScalarVolumeSource, ScalarTransfer)],
        masks: &[NativeMaskVolume],
        world: Option<&palace_frame::NativeWorldAnnotationPacket>,
    ) -> Self {
        Self {
            sources: transfers.iter().map(|(source, _)| source.clone()).collect(),
            label_revisions: masks.iter().map(|mask| mask.cache_id).collect(),
            world_revision: world.map(|packet| packet.cache_id),
        }
    }
}

/// Authoritative Palace work attributed to one immutable volume/label/world revision tuple.
/// Uploads count actual runtime copy commands, rather than inferred cache misses.
#[cfg(feature = "renderer-native")]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct NativeRevisionCounters {
    pub(crate) renders: u64,
    pub(crate) metadata_reads: u64,
    pub(crate) content_uploads: u64,
    pub(crate) content_upload_bytes: u64,
}

#[cfg(feature = "renderer-native")]
enum PalaceNativeRequest {
    Render {
        root: Arc<PathBuf>,
        size: FrameSize,
        controls: CameraControls,
        transfers: Arc<[(ScalarVolumeSource, ScalarTransfer)]>,
        annotations: Vec<palace_frame::ProjectedAnnotationPrimitive>,
        world_annotations: Option<palace_frame::NativeWorldAnnotationPacket>,
        masks: Vec<NativeMaskVolume>,
        markers: Vec<NativeProjectedMarker>,
        mask_camera: Option<palace_frame::CameraRayBasis>,
        policy: ProgressiveFramePolicy,
        response: std::sync::mpsc::SyncSender<(
            Result<PersistentRenderResult, String>,
            Vec<palace_frame::ProjectedAnnotationPrimitive>,
        )>,
    },
    Refine {
        size: FrameSize,
        controls: CameraControls,
        transfers: Arc<[(ScalarVolumeSource, ScalarTransfer)]>,
        frame_duration: Duration,
        response: std::sync::mpsc::SyncSender<Result<PersistentRefineResult, String>>,
    },
    Shutdown,
}

#[cfg(feature = "renderer-native")]
struct PalaceNativeWorker {
    requests: std::sync::mpsc::Sender<PalaceNativeRequest>,
    thread: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
    annotation_projection:
        std::sync::Mutex<newvolim_portable::render::overlays::AnnotationProjectionScratch>,
    annotation_packets: std::sync::Mutex<Vec<palace_frame::ProjectedAnnotationPrimitive>>,
    revision_counters:
        Arc<std::sync::Mutex<HashMap<NativeContentRevision, NativeRevisionCounters>>>,
}

#[cfg(feature = "renderer-native")]
impl Drop for PalaceNativeWorker {
    fn drop(&mut self) {
        let _ = self.requests.send(PalaceNativeRequest::Shutdown);
        if let Ok(thread) = self.thread.get_mut() {
            if let Some(thread) = thread.take() {
                let _ = thread.join();
            }
        }
    }
}

#[cfg(not(feature = "renderer-native"))]
#[derive(Clone)]
pub(crate) struct PalaceNativeService;

/// Sendable handle for a Palace renderer which remains on one dedicated OS thread.
///
/// `palace_core::RunTime` and its operator graphs deliberately contain thread-affine state and
/// are not `Send`. Creating them inside this worker, rather than moving them into a Tokio blocking
/// task, lets Palace retain Vulkan pipelines, feedback state, and CPU/GPU allocations across all
/// server frames.
#[derive(Clone)]
#[cfg(feature = "renderer-native")]
pub(crate) struct PalaceNativeService {
    worker: Arc<PalaceNativeWorker>,
}

#[cfg(feature = "renderer-native")]
impl PalaceNativeService {
    pub(crate) fn start(config: PalaceNativeConfig) -> Result<Self, String> {
        let (requests, receiver) = std::sync::mpsc::channel::<PalaceNativeRequest>();
        let revision_counters: Arc<
            std::sync::Mutex<HashMap<NativeContentRevision, NativeRevisionCounters>>,
        > = Arc::new(std::sync::Mutex::new(HashMap::new()));
        let worker_revision_counters = Arc::clone(&revision_counters);
        let thread = std::thread::Builder::new()
            .name("rozt-palace-vulkan".into())
            .spawn(move || {
                let mut gpu_cache_bytes = config.gpu_cache_bytes;
                let make_renderer = |gpu_cache_bytes: u64| -> Result<PersistentFrameRenderer, String> {
                    let mut renderer = PersistentFrameRenderer::with_runtime_config(
                        config.cpu_cache_bytes,
                        gpu_cache_bytes,
                        config.cached_datasets,
                        config.devices.clone(),
                    )
                    .map_err(|error| error.to_string())?;
                    renderer
                        .prewarm_native_scalar_pipelines()
                        .map_err(|error| format!("Palace native pipeline prewarm failed: {error}"))?;
                    Ok(renderer)
                };
                let mut renderer = make_renderer(gpu_cache_bytes);
                while let Ok(request) = receiver.recv() {
                    // Grow the GPU cache with the scene's source count (a live set that does not
                    // fit makes Palace give up on the frame), up to the configured ceiling.
                    if let PalaceNativeRequest::Render { transfers, .. } = &request {
                        let wanted = gpu_cache_for_sources(
                            transfers.len(),
                            config.gpu_cache_bytes,
                            config.gpu_cache_max_bytes,
                        );
                        if wanted > gpu_cache_bytes {
                            eprintln!(
                                "Palace GPU cache grows from {} to {} MiB for a scene with {} sources",
                                gpu_cache_bytes >> 20,
                                wanted >> 20,
                                transfers.len()
                            );
                            gpu_cache_bytes = wanted;
                            discard_renderer(&mut renderer);
                            renderer = make_renderer(gpu_cache_bytes);
                        }
                    }
                    // A panic inside Palace must not end this worker: every later frame would
                    // fail until the server restarts. Rebuild the renderer instead.
                    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> bool {
                    match request {
                        PalaceNativeRequest::Render {
                            root,
                            size,
                            controls,
                            transfers,
                            annotations,
                            world_annotations,
                            masks,
                            markers,
                            mask_camera,
                            policy,
                            response,
                        } => {
                            let revision = NativeContentRevision::new(
                                transfers.as_ref(),
                                &masks,
                                world_annotations.as_ref(),
                            );
                            let result = match renderer.as_mut() {
                                Ok(renderer) => {
                                    let transfers_before = renderer.transfer_stats();
                                    let result = match transfers.as_ref() {
                                    [(source, transfer)] if !annotations.is_empty() || world_annotations.is_some() || !masks.is_empty() || !markers.is_empty() => renderer
                                        .render_local_zarr_scalar_selection_with_annotations_versioned_using(
                                            &source.root, source.selection.clone(), size, controls, *transfer, &annotations,
                                            world_annotations.as_ref(), &masks, &markers, mask_camera, policy,
                                        ),
                                    [(source, transfer)] if transfer.displacement.is_none() => renderer
                                        .render_local_zarr_scalar_selection_versioned_using(
                                            &source.root, source.selection.clone(), size, controls, *transfer, policy,
                                        ),
                                    // Displaced sources (even a single one) use the placed
                                    // multi-source raycaster, which evaluates the B-spline.
                                    channels @ [_, ..] if channels.len() <= newvolim_protocol::MAX_ENABLED_IMAGE_CHANNELS => renderer
                                        .render_local_zarr_multi_scalar_selections_versioned_using(
                                            channels.iter().map(|(source, _)| source.clone()).collect(),
                                            size,
                                            controls,
                                            channels.iter().map(|(_, transfer)| *transfer).collect(),
                                            &annotations,
                                            world_annotations.as_ref(),
                                            &masks,
                                            &markers,
                                            mask_camera,
                                            policy,
                                        ),
                                    [] => renderer
                                        .render_local_zarr_with_camera_attachments_using_versioned(
                                            root.as_path(),
                                            size,
                                            controls,
                                            palace_frame::CameraRenderOptions::default(),
                                        ),
                                        _ => Err(palace_frame::FrameError::InvalidTransfer),
                                    }
                                    .map_err(|error| error.to_string());
                                    let transfers_after = renderer.transfer_stats();
                                    if let Ok(rendered) = &result {
                                        if let Ok(mut counters) = worker_revision_counters.lock() {
                                            let counters = counters.entry(revision).or_default();
                                            counters.renders = counters.renders.saturating_add(1);
                                            counters.metadata_reads = counters.metadata_reads.saturating_add(
                                                u64::from(!rendered.timings.source_cache_hit),
                                            );
                                            counters.content_uploads = counters.content_uploads.saturating_add(
                                                transfers_after.cpu_to_gpu_copies.saturating_sub(
                                                    transfers_before.cpu_to_gpu_copies,
                                                ),
                                            );
                                            counters.content_upload_bytes = counters.content_upload_bytes.saturating_add(
                                                transfers_after.cpu_to_gpu_bytes.saturating_sub(
                                                    transfers_before.cpu_to_gpu_bytes,
                                                ),
                                            );
                                        }
                                    }
                                    result
                                }
                                Err(error) => Err(error.clone()),
                            };
                            if result.is_err() {
                                discard_renderer(&mut renderer);
                                renderer = make_renderer(gpu_cache_bytes);
                            }
                            let _ = response.send((result, annotations));
                        }
                        PalaceNativeRequest::Refine {
                            size,
                            controls,
                            transfers,
                            frame_duration,
                            response,
                        } => {
                            let result = match renderer.as_mut() {
                                Ok(renderer) => match transfers.as_ref() {
                                    [(source, transfer)] if transfer.displacement.is_none() => renderer
                                        .refine_local_zarr_scalar_selection_versioned(
                                            &source.root, source.selection.clone(), size, controls, *transfer,
                                            frame_duration,
                                        ),
                                    channels @ [_, ..] if channels.len() <= newvolim_protocol::MAX_ENABLED_IMAGE_CHANNELS => renderer
                                        .refine_local_zarr_multi_scalar_selections_versioned(
                                            channels.iter().map(|(source, _)| source.clone()).collect(),
                                            size,
                                            controls,
                                            channels.iter().map(|(_, transfer)| *transfer).collect(),
                                            frame_duration,
                                        ),
                                    _ => Err(palace_frame::FrameError::InvalidTransfer),
                                }
                                .map_err(|error| error.to_string()),
                                Err(error) => Err(error.clone()),
                            };
                            if result.is_err() {
                                discard_renderer(&mut renderer);
                                renderer = make_renderer(gpu_cache_bytes);
                            }
                            let _ = response.send(result);
                        }
                        PalaceNativeRequest::Shutdown => return true,
                    }
                    false
                    }));
                    match outcome {
                        Ok(true) => break,
                        Ok(false) => {}
                        Err(_) => {
                            eprintln!("Palace native worker recovered from a panic; rebuilding the renderer");
                            discard_renderer(&mut renderer);
                            renderer = make_renderer(gpu_cache_bytes);
                        }
                    }
                }
            })
            .map_err(|error| format!("could not start Palace Vulkan worker: {error}"))?;
        Ok(Self {
            worker: Arc::new(PalaceNativeWorker {
                requests,
                thread: std::sync::Mutex::new(Some(thread)),
                annotation_projection: std::sync::Mutex::new(Default::default()),
                annotation_packets: std::sync::Mutex::new(Vec::new()),
                revision_counters,
            }),
        })
    }

    #[cfg(test)]
    pub(crate) fn revision_counters(
        &self,
        transfers: &[(ScalarVolumeSource, ScalarTransfer)],
        masks: &[NativeMaskVolume],
        world: Option<&palace_frame::NativeWorldAnnotationPacket>,
    ) -> NativeRevisionCounters {
        let revision = NativeContentRevision::new(transfers, masks, world);
        self.worker
            .revision_counters
            .lock()
            .ok()
            .and_then(|counters| counters.get(&revision).copied())
            .unwrap_or_default()
    }

    /// Reuse the camera-projection buffer across frames. The final Palace packet is moved to its
    /// dedicated worker, but the portable intermediate never needs a frame-sized allocation.
    pub(crate) fn with_annotation_projection_scratch<T>(
        &self,
        project: impl FnOnce(
            &mut newvolim_portable::render::overlays::AnnotationProjectionScratch,
        ) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut scratch = self
            .worker
            .annotation_projection
            .lock()
            .map_err(|_| "Palace annotation projection scratch lock poisoned".to_owned())?;
        project(&mut scratch)
    }

    pub(crate) fn take_annotation_packets(
        &self,
    ) -> Result<Vec<palace_frame::ProjectedAnnotationPrimitive>, String> {
        let mut packets = self
            .worker
            .annotation_packets
            .lock()
            .map_err(|_| "Palace annotation packet pool lock poisoned".to_owned())?;
        packets.clear();
        Ok(std::mem::take(&mut *packets))
    }

    pub(crate) fn render(
        &self,
        root: Arc<PathBuf>,
        size: FrameSize,
        controls: CameraControls,
        transfers: Arc<[(ScalarVolumeSource, ScalarTransfer)]>,
        annotations: Vec<palace_frame::ProjectedAnnotationPrimitive>,
        world_annotations: Option<palace_frame::NativeWorldAnnotationPacket>,
        masks: Vec<NativeMaskVolume>,
        markers: Vec<NativeProjectedMarker>,
        mask_camera: Option<palace_frame::CameraRayBasis>,
        policy: ProgressiveFramePolicy,
    ) -> Result<PersistentRenderResult, String> {
        let (response, receive) = std::sync::mpsc::sync_channel(1);
        self.worker
            .requests
            .send(PalaceNativeRequest::Render {
                root,
                size,
                controls,
                transfers,
                annotations,
                world_annotations,
                masks,
                markers,
                mask_camera,
                policy,
                response,
            })
            .map_err(|_| "Palace Vulkan worker stopped".to_owned())?;
        let (result, mut annotations) = receive
            .recv()
            .map_err(|_| "Palace Vulkan worker dropped a frame".to_owned())?;
        annotations.clear();
        if let Ok(mut pool) = self.worker.annotation_packets.lock() {
            if annotations.capacity() > pool.capacity() {
                *pool = annotations;
            }
        }
        result
    }

    pub(crate) fn refine(
        &self,
        size: FrameSize,
        controls: CameraControls,
        transfers: Arc<[(ScalarVolumeSource, ScalarTransfer)]>,
        frame_duration: Duration,
    ) -> Result<PersistentRefineResult, String> {
        let (response, receive) = std::sync::mpsc::sync_channel(1);
        self.worker
            .requests
            .send(PalaceNativeRequest::Refine {
                size,
                controls,
                transfers,
                frame_duration,
                response,
            })
            .map_err(|_| "Palace Vulkan worker stopped".to_owned())?;
        receive
            .recv()
            .map_err(|_| "Palace Vulkan worker dropped a refinement".to_owned())?
    }
}

#[cfg(test)]
mod cache_sizing_tests {
    use super::gpu_cache_for_sources;

    #[test]
    fn gpu_cache_grows_with_sources_between_base_and_ceiling() {
        const MIB: u64 = 1024 * 1024;
        // Few sources keep the configured base.
        assert_eq!(gpu_cache_for_sources(1, 1024 * MIB, 6144 * MIB), 1024 * MIB);
        // Nine sources need more than the 1 GiB that failed in practice.
        assert_eq!(gpu_cache_for_sources(9, 1024 * MIB, 6144 * MIB), 1440 * MIB);
        // The ceiling bounds growth; a ceiling below the base means no growth.
        assert_eq!(gpu_cache_for_sources(64, 1024 * MIB, 6144 * MIB), 6144 * MIB);
        assert_eq!(gpu_cache_for_sources(64, 4096 * MIB, 0), 4096 * MIB);
    }
}
