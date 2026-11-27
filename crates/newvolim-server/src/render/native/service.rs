#[derive(Clone, Debug)]
pub(crate) struct PalaceNativeConfig {
    pub(crate) cpu_cache_bytes: usize,
    pub(crate) gpu_cache_bytes: u64,
    /// Ceiling for the GPU cache when a scene needs more than `gpu_cache_bytes` (the worker grows
    /// the cache with the scene's source count, and again when a frame exhausts it). Growth is
    /// always bounded by the device's free memory less a reserve for other processes. 0 = no
    /// fixed ceiling; a value at or below `gpu_cache_bytes` disables growth.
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

const MIB: u64 = 1024 * 1024;
/// Measured: 1 GiB did not fit nine displaced pieces, 4 GiB fitted 32.
const GPU_CACHE_PER_SOURCE: u64 = 160 * MIB;
/// Never size a cache below this, however little the device reports free.
const MIN_GPU_CACHE: u64 = 256 * MIB;
/// A retry after an exhausted cache must grow it at least this much to be worth a rebuild.
const MIN_USEFUL_GROWTH: u64 = 256 * MIB;

/// The fixed ceiling a configuration allows (`u64::MAX` = only the device bounds growth).
pub(crate) fn gpu_cache_ceiling(base: u64, configured_max: u64) -> u64 {
    if configured_max == 0 {
        u64::MAX
    } else {
        configured_max.max(base)
    }
}

/// Device memory left alone: other processes on the GPU and this renderer's allocations outside
/// its cache (frame targets, pipelines, staging buffers).
pub(crate) fn device_reserve(heap_bytes: u64) -> u64 {
    (heap_bytes / 10).max(1024 * MIB)
}

/// The largest cache a rebuilt renderer can take: what the device has available now plus what
/// the current cache holds (released by the rebuild), less the reserve.
#[cfg(feature = "renderer-native")]
pub(crate) fn affordable_gpu_cache(state: &palace_frame::GpuMemoryState) -> u64 {
    affordable_gpu_cache_bytes(
        state.device.available_bytes(),
        state.cache_allocated_bytes,
        state.device.heap_bytes,
    )
}

pub(crate) fn affordable_gpu_cache_bytes(available: u64, cache_allocated: u64, heap: u64) -> u64 {
    available
        .saturating_add(cache_allocated)
        .saturating_sub(device_reserve(heap))
        .max(MIN_GPU_CACHE)
}

/// GPU cache for a scene with `sources` sources: ~160 MiB per source, never below the configured
/// base, capped by the ceiling and by what the device can afford (when known).
pub(crate) fn gpu_cache_for_sources(
    sources: usize,
    base: u64,
    ceiling: u64,
    affordable: Option<u64>,
) -> u64 {
    let wanted = (sources as u64)
        .saturating_mul(GPU_CACHE_PER_SOURCE)
        .max(base)
        .min(ceiling.max(base));
    affordable.map_or(wanted, |affordable| wanted.min(affordable))
}

/// The cache to retry with after `current` was exhausted: half again as large (at least
/// 512 MiB more), within the ceiling and the device. `None` when that is not a useful growth.
pub(crate) fn grown_gpu_cache(current: u64, ceiling: u64, affordable: Option<u64>) -> Option<u64> {
    let target = current
        .saturating_add(current / 2)
        .max(current.saturating_add(512 * MIB))
        .min(ceiling);
    let target = affordable.map_or(target, |affordable| target.min(affordable));
    (target >= current.saturating_add(MIN_USEFUL_GROWTH)).then_some(target)
}

/// Why a Palace frame failed, as far as the worker's recovery is concerned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum NativeFailure {
    /// The executor made no progress: the frame's live set did not fit the cache budget.
    Exhausted(String),
    /// The Vulkan device was lost (on NVIDIA an MMU fault, seen under cache pressure).
    DeviceLost(String),
    /// Any other panic inside Palace.
    Panic(String),
    /// Any other error.
    Other(String),
}

impl NativeFailure {
    pub(crate) fn from_error(message: String) -> Self {
        if message.contains(STALL_ERROR_PREFIX) {
            Self::Exhausted(message)
        } else if is_device_lost(&message) {
            Self::DeviceLost(message)
        } else {
            Self::Other(message)
        }
    }

    pub(crate) fn from_panic(message: String) -> Self {
        if is_device_lost(&message) {
            Self::DeviceLost(message)
        } else {
            Self::Panic(message)
        }
    }

    /// Failures a larger cache or a coarser frame can avoid.
    fn is_budget(&self) -> bool {
        matches!(self, Self::Exhausted(_) | Self::DeviceLost(_))
    }

    fn summary(&self) -> &'static str {
        match self {
            Self::Exhausted(_) => "GPU cache budget exhausted (no progress)",
            Self::DeviceLost(_) => "GPU device lost under cache pressure",
            Self::Panic(_) => "renderer panicked",
            Self::Other(_) => "render failed",
        }
    }

    fn message(&self) -> &str {
        match self {
            Self::Exhausted(m) | Self::DeviceLost(m) | Self::Panic(m) | Self::Other(m) => m,
        }
    }
}

use palace_core::runtime::STALL_ERROR_PREFIX;

fn is_device_lost(message: &str) -> bool {
    message.contains("DEVICE_LOST") || message.contains("device has been lost")
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_owned()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "non-string panic payload".to_owned()
    }
}

/// First line of a (possibly multi-line) message, for one-line logs.
fn first_line(message: &str) -> &str {
    message.lines().next().unwrap_or(message)
}

/// Drop a renderer that failed or panicked. Its runtime may still hold in-flight tasks with
/// write handles that will never be completed; tolerate those, and contain any panic.
#[cfg(feature = "renderer-native")]
fn discard_renderer(renderer: &mut Result<PersistentFrameRenderer, String>) {
    let old = std::mem::replace(renderer, Err("Palace renderer is being rebuilt".into()));
    let dropped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        palace_core::storage::abandoning(move || drop(old));
    }));
    if let Err(payload) = dropped {
        eprintln!(
            "WARN palace: renderer teardown panicked ({}); its resources were abandoned",
            first_line(&panic_message(payload.as_ref()))
        );
    }
}

#[cfg(feature = "renderer-native")]
use palace_frame::{
    CameraControls, FrameSize, NativeMaskVolume, NativeProjectedMarker, PersistentFrameRenderer,
    PersistentRefineResult, PersistentRenderResult, ProgressiveFramePolicy, ScalarTransfer,
    ScalarVolumeSource,
};
#[cfg(feature = "renderer-native")]
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};

/// How long a caller waits for the worker's answer before failing the frame. Palace itself
/// gives up on a stalled frame after 5 s (120 s while the device is busy).
#[cfg(feature = "renderer-native")]
const WORKER_REPLY_TIMEOUT: Duration = Duration::from_secs(180);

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
type RevisionCounters = Arc<std::sync::Mutex<HashMap<NativeContentRevision, NativeRevisionCounters>>>;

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

/// Identity of a scene's sources, for remembering scenes that only fit as coarse previews.
#[cfg(feature = "renderer-native")]
fn scene_key(transfers: &[(ScalarVolumeSource, ScalarTransfer)]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for (source, _) in transfers {
        source.hash(&mut hasher);
    }
    hasher.finish()
}

#[cfg(feature = "renderer-native")]
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(1)
        .max(1)
}

/// What the worker does after a failed attempt.
#[cfg(feature = "renderer-native")]
enum Recovery {
    Retry,
    /// The scene is now rendered as coarse previews; a refinement reports itself complete.
    Degraded,
    GiveUp(String),
}

/// State owned by the dedicated Palace thread.
#[cfg(feature = "renderer-native")]
struct WorkerState {
    config: PalaceNativeConfig,
    ceiling: u64,
    gpu_cache_bytes: u64,
    renderer: Result<PersistentFrameRenderer, String>,
    /// Scenes whose full-resolution live set did not fit any affordable cache: they are rendered
    /// as coarse previews (reported final) until the cache grows.
    degraded: HashSet<u64>,
    revision_counters: RevisionCounters,
}

#[cfg(feature = "renderer-native")]
impl WorkerState {
    fn new(config: PalaceNativeConfig, revision_counters: RevisionCounters) -> Self {
        let gpu_cache_bytes = config.gpu_cache_bytes;
        let ceiling = gpu_cache_ceiling(config.gpu_cache_bytes, config.gpu_cache_max_bytes);
        let renderer = Self::make_renderer(&config, gpu_cache_bytes);
        if let Err(error) = &renderer {
            eprintln!("ERROR palace: could not create the renderer: {error}");
        }
        Self {
            config,
            ceiling,
            gpu_cache_bytes,
            renderer,
            degraded: HashSet::new(),
            revision_counters,
        }
    }

    fn make_renderer(
        config: &PalaceNativeConfig,
        gpu_cache_bytes: u64,
    ) -> Result<PersistentFrameRenderer, String> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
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
        }))
        .unwrap_or_else(|payload| {
            Err(format!(
                "Palace renderer construction panicked: {}",
                first_line(&panic_message(payload.as_ref()))
            ))
        })
    }

    /// Memory of the first admitted device, if the renderer is alive.
    fn memory(&self) -> Option<palace_frame::GpuMemoryState> {
        let renderer = self.renderer.as_ref().ok()?;
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| renderer.gpu_memory()))
            .ok()?
            .first()
            .copied()
    }

    fn rebuild(&mut self, gpu_cache_bytes: u64) {
        discard_renderer(&mut self.renderer);
        self.gpu_cache_bytes = gpu_cache_bytes;
        self.renderer = Self::make_renderer(&self.config, gpu_cache_bytes);
        if let Err(error) = &self.renderer {
            eprintln!(
                "ERROR palace: could not rebuild the renderer with a {} MiB GPU cache: {error}",
                gpu_cache_bytes >> 20
            );
        }
    }

    /// Grow the cache ahead of a scene with many sources (about 160 MiB each), within the
    /// ceiling and the device's free memory.
    fn prepare_for_sources(&mut self, sources: usize) {
        if self.ceiling <= self.gpu_cache_bytes {
            return;
        }
        let memory = self.memory();
        let affordable = memory.as_ref().map(affordable_gpu_cache);
        let wanted = gpu_cache_for_sources(
            sources,
            self.config.gpu_cache_bytes,
            self.ceiling,
            affordable,
        );
        if wanted >= self.gpu_cache_bytes.saturating_add(MIN_USEFUL_GROWTH) {
            eprintln!(
                "palace: GPU cache grows from {} to {} MiB for a scene with {sources} sources \
                 (device: {} MiB available)",
                self.gpu_cache_bytes >> 20,
                wanted >> 20,
                memory.map_or("unknown".to_owned(), |m| (m.device.available_bytes() >> 20).to_string()),
            );
            self.rebuild(wanted);
            self.degraded.clear();
        }
    }

    /// Decide and prepare the next attempt after `failure`; logs one line.
    fn recover(
        &mut self,
        failure: &NativeFailure,
        sources: usize,
        grown: &mut bool,
        preview_only: bool,
        scene: u64,
    ) -> Recovery {
        let memory = self.memory();
        let current = self.gpu_cache_bytes;
        if !failure.is_budget() {
            let action = "rebuild the renderer; frame failed";
            eprintln!(
                "{} palace: {} for a scene with {sources} sources: {}; action: {action}",
                if matches!(failure, NativeFailure::Panic(_)) { "ERROR" } else { "WARN" },
                failure.summary(),
                first_line(failure.message()),
            );
            self.rebuild(current);
            return Recovery::GiveUp(format!("Palace {}: {}", failure.summary(), first_line(failure.message())));
        }
        let affordable = memory.as_ref().map(affordable_gpu_cache);
        let context = format!(
            "{} for a scene with {sources} sources (estimated need {} MiB; cache {} MiB, {} MiB \
             allocated; device {} MiB available of {} MiB)",
            failure.summary(),
            (sources as u64 * GPU_CACHE_PER_SOURCE) >> 20,
            current >> 20,
            memory.map_or("?".to_owned(), |m| (m.cache_allocated_bytes >> 20).to_string()),
            memory.map_or("?".to_owned(), |m| (m.device.available_bytes() >> 20).to_string()),
            memory.map_or("?".to_owned(), |m| (m.device.heap_bytes >> 20).to_string()),
        );
        if !*grown {
            if let Some(target) = grown_gpu_cache(current, self.ceiling, affordable) {
                eprintln!(
                    "WARN palace: {context}; action: grow the cache to {} MiB and retry",
                    target >> 20
                );
                *grown = true;
                self.rebuild(target);
                self.degraded.clear();
                return Recovery::Retry;
            }
        }
        let limit = if self.ceiling == u64::MAX {
            "the device's free memory".to_owned()
        } else {
            format!("min({} MiB ceiling, device)", self.ceiling >> 20)
        };
        if !preview_only {
            eprintln!(
                "WARN palace: {context}; action: degrade this scene to coarse previews (cache \
                 limited by {limit})"
            );
            self.rebuild(current);
            if self.degraded.len() >= 256 {
                self.degraded.clear();
            }
            self.degraded.insert(scene);
            return Recovery::Degraded;
        }
        eprintln!("WARN palace: {context}; action: frame dropped (already a coarse preview; cache limited by {limit})");
        self.rebuild(current);
        Recovery::GiveUp(format!(
            "Palace could not render this {sources}-source scene within a {} MiB GPU cache: {}",
            current >> 20,
            failure.summary()
        ))
    }

    fn render(
        &mut self,
        root: &PathBuf,
        size: FrameSize,
        controls: CameraControls,
        transfers: &Arc<[(ScalarVolumeSource, ScalarTransfer)]>,
        annotations: &[palace_frame::ProjectedAnnotationPrimitive],
        world_annotations: Option<&palace_frame::NativeWorldAnnotationPacket>,
        masks: &[NativeMaskVolume],
        markers: &[NativeProjectedMarker],
        mask_camera: Option<palace_frame::CameraRayBasis>,
        mut policy: ProgressiveFramePolicy,
    ) -> Result<PersistentRenderResult, String> {
        let sources = transfers.len();
        let scene = scene_key(transfers);
        let mut forced_preview = false;
        if !policy.preview_only && self.degraded.contains(&scene) {
            policy.preview_only = true;
            forced_preview = true;
        }
        let mut grown = false;
        loop {
            let attempt = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.render_once(
                    root, size, controls, transfers, annotations, world_annotations, masks,
                    markers, mask_camera, policy,
                )
            }));
            let failure = match attempt {
                Ok(Ok(mut rendered)) => {
                    if forced_preview {
                        // The coarse preview is the best this scene gets on this device; report
                        // it complete so the client does not request refinements that would
                        // stall again.
                        rendered.version = palace_core::storage::DataVersionType::Final;
                    }
                    return Ok(rendered);
                }
                Ok(Err(error)) => NativeFailure::from_error(error),
                Err(payload) => NativeFailure::from_panic(panic_message(payload.as_ref())),
            };
            match self.recover(&failure, sources, &mut grown, policy.preview_only, scene) {
                Recovery::Retry => {}
                Recovery::Degraded => {
                    policy.preview_only = true;
                    forced_preview = true;
                }
                Recovery::GiveUp(message) => return Err(message),
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_once(
        &mut self,
        root: &PathBuf,
        size: FrameSize,
        controls: CameraControls,
        transfers: &Arc<[(ScalarVolumeSource, ScalarTransfer)]>,
        annotations: &[palace_frame::ProjectedAnnotationPrimitive],
        world_annotations: Option<&palace_frame::NativeWorldAnnotationPacket>,
        masks: &[NativeMaskVolume],
        markers: &[NativeProjectedMarker],
        mask_camera: Option<palace_frame::CameraRayBasis>,
        policy: ProgressiveFramePolicy,
    ) -> Result<PersistentRenderResult, String> {
        let revision = NativeContentRevision::new(transfers.as_ref(), masks, world_annotations);
        let renderer = self.renderer.as_mut().map_err(|error| error.clone())?;
        let transfers_before = renderer.transfer_stats();
        let result = match transfers.as_ref() {
            [(source, transfer)] if !annotations.is_empty() || world_annotations.is_some() || !masks.is_empty() || !markers.is_empty() => renderer
                .render_local_zarr_scalar_selection_with_annotations_versioned_using(
                    &source.root, source.selection.clone(), size, controls, *transfer, annotations,
                    world_annotations, masks, markers, mask_camera, policy,
                ),
            [(source, transfer)] if transfer.displacement.is_none() => renderer
                .render_local_zarr_scalar_selection_versioned_using(
                    &source.root, source.selection.clone(), size, controls, *transfer, policy,
                ),
            // Displaced sources (even a single one) use the placed multi-source raycaster, which
            // evaluates the B-spline.
            channels @ [_, ..] if channels.len() <= newvolim_protocol::MAX_ENABLED_IMAGE_CHANNELS => renderer
                .render_local_zarr_multi_scalar_selections_versioned_using(
                    channels.iter().map(|(source, _)| source.clone()).collect(),
                    size,
                    controls,
                    channels.iter().map(|(_, transfer)| *transfer).collect(),
                    annotations,
                    world_annotations,
                    masks,
                    markers,
                    mask_camera,
                    policy,
                ),
            [] => renderer.render_local_zarr_with_camera_attachments_using_versioned(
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
            if let Ok(mut counters) = self.revision_counters.lock() {
                let counters = counters.entry(revision).or_default();
                counters.renders = counters.renders.saturating_add(1);
                counters.metadata_reads = counters
                    .metadata_reads
                    .saturating_add(u64::from(!rendered.timings.source_cache_hit));
                counters.content_uploads = counters.content_uploads.saturating_add(
                    transfers_after
                        .cpu_to_gpu_copies
                        .saturating_sub(transfers_before.cpu_to_gpu_copies),
                );
                counters.content_upload_bytes = counters.content_upload_bytes.saturating_add(
                    transfers_after
                        .cpu_to_gpu_bytes
                        .saturating_sub(transfers_before.cpu_to_gpu_bytes),
                );
            }
        }
        result
    }

    fn refine(
        &mut self,
        size: FrameSize,
        controls: CameraControls,
        transfers: &Arc<[(ScalarVolumeSource, ScalarTransfer)]>,
        frame_duration: Duration,
    ) -> Result<PersistentRefineResult, String> {
        let sources = transfers.len();
        let scene = scene_key(transfers);
        let complete = || PersistentRefineResult {
            version: palace_core::storage::DataVersionType::Final,
            timings: Default::default(),
        };
        if self.degraded.contains(&scene) {
            // Settled presentation renders this scene as a coarse preview; nothing to refine.
            return Ok(complete());
        }
        let mut grown = false;
        loop {
            let attempt = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let renderer = self.renderer.as_mut().map_err(|error| error.clone())?;
                match transfers.as_ref() {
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
                .map_err(|error| error.to_string())
            }));
            let failure = match attempt {
                Ok(Ok(refined)) => return Ok(refined),
                Ok(Err(error)) => NativeFailure::from_error(error),
                Err(payload) => NativeFailure::from_panic(panic_message(payload.as_ref())),
            };
            match self.recover(&failure, sources, &mut grown, false, scene) {
                Recovery::Retry => {}
                Recovery::Degraded => return Ok(complete()),
                Recovery::GiveUp(message) => return Err(message),
            }
        }
    }
}

#[cfg(feature = "renderer-native")]
struct PalaceNativeWorker {
    requests: std::sync::mpsc::Sender<PalaceNativeRequest>,
    thread: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
    /// Wall-clock milliseconds at which the worker took its current request; 0 when idle.
    busy_since_ms: Arc<AtomicU64>,
}

#[cfg(feature = "renderer-native")]
impl PalaceNativeWorker {
    fn spawn(config: PalaceNativeConfig, revision_counters: RevisionCounters) -> Result<Self, String> {
        let (requests, receiver) = std::sync::mpsc::channel::<PalaceNativeRequest>();
        let busy_since_ms = Arc::new(AtomicU64::new(0));
        let worker_busy = Arc::clone(&busy_since_ms);
        let thread = std::thread::Builder::new()
            .name("rozt-palace-vulkan".into())
            .spawn(move || {
                let mut state = WorkerState::new(config, revision_counters);
                while let Ok(request) = receiver.recv() {
                    worker_busy.store(now_ms(), Ordering::Relaxed);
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
                            state.prepare_for_sources(transfers.len());
                            let result = state.render(
                                &root,
                                size,
                                controls,
                                &transfers,
                                &annotations,
                                world_annotations.as_ref(),
                                &masks,
                                &markers,
                                mask_camera,
                                policy,
                            );
                            let _ = response.send((result, annotations));
                        }
                        PalaceNativeRequest::Refine {
                            size,
                            controls,
                            transfers,
                            frame_duration,
                            response,
                        } => {
                            let result = state.refine(size, controls, &transfers, frame_duration);
                            let _ = response.send(result);
                        }
                        PalaceNativeRequest::Shutdown => break,
                    }
                    worker_busy.store(0, Ordering::Relaxed);
                }
                discard_renderer(&mut state.renderer);
            })
            .map_err(|error| format!("could not start Palace Vulkan worker: {error}"))?;
        Ok(Self {
            requests,
            thread: std::sync::Mutex::new(Some(thread)),
            busy_since_ms,
        })
    }

    /// The worker thread has ended (it only does so on shutdown or an uncontained panic).
    fn exited(&self) -> bool {
        self.thread
            .lock()
            .map(|thread| thread.as_ref().is_none_or(|thread| thread.is_finished()))
            .unwrap_or(true)
    }

    /// Join an exited worker and describe how it ended.
    fn exit_reason(&self) -> String {
        let Some(thread) = self.thread.lock().ok().and_then(|mut thread| thread.take()) else {
            return "already joined".to_owned();
        };
        match thread.join() {
            Ok(()) => "returned".to_owned(),
            Err(payload) => format!("panicked: {}", first_line(&panic_message(payload.as_ref()))),
        }
    }

    fn busy_for(&self) -> Option<Duration> {
        match self.busy_since_ms.load(Ordering::Relaxed) {
            0 => None,
            since => Some(Duration::from_millis(now_ms().saturating_sub(since))),
        }
    }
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

#[cfg(feature = "renderer-native")]
struct PalaceNativeShared {
    config: PalaceNativeConfig,
    worker: std::sync::Mutex<Arc<PalaceNativeWorker>>,
    annotation_projection:
        std::sync::Mutex<newvolim_portable::render::overlays::AnnotationProjectionScratch>,
    annotation_packets: std::sync::Mutex<Vec<palace_frame::ProjectedAnnotationPrimitive>>,
    revision_counters: RevisionCounters,
}

/// Sendable handle for a Palace renderer which remains on one dedicated OS thread.
///
/// `palace_core::RunTime` and its operator graphs deliberately contain thread-affine state and
/// are not `Send`. Creating them inside this worker, rather than moving them into a Tokio blocking
/// task, lets Palace retain Vulkan pipelines, feedback state, and CPU/GPU allocations across all
/// server frames.
///
/// Failures degrade rather than end the service: a frame that exhausts the GPU cache grows the
/// cache (within the device's free memory) or is rendered as a coarse preview; a panic rebuilds
/// the renderer; a worker thread that exits anyway is respawned on the next frame; a caller
/// never waits longer than [`WORKER_REPLY_TIMEOUT`].
#[derive(Clone)]
#[cfg(feature = "renderer-native")]
pub(crate) struct PalaceNativeService {
    shared: Arc<PalaceNativeShared>,
}

#[cfg(feature = "renderer-native")]
impl PalaceNativeService {
    pub(crate) fn start(config: PalaceNativeConfig) -> Result<Self, String> {
        let revision_counters: RevisionCounters = Arc::new(std::sync::Mutex::new(HashMap::new()));
        let worker = PalaceNativeWorker::spawn(config.clone(), Arc::clone(&revision_counters))?;
        Ok(Self {
            shared: Arc::new(PalaceNativeShared {
                config,
                worker: std::sync::Mutex::new(Arc::new(worker)),
                annotation_projection: std::sync::Mutex::new(Default::default()),
                annotation_packets: std::sync::Mutex::new(Vec::new()),
                revision_counters,
            }),
        })
    }

    /// The live worker, respawning it first if its thread has exited.
    fn worker(&self) -> Result<Arc<PalaceNativeWorker>, String> {
        let mut worker = self
            .shared
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if worker.exited() {
            let reason = worker.exit_reason();
            eprintln!("ERROR palace: the render worker thread exited ({reason}); action: respawn");
            let fresh = PalaceNativeWorker::spawn(
                self.shared.config.clone(),
                Arc::clone(&self.shared.revision_counters),
            )
            .inspect_err(|error| eprintln!("ERROR palace: could not respawn the render worker: {error}"))?;
            *worker = Arc::new(fresh);
        }
        Ok(Arc::clone(&worker))
    }

    /// Send one request and wait (bounded) for its answer.
    fn call<T>(
        &self,
        what: &str,
        request: impl FnOnce(std::sync::mpsc::SyncSender<T>) -> PalaceNativeRequest,
    ) -> Result<T, String> {
        let worker = self.worker()?;
        if let Some(busy) = worker.busy_for().filter(|busy| *busy > WORKER_REPLY_TIMEOUT) {
            return Err(format!(
                "Palace Vulkan worker has been busy with one frame for {} s; {what} rejected",
                busy.as_secs()
            ));
        }
        let (response, receive) = std::sync::mpsc::sync_channel(1);
        worker
            .requests
            .send(request(response))
            .map_err(|_| format!("Palace Vulkan worker stopped; {what} failed (respawning)"))?;
        match receive.recv_timeout(WORKER_REPLY_TIMEOUT) {
            Ok(value) => Ok(value),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                eprintln!(
                    "ERROR palace: the render worker did not answer a {what} within {} s; \
                     action: fail the {what}",
                    WORKER_REPLY_TIMEOUT.as_secs()
                );
                Err(format!(
                    "Palace Vulkan worker did not answer within {} s",
                    WORKER_REPLY_TIMEOUT.as_secs()
                ))
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                eprintln!("ERROR palace: the render worker dropped a {what}; action: respawn on the next frame");
                Err(format!("Palace Vulkan worker dropped a {what}"))
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn revision_counters(
        &self,
        transfers: &[(ScalarVolumeSource, ScalarTransfer)],
        masks: &[NativeMaskVolume],
        world: Option<&palace_frame::NativeWorldAnnotationPacket>,
    ) -> NativeRevisionCounters {
        let revision = NativeContentRevision::new(transfers, masks, world);
        self.shared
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
            .shared
            .annotation_projection
            .lock()
            .map_err(|_| "Palace annotation projection scratch lock poisoned".to_owned())?;
        project(&mut scratch)
    }

    pub(crate) fn take_annotation_packets(
        &self,
    ) -> Result<Vec<palace_frame::ProjectedAnnotationPrimitive>, String> {
        let mut packets = self
            .shared
            .annotation_packets
            .lock()
            .map_err(|_| "Palace annotation packet pool lock poisoned".to_owned())?;
        packets.clear();
        Ok(std::mem::take(&mut *packets))
    }

    #[allow(clippy::too_many_arguments)]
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
        let (result, mut annotations) = self.call("frame", |response| PalaceNativeRequest::Render {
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
        })?;
        annotations.clear();
        if let Ok(mut pool) = self.shared.annotation_packets.lock() {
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
        self.call("refinement", |response| PalaceNativeRequest::Refine {
            size,
            controls,
            transfers,
            frame_duration,
            response,
        })?
    }
}

#[cfg(test)]
mod cache_sizing_tests {
    use super::*;

    #[test]
    fn gpu_cache_grows_with_sources_between_base_and_ceiling() {
        // Few sources keep the configured base.
        assert_eq!(gpu_cache_for_sources(1, 1024 * MIB, 6144 * MIB, None), 1024 * MIB);
        // Nine sources need more than the 1 GiB that failed in practice.
        assert_eq!(gpu_cache_for_sources(9, 1024 * MIB, 6144 * MIB, None), 1440 * MIB);
        // The ceiling bounds growth; a ceiling below the base means no growth.
        assert_eq!(gpu_cache_for_sources(64, 1024 * MIB, 6144 * MIB, None), 6144 * MIB);
        assert_eq!(gpu_cache_for_sources(64, 4096 * MIB, 0, None), 4096 * MIB);
    }

    #[test]
    fn gpu_cache_growth_is_bounded_by_the_device() {
        let unlimited = gpu_cache_ceiling(4096 * MIB, 0);
        assert_eq!(unlimited, u64::MAX);
        // 41 sources want 6560 MiB; a 16 GiB device with 9 GiB available (4 GiB of it held by
        // the current cache) affords 9 + 4 - 1.6 GiB.
        let heap = 16384 * MIB;
        let affordable = affordable_gpu_cache_bytes(9216 * MIB, 4096 * MIB, heap);
        assert_eq!(affordable, 9216 * MIB + 4096 * MIB - heap / 10);
        assert_eq!(gpu_cache_for_sources(41, 4096 * MIB, unlimited, Some(affordable)), 6560 * MIB);
        // With little free memory the cache shrinks to what the device affords, never below
        // the floor.
        let tight = affordable_gpu_cache_bytes(1024 * MIB, 0, heap);
        assert_eq!(tight, MIN_GPU_CACHE);
        assert_eq!(gpu_cache_for_sources(41, 4096 * MIB, unlimited, Some(tight)), MIN_GPU_CACHE);
    }

    #[test]
    fn exhausted_cache_grows_once_within_limits() {
        // Half again, at least 512 MiB more.
        assert_eq!(grown_gpu_cache(6144 * MIB, u64::MAX, None), Some(9216 * MIB));
        assert_eq!(grown_gpu_cache(512 * MIB, u64::MAX, None), Some(1024 * MIB));
        // At the ceiling (or with no room on the device) there is no useful growth.
        assert_eq!(grown_gpu_cache(8192 * MIB, 8192 * MIB, None), None);
        assert_eq!(grown_gpu_cache(6144 * MIB, u64::MAX, Some(6300 * MIB)), None);
        // Bounded by what the device affords.
        assert_eq!(grown_gpu_cache(6144 * MIB, u64::MAX, Some(8000 * MIB)), Some(8000 * MIB));
    }

    #[test]
    fn failures_are_classified_for_recovery() {
        let stall = format!("{STALL_ERROR_PREFIX} for 5 s; the live set may exceed its cache budget");
        assert!(matches!(NativeFailure::from_error(stall), NativeFailure::Exhausted(_)));
        assert!(matches!(
            NativeFailure::from_panic(
                "Wait for fences failed The logical device has been lost. See <...>".into()
            ),
            NativeFailure::DeviceLost(_)
        ));
        assert!(matches!(
            NativeFailure::from_panic("assertion failed: Err(ERROR_DEVICE_LOST)".into()),
            NativeFailure::DeviceLost(_)
        ));
        assert!(matches!(
            NativeFailure::from_panic("index out of bounds".into()),
            NativeFailure::Panic(_)
        ));
        assert!(matches!(
            NativeFailure::from_error("invalid transfer".into()),
            NativeFailure::Other(_)
        ));
    }
}
