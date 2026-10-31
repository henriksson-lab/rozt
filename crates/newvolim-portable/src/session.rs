//! Desktop-owned local-data session boundary.
//!
//! The webview can ask the host to inspect a user-selected local OME-Zarr root, but it never
//! receives a filesystem handle or arbitrary server-side path access. Pixel transport is a later
//! concern; this module establishes the small, serializable state that transport will consume.

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

use blockflow::{
    budget::MemoryBudget,
    cache::{ArrayPolicy, ChunkCache, ChunkFetcher},
    region::Region,
    Dtype,
};

use crate::render_budget::{assess_storage, LevelGeometry, StorageBudget};
use newvolim_io::{
    level_transform, read_array_info, read_array_region, read_dataset_metadata,
    read_local_exact_timeline, select_timeline_index, CoordinateTransformation, DatasetMetadata,
    MetadataError, Multiscale, TimeSelectionPolicy,
};
use newvolim_protocol::{DatasetVersion, ImageInstanceDisplayState, PinnedDatasetVersion};
use newvolim_render::{
    annotation_overlay, native_layer_descriptors, AnnotationOverlay, ImageLayerRenderRequest,
    LayerRenderError, LayerRenderLimits, LayerRenderPlan, NativeLayerDescriptor,
    NativePortableFrameInput, NativePortableSceneInput, NativePortableVolumeInput,
    OverlayPrimitive, OverlayStyle, PickRay, PortableChannelTransfer, PortablePageSubmission,
    PortablePageUpload, PortableScalarType, PortableSceneLayerInput, PortableVolumeChannel,
    SelectedChannel,
};
use newvolim_scene::qupath::{Annotation as QuPathAnnotation, Geometry as QuPathGeometry};
use newvolim_scene::{
    Annotation, AnnotationGeometry, AnnotationId, ChannelState, ChannelWindow, Layer, LayerId,
    LayerTransform, Scene,
};
use serde::{Deserialize, Serialize};
use std::sync::{
    atomic::{AtomicU64, AtomicUsize, Ordering},
    Arc, Mutex, OnceLock,
};

#[derive(Clone, Debug, Default)]
pub struct LocalSession {
    dataset_root: Option<PathBuf>,
    metadata: Option<DatasetMetadata>,
    voxel_shape_xyz: Option<[u64; 3]>,
    scene: Scene,
    layer_sources: HashMap<LayerId, LocalOmeZarrSource>,
    /// The dataset each image layer reads. The first layer reads the opened dataset; layers
    /// added with [`LocalSession::add_portable_image_layer`] read their own. Every per-layer
    /// resolution — level sources, transforms, spacings, chunk reads — goes through this map,
    /// so a layer never silently reads the opened dataset's arrays.
    layer_datasets: HashMap<LayerId, LayerDataset>,
    /// Physical time in the primary image's declared unit. Every image layer
    /// maps this value through its own acquisition timeline.
    scene_time: f64,
    time_selection_policy: TimeSelectionPolicy,
    /// Monotonic within this scene. A removed image instance never donates its identity to a
    /// later instance, so delayed replies and saved state cannot target the wrong image.
    next_layer_id: u64,
    next_annotation_id: u64,
    /// Scene annotation IDs originating from typed landmarks. Their semantic survives the
    /// QuPath-to-render conversion here so presentation may keep them visibly selectable
    /// without changing their stored coordinates or the sizing of ordinary annotations.
    // These maps belong to the immutable annotation revision, not to camera/display state.
    // A render clones `LocalSession` for isolation; keeping them behind `Arc` makes that clone
    // constant-time even for graphs expanded into tens of thousands of scene annotations.
    landmark_annotation_ids: Arc<HashSet<AnnotationId>>,
    graph_volume_modes: Arc<HashMap<AnnotationId, bool>>,
    source_annotation_ids: Arc<HashMap<AnnotationId, u64>>,
    instance_annotation_owners: Arc<HashMap<AnnotationId, newvolim_protocol::ImageAnnotationOwner>>,
    /// Camera-independent expanded geometry. Cloning a session shares this immutable packet;
    /// annotation edits replace it atomically in that clone. Camera motion must never repeat
    /// polygon triangulation or graph path expansion.
    annotation_overlays: Arc<Vec<AnnotationOverlay>>,
    world_graph_annotations: Option<palace_frame::NativeWorldAnnotationPacket>,
    portable_world_annotations: Option<palace_core::gpu::world_annotation::WorldAnnotationPacket>,
    defer_portable_annotation_fusion: bool,
    prepared_scene_overlay: Option<Arc<palace_core::gpu::scene_overlay::SceneOverlayPacket>>,
    portable_renderer: PortableRendererContext,
    depth_scale: DepthScale,
    /// Native decoded source chunks shared process-wide with Blockflow consumers. Portable words
    /// are derived only at the renderer boundary; source precision and channel identity remain
    /// available to model jobs.
    pixels: DatasetPixels,
    /// Finished page packing for a channel's exact chunk plan. Pages are immutable and their
    /// scalar storage is shared across frames, while each frame keeps its own camera and LUT.
    packed_pages: Arc<Mutex<SessionPageCache>>,
}

/// Process-owned portable GPU state shared by every dataset and tab session of one server.
///
/// This is an ordinary owned value, not a leaked static: application teardown drops WGPU before
/// the driver exits, while cloned contexts let adapter acquisition, compiled pipelines and GPU
/// page uploads survive dataset/session boundaries. A standalone `LocalSession::default()` keeps
/// an independent context so command-line tools and tests retain deterministic lifetime.
#[derive(Clone, Debug, Default)]
pub struct PortableRendererContext {
    device: Arc<OnceLock<Option<(wgpu::Device, wgpu::Queue)>>>,
    recorder: Arc<OnceLock<Option<palace_wgpu::WgpuRuntimeRecorder>>>,
}

#[derive(Debug)]
struct SessionPageCache {
    /// Several camera working sets may exist for the same source channel. Keeping the plan in
    /// the entry identity lets an orbit return to a recently visible set without repacking and
    /// re-uploading it; the previous map keyed only by source silently replaced that set on every
    /// camera change.
    entries: std::collections::VecDeque<(
        (PathBuf, u64, u32, u32, u32),
        palace_core::gpu::PortableChunkPlan,
        Vec<palace_core::gpu::PortableTensorPage>,
        blockflow::budget::Lease,
    )>,
    scalar_ranges: HashMap<((PathBuf, u64, u32, u32, u32), u32), [f32; 2]>,
    total_words: usize,
    hits: u64,
    misses: u64,
}

impl SessionPageCache {
    const BUDGET_WORDS: usize = 64 * 1024 * 1024; // 256 MiB, separate from decoded chunks.

    fn get(
        &mut self,
        key: &(PathBuf, u64, u32, u32, u32),
        plan: &palace_core::gpu::PortableChunkPlan,
    ) -> Option<Vec<palace_core::gpu::PortableTensorPage>> {
        let index = self
            .entries
            .iter()
            .position(|(cached_key, cached_plan, _, _)| cached_key == key && cached_plan == plan);
        if let Some(index) = index {
            self.hits += 1;
            let entry = self.entries.remove(index).expect("found packed page plan");
            let pages = entry.2.clone();
            self.entries.push_back(entry);
            Some(pages)
        } else {
            self.misses += 1;
            None
        }
    }

    fn most_recent_plan(
        &self,
        key: &(PathBuf, u64, u32, u32, u32),
    ) -> Option<palace_core::gpu::PortableChunkPlan> {
        self.entries
            .iter()
            .rev()
            .find(|(cached_key, _, _, _)| cached_key == key)
            .map(|(_, plan, _, _)| plan.clone())
    }

    fn insert(
        &mut self,
        key: (PathBuf, u64, u32, u32, u32),
        plan: &palace_core::gpu::PortableChunkPlan,
        pages: &[palace_core::gpu::PortableTensorPage],
        lease: blockflow::budget::Lease,
    ) {
        if let Some(index) = self
            .entries
            .iter()
            .position(|(cached_key, cached_plan, _, _)| cached_key == &key && cached_plan == plan)
        {
            let (_, _, old, _) = self.entries.remove(index).expect("found packed page plan");
            self.total_words -= old.iter().map(|page| page.words().len()).sum::<usize>();
        }
        self.total_words += pages.iter().map(|page| page.words().len()).sum::<usize>();
        self.entries
            .push_back((key, plan.clone(), pages.to_vec(), lease));
        while self.total_words > Self::BUDGET_WORDS && self.entries.len() > 1 {
            let Some((_, _, oldest, _)) = self.entries.pop_front() else {
                break;
            };
            self.total_words -= oldest.iter().map(|page| page.words().len()).sum::<usize>();
        }
    }

    fn stats(&self) -> (u64, u64, usize, usize) {
        (self.hits, self.misses, self.entries.len(), self.total_words)
    }

    fn scalar_ranges_for_plan(
        &mut self,
        key: &(PathBuf, u64, u32, u32, u32),
        plan: &palace_core::gpu::PortableChunkPlan,
        pages: &[palace_core::gpu::PortableTensorPage],
        scalar_type: PortableScalarType,
    ) -> Result<Vec<Option<[f32; 2]>>, SessionError> {
        plan.chunks()
            .iter()
            .map(|chunk| {
                let range_key = (key.clone(), chunk.chunk_index);
                if let Some(range) = self.scalar_ranges.get(&range_key) {
                    return Ok(Some(*range));
                }
                let page = pages.get(chunk.page as usize).ok_or_else(|| {
                    SessionError::LayerSource("planned chunk names a missing scalar page".into())
                })?;
                let length = chunk
                    .logical_xyz
                    .iter()
                    .try_fold(1_usize, |total, extent| total.checked_mul(*extent as usize))
                    .ok_or_else(|| {
                        SessionError::LayerSource("planned chunk scalar count overflows".into())
                    })?;
                let first = chunk.first_word as usize;
                let words = page.words().get(first..first + length).ok_or_else(|| {
                    SessionError::LayerSource("planned chunk exceeds its scalar page".into())
                })?;
                let mut minimum = f32::INFINITY;
                let mut maximum = f32::NEG_INFINITY;
                for word in words {
                    let value = match scalar_type {
                        PortableScalarType::Float32 => f32::from_bits(*word),
                        PortableScalarType::Uint8
                        | PortableScalarType::Uint16
                        | PortableScalarType::Uint32 => *word as f32,
                    };
                    if value.is_finite() {
                        minimum = minimum.min(value);
                        maximum = maximum.max(value);
                    }
                }
                let range = minimum.is_finite().then_some([minimum, maximum]);
                if let Some(range) = range {
                    self.scalar_ranges.insert(range_key, range);
                }
                Ok(range)
            })
            .collect()
    }
}

impl Default for SessionPageCache {
    fn default() -> Self {
        Self {
            entries: Default::default(),
            scalar_ranges: Default::default(),
            total_words: 0,
            hits: 0,
            misses: 0,
        }
    }
}

#[derive(Clone)]
pub struct DatasetPixels {
    cache: Arc<ChunkCache>,
    budget: MemoryBudget,
    readers: Arc<Mutex<HashMap<String, Arc<newvolim_io::LocalArrayReader>>>>,
}

impl std::fmt::Debug for DatasetPixels {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DatasetPixels")
            .field("stats", &self.cache.stats())
            .finish()
    }
}

impl Default for DatasetPixels {
    fn default() -> Self {
        static SHARED: OnceLock<(
            Arc<ChunkCache>,
            MemoryBudget,
            Arc<Mutex<HashMap<String, Arc<newvolim_io::LocalArrayReader>>>>,
        )> = OnceLock::new();
        let (cache, budget, readers) = SHARED.get_or_init(|| {
            let budget = MemoryBudget::new(8 * 1024 * 1024 * 1024);
            (
                Arc::new(ChunkCache::new(budget.clone(), 512 * 1024 * 1024)),
                budget,
                Arc::new(Mutex::new(HashMap::new())),
            )
        });
        Self {
            cache: cache.clone(),
            budget: budget.clone(),
            readers: readers.clone(),
        }
    }
}

impl DatasetPixels {
    pub fn new(total_memory_bytes: u64, cache_capacity_bytes: u64) -> Self {
        let budget = MemoryBudget::new(total_memory_bytes);
        Self {
            cache: Arc::new(ChunkCache::new(
                budget.clone(),
                cache_capacity_bytes.min(total_memory_bytes),
            )),
            budget,
            readers: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn cache(&self) -> Arc<ChunkCache> {
        self.cache.clone()
    }

    pub fn memory_budget(&self) -> MemoryBudget {
        self.budget.clone()
    }

    fn cache_lease(&self, bytes: u64) -> Option<blockflow::budget::Lease> {
        self.budget.try_acquire_opportunistic(bytes)
    }

    fn local_reader(
        &self,
        identity: &str,
        root: &Path,
        array_path: &str,
    ) -> Result<Arc<newvolim_io::LocalArrayReader>, SessionError> {
        if let Some(reader) = self
            .readers
            .lock()
            .map_err(|_| SessionError::LayerSource("array reader cache was poisoned".into()))?
            .get(identity)
            .cloned()
        {
            return Ok(reader);
        }
        let opened = Arc::new(
            newvolim_io::LocalArrayReader::open(root, array_path)
                .map_err(SessionError::LayerSource)?,
        );
        let mut readers = self
            .readers
            .lock()
            .map_err(|_| SessionError::LayerSource("array reader cache was poisoned".into()))?;
        Ok(readers
            .entry(identity.to_owned())
            .or_insert_with(|| opened.clone())
            .clone())
    }
}

struct LocalArrayFetcher {
    reader: Arc<newvolim_io::LocalArrayReader>,
}

/// Scalar representation used by the native-width browser source-chunk route.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum NativeChunkScalar {
    U8 = 1,
    U16 = 2,
    U32 = 3,
    F32 = 4,
}

impl NativeChunkScalar {
    pub fn bytes(self) -> usize {
        match self {
            Self::U8 => 1,
            Self::U16 => 2,
            Self::U32 | Self::F32 => 4,
        }
    }
}

impl ChunkFetcher for LocalArrayFetcher {
    fn fetch(&self, region: &Region) -> blockflow::Result<Vec<u8>> {
        let start = region
            .start
            .iter()
            .map(|&value| value as u64)
            .collect::<Vec<_>>();
        let shape = region
            .shape
            .iter()
            .map(|&value| value as u64)
            .collect::<Vec<_>>();
        self.reader
            .read_region(&start, &shape)
            .map_err(|error| blockflow::Error::backend(error.to_string()))
    }
}

/// How far light penetrates the volume, as a multiplier on the scene's opacity reference: the
/// distance over which a fully opaque voxel absorbs everything is the scene diagonal / 256 at
/// scale 1, four times that at scale 4. A scene-wide setting, so it is one slider in the page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DepthScale(f32);

impl DepthScale {
    pub const MIN: f32 = 0.05;
    pub const MAX: f32 = 100.0;

    pub fn new(scale: f32) -> Option<Self> {
        (scale.is_finite() && (Self::MIN..=Self::MAX).contains(&scale)).then_some(Self(scale))
    }

    pub fn get(self) -> f32 {
        self.0
    }
}

impl Default for DepthScale {
    fn default() -> Self {
        Self(1.0)
    }
}

fn scene_unit_conversion(
    reference: &DatasetMetadata,
    source: &DatasetMetadata,
) -> Result<[f64; 3], SessionError> {
    fn unit<'a>(metadata: &'a DatasetMetadata, name: &str) -> Option<&'a str> {
        metadata
            .multiscales
            .first()?
            .axes
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case(name))?
            .unit
            .as_deref()
    }
    fn metres(unit: &str) -> Option<f64> {
        match unit.to_ascii_lowercase().as_str() {
            "m" | "meter" | "metre" => Some(1.),
            "mm" | "millimeter" | "millimetre" => Some(1e-3),
            "um" | "µm" | "micrometer" | "micrometre" => Some(1e-6),
            "nm" | "nanometer" | "nanometre" => Some(1e-9),
            _ => None,
        }
    }
    let mut factors = [1.; 3];
    for (d, axis) in ["x", "y", "z"].iter().enumerate() {
        match (unit(reference, axis), unit(source, axis)) {
            (None, None) => {}
            (Some(a), Some(b)) if a.eq_ignore_ascii_case(b) => {}
            (Some(a), Some(b)) => {
                factors[d] = metres(b)
                    .zip(metres(a))
                    .map(|(b, a)| b / a)
                    .ok_or_else(|| {
                        SessionError::LayerSource(format!("incompatible {axis} units: {a}/{b}"))
                    })?;
            }
            _ => {
                return Err(SessionError::LayerSource(format!(
                    "reference and source must both declare {axis} units"
                )))
            }
        }
    }
    Ok(factors)
}

fn layer_timeline(
    root: &Path,
    metadata: &DatasetMetadata,
    source: &LocalOmeZarrSource,
) -> Result<(Vec<f64>, Option<String>), SessionError> {
    let Some(time_axis) = source.time_axis.map(|axis| axis as usize) else {
        return Ok((vec![0.0], None));
    };
    let multiscale = metadata
        .multiscales
        .first()
        .ok_or_else(|| SessionError::LayerSource("dataset has no multiscale metadata".into()))?;
    let count = usize::try_from(source.shape[time_axis])
        .map_err(|_| SessionError::LayerSource("time extent does not fit this platform".into()))?;
    if let Some(exact) =
        read_local_exact_timeline(root, multiscale, source.level as usize, count)
            .map_err(|error| SessionError::LayerSource(format!("exact NGFF timeline: {error}")))?
    {
        return Ok((exact.values, exact.unit));
    }
    let transform = level_transform(multiscale, source.level as usize)
        .map_err(|error| SessionError::LayerSource(error.to_string()))?;
    let values = (0..count)
        .map(|index| {
            let mut point = vec![0.0; multiscale.axes.len()];
            point[time_axis] = index as f64;
            transform
                .apply(&point)
                .map(|physical| physical[time_axis])
                .map_err(|error| SessionError::LayerSource(error.to_string()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if values.iter().any(|value| !value.is_finite())
        || values.windows(2).any(|pair| pair[0] >= pair[1])
    {
        return Err(SessionError::LayerSource(
            "time transform must produce finite, strictly increasing acquisition times".into(),
        ));
    }
    let unit = multiscale.axes[time_axis].unit.clone();
    Ok((values, unit))
}

fn time_unit_seconds(unit: Option<&str>) -> Option<f64> {
    match unit.map(str::to_ascii_lowercase).as_deref() {
        None => Some(1.0),
        Some("second" | "seconds" | "s") => Some(1.0),
        Some("millisecond" | "milliseconds" | "ms") => Some(1e-3),
        Some("minute" | "minutes" | "min") => Some(60.0),
        Some("hour" | "hours" | "h") => Some(3600.0),
        _ => None,
    }
}

fn scene_time_in_layer_units(
    scene_time: f64,
    scene_unit: Option<&str>,
    layer_unit: Option<&str>,
) -> Result<f64, SessionError> {
    let scene = time_unit_seconds(scene_unit).ok_or_else(|| {
        SessionError::LayerSource(format!("unsupported scene time unit {scene_unit:?}"))
    })?;
    let layer = time_unit_seconds(layer_unit).ok_or_else(|| {
        SessionError::LayerSource(format!("unsupported layer time unit {layer_unit:?}"))
    })?;
    Ok(scene_time * scene / layer)
}

/// One image layer's canonical dataset root and parsed NGFF metadata.
#[derive(Clone, Debug)]
struct LayerDataset {
    root: PathBuf,
    metadata: DatasetMetadata,
    instance_id: String,
    dataset_id: String,
    publication: PinnedDatasetVersion,
    source_revision: String,
    source_transform: LayerTransform,
    /// Unit conversion into the reference scene; original NGFF metadata is untouched.
    scene_unit_scale: [f64; 3],
    timeline: Vec<f64>,
    time_unit: Option<String>,
    time_visible: bool,
}

fn default_publication() -> PinnedDatasetVersion {
    PinnedDatasetVersion::try_from(DatasetVersion(1))
        .expect("the compatibility publication is nonzero")
}

/// Number of times a WGPU device has actually been acquired in this process.
///
/// Exposed so a test can prove the cache below, rather than inferring it from timing.
pub static PORTABLE_DEVICE_ACQUISITIONS: AtomicUsize = AtomicUsize::new(0);

impl LocalSession {
    pub fn with_dataset_pixels(pixels: DatasetPixels) -> Self {
        Self {
            pixels,
            ..Self::default()
        }
    }

    pub fn with_dataset_pixels_and_renderer(
        pixels: DatasetPixels,
        portable_renderer: PortableRendererContext,
    ) -> Self {
        Self {
            pixels,
            portable_renderer,
            ..Self::default()
        }
    }

    pub fn dataset_pixels(&self) -> DatasetPixels {
        self.pixels.clone()
    }

    /// Complete immutable source identity for cache and chunk-request boundaries.  Layer IDs are
    /// scene-local and may be reused after a tab rebuild, so the authored instance ID and pinned
    /// publication are both part of the identity.
    pub fn source_identity(
        &self,
        layer_id: LayerId,
        timepoint: u32,
    ) -> Result<newvolim_protocol::SourceIdentity, SessionError> {
        let source = self.layer_datasets.get(&layer_id).ok_or_else(|| {
            SessionError::LayerSource(format!("scene has no image layer {}", layer_id.0))
        })?;
        Ok(newvolim_protocol::SourceIdentity {
            dataset_id: newvolim_protocol::DatasetId(source.dataset_id.clone()),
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
    pub fn portable_device(&self) -> Option<&(wgpu::Device, wgpu::Queue)> {
        self.portable_renderer.device()
    }

    pub fn portable_recorder(&self) -> Option<&palace_wgpu::WgpuRuntimeRecorder> {
        self.portable_renderer.recorder()
    }

    pub fn portable_gpu_total_ms(&self) -> f64 {
        self.portable_recorder()
            .map_or(0.0, palace_wgpu::WgpuRuntimeRecorder::scene_gpu_total_ms)
    }

    pub fn portable_host_phase_totals(&self) -> palace_wgpu::SceneHostPhaseSnapshot {
        self.portable_recorder().map_or_else(
            palace_wgpu::SceneHostPhaseSnapshot::default,
            palace_wgpu::WgpuRuntimeRecorder::scene_host_phase_totals,
        )
    }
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

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSummary {
    pub dataset_root: Option<String>,
    pub multiscale_count: usize,
    pub channel_count: usize,
    pub renderer_connected: bool,
    pub voxel_shape_xyz: Option<[u64; 3]>,
}

/// A Palace camera ray expressed in the physical `[x, y, z]` coordinate system that owns
/// persisted annotations. `physical_distance_per_palace_unit` converts the renderer-owned
/// first-opacity sidecar before it is used as an annotation occlusion bound.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PalacePhysicalRay {
    pub ray: PickRay,
    pub physical_distance_per_palace_unit: f64,
}

pub use newvolim_protocol::{ChannelSummary, LayerChannelSummary};

#[derive(Clone, Debug, PartialEq)]
pub struct PalaceNativeScalarChannel {
    pub root: PathBuf,
    pub channel: ChannelState,
    /// Source-local physical coordinates into the reference camera's local physical frame.
    pub placement: newvolim_scene::RigidPlacement,
    pub source_revision: String,
    pub opacity_reference_scale: f32,
    pub source_index: u32,
    pub timepoint: u32,
    pub channel_axis: Option<u32>,
    pub time_axis: Option<u32>,
    pub spatial_axes_xyz: [u32; 3],
}

/// A local, canonicalized OME-Zarr address for one image layer.  The layer plan selects display
/// channels; this source states exactly which array axis and timepoint those indices address.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalOmeZarrSource {
    pub root: String,
    pub multiscale_index: u32,
    pub level: u32,
    pub array_path: String,
    pub axes: Vec<String>,
    pub shape: Vec<u64>,
    pub chunk_shape: Vec<u64>,
    pub dtype: String,
    pub chunk_key_encoding: LocalChunkKeyEncoding,
    pub spatial_axes_xyz: [u32; 3],
    pub channel_axis: Option<u32>,
    pub time_axis: Option<u32>,
    pub timepoint: u32,
}

/// A missing Z axis is represented as a virtual singleton dimension. NGFF permits 2D
/// multiscales (`c,y,x`), while the renderer always consumes XYZ volumes.
const VIRTUAL_SPATIAL_AXIS: u32 = u32::MAX;

impl LocalOmeZarrSource {
    pub(crate) fn spatial_axis(&self, xyz: usize) -> Option<usize> {
        (self.spatial_axes_xyz[xyz] != VIRTUAL_SPATIAL_AXIS)
            .then_some(self.spatial_axes_xyz[xyz] as usize)
    }

    pub(crate) fn spatial_shape(&self, xyz: usize) -> u64 {
        self.spatial_axis(xyz).map_or(1, |axis| self.shape[axis])
    }

    pub(crate) fn spatial_chunk_shape(&self, xyz: usize) -> u64 {
        self.spatial_axis(xyz)
            .map_or(1, |axis| self.chunk_shape[axis])
    }

    fn logical_extent_xyz(&self, extent: &[u64], xyz: usize) -> u64 {
        self.spatial_axis(xyz).map_or(1, |axis| extent[axis])
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum LocalChunkKeyEncoding {
    /// Zarr v2 with the default `.` dimension separator: `0/1.2.3.4`.
    V2Dot,
    /// Zarr v2 with `"dimension_separator": "/"` (the IDR/bioformats2raw layout): `0/1/2/3/4`.
    V2Slash,
    /// Zarr v3 `default` chunk key encoding with a `/` separator: `0/c/1/2/3/4`.
    V3Slash,
}

/// An image-layer request coupled to the one local array it is allowed to read.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalLayerRenderRequest {
    pub layer: ImageLayerRenderRequest,
    pub source: LocalOmeZarrSource,
}

/// Linear chunk index for an XYZ chunk coordinate, X fastest, matching `PortableChunkGrid`.
fn linear_chunk_index(chunk_xyz: [u64; 3], x_count: u32, y_count: u32) -> Option<u32> {
    let [x, y, z] = chunk_xyz.map(|value| u32::try_from(value).ok());
    let (x, y, z) = (x?, y?, z?);
    x.checked_add(x_count.checked_mul(y.checked_add(y_count.checked_mul(z)?)?)?)
}

/// Build one chunk address for a bound layer request.
///
/// Shared by both chunk planners so a demand-driven set and a rectangular region cannot construct
/// addresses differently: asset path encoding, dataset axis order, channel and timepoint
/// placement, and the edge-aware logical extent all live here once.
fn chunk_address(
    request: &LocalLayerRenderRequest,
    channel: &newvolim_render::SelectedChannel,
    chunk_xyz: [u64; 3],
) -> Result<LocalChunkAddress, SessionError> {
    let source = &request.source;
    let mut coordinates = vec![0_u64; source.axes.len()];
    for axis in 0..3 {
        if let Some(source_axis) = source.spatial_axis(axis) {
            coordinates[source_axis] = chunk_xyz[axis];
        } else if chunk_xyz[axis] != 0 {
            return Err(SessionError::LayerSource(
                "virtual singleton Z accepts only chunk coordinate zero".into(),
            ));
        }
    }
    if let Some(axis) = source.channel_axis {
        coordinates[axis as usize] = u64::from(channel.source_index);
    } else if channel.source_index != 0 {
        return Err(SessionError::LayerSource(format!(
            "layer {} selects C={} but source has no C axis",
            request.layer.layer_id.0, channel.source_index
        )));
    }
    if let Some(axis) = source.time_axis {
        coordinates[axis as usize] = u64::from(source.timepoint);
    }
    let coordinate_key = match source.chunk_key_encoding {
        LocalChunkKeyEncoding::V2Dot => coordinates
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join("."),
        LocalChunkKeyEncoding::V2Slash | LocalChunkKeyEncoding::V3Slash => coordinates
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join("/"),
    };
    let asset_path = match source.chunk_key_encoding {
        LocalChunkKeyEncoding::V2Dot | LocalChunkKeyEncoding::V2Slash => {
            format!("{}/{}", source.array_path, coordinate_key)
        }
        LocalChunkKeyEncoding::V3Slash => format!("{}/c/{}", source.array_path, coordinate_key),
    };
    let logical_extent = coordinates
        .iter()
        .zip(source.shape.iter().zip(source.chunk_shape.iter()))
        .map(|(coordinate, (shape, chunk))| {
            shape
                .saturating_sub(coordinate.saturating_mul(*chunk))
                .min(*chunk)
        })
        .collect();
    Ok(LocalChunkAddress {
        asset_path,
        coordinates,
        channel: channel.source_index,
        timepoint: source.timepoint,
        spatial_chunk_xyz: chunk_xyz,
        logical_extent,
    })
}

/// One concrete asset read, preserving the array's declared coordinate order.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalChunkAddress {
    pub asset_path: String,
    pub coordinates: Vec<u64>,
    pub channel: u32,
    pub timepoint: u32,
    pub spatial_chunk_xyz: [u64; 3],
    pub logical_extent: Vec<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadedLocalChunk {
    pub address: LocalChunkAddress,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalLayerChunkPlan {
    pub request: LocalLayerRenderRequest,
    pub chunks: Vec<LocalChunkAddress>,
}

/// An inclusive-start, exclusive-end box in spatial *chunk*, not voxel, coordinates.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SpatialChunkRegion {
    pub origin_xyz: [u64; 3],
    pub extent_xyz: [u32; 3],
}

impl SpatialChunkRegion {
    pub const fn new(origin_xyz: [u64; 3], extent_xyz: [u32; 3]) -> Self {
        Self {
            origin_xyz,
            extent_xyz,
        }
    }
}

/// A portable, deliberately small annotation document. The canonical dataset root prevents an
/// import from silently attaching physical coordinates to a different volume.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct AnnotationDocument {
    format_version: u32,
    dataset_root: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    coordinate_units: Option<String>,
    annotations: Vec<Annotation>,
}

const ANNOTATION_DOCUMENT_VERSION: u32 = 2;
const MAX_ANNOTATION_VERTICES: usize = 4_096;

#[derive(Debug)]
pub enum SessionError {
    Metadata(MetadataError),
    NotDirectory(PathBuf),
    LayerRender(LayerRenderError),
    LayerSource(String),
    Annotation(String),
    AnnotationDocument(String),
}

impl std::fmt::Display for SessionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Metadata(error) => write!(formatter, "could not open OME-Zarr metadata: {error}"),
            Self::NotDirectory(path) => write!(
                formatter,
                "OME-Zarr root is not a directory: {}",
                path.display()
            ),
            Self::LayerRender(error) => {
                write!(formatter, "could not prepare layer render plan: {error}")
            }
            Self::LayerSource(message) => write!(formatter, "layer source error: {message}"),
            Self::Annotation(message) => write!(formatter, "could not place annotation: {message}"),
            Self::AnnotationDocument(message) => {
                write!(formatter, "annotation document error: {message}")
            }
        }
    }
}

impl std::error::Error for SessionError {}

impl From<MetadataError> for SessionError {
    fn from(value: MetadataError) -> Self {
        Self::Metadata(value)
    }
}

impl From<LayerRenderError> for SessionError {
    fn from(value: LayerRenderError) -> Self {
        Self::LayerRender(value)
    }
}

impl LocalSession {
    /// Explicitly prepare one level-zero image layer for the bounded native portable recorder.
    /// Opening metadata alone never grants a renderer a source binding; the UI calls this once
    /// the user elects the local native route.
    pub fn prepare_default_portable_image_layer(
        &mut self,
    ) -> Result<LocalOmeZarrSource, SessionError> {
        self.prepare_portable_image_layer_at_level(0)
    }

    /// Admit the default image layer at a chosen pyramid level.
    ///
    /// Both the source array and the physical transform follow the level, because NGFF declares
    /// coordinate transformations per dataset: admitting a coarser array while keeping level
    /// zero's transform would render it at the wrong physical extent.
    pub fn prepare_portable_image_layer_at_level(
        &mut self,
        level: u32,
    ) -> Result<LocalOmeZarrSource, SessionError> {
        if !self.scene.layers().is_empty() {
            return Err(SessionError::LayerSource(
                "default portable layer can only be prepared for an empty scene".into(),
            ));
        }
        let root = self.dataset_root.clone().ok_or_else(|| {
            SessionError::LayerSource(
                "open a local OME-Zarr dataset before preparing a layer".into(),
            )
        })?;
        let metadata = self.metadata.clone().ok_or_else(|| {
            SessionError::LayerSource("opened dataset has no parsed metadata".into())
        })?;
        let layer_id = LayerId(0);
        let (layer, source) =
            image_layer_for_dataset(layer_id, "OME-Zarr level 0", &root, &metadata, level)?;
        let (timeline, time_unit) = layer_timeline(&root, &metadata, &source)?;
        self.scene_time = timeline.first().copied().unwrap_or(0.0);
        let source_transform = layer.transform;
        self.scene
            .insert_layer(layer)
            .map_err(|error| SessionError::LayerSource(error.to_string()))?;
        self.layer_sources.insert(layer_id, source.clone());
        self.layer_datasets.insert(
            layer_id,
            LayerDataset {
                root,
                metadata,
                instance_id: "primary".into(),
                dataset_id: String::new(),
                publication: default_publication(),
                source_revision: String::new(),
                source_transform,
                scene_unit_scale: [1.; 3],
                timeline,
                time_unit,
                time_visible: true,
            },
        );
        self.next_layer_id = 1;
        Ok(source)
    }

    /// Bind registry identity after the configured dataset has been resolved by the host.
    pub fn bind_image_layer_identity(
        &mut self,
        layer_id: LayerId,
        dataset_id: impl Into<String>,
        source_revision: impl Into<String>,
    ) -> Result<(), SessionError> {
        self.bind_image_layer_source_identity(
            layer_id,
            dataset_id,
            default_publication(),
            source_revision,
        )
    }

    pub fn bind_image_layer_source_identity(
        &mut self,
        layer_id: LayerId,
        dataset_id: impl Into<String>,
        publication: PinnedDatasetVersion,
        source_revision: impl Into<String>,
    ) -> Result<(), SessionError> {
        let source = self.layer_datasets.get_mut(&layer_id).ok_or_else(|| {
            SessionError::LayerSource(format!("scene has no image layer {}", layer_id.0))
        })?;
        source.dataset_id = dataset_id.into();
        source.publication = publication;
        source.source_revision = source_revision.into();
        Ok(())
    }

    /// Add a second (or later) image layer that reads its **own** OME-Zarr dataset, composited
    /// in scene order over the layers before it. The layer is built exactly as the default
    /// layer is — level zero, `omero` channels and windows — and bound to its own root and
    /// metadata, so the demand route plans, reads and renders it from that dataset. The four
    /// static page bindings are shared by every enabled channel of every layer, so a layer that
    /// would take the scene past four is refused before it enters the scene.
    pub fn add_portable_image_layer(
        &mut self,
        root: impl AsRef<Path>,
    ) -> Result<LayerId, SessionError> {
        self.add_portable_image_layer_with_identity(root, String::new(), String::new())
    }

    pub fn add_portable_image_layer_with_identity(
        &mut self,
        root: impl AsRef<Path>,
        dataset_id: String,
        source_revision: String,
    ) -> Result<LayerId, SessionError> {
        self.add_portable_image_layer_instance(root, dataset_id, source_revision, String::new())
    }

    pub fn add_portable_image_layer_instance(
        &mut self,
        root: impl AsRef<Path>,
        dataset_id: String,
        source_revision: String,
        requested_instance_id: String,
    ) -> Result<LayerId, SessionError> {
        self.add_portable_image_layer_instance_with_publication(
            root,
            dataset_id,
            default_publication(),
            source_revision,
            requested_instance_id,
        )
    }

    pub fn add_portable_image_layer_instance_with_publication(
        &mut self,
        root: impl AsRef<Path>,
        dataset_id: String,
        publication: PinnedDatasetVersion,
        source_revision: String,
        requested_instance_id: String,
    ) -> Result<LayerId, SessionError> {
        if self.dataset_root.is_none() {
            return Err(SessionError::LayerSource(
                "open a local OME-Zarr dataset before adding a layer".into(),
            ));
        }
        let root = root
            .as_ref()
            .canonicalize()
            .map_err(|error| SessionError::Metadata(MetadataError::Io(error)))?;
        if !root.is_dir() {
            return Err(SessionError::NotDirectory(root));
        }
        let metadata = read_dataset_metadata(&root)?;
        let layer_id = LayerId(self.next_layer_id.max(1));
        let instance_id = if requested_instance_id.trim().is_empty() {
            format!("image-{}", layer_id.0)
        } else {
            requested_instance_id.trim().to_owned()
        };
        if self
            .layer_datasets
            .values()
            .any(|source| source.instance_id == instance_id)
        {
            return Err(SessionError::LayerSource(format!(
                "image instance ID `{instance_id}` is already loaded"
            )));
        }
        let name = root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "OME-Zarr layer".to_owned());
        let (mut layer, mut source) = image_layer_for_dataset(layer_id, name, &root, &metadata, 0)?;
        let (timeline, time_unit) = layer_timeline(&root, &metadata, &source)?;
        let reference_time_unit = self
            .layer_datasets
            .get(&LayerId(0))
            .and_then(|dataset| dataset.time_unit.as_deref());
        let layer_time =
            scene_time_in_layer_units(self.scene_time, reference_time_unit, time_unit.as_deref())?;
        if source.time_axis.is_some() {
            source.timepoint =
                select_timeline_index(&timeline, layer_time, self.time_selection_policy)
                    .and_then(|index| u32::try_from(index).ok())
                    .ok_or_else(|| {
                        SessionError::LayerSource(format!(
                            "scene time {} has no acquisition under {:?}",
                            self.scene_time, self.time_selection_policy
                        ))
                    })?;
        }
        let reference = self
            .metadata
            .as_ref()
            .ok_or_else(|| SessionError::LayerSource("missing reference metadata".into()))?;
        let scene_unit_scale = scene_unit_conversion(reference, &metadata)?;
        layer.transform.scale =
            std::array::from_fn(|d| layer.transform.scale[d] * scene_unit_scale[d]);
        layer.transform.translation =
            std::array::from_fn(|d| layer.transform.translation[d] * scene_unit_scale[d]);
        let source_transform = layer.transform;
        let enabled_channels = self
            .scene
            .layers()
            .iter()
            .flat_map(|layer| layer.channels.iter())
            .filter(|channel| channel.enabled)
            .count();
        let mut remaining = 4_usize.saturating_sub(enabled_channels);
        for channel in &mut layer.channels {
            if channel.enabled {
                channel.enabled = remaining > 0;
                remaining = remaining.saturating_sub(1);
            }
        }
        self.scene
            .insert_layer(layer)
            .map_err(|error| SessionError::LayerSource(error.to_string()))?;
        self.layer_sources.insert(layer_id, source);
        self.layer_datasets.insert(
            layer_id,
            LayerDataset {
                root,
                metadata,
                instance_id,
                dataset_id,
                publication,
                source_revision,
                source_transform,
                scene_unit_scale,
                timeline,
                time_unit,
                time_visible: true,
            },
        );
        self.next_layer_id = layer_id
            .0
            .checked_add(1)
            .ok_or_else(|| SessionError::LayerSource("image layer IDs exhausted".into()))?;
        Ok(layer_id)
    }

    /// The dataset an image layer reads: its own when it was added with its own root, else the
    /// opened dataset.
    fn layer_dataset(&self, layer_id: LayerId) -> Result<(&Path, &DatasetMetadata), SessionError> {
        if let Some(dataset) = self.layer_datasets.get(&layer_id) {
            return Ok((&dataset.root, &dataset.metadata));
        }
        let root = self.dataset_root.as_ref().ok_or_else(|| {
            SessionError::LayerSource("open a local OME-Zarr dataset before rendering".into())
        })?;
        let metadata = self.metadata.as_ref().ok_or_else(|| {
            SessionError::LayerSource("opened dataset has no parsed metadata".into())
        })?;
        Ok((root, metadata))
    }
    pub fn open_local_omezarr(
        &mut self,
        root: impl AsRef<Path>,
    ) -> Result<SessionSummary, SessionError> {
        // Canonicalization makes the persisted/displayed path unambiguous and rejects dangling
        // paths before parsing untrusted metadata.
        let root = root
            .as_ref()
            .canonicalize()
            .map_err(|error| SessionError::Metadata(MetadataError::Io(error)))?;
        if !root.is_dir() {
            return Err(SessionError::NotDirectory(root));
        }
        let metadata = read_dataset_metadata(&root)?;
        let voxel_shape_xyz = metadata
            .multiscales
            .first()
            .and_then(|multiscale| {
                multiscale
                    .datasets
                    .first()
                    .map(|dataset| (multiscale, dataset))
            })
            .and_then(|(multiscale, dataset)| {
                read_array_info(&root, &dataset.path)
                    .ok()
                    .and_then(|array| {
                        let axis = |name| {
                            multiscale
                                .axes
                                .iter()
                                .position(|axis| axis.name.eq_ignore_ascii_case(name))
                        };
                        Some([
                            array.shape.get(axis("x")?)?.to_owned(),
                            array.shape.get(axis("y")?)?.to_owned(),
                            axis("z")
                                .and_then(|index| array.shape.get(index).copied())
                                .unwrap_or(1),
                        ])
                    })
            });
        // The process cache uses canonical store and array identities, so reopening another
        // dataset cannot alias old source chunks. Renderer-specific packed pages still reset.
        self.packed_pages = Arc::new(Mutex::new(SessionPageCache::default()));
        self.layer_sources.clear();
        self.layer_datasets.clear();
        self.dataset_root = Some(root);
        self.metadata = Some(metadata);
        self.voxel_shape_xyz = voxel_shape_xyz;
        // Physical annotation coordinates are meaningful only for the dataset that supplied
        // their NGFF transform. Never carry them into a newly opened root.
        self.scene = Scene::default();
        self.annotation_overlays = Arc::new(Vec::new());
        self.world_graph_annotations = None;
        self.portable_world_annotations = None;
        self.prepared_scene_overlay = None;
        self.next_annotation_id = 0;
        Ok(self.summary())
    }

    pub fn summary(&self) -> SessionSummary {
        self.summary_with_shape(self.voxel_shape_xyz)
    }

    fn summary_with_shape(&self, voxel_shape_xyz: Option<[u64; 3]>) -> SessionSummary {
        let metadata = self.metadata.as_ref();
        SessionSummary {
            dataset_root: self
                .dataset_root
                .as_ref()
                .map(|path| path.display().to_string()),
            multiscale_count: metadata.map_or(0, |value| value.multiscales.len()),
            channel_count: metadata.map_or(0, |value| {
                value.omero.as_ref().map_or(0, |omero| omero.channels.len())
            }),
            // Opening metadata alone is not a completed render or streamed frame. The separate
            // render commands provide Palace readback, so do not use this flag as a renderer
            // capability probe.
            renderer_connected: false,
            voxel_shape_xyz,
        }
    }

    pub fn dataset_root(&self) -> Option<PathBuf> {
        self.dataset_root.clone()
    }

    /// Every store this session reads: the opened dataset and each added layer's own root.
    pub fn dataset_roots(&self) -> Vec<PathBuf> {
        self.dataset_root
            .iter()
            .cloned()
            .chain(
                self.layer_datasets
                    .values()
                    .map(|dataset| dataset.root.clone()),
            )
            .collect()
    }

    /// Every image layer's channels, in scene order, for the transfer-function panel.
    /// The scene's see-through depth multiplier (1 by default).
    pub fn depth_scale(&self) -> f32 {
        self.depth_scale.get()
    }

    /// Number of timepoints in the base image. A dataset without a T axis has one timepoint.
    pub fn timepoint_count(&self) -> u32 {
        self.layer_datasets
            .get(&LayerId(0))
            .and_then(|dataset| u32::try_from(dataset.timeline.len()).ok())
            .unwrap_or(1)
            .max(1)
    }

    pub fn timepoint(&self) -> u32 {
        self.layer_sources
            .get(&LayerId(0))
            .map_or(0, |source| source.timepoint)
    }

    /// Select a primary-image acquisition. Every other time-varying layer is
    /// selected by physical scene time, never by reusing this array index.
    pub fn set_timepoint(&mut self, timepoint: u32) -> Result<(), SessionError> {
        let primary = self.layer_datasets.get(&LayerId(0)).ok_or_else(|| {
            SessionError::LayerSource("primary image layer is not prepared".into())
        })?;
        let index = usize::try_from(timepoint).map_err(|_| {
            SessionError::LayerSource("timepoint does not fit this platform".into())
        })?;
        let scene_time = *primary.timeline.get(index).ok_or_else(|| {
            SessionError::LayerSource(format!(
                "timepoint {timepoint} is outside primary extent {}",
                primary.timeline.len()
            ))
        })?;
        let primary_unit = primary.time_unit.clone();
        self.scene_time = scene_time;
        let ids = self.layer_datasets.keys().copied().collect::<Vec<_>>();
        for id in ids {
            let (selection, has_time_axis) = {
                let dataset = &self.layer_datasets[&id];
                let layer_time = scene_time_in_layer_units(
                    scene_time,
                    primary_unit.as_deref(),
                    dataset.time_unit.as_deref(),
                )?;
                (
                    select_timeline_index(
                        &dataset.timeline,
                        layer_time,
                        self.time_selection_policy,
                    ),
                    self.layer_sources
                        .get(&id)
                        .is_some_and(|source| source.time_axis.is_some()),
                )
            };
            if let Some(dataset) = self.layer_datasets.get_mut(&id) {
                dataset.time_visible = selection.is_some() || !has_time_axis;
            }
            if has_time_axis {
                if let Some(index) = selection {
                    self.layer_sources
                        .get_mut(&id)
                        .expect("layer source exists")
                        .timepoint = u32::try_from(index).map_err(|_| {
                        SessionError::LayerSource("selected time index exceeds u32".into())
                    })?;
                }
            }
        }
        Ok(())
    }

    pub fn set_time_selection_policy(
        &mut self,
        policy: TimeSelectionPolicy,
    ) -> Result<(), SessionError> {
        self.time_selection_policy = policy;
        let current = self.timepoint();
        self.set_timepoint(current)
    }

    pub fn time_selection_policy(&self) -> TimeSelectionPolicy {
        self.time_selection_policy
    }

    /// Finest-level spatial calibration in XYZ order and the declared unit of each axis.
    pub fn spatial_calibration(&self) -> Result<([f64; 3], [Option<String>; 3]), SessionError> {
        let metadata = self.metadata.as_ref().ok_or_else(|| {
            SessionError::LayerSource("opened dataset has no parsed metadata".into())
        })?;
        let multiscale = metadata.multiscales.first().ok_or_else(|| {
            SessionError::LayerSource("dataset has no multiscale metadata".into())
        })?;
        let transform = portable_axis_aligned_transform(multiscale, 0)?;
        let units = std::array::from_fn(|output_axis| {
            let name = ["x", "y", "z"][output_axis];
            multiscale
                .axes
                .iter()
                .find(|axis| axis.name.eq_ignore_ascii_case(name))
                .and_then(|axis| axis.unit.clone())
        });
        let spacing = std::array::from_fn(|axis| {
            if units[axis].is_some()
                || multiscale
                    .axes
                    .iter()
                    .any(|candidate| candidate.name.eq_ignore_ascii_case(["x", "y", "z"][axis]))
            {
                transform.scale[axis].abs()
            } else {
                1.0
            }
        });
        Ok((spacing, units))
    }

    pub fn set_depth_scale(&mut self, scale: f32) -> Result<(), SessionError> {
        self.depth_scale = DepthScale::new(scale).ok_or_else(|| {
            SessionError::LayerSource(format!(
                "depth scale {scale} is outside {}..={}",
                DepthScale::MIN,
                DepthScale::MAX
            ))
        })?;
        Ok(())
    }

    pub fn layer_channels(&self) -> Vec<LayerChannelSummary> {
        let transform = |value: LayerTransform| newvolim_protocol::LayerTransformValue {
            scale: value.scale,
            translation: value.translation,
            placement: value.placement,
        };
        self.scene
            .layers()
            .iter()
            .filter(|layer| layer.kind == newvolim_scene::LayerKind::Image)
            .map(|layer| {
                let source = self.layer_datasets.get(&layer.id);
                let metadata = source.map(|source| &source.metadata);
                LayerChannelSummary {
                    layer_id: layer.id.0,
                    instance_id: source
                        .map(|source| source.instance_id.clone())
                        .unwrap_or_else(|| format!("image-{}", layer.id.0)),
                    dataset_id: source
                        .map(|source| source.dataset_id.clone())
                        .unwrap_or_default(),
                    source_revision: source
                        .map(|source| source.source_revision.clone())
                        .unwrap_or_default(),
                    source_path: source
                        .map(|source| source.root.display().to_string())
                        .unwrap_or_default(),
                    name: layer.name.clone(),
                    visible: layer.visible && source.is_none_or(|source| source.time_visible),
                    transform: transform(layer.transform),
                    source_transform: source
                        .map(|source| source.source_transform)
                        .map(transform)
                        .unwrap_or_else(|| transform(layer.transform)),
                    storage: self.layer_storage_budget(layer.id).ok(),
                    channels: layer
                        .channels
                        .iter()
                        .enumerate()
                        .map(|(source_index, state)| ChannelSummary {
                            source_index,
                            label: metadata
                                .and_then(|metadata| metadata.omero.as_ref())
                                .and_then(|omero| omero.channels.get(source_index))
                                .and_then(|channel| channel.label.as_deref())
                                .map(str::trim)
                                .filter(|label| !label.is_empty())
                                .map(str::to_owned),
                            enabled: state.enabled,
                            color_srgb: state.color_srgb,
                            window_start: state.window.start,
                            window_end: state.window.end,
                            opacity: state.opacity,
                            inverted: state.inverted,
                        })
                        .collect(),
                }
            })
            .collect()
    }

    /// What one image layer's storage permits, from array metadata alone (no chunk is read):
    /// every pyramid level's shape and chunk (a shard counts as the chunk), judged against the
    /// GPU page and the 2D per-view decode budget. See [`crate::render_budget`].
    pub fn layer_storage_budget(&self, layer_id: LayerId) -> Result<StorageBudget, SessionError> {
        self.layer_storage(layer_id).map(|(_, budget)| budget)
    }

    /// [`Self::layer_storage_budget`] with the per-level geometry it was decided from, finest
    /// first, for a caller that words its own refusal (the 2D per-view guard).
    pub fn layer_storage(
        &self,
        layer_id: LayerId,
    ) -> Result<(Vec<LevelGeometry>, StorageBudget), SessionError> {
        let (root, metadata) = self.layer_dataset(layer_id)?;
        let level_count = metadata
            .multiscales
            .first()
            .map(|multiscale| multiscale.datasets.len())
            .unwrap_or(0);
        let sources = (0..level_count as u32)
            .map(|level| LocalOmeZarrSource::for_level(root, metadata, level))
            .collect::<Result<Vec<_>, _>>()?;
        let levels = sources
            .iter()
            .map(|source| LevelGeometry {
                shape_xyz: std::array::from_fn(|axis| source.spatial_shape(axis)),
                chunk_xyz: std::array::from_fn(|axis| source.spatial_chunk_shape(axis)),
            })
            .collect::<Vec<_>>();
        let level0 = sources
            .first()
            .ok_or_else(|| SessionError::LayerSource("dataset declares no levels".into()))?;
        let channels = self
            .scene
            .layer(layer_id)
            .map(|layer| {
                layer
                    .channels
                    .iter()
                    .filter(|channel| channel.enabled)
                    .count()
            })
            .unwrap_or(1);
        let budget = assess_storage(
            &levels,
            &level0.dtype,
            portable_dtype_width(&level0.dtype)? as u64,
            channels as u32,
        )
        .ok_or_else(|| SessionError::LayerSource("dataset declares no levels".into()))?;
        Ok((levels, budget))
    }

    /// The reason no 3D route can draw the visible layers, if there is one: some layer's chunks
    /// exceed a GPU page at every level. Every route would fail on it, so callers report this
    /// instead of trying them in turn.
    pub fn three_d_unrenderable(&self) -> Option<String> {
        let requests = self
            .local_layer_render_requests(LayerRenderLimits::new(4, 4))
            .ok()?;
        let several = requests.len() > 1;
        requests.iter().find_map(|request| {
            let error = self
                .layer_storage_budget(request.layer.layer_id)
                .ok()?
                .three_d_error?;
            Some(if several {
                let name = self
                    .scene
                    .layer(request.layer.layer_id)
                    .map(|layer| layer.name.clone())
                    .unwrap_or_default();
                format!("{error} (layer {name})")
            } else {
                error
            })
        })
    }

    /// Show or hide one image layer. A hidden layer leaves every render plan (and with it the
    /// 3D storage refusal); with every image layer hidden the 3D routes draw an empty frame of
    /// the same camera geometry and the 2D routes draw blank slices, so overlays (annotations,
    /// detections) are shown on their own.
    pub fn set_layer_visible(
        &mut self,
        layer_id: LayerId,
        visible: bool,
    ) -> Result<(), SessionError> {
        let layer = self.scene.layer_mut(layer_id).ok_or_else(|| {
            SessionError::LayerSource(format!("scene has no layer {}", layer_id.0))
        })?;
        if layer.kind != newvolim_scene::LayerKind::Image {
            return Err(SessionError::LayerSource(format!(
                "layer {} is not an image layer",
                layer_id.0
            )));
        }
        layer.visible = visible;
        Ok(())
    }

    /// Remove one added image instance. The primary image is the coordinate/navigation anchor
    /// and cannot be removed from its own dataset session.
    pub fn remove_image_layer(&mut self, layer_id: LayerId) -> Result<(), SessionError> {
        if layer_id == LayerId(0) {
            return Err(SessionError::LayerSource(
                "the primary image cannot be removed from its dataset session".into(),
            ));
        }
        let layer = self.scene.layer(layer_id).ok_or_else(|| {
            SessionError::LayerSource(format!("scene has no layer {}", layer_id.0))
        })?;
        if layer.kind != newvolim_scene::LayerKind::Image {
            return Err(SessionError::LayerSource(format!(
                "layer {} is not an image layer",
                layer_id.0
            )));
        }
        self.scene.remove_layer(layer_id);
        self.layer_sources.remove(&layer_id);
        self.layer_datasets.remove(&layer_id);
        Ok(())
    }

    /// Move an image one position in image compositing order. Non-image scene overlays retain
    /// their own ordering and identity.
    pub fn move_image_layer(
        &mut self,
        layer_id: LayerId,
        direction: i8,
    ) -> Result<(), SessionError> {
        if !matches!(direction, -1 | 1) {
            return Err(SessionError::LayerSource(
                "image layer direction must be -1 or 1".into(),
            ));
        }
        let images = self
            .scene
            .layers()
            .iter()
            .filter(|layer| layer.kind == newvolim_scene::LayerKind::Image)
            .map(|layer| layer.id)
            .collect::<Vec<_>>();
        let index = images
            .iter()
            .position(|id| *id == layer_id)
            .ok_or_else(|| {
                SessionError::LayerSource(format!("scene has no image layer {}", layer_id.0))
            })?;
        let other = if direction < 0 {
            index.checked_sub(1)
        } else {
            (index + 1 < images.len()).then_some(index + 1)
        };
        if let Some(other) = other {
            self.scene
                .swap_layers(layer_id, images[other])
                .map_err(|error| SessionError::LayerSource(error.to_string()))?;
        }
        Ok(())
    }

    /// Apply a presentation translation while preserving the dataset's authored scale. The
    /// source transform remains in the summary, making Reset exact and preventing cumulative
    /// rounding drift.
    pub fn set_image_layer_translation(
        &mut self,
        layer_id: LayerId,
        translation: [f64; 3],
    ) -> Result<(), SessionError> {
        let layer = self.scene.layer_mut(layer_id).ok_or_else(|| {
            SessionError::LayerSource(format!("scene has no layer {}", layer_id.0))
        })?;
        if layer.kind != newvolim_scene::LayerKind::Image {
            return Err(SessionError::LayerSource(format!(
                "layer {} is not an image layer",
                layer_id.0
            )));
        }
        layer.transform = LayerTransform::new(layer.transform.scale, translation)
            .map_err(|error| SessionError::LayerSource(error.to_string()))?;
        Ok(())
    }

    /// Apply proper physical placement after the immutable source calibration.
    /// Unlike the legacy translation setter, this never rewrites the authored origin.
    pub fn set_image_layer_placement(
        &mut self,
        layer_id: LayerId,
        placement: newvolim_scene::RigidPlacement,
    ) -> Result<(), SessionError> {
        let placement = placement.validated().map_err(SessionError::LayerSource)?;
        let layer = self.scene.layer(layer_id).ok_or_else(|| {
            SessionError::LayerSource(format!("scene has no layer {}", layer_id.0))
        })?;
        if layer.kind != newvolim_scene::LayerKind::Image {
            return Err(SessionError::LayerSource(format!(
                "layer {} is not an image layer",
                layer_id.0
            )));
        }
        let authored = self
            .layer_datasets
            .get(&layer_id)
            .map(|s| s.source_transform)
            .unwrap_or(layer.transform);
        let transformed = authored
            .with_placement(placement)
            .map_err(|e| SessionError::LayerSource(e.to_string()))?;
        self.scene
            .layer_mut(layer_id)
            .expect("validated image layer")
            .transform = transformed;
        Ok(())
    }

    /// Whether any image layer is visible with at least one enabled channel: when none is,
    /// renderers draw overlays alone. A layer whose channels are all disabled contributes
    /// nothing to a render plan, so it counts as hidden here.
    pub fn has_visible_image_layer(&self) -> bool {
        self.scene.layers().iter().any(|layer| {
            layer.kind == newvolim_scene::LayerKind::Image
                && layer.visible
                && self
                    .layer_datasets
                    .get(&layer.id)
                    .is_none_or(|dataset| dataset.time_visible)
                && layer.channels.iter().any(|channel| channel.enabled)
        })
    }

    /// The narrow scene shape Palace's native scalar-volume raycaster can reproduce without
    /// flattening ROZT scene semantics. The server uses this as a capability check, never as a
    /// heuristic fallback. Up to four volume channels (and one timepoint) may come from multiple
    /// image roots with independent proper-rigid placements; Palace samples them in one physical
    /// ray march rather than blending completed images. Their source pyramids must still have the
    /// same geometry so one conservative LOD can be selected across all sources. A lone channel
    /// may instead be an isosurface.
    pub fn palace_native_scalar_channels(&self) -> Option<Vec<PalaceNativeScalarChannel>> {
        let images = self.scene.layers().iter().filter(|layer| {
            layer.kind == newvolim_scene::LayerKind::Image
                && layer.visible
                && self
                    .layer_datasets
                    .get(&layer.id)
                    .is_none_or(|dataset| dataset.time_visible)
                && layer.channels.iter().any(|channel| channel.enabled)
        });
        // Palace fits its camera around a zero-origin physical box. The scene renderer instead
        // carries authored NGFF origins and applies placement afterwards. Express the selected
        // source in the reference image's zero-origin camera frame so those two conventions are
        // exactly equivalent without resampling any voxels.
        let reference_translation = self.portable_level_transform(0).ok()?.translation;
        let mut selected = Vec::new();
        let mut geometry = None;
        for layer in images {
            let dataset = self.layer_datasets.get(&layer.id)?;
            let source = self.layer_sources.get(&layer.id)?;
            if source.spatial_axes_xyz.contains(&VIRTUAL_SPATIAL_AXIS) {
                return None;
            }
            let scalar_axes = [source.channel_axis, source.time_axis]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>();
            let remaining = (0..source.axes.len() as u32)
                .filter(|axis| !scalar_axes.contains(axis))
                .collect::<Vec<_>>();
            if scalar_axes.len() + 3 != source.axes.len()
                || scalar_axes.iter().any(|axis| {
                    source
                        .spatial_axes_xyz
                        .iter()
                        .any(|spatial| spatial == axis)
                })
                || remaining
                    != [
                        source.spatial_axes_xyz[2],
                        source.spatial_axes_xyz[1],
                        source.spatial_axes_xyz[0],
                    ]
            {
                return None;
            }
            let placed_source_origin = layer
                .transform
                .placement
                .transform_point(layer.transform.translation);
            let placement = newvolim_scene::RigidPlacement::new(
                layer.transform.placement.rotation_xyzw,
                std::array::from_fn(|axis| {
                    placed_source_origin[axis] - reference_translation[axis]
                }),
            )
            .ok()?;
            let source_shape: [u64; 3] = std::array::from_fn(|axis| source.spatial_shape(axis));
            let source_geometry = (source_shape, dataset.metadata.multiscales.clone());
            if geometry
                .as_ref()
                .is_some_and(|existing| existing != &source_geometry)
            {
                return None;
            }
            geometry = Some(source_geometry);
            for (source_index, channel) in layer
                .channels
                .iter()
                .enumerate()
                .filter(|(_, channel)| channel.enabled)
            {
                selected.push(PalaceNativeScalarChannel {
                    root: dataset.root.clone(),
                    source_index: source_index.try_into().ok()?,
                    channel: channel.clone(),
                    placement,
                    source_revision: dataset.source_revision.clone(),
                    opacity_reference_scale: self.depth_scale.get(),
                    timepoint: source.timepoint,
                    channel_axis: source.channel_axis,
                    time_axis: source.time_axis,
                    spatial_axes_xyz: source.spatial_axes_xyz,
                });
                if selected.len() > 4 {
                    return None;
                }
            }
        }
        if selected.is_empty()
            || (selected.len() >= 2
                && selected.iter().any(|channel| {
                    channel.channel.volume_mode != newvolim_scene::ChannelVolumeMode::Volume
                }))
        {
            return None;
        }
        Some(selected)
    }

    pub fn palace_native_scalar_channel(&self) -> Option<PalaceNativeScalarChannel> {
        let mut channels = self.palace_native_scalar_channels()?;
        (channels.len() == 1).then(|| channels.remove(0))
    }

    /// Replace one channel's transfer state. The next render plan reads the scene, so every
    /// route — demand-driven, static, orthogonal — picks the change up on its next frame.
    ///
    /// Every channel of a layer may be disabled. A layer with no enabled channel is dropped
    /// from the render plan exactly like a hidden layer, and `has_visible_image_layer` counts
    /// it as hidden, so with nothing left to draw every route takes its empty-frame/blank-slice
    /// path instead of keeping the last channel on screen.
    pub fn set_channel_state(
        &mut self,
        layer_id: LayerId,
        channel: usize,
        state: ChannelState,
    ) -> Result<(), SessionError> {
        self.set_channel_state_inner(layer_id, channel, state, true)
    }

    /// Replace channel state for a display-neutral source manifest. Raw 2D clients composite
    /// channels in repeated WebGL draw calls and therefore do not share Palace's four-channel
    /// binding limit. This remains crate-private so ordinary renderer state cannot bypass the
    /// volume admission contract.
    pub(crate) fn set_source_manifest_channel_state(
        &mut self,
        layer_id: LayerId,
        channel: usize,
        state: ChannelState,
    ) -> Result<(), SessionError> {
        self.set_channel_state_inner(layer_id, channel, state, false)
    }

    fn set_channel_state_inner(
        &mut self,
        layer_id: LayerId,
        channel: usize,
        state: ChannelState,
        enforce_renderer_limit: bool,
    ) -> Result<(), SessionError> {
        ChannelWindow::new(state.window.start, state.window.end)
            .map_err(|error| SessionError::LayerSource(format!("channel window: {error:?}")))?;
        if !state.opacity.is_finite() || !(0.0..=1.0).contains(&state.opacity) {
            return Err(SessionError::LayerSource(format!(
                "channel opacity {} is outside [0, 1]",
                state.opacity
            )));
        }
        let enabled_elsewhere = self
            .scene
            .layers()
            .iter()
            .flat_map(|layer| {
                layer
                    .channels
                    .iter()
                    .enumerate()
                    .map(move |(index, state)| (layer.id, index, state))
            })
            .filter(|(id, index, current)| {
                !(*id == layer_id && *index == channel) && current.enabled
            })
            .count();
        if enforce_renderer_limit && state.enabled && enabled_elsewhere >= 4 {
            return Err(SessionError::LayerSource(
                "four image channels are already enabled; disable one before enabling another"
                    .into(),
            ));
        }
        let layer = self.scene.layer_mut(layer_id).ok_or_else(|| {
            SessionError::LayerSource(format!("scene has no layer {}", layer_id.0))
        })?;
        if layer.kind != newvolim_scene::LayerKind::Image {
            return Err(SessionError::LayerSource(format!(
                "layer {} is not an image layer",
                layer_id.0
            )));
        }
        if channel >= layer.channels.len() {
            return Err(SessionError::LayerSource(format!(
                "layer {} has {} channels, so channel {channel} does not exist",
                layer_id.0,
                layer.channels.len()
            )));
        }
        layer.channels[channel] = state;
        Ok(())
    }

    /// Atomically replace the complete display state of every loaded image instance.
    ///
    /// Bookmarks can exchange enabled channels between images. Applying those channels one at a
    /// time would transiently exceed the four-page renderer bound and could leave half a scene
    /// applied after an error. This validates the complete, identity-keyed request and commits a
    /// session clone only after every visibility, placement and channel edit succeeds.
    pub fn apply_image_display_states(
        &mut self,
        states: &[ImageInstanceDisplayState],
    ) -> Result<(), SessionError> {
        let image_layers = self
            .scene
            .layers()
            .iter()
            .filter(|layer| layer.kind == newvolim_scene::LayerKind::Image)
            .map(|layer| layer.id)
            .collect::<Vec<_>>();
        if states.len() != image_layers.len() {
            return Err(SessionError::LayerSource(format!(
                "display state names {} image instances, but the scene has {}",
                states.len(),
                image_layers.len()
            )));
        }
        let by_instance = image_layers
            .iter()
            .map(|layer_id| {
                self.layer_datasets
                    .get(layer_id)
                    .map(|source| (source.instance_id.as_str(), *layer_id))
                    .ok_or_else(|| {
                        SessionError::LayerSource(format!(
                            "image layer {} has no source identity",
                            layer_id.0
                        ))
                    })
            })
            .collect::<Result<HashMap<_, _>, _>>()?;
        let mut seen = std::collections::HashSet::new();
        let mut enabled = 0_usize;
        for state in states {
            if state.instance_id.trim().is_empty() || !seen.insert(state.instance_id.as_str()) {
                return Err(SessionError::LayerSource(format!(
                    "duplicate or empty image instance ID `{}`",
                    state.instance_id
                )));
            }
            let layer_id = by_instance.get(state.instance_id.as_str()).ok_or_else(|| {
                SessionError::LayerSource(format!(
                    "scene has no image instance `{}`",
                    state.instance_id
                ))
            })?;
            let layer = self
                .scene
                .layer(*layer_id)
                .expect("indexed image layer exists");
            if state.channels.len() != layer.channels.len() {
                return Err(SessionError::LayerSource(format!(
                    "image instance `{}` has {} channels, not {}",
                    state.instance_id,
                    layer.channels.len(),
                    state.channels.len()
                )));
            }
            let mut channel_indexes = std::collections::HashSet::new();
            for channel in &state.channels {
                if channel.source_index >= layer.channels.len()
                    || !channel_indexes.insert(channel.source_index)
                {
                    return Err(SessionError::LayerSource(format!(
                        "image instance `{}` has a duplicate or invalid channel index {}",
                        state.instance_id, channel.source_index
                    )));
                }
                ChannelWindow::new(channel.window[0], channel.window[1]).map_err(|error| {
                    SessionError::LayerSource(format!("channel window: {error:?}"))
                })?;
                if !channel.opacity.is_finite() || !(0.0..=1.0).contains(&channel.opacity) {
                    return Err(SessionError::LayerSource(format!(
                        "channel opacity {} is outside [0, 1]",
                        channel.opacity
                    )));
                }
                enabled += usize::from(channel.enabled);
            }
        }
        if seen.len() != by_instance.len() {
            return Err(SessionError::LayerSource(
                "display state does not name every loaded image instance".into(),
            ));
        }
        if enabled > 4 {
            return Err(SessionError::LayerSource(format!(
                "display state enables {enabled} image channels; at most four fit the renderer"
            )));
        }

        let mut next = self.clone();
        // Disable first so exchanging channels across images never observes a transient fifth.
        for layer_id in &image_layers {
            let channel_count = next
                .scene
                .layer(*layer_id)
                .expect("validated image layer exists")
                .channels
                .len();
            for index in 0..channel_count {
                let mut channel = next
                    .scene
                    .layer(*layer_id)
                    .expect("validated image layer exists")
                    .channels[index]
                    .clone();
                channel.enabled = false;
                next.set_channel_state(*layer_id, index, channel)?;
            }
        }
        for state in states {
            let layer_id = *by_instance
                .get(state.instance_id.as_str())
                .expect("validated instance exists");
            next.set_layer_visible(layer_id, state.visible)?;
            if let Some(placement) = state.placement {
                next.set_image_layer_placement(layer_id, placement)?;
            } else {
                next.set_image_layer_translation(layer_id, state.translation_xyz)?;
            }
            for desired in &state.channels {
                let mut channel = next
                    .scene
                    .layer(layer_id)
                    .expect("validated image layer exists")
                    .channels[desired.source_index]
                    .clone();
                channel.enabled = desired.enabled;
                channel.color_srgb = desired.color_srgb;
                channel.window = ChannelWindow::new(desired.window[0], desired.window[1])
                    .expect("window was validated");
                channel.opacity = desired.opacity;
                channel.inverted = desired.inverted;
                next.set_channel_state(layer_id, desired.source_index, channel)?;
            }
        }
        *self = next;
        Ok(())
    }

    /// Retain exactly one image channel and render it as an isosurface.  This is used by the
    /// landmark picker so its first-opacity depth means the selected scientific surface rather
    /// than whichever translucent channel happened to accumulate first in the display recipe.
    pub fn retain_isosurface_target(
        &mut self,
        layer_id: LayerId,
        channel: usize,
        value: f32,
    ) -> Result<(), SessionError> {
        if !value.is_finite() {
            return Err(SessionError::LayerSource(
                "isosurface value must be finite".into(),
            ));
        }
        let mut found = false;
        let image_layers = self
            .scene
            .layers()
            .iter()
            .filter(|layer| layer.kind == newvolim_scene::LayerKind::Image)
            .map(|layer| layer.id)
            .collect::<Vec<_>>();
        for id in image_layers {
            let layer = self.scene.layer_mut(id).expect("image layer still exists");
            layer.visible = layer.id == layer_id;
            for (index, state) in layer.channels.iter_mut().enumerate() {
                let target = layer.id == layer_id && index == channel;
                state.enabled = target;
                if target {
                    state.volume_mode = newvolim_scene::ChannelVolumeMode::Isosurface;
                    state.isosurface_value = value;
                    state.opacity = 1.0;
                    found = true;
                }
            }
        }
        if found {
            Ok(())
        } else {
            Err(SessionError::LayerSource(format!(
                "scene has no image layer {} channel {channel}",
                layer_id.0
            )))
        }
    }

    /// Clamp an untrusted UI/IPC crosshair to the opened level-zero array. This keeps the
    /// desktop and remote render paths aligned: pane clicks select a voxel, while direct IPC
    /// callers cannot turn an oversized coordinate into an invalid slice request.
    pub fn clamp_crosshair_xyz(&self, requested: [u32; 3]) -> Result<[u32; 3], SessionError> {
        let shape = self.voxel_shape_xyz.ok_or_else(|| {
            SessionError::Annotation(
                "opened OME-Zarr dataset has no usable level-zero X/Y/Z array shape".into(),
            )
        })?;
        let clamp_axis = |axis: usize| {
            let maximum = shape[axis].checked_sub(1).ok_or_else(|| {
                SessionError::Annotation("level-zero array has an empty spatial axis".into())
            })?;
            u32::try_from(u64::from(requested[axis]).min(maximum)).map_err(|_| {
                SessionError::Annotation(
                    "level-zero array extent cannot be represented by the slice API".into(),
                )
            })
        };
        Ok([clamp_axis(0)?, clamp_axis(1)?, clamp_axis(2)?])
    }

    /// Physical horizontal-to-vertical aspect ratios for the linked XY, XZ, and YZ panes.
    /// A non-axis-aligned or incomplete NGFF transform deliberately falls back to square pixels:
    /// the legacy Palace slice route remains usable while the portable route is restricted to
    /// its explicitly axis-aligned admission contract.
    pub fn orthogonal_physical_aspect_ratios(&self) -> [f64; 3] {
        let Some(multiscale) = self
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.multiscales.first())
        else {
            return [1.0; 3];
        };
        let Ok(transform) = portable_axis_aligned_transform(multiscale, 0) else {
            return [1.0; 3];
        };
        let spacing = transform.scale.map(f64::abs);
        let Some(shape) = self.voxel_shape_xyz else {
            return [1.0; 3];
        };
        let ratio = |horizontal: usize, vertical: usize| {
            let horizontal_extent = spacing[horizontal] * shape[horizontal] as f64;
            let vertical_extent = spacing[vertical] * shape[vertical] as f64;
            (horizontal_extent.is_finite()
                && vertical_extent.is_finite()
                && horizontal_extent > 0.0
                && vertical_extent > 0.0)
                .then_some(horizontal_extent / vertical_extent)
                .filter(|value| value.is_finite() && *value > 0.0)
                .unwrap_or(1.0)
        };
        [ratio(0, 1), ratio(0, 2), ratio(1, 2)]
    }

    pub fn annotations(&self) -> &[Annotation] {
        self.scene.annotations()
    }

    pub fn annotation_overlays(&self) -> &[AnnotationOverlay] {
        &self.annotation_overlays
    }

    pub fn world_graph_annotations(&self) -> Option<&palace_frame::NativeWorldAnnotationPacket> {
        self.world_graph_annotations.as_ref()
    }

    /// Whether any annotation still needs camera-dependent CPU projection. Trace-graph points
    /// and segments live in `world_graph_annotations` and are projected/clipped by the GPU.
    pub fn has_projected_annotation_fallback(&self) -> bool {
        self.annotations()
            .iter()
            .any(|annotation| self.graph_volume_mode(annotation.id).is_none())
    }

    /// Copy a revision-keyed, already validated annotation binding without rebuilding geometry.
    /// Image layers and camera/display state remain owned by `self`; only the annotation lane and
    /// its derived immutable packets are shared.
    pub fn install_prepared_annotation_binding(&mut self, prepared: &LocalSession) {
        self.scene
            .replace_annotations_shared(prepared.scene.shared_annotations());
        self.next_annotation_id = prepared.next_annotation_id;
        self.landmark_annotation_ids = prepared.landmark_annotation_ids.clone();
        self.graph_volume_modes = prepared.graph_volume_modes.clone();
        self.source_annotation_ids = prepared.source_annotation_ids.clone();
        self.instance_annotation_owners = prepared.instance_annotation_owners.clone();
        self.annotation_overlays = prepared.annotation_overlays.clone();
        self.world_graph_annotations = prepared.world_graph_annotations.clone();
        self.portable_world_annotations = prepared.portable_world_annotations.clone();
    }

    fn refresh_annotation_overlays(&mut self) {
        const STYLE: OverlayStyle = OverlayStyle {
            point_radius: 0.5,
            line_radius: 0.25,
        };
        self.annotation_overlays = Arc::new(
            self.scene
                .annotations()
                .iter()
                .map(|annotation| annotation_overlay(annotation, STYLE))
                .collect(),
        );
        self.world_graph_annotations = self.build_world_graph_annotations();
        self.portable_world_annotations = self.build_portable_world_annotations();
    }

    /// Marker/mask compatibility path keeps their established before-annotation ordering.
    pub fn with_deferred_portable_annotations(&self) -> Self {
        let mut result = self.clone();
        result.defer_portable_annotation_fusion = true;
        result
    }
    pub fn portable_annotation_fusion_enabled(&self) -> bool {
        !self.defer_portable_annotation_fusion
    }

    pub fn with_prepared_scene_overlay(
        &self,
        packet: palace_core::gpu::scene_overlay::SceneOverlayPacket,
    ) -> Self {
        let mut result = self.clone();
        result.prepared_scene_overlay = Some(Arc::new(packet));
        result
    }
    pub fn prepared_scene_overlay(
        &self,
    ) -> Option<&palace_core::gpu::scene_overlay::SceneOverlayPacket> {
        self.prepared_scene_overlay.as_deref()
    }

    pub fn portable_world_annotations(
        &self,
    ) -> Option<&palace_core::gpu::world_annotation::WorldAnnotationPacket> {
        self.portable_world_annotations.as_ref()
    }

    fn build_portable_world_annotations(
        &self,
    ) -> Option<palace_core::gpu::world_annotation::WorldAnnotationPacket> {
        use palace_core::gpu::world_annotation::{
            WorldAnnotationPacket, LANDMARK_GLYPH, SHOW_THROUGH_VOLUME,
        };
        static NEXT_REVISION: AtomicU64 = AtomicU64::new(1);
        let calibration = self.portable_level_transform(0).ok()?;
        let spacing = self.portable_level_spacings().ok()?.into_iter().next()?;
        let physical = |position| {
            let [x, y, z] = calibration.world_to_voxel(position);
            [
                z as f32 * spacing[2],
                y as f32 * spacing[1],
                x as f32 * spacing[0],
            ]
        };
        let mut words = Vec::new();
        for (annotation, overlay) in self
            .annotations()
            .iter()
            .zip(self.annotation_overlays.iter())
        {
            let id = u32::try_from(annotation.id.0.checked_add(1)?).ok()?;
            let show = self.graph_volume_mode(annotation.id) == Some(true)
                || annotation.label.starts_with("\0rozt-object:");
            for primitive in &overlay.primitives {
                let (kind, color, radius, a, b, c) = match *primitive {
                    OverlayPrimitive::Point {
                        center,
                        radius,
                        color_srgb,
                    } => (1, color_srgb, radius, center, center, center),
                    OverlayPrimitive::Segment {
                        start,
                        end,
                        radius,
                        color_srgb,
                    } => (2, color_srgb, radius, start, end, end),
                    OverlayPrimitive::Triangle {
                        vertices: [a, b, c],
                        color_srgb,
                    } => (3, color_srgb, 0., a, b, c),
                };
                let flags = kind
                    | if show { SHOW_THROUGH_VOLUME } else { 0 }
                    | if kind == 1 && self.is_landmark_annotation(annotation.id) {
                        LANDMARK_GLYPH
                    } else {
                        0
                    };
                let color = u32::from_be_bytes([
                    ((1. - annotation.opacity) * 255.).round() as u8,
                    color[0],
                    color[1],
                    color[2],
                ]);
                words.extend([flags, id, color, radius.to_bits()]);
                words.extend([a, b, c].into_iter().flat_map(physical).map(f32::to_bits));
            }
        }
        if words.is_empty() {
            return None;
        }
        WorldAnnotationPacket::new(NEXT_REVISION.fetch_add(1, Ordering::Relaxed), words.into()).ok()
    }

    fn build_world_graph_annotations(&self) -> Option<palace_frame::NativeWorldAnnotationPacket> {
        static NEXT_CACHE_ID: AtomicU64 = AtomicU64::new(1);
        let spacing = self.portable_level_spacings().ok()?.into_iter().next()?;
        let spacing_zyx = [spacing[2], spacing[1], spacing[0]];
        let physical_zyx = |position: [f64; 3]| {
            let [x, y, z] = self.physical_point_voxel_xyz_f64(position).ok()?;
            Some([
                z as f32 * spacing_zyx[0],
                y as f32 * spacing_zyx[1],
                x as f32 * spacing_zyx[2],
            ])
        };
        let mut words = Vec::new();
        let mut count = 0_u32;
        for (annotation, overlay) in self
            .annotations()
            .iter()
            .zip(self.annotation_overlays.iter())
        {
            let Some(show_through) = self.graph_volume_mode(annotation.id) else {
                continue;
            };
            let renderer_id = annotation
                .id
                .0
                .checked_add(1)
                .and_then(|id| u32::try_from(id).ok())?;
            let transparency = ((1.0 - annotation.opacity) * 255.0).round() as u8;
            for primitive in &overlay.primitives {
                let (kind, color, radius, a, b) = match *primitive {
                    OverlayPrimitive::Point {
                        center, color_srgb, ..
                    } => (1_u32, color_srgb, 1.5_f32, center, center),
                    OverlayPrimitive::Segment {
                        start,
                        end,
                        color_srgb,
                        ..
                    } => (2_u32, color_srgb, 1.0_f32, start, end),
                    // Typed trace graphs expand only to points and segments. Other physical
                    // annotations remain on the projected fallback path.
                    OverlayPrimitive::Triangle { .. } => continue,
                };
                let a = physical_zyx(a)?;
                let b = physical_zyx(b)?;
                let flags = kind | if show_through { 1_u32 << 31 } else { 0 };
                let color = u32::from_be_bytes([transparency, color[0], color[1], color[2]]);
                words.extend([
                    flags,
                    renderer_id,
                    color,
                    radius.to_bits(),
                    a[0].to_bits(),
                    a[1].to_bits(),
                    a[2].to_bits(),
                    b[0].to_bits(),
                    b[1].to_bits(),
                    b[2].to_bits(),
                    b[0].to_bits(),
                    b[1].to_bits(),
                    b[2].to_bits(),
                ]);
                count = count.checked_add(1)?;
            }
        }
        (count > 0).then(|| palace_frame::NativeWorldAnnotationPacket {
            cache_id: NEXT_CACHE_ID.fetch_add(1, Ordering::Relaxed),
            primitive_count: count,
            words: words.into(),
        })
    }

    /// Attach server-owned physical meshes in a reserved, JS-exact ID namespace.
    /// QuPath synchronization preserves these objects independently of its display copy.
    pub fn set_registered_surfaces(
        &mut self,
        annotations: Vec<Annotation>,
    ) -> Result<(), SessionError> {
        let mut next_annotations = self
            .scene
            .annotations()
            .iter()
            .filter(|annotation| annotation.id.0 < (1_u64 << 31))
            .cloned()
            .collect::<Vec<_>>();
        next_annotations.reserve(annotations.len());
        for item in annotations {
            if item.id.0 < (1_u64 << 31)
                || item.id.0 >= ((1_u64 << 32) - 1)
                || !matches!(item.geometry, AnnotationGeometry::TriangleMesh { .. })
            {
                return Err(SessionError::Annotation(
                    "invalid registered surface ID/geometry".into(),
                ));
            }
            item.geometry
                .validate()
                .map_err(|e| SessionError::Annotation(e.to_string()))?;
            next_annotations.push(item);
        }
        self.scene
            .replace_annotations(next_annotations)
            .map_err(|e| SessionError::Annotation(e.to_string()))?;
        self.refresh_annotation_overlays();
        Ok(())
    }

    /// Project QuPath's level-zero XY annotations into this session's physical scene. The
    /// browser editor keeps QuPath GeoJSON as the authority; the scene is the 3D display copy.
    pub fn set_qupath_annotations(
        &mut self,
        items: &[QuPathAnnotation],
    ) -> Result<(), SessionError> {
        let mut next_annotations = self
            .scene
            .annotations()
            .iter()
            .filter(|annotation| annotation.id.0 >= (1_u64 << 31))
            .cloned()
            .collect::<Vec<_>>();
        self.landmark_annotation_ids = Arc::new(HashSet::new());
        self.graph_volume_modes = Arc::new(HashMap::new());
        self.source_annotation_ids = Arc::new(HashMap::new());
        self.instance_annotation_owners = Arc::new(HashMap::new());
        let mut next_id = 0_u64;
        for item in items {
            if let Some(newvolim_protocol::AnnotationSemantic::Graph(graph)) = &item.semantic {
                let geometries = newvolim_scene::trace_graph::physical_geometry(graph, |p| {
                    self.voxel_point_physical_f64(p).map_err(|e| e.to_string())
                })
                .map_err(SessionError::Annotation)?;
                for geometry in geometries {
                    if next_id >= (1_u64 << 31) {
                        return Err(SessionError::Annotation(
                            "trace display ID namespace exhausted".into(),
                        ));
                    }
                    let id = AnnotationId(next_id);
                    let converted = Annotation::new(
                        id,
                        item.display_name(),
                        geometry,
                        item.effective_color().unwrap_or([51, 230, 255]),
                    )
                    .map_err(|e| SessionError::Annotation(e.to_string()))?;
                    next_annotations.push(converted);
                    Arc::make_mut(&mut self.source_annotation_ids).insert(id, item.id);
                    Arc::make_mut(&mut self.graph_volume_modes)
                        .insert(id, graph.show_through_volume);
                    next_id += 1;
                }
                continue;
            }
            if let Some(newvolim_protocol::AnnotationSemantic::Landmark(landmark)) = &item.semantic
            {
                if !landmark.enabled {
                    continue;
                }
                let xyz = match landmark.position {
                    newvolim_protocol::LandmarkPosition::D2 { coordinates } => {
                        [coordinates[0], coordinates[1], 0.0]
                    }
                    newvolim_protocol::LandmarkPosition::D3 { coordinates } => coordinates,
                };
                let physical = match landmark.coordinate_system.space {
                    newvolim_protocol::LandmarkCoordinateSpace::LevelZeroVoxelCenter => {
                        self.voxel_point_physical_f64(xyz)?
                    }
                    newvolim_protocol::LandmarkCoordinateSpace::Physical => xyz,
                };
                let converted = Annotation::new(
                    AnnotationId(next_id),
                    item.display_name(),
                    AnnotationGeometry::Point(physical),
                    item.effective_color().unwrap_or([51, 230, 255]),
                )
                .map_err(|error| SessionError::Annotation(error.to_string()))?;
                next_annotations.push(converted);
                Arc::make_mut(&mut self.source_annotation_ids)
                    .insert(AnnotationId(next_id), item.id);
                Arc::make_mut(&mut self.landmark_annotation_ids).insert(AnnotationId(next_id));
                next_id = next_id
                    .checked_add(1)
                    .ok_or_else(|| SessionError::Annotation("annotation IDs exhausted".into()))?;
                continue;
            }
            let frame = item.orthogonal_plane.frame();
            let cut_axis = frame.cut.index();
            let shape_cut = self
                .voxel_shape_xyz
                .map(|shape| shape[cut_axis])
                .unwrap_or(0);
            if item.plane.z < 0 || item.plane.z as u64 >= shape_cut {
                continue;
            }
            let cut = item.plane.z as f64 + 0.5;
            let end_plane = (item.plane.z as u64 + item.z_extent as u64).min(shape_cut - 1);
            let end_cut = end_plane as f64 + 0.5;
            for geometry in std::iter::once(&item.geometry).chain(item.nucleus.iter()) {
                let mut display = self.qupath_scene_geometry(geometry, frame, cut)?;
                if end_cut > cut {
                    display.extend(self.qupath_scene_geometry(geometry, frame, end_cut)?);
                    display.extend(self.qupath_span_connectors(geometry, frame, cut, end_cut)?);
                }
                for geometry in display {
                    Arc::make_mut(&mut self.source_annotation_ids)
                        .insert(AnnotationId(next_id), item.id);
                    if next_id >= (1_u64 << 31) {
                        return Err(SessionError::Annotation(
                            "QuPath display ID namespace exhausted".into(),
                        ));
                    }
                    let converted = Annotation::new(
                        AnnotationId(next_id),
                        item.display_name(),
                        geometry,
                        item.effective_color().unwrap_or([51, 230, 255]),
                    )
                    .map_err(|error| SessionError::Annotation(error.to_string()))?;
                    next_annotations.push(converted);
                    next_id = next_id.checked_add(1).ok_or_else(|| {
                        SessionError::Annotation("annotation IDs exhausted".into())
                    })?;
                }
            }
        }
        self.scene
            .replace_annotations(next_annotations)
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        self.refresh_annotation_overlays();
        self.next_annotation_id = next_id;
        Ok(())
    }

    pub fn source_annotation_id(&self, id: AnnotationId) -> Option<u64> {
        self.source_annotation_ids.get(&id).copied()
    }

    pub fn instance_annotation_owners(
        &self,
    ) -> &HashMap<AnnotationId, newvolim_protocol::ImageAnnotationOwner> {
        &self.instance_annotation_owners
    }

    /// Replace only ephemeral source-annotation display records. Registered physical
    /// surfaces have a separate namespace and remain intact. Source stores are never edited.
    pub fn set_instance_annotation_display(
        &mut self,
        items: Vec<(
            Annotation,
            bool,
            Option<bool>,
            newvolim_protocol::ImageAnnotationOwner,
        )>,
    ) -> Result<(), SessionError> {
        let mut next_annotations = self
            .scene
            .annotations()
            .iter()
            .filter(|annotation| annotation.id.0 >= (1_u64 << 31))
            .cloned()
            .collect::<Vec<_>>();
        next_annotations.reserve(items.len());
        let mut landmarks = HashSet::new();
        let mut graph_modes = HashMap::new();
        let mut sources = HashMap::new();
        let mut owners = HashMap::new();
        for (index, (mut annotation, is_landmark, show_through_volume, owner)) in
            items.into_iter().enumerate()
        {
            if index as u64 >= (1u64 << 31) {
                return Err(SessionError::Annotation(
                    "instance annotation namespace exhausted".into(),
                ));
            }
            let id = AnnotationId(index as u64);
            annotation.id = id;
            annotation
                .geometry
                .validate()
                .map_err(|e| SessionError::Annotation(e.to_string()))?;
            sources.insert(id, owner.annotation_id);
            owners.insert(id, owner);
            if is_landmark {
                landmarks.insert(id);
            }
            if let Some(mode) = show_through_volume {
                graph_modes.insert(id, mode);
            }
            next_annotations.push(annotation);
        }
        self.scene
            .replace_annotations(next_annotations)
            .map_err(|e| SessionError::Annotation(e.to_string()))?;
        self.landmark_annotation_ids = Arc::new(landmarks);
        self.graph_volume_modes = Arc::new(graph_modes);
        self.source_annotation_ids = Arc::new(sources);
        self.instance_annotation_owners = Arc::new(owners);
        self.refresh_annotation_overlays();
        Ok(())
    }

    /// Whether a renderer annotation was created from a typed landmark observation.
    pub fn has_embedded_graph_annotations(&self) -> bool {
        self.graph_volume_modes.values().any(|mode| !mode)
    }

    pub fn graph_volume_mode(&self, id: AnnotationId) -> Option<bool> {
        self.graph_volume_modes.get(&id).copied()
    }

    pub fn is_landmark_annotation(&self, id: AnnotationId) -> bool {
        self.landmark_annotation_ids.contains(&id)
    }

    /// A Z-spanning QuPath shape becomes two planar end caps and vertical edges in the 3D
    /// overlay. A long freehand path uses sampled vertical edges to keep the projected packet
    /// bounded independently of the number of Z slices it covers.
    fn qupath_span_connectors(
        &self,
        geometry: &QuPathGeometry,
        frame: newvolim_protocol::PlaneFrame,
        cut0: f64,
        cut1: f64,
    ) -> Result<Vec<AnnotationGeometry>, SessionError> {
        let mut points = geometry.markers();
        for path in geometry.outlines() {
            let vertices = if path.len() > 1 && path.first() == path.last() {
                &path[..path.len() - 1]
            } else {
                &path[..]
            };
            if vertices.is_empty() {
                continue;
            }
            let stride = vertices.len().div_ceil(64);
            points.extend(vertices.iter().step_by(stride).copied());
        }
        points
            .into_iter()
            .map(|point| {
                Ok(AnnotationGeometry::Polyline(vec![
                    self.voxel_point_physical_f64(frame.plane_to_xyz(point, cut0))?,
                    self.voxel_point_physical_f64(frame.plane_to_xyz(point, cut1))?,
                ]))
            })
            .collect()
    }

    fn qupath_scene_geometry(
        &self,
        geometry: &QuPathGeometry,
        frame: newvolim_protocol::PlaneFrame,
        cut: f64,
    ) -> Result<Vec<AnnotationGeometry>, SessionError> {
        let physical =
            |point: [f64; 2]| self.voxel_point_physical_f64(frame.plane_to_xyz(point, cut));
        let line = |points: &[[f64; 2]]| {
            points
                .iter()
                .copied()
                .map(physical)
                .collect::<Result<Vec<_>, _>>()
        };
        let mut out = Vec::new();
        match geometry {
            QuPathGeometry::Point(point) => out.push(AnnotationGeometry::Point(physical(*point)?)),
            QuPathGeometry::MultiPoint(points) => {
                for point in points {
                    out.push(AnnotationGeometry::Point(physical(*point)?));
                }
            }
            QuPathGeometry::LineString(points) => {
                if points.len() >= 2 {
                    out.push(AnnotationGeometry::Polyline(line(points)?));
                }
            }
            QuPathGeometry::MultiLineString(lines) => {
                for points in lines {
                    if points.len() >= 2 {
                        out.push(AnnotationGeometry::Polyline(line(points)?));
                    }
                }
            }
            QuPathGeometry::Polygon(rings) => {
                for (index, ring) in rings.iter().enumerate() {
                    if ring.len() >= 3 {
                        let points = line(ring)?;
                        out.push(if index == 0 {
                            AnnotationGeometry::Polygon(points)
                        } else {
                            AnnotationGeometry::Polyline(points)
                        });
                    }
                }
            }
            QuPathGeometry::MultiPolygon(polygons) => {
                for rings in polygons {
                    out.extend(self.qupath_scene_geometry(
                        &QuPathGeometry::Polygon(rings.clone()),
                        frame,
                        cut,
                    )?);
                }
            }
        }
        Ok(out)
    }

    /// Map a continuous level-zero XYZ voxel coordinate through the declared NGFF transform.
    pub fn voxel_point_physical_f64(&self, voxel_xyz: [f64; 3]) -> Result<[f64; 3], SessionError> {
        let metadata = self
            .metadata
            .as_ref()
            .ok_or_else(|| SessionError::Annotation("open an OME-Zarr dataset first".into()))?;
        let multiscale = metadata
            .multiscales
            .first()
            .ok_or_else(|| SessionError::Annotation("dataset has no multiscale metadata".into()))?;
        let axis = |name: &str| {
            multiscale
                .axes
                .iter()
                .position(|axis| axis.name.eq_ignore_ascii_case(name))
        };
        let (x, y, z) = (
            axis("x")
                .ok_or_else(|| SessionError::Annotation("multiscale lacks an x axis".into()))?,
            axis("y")
                .ok_or_else(|| SessionError::Annotation("multiscale lacks a y axis".into()))?,
            axis("z"),
        );
        let mut point = vec![0.0; multiscale.axes.len()];
        point[x] = voxel_xyz[0];
        point[y] = voxel_xyz[1];
        if let Some(z) = z {
            point[z] = voxel_xyz[2];
        }
        let transformed = level_transform(multiscale, 0)
            .and_then(|transform| transform.apply(&point))
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        let physical_z = match z {
            Some(z) => transformed[z],
            None => {
                voxel_xyz[2]
                    * portable_axis_aligned_transform(multiscale, 0)
                        .map_err(|error| SessionError::Annotation(error.to_string()))?
                        .scale[2]
            }
        };
        Ok([transformed[x], transformed[y], physical_z])
    }

    /// Translate the session-owned scene state into the bounded request consumed by a local
    /// renderer.  The host owns this policy boundary so the webview cannot quietly select a
    /// different layer order or channel page from the persisted scene.
    pub fn layer_render_plan(
        &self,
        limits: LayerRenderLimits,
    ) -> Result<LayerRenderPlan, SessionError> {
        let mut scene = self.scene.clone();
        for (id, dataset) in &self.layer_datasets {
            if !dataset.time_visible {
                if let Some(layer) = scene.layer_mut(*id) {
                    layer.visible = false;
                }
            }
        }
        Ok(LayerRenderPlan::from_scene(&scene, limits)?)
    }

    /// Bind an existing image layer to level zero of the currently opened local OME-Zarr root.
    /// Callers that add another source must bind it explicitly; a layer ID alone never implies a
    /// filesystem path or channel-axis convention.
    pub fn bind_layer_to_open_dataset(&mut self, layer_id: LayerId) -> Result<(), SessionError> {
        let layer = self.scene.layer(layer_id).ok_or_else(|| {
            SessionError::LayerSource(format!("scene has no layer {}", layer_id.0))
        })?;
        if layer.kind != newvolim_scene::LayerKind::Image {
            return Err(SessionError::LayerSource(format!(
                "layer {} is not an image layer",
                layer_id.0
            )));
        }
        let root = self.dataset_root.as_ref().ok_or_else(|| {
            SessionError::LayerSource("open a local OME-Zarr dataset before binding a layer".into())
        })?;
        let metadata = self.metadata.as_ref().ok_or_else(|| {
            SessionError::LayerSource("opened dataset has no parsed metadata".into())
        })?;
        let source = LocalOmeZarrSource::level_zero(root, metadata)?;
        self.layer_sources.insert(layer_id, source);
        Ok(())
    }

    /// Produce renderer-ready image requests coupled to their authorized local OME-Zarr array.
    /// A selected C index is checked against the source's C axis here, after scene policy has
    /// selected visible/enabled content but before any renderer allocates or reads a chunk.
    pub fn local_layer_render_requests(
        &self,
        limits: LayerRenderLimits,
    ) -> Result<Vec<LocalLayerRenderRequest>, SessionError> {
        let plan = self.layer_render_plan(limits)?;
        plan.image_layers
            .into_iter()
            .map(|layer| {
                let source = self.layer_sources.get(&layer.layer_id).cloned().ok_or_else(|| {
                    SessionError::LayerSource(format!(
                        "image layer {} has no bound local OME-Zarr source",
                        layer.layer_id.0
                    ))
                })?;
                let channel_count = source
                    .channel_axis
                    .map(|axis| source.shape[axis as usize])
                    .unwrap_or(1);
                for channel in &layer.channels {
                    if u64::from(channel.source_index) >= channel_count {
                        return Err(SessionError::LayerSource(format!(
                            "image layer {} selected C={} but its source has {channel_count} channel(s)",
                            layer.layer_id.0, channel.source_index
                        )));
                    }
                }
                Ok(LocalLayerRenderRequest { layer, source })
            })
            .collect()
    }

    /// The same bound layer requests, but reading a chosen pyramid level.
    ///
    /// Level *selection* is a per-frame decision; re-admitting the layer is not.
    /// `prepare_portable_image_layer_at_level` takes `&mut self` and requires an empty scene, so
    /// driving a level switch through it would destroy the user's scene every frame. Nothing about
    /// a level is session state though: the source array and its physical transform are both pure
    /// functions of the dataset metadata and the level index, so a renderer can ask for a level
    /// without the session changing at all.
    ///
    /// The layer's own channel selection, transform authority and visibility are untouched; only
    /// the array being read moves.
    pub fn local_layer_render_requests_at_level(
        &self,
        limits: LayerRenderLimits,
        level: u32,
    ) -> Result<Vec<LocalLayerRenderRequest>, SessionError> {
        self.local_layer_render_requests(limits)?
            .into_iter()
            .map(|request| {
                let (root, metadata) = self.layer_dataset(request.layer.layer_id)?;
                let mut source = LocalOmeZarrSource::for_level(root, metadata, level)?;
                source.timepoint = request.source.timepoint;
                let channel_count = source
                    .channel_axis
                    .map(|axis| source.shape[axis as usize])
                    .unwrap_or(1);
                for channel in &request.layer.channels {
                    if u64::from(channel.source_index) >= channel_count {
                        return Err(SessionError::LayerSource(format!(
                            "image layer {} selected C={} but level {level} has {channel_count} channel(s)",
                            request.layer.layer_id.0, channel.source_index
                        )));
                    }
                }
                Ok(LocalLayerRenderRequest {
                    layer: request.layer,
                    source,
                })
            })
            .collect()
    }

    /// Resolve one immutable source channel without consulting its current display visibility or
    /// enabled state. Chunk transport is source-data access: toggling a channel in WebGL must not
    /// mutate the server scene merely to make that source readable.
    pub fn local_layer_source_request_at_level(
        &self,
        layer_id: LayerId,
        level: u32,
        source_index: u32,
    ) -> Result<LocalLayerRenderRequest, SessionError> {
        let layer = self.scene.layer(layer_id).ok_or_else(|| {
            SessionError::LayerSource(format!("scene has no layer {}", layer_id.0))
        })?;
        if layer.kind != newvolim_scene::LayerKind::Image {
            return Err(SessionError::LayerSource(format!(
                "layer {} is not an image layer",
                layer_id.0
            )));
        }
        let state = layer
            .channels
            .get(source_index as usize)
            .cloned()
            .ok_or_else(|| {
                SessionError::LayerSource(format!(
                    "image layer {} has no source channel {source_index}",
                    layer_id.0
                ))
            })?;
        let (root, metadata) = self.layer_dataset(layer_id)?;
        let mut source = LocalOmeZarrSource::for_level(root, metadata, level)?;
        source.timepoint = self
            .layer_sources
            .get(&layer_id)
            .map_or(0, |bound| bound.timepoint);
        let channel_count = source
            .channel_axis
            .map(|axis| source.shape[axis as usize])
            .unwrap_or(1);
        if u64::from(source_index) >= channel_count {
            return Err(SessionError::LayerSource(format!(
                "image layer {} selected C={source_index} but level {level} has {channel_count} channel(s)",
                layer_id.0
            )));
        }
        Ok(LocalLayerRenderRequest {
            layer: ImageLayerRenderRequest {
                layer_id,
                transform: layer.transform,
                channels: vec![SelectedChannel {
                    source_index,
                    state,
                }],
            },
            source,
        })
    }

    /// Render requests with one level per image layer, in plan order. A scene of layers at
    /// different spacings selects a different pyramid level per layer.
    pub fn local_layer_render_requests_at_levels(
        &self,
        limits: LayerRenderLimits,
        levels: &[u32],
    ) -> Result<Vec<LocalLayerRenderRequest>, SessionError> {
        let requests = self.local_layer_render_requests(limits)?;
        if requests.len() != levels.len() {
            return Err(SessionError::LayerSource(format!(
                "{} levels were given for {} image layers",
                levels.len(),
                requests.len()
            )));
        }
        requests
            .into_iter()
            .zip(levels)
            .map(|(request, &level)| {
                let (root, metadata) = self.layer_dataset(request.layer.layer_id)?;
                let mut source = LocalOmeZarrSource::for_level(root, metadata, level)?;
                source.timepoint = request.source.timepoint;
                let channel_count = source
                    .channel_axis
                    .map(|axis| source.shape[axis as usize])
                    .unwrap_or(1);
                for channel in &request.layer.channels {
                    if u64::from(channel.source_index) >= channel_count {
                        return Err(SessionError::LayerSource(format!(
                            "image layer {} selected C={} but level {level} has {channel_count} channel(s)",
                            request.layer.layer_id.0, channel.source_index
                        )));
                    }
                }
                Ok(LocalLayerRenderRequest {
                    layer: request.layer,
                    source,
                })
            })
            .collect()
    }

    /// One layer's chunk plan at its own level for the chunks its residency demanded.
    pub fn layer_chunk_plan_for_chunks_at_level(
        &self,
        limits: LayerRenderLimits,
        layer_id: LayerId,
        level: u32,
        chunks_xyz: &[[u64; 3]],
        max_chunk_addresses: usize,
    ) -> Result<LocalLayerChunkPlan, SessionError> {
        let requests = self.local_layer_render_requests(limits)?;
        let levels = requests
            .iter()
            .map(|request| {
                if request.layer.layer_id == layer_id {
                    level
                } else {
                    0
                }
            })
            .collect::<Vec<_>>();
        let request = self
            .local_layer_render_requests_at_levels(limits, &levels)?
            .into_iter()
            .find(|request| request.layer.layer_id == layer_id)
            .ok_or_else(|| {
                SessionError::LayerSource(format!("layer {} is not in the render plan", layer_id.0))
            })?;
        let mut plans =
            self.chunk_plan_for_chunks(vec![request], chunks_xyz, max_chunk_addresses)?;
        plans.pop().ok_or_else(|| {
            SessionError::LayerSource("layer chunk planning produced no plan".into())
        })
    }

    /// Plan an explicit chunk set against a chosen pyramid level.
    pub fn local_layer_chunk_plan_for_chunks_at_level(
        &self,
        limits: LayerRenderLimits,
        level: u32,
        chunks_xyz: &[[u64; 3]],
        max_chunk_addresses: usize,
    ) -> Result<Vec<LocalLayerChunkPlan>, SessionError> {
        self.chunk_plan_for_chunks(
            self.local_layer_render_requests_at_level(limits, level)?,
            chunks_xyz,
            max_chunk_addresses,
        )
    }

    /// The physical transform of one pyramid level, for a renderer choosing a level per frame.
    pub fn portable_level_transform(&self, level: u32) -> Result<LayerTransform, SessionError> {
        let metadata = self.metadata.as_ref().ok_or_else(|| {
            SessionError::LayerSource("opened dataset has no parsed metadata".into())
        })?;
        let multiscale = metadata.multiscales.first().ok_or_else(|| {
            SessionError::LayerSource("dataset has no multiscale metadata".into())
        })?;
        portable_axis_aligned_transform(multiscale, level as usize)
    }

    /// One image layer's transform at a pyramid level, from the dataset that layer reads.
    pub fn portable_layer_level_transform(
        &self,
        layer_id: LayerId,
        level: u32,
    ) -> Result<LayerTransform, SessionError> {
        let (_, metadata) = self.layer_dataset(layer_id)?;
        let multiscale = metadata.multiscales.first().ok_or_else(|| {
            SessionError::LayerSource("dataset has no multiscale metadata".into())
        })?;
        let mut transform = portable_axis_aligned_transform(multiscale, level as usize)?;
        if let Some(layer) = self.scene.layer(layer_id) {
            if let Some(source) = self.layer_datasets.get(&layer_id) {
                for d in 0..3 {
                    transform.scale[d] *= source.scene_unit_scale[d];
                    transform.translation[d] *= source.scene_unit_scale[d];
                }
                // Legacy translation edits changed the level-zero effective origin.
                // Carry that physical delta to every level without scaling it by LOD.
                for d in 0..3 {
                    transform.translation[d] +=
                        layer.transform.translation[d] - source.source_transform.translation[d];
                }
            }
            transform.placement = layer.transform.placement;
        }
        Ok(transform)
    }

    /// One image layer's voxel spacings per pyramid level, from the dataset that layer reads.
    pub fn portable_layer_level_spacings(
        &self,
        layer_id: LayerId,
    ) -> Result<Vec<[f32; 3]>, SessionError> {
        let (_, metadata) = self.layer_dataset(layer_id)?;
        let multiscale = metadata.multiscales.first().ok_or_else(|| {
            SessionError::LayerSource("dataset has no multiscale metadata".into())
        })?;
        (0..multiscale.datasets.len())
            .map(|level| {
                let transform = self.portable_layer_level_transform(layer_id, level as u32)?;
                Ok(transform.scale.map(|value| value.abs() as f32))
            })
            .collect()
    }

    /// Shared physical unit of an image layer's X and Y axes, when both declare the same unit.
    pub fn portable_layer_xy_unit(
        &self,
        layer_id: LayerId,
    ) -> Result<Option<String>, SessionError> {
        self.portable_layer_plane_unit(layer_id, 0, 1)
    }

    /// Shared physical unit of two spatial axes, when both declare the same unit.
    pub fn portable_layer_plane_unit(
        &self,
        layer_id: LayerId,
        horizontal_axis: usize,
        vertical_axis: usize,
    ) -> Result<Option<String>, SessionError> {
        let (_, metadata) = self.layer_dataset(layer_id)?;
        let multiscale = metadata.multiscales.first().ok_or_else(|| {
            SessionError::LayerSource("dataset has no multiscale metadata".into())
        })?;
        let unit = |name: &str| {
            multiscale
                .axes
                .iter()
                .find(|axis| axis.name.eq_ignore_ascii_case(name))
                .and_then(|axis| axis.unit.as_deref())
        };
        let names = ["x", "y", "z"];
        let Some(horizontal) = names.get(horizontal_axis) else {
            return Ok(None);
        };
        let Some(vertical) = names.get(vertical_axis) else {
            return Ok(None);
        };
        Ok(match (unit(horizontal), unit(vertical)) {
            (Some(x), Some(y)) if x.eq_ignore_ascii_case(y) => Some(x.to_owned()),
            _ => None,
        })
    }

    /// Native portable-renderer admission: descriptors and local source bindings are derived
    /// from the same ordered scene plan, so page allocation cannot diverge from chunk selection.
    pub fn native_layer_admission(
        &self,
        limits: LayerRenderLimits,
    ) -> Result<(Vec<NativeLayerDescriptor>, Vec<LocalLayerRenderRequest>), SessionError> {
        let plan = self.layer_render_plan(limits)?;
        let descriptors = native_layer_descriptors(&plan)?;
        let requests = self.local_layer_render_requests(limits)?;
        if descriptors.len() != requests.len()
            || descriptors
                .iter()
                .zip(&requests)
                .any(|(descriptor, request)| descriptor.layer_id != request.layer.layer_id)
        {
            return Err(SessionError::LayerSource(
                "native layer descriptor order does not match local source bindings".into(),
            ));
        }
        Ok((descriptors, requests))
    }

    /// Turns ordered local chunk reads into the exact four-page input used by the portable wgpu
    /// recorder.  A descriptor page is assigned to its corresponding enabled channel, preserving
    /// scene order and the descriptor's physical transform for the later draw step.
    pub fn native_portable_page_admission(
        &self,
        descriptors: Vec<NativeLayerDescriptor>,
        plans: &[LocalLayerChunkPlan],
        loaded: &[LoadedLocalChunk],
    ) -> Result<NativePortableVolumeInput, SessionError> {
        if descriptors.len() != plans.len() {
            return Err(SessionError::LayerSource(
                "native descriptors do not match local chunk plans".into(),
            ));
        }
        if let ([descriptor], [plan]) = (descriptors.as_slice(), plans) {
            if descriptor.layer_id != plan.request.layer.layer_id {
                return Err(SessionError::LayerSource(
                    "native descriptor does not match its local layer request".into(),
                ));
            }
            if loaded.len() != plan.chunks.len()
                || loaded
                    .iter()
                    .zip(&plan.chunks)
                    .any(|(loaded, planned)| loaded.address != *planned)
            {
                return Err(SessionError::LayerSource(
                    "loaded chunks are not in the approved local chunk-plan order".into(),
                ));
            }
            let page_words = (PortablePageSubmission::PAGE_BYTES / 4) as usize;
            let mut dimensions_xyz = None;
            let mut uploads = Vec::new();
            let mut channels = Vec::new();
            let mut next_page = 0_u32;
            for channel in &plan.request.layer.channels {
                let tiles = loaded
                    .iter()
                    .filter(|loaded| loaded.address.channel == channel.source_index)
                    .map(|loaded| {
                        Ok((
                            loaded.address.clone(),
                            portable_words_xyz(
                                &loaded.bytes,
                                &loaded.address,
                                &plan.request.source,
                            )?,
                        ))
                    })
                    .collect::<Result<Vec<_>, SessionError>>()?;
                let (words, dimensions, _) =
                    assemble_portable_xyz_tiles(&tiles, &plan.request.source)?;
                if dimensions_xyz
                    .replace(dimensions)
                    .is_some_and(|previous| previous != dimensions)
                {
                    return Err(SessionError::LayerSource(
                        "selected portable channels do not share one XYZ extent".into(),
                    ));
                }
                let page_count = u32::try_from(words.chunks(page_words).len()).map_err(|_| {
                    SessionError::LayerSource("portable channel page count overflows u32".into())
                })?;
                let end = next_page.checked_add(page_count).ok_or_else(|| {
                    SessionError::LayerSource("portable channel pages overflow u32".into())
                })?;
                if page_count == 0 || end > PortablePageSubmission::PAGE_COUNT {
                    return Err(SessionError::LayerSource(
                        "selected portable channels exceed four static pages".into(),
                    ));
                }
                uploads.extend(words.chunks(page_words).enumerate().map(|(offset, words)| {
                    PortablePageUpload {
                        page: next_page + offset as u32,
                        words: words.to_vec(),
                    }
                }));
                channels.push(PortableVolumeChannel {
                    page_offset: next_page,
                    page_count,
                    transfer: PortableChannelTransfer::from(channel),
                });
                next_page = end;
            }
            let frame = NativePortableFrameInput::new(
                vec![NativeLayerDescriptor {
                    page_offset: 0,
                    page_count: next_page,
                    ..descriptor.clone()
                }],
                PortablePageSubmission::from_uploads(uploads)?,
            )?;
            return NativePortableVolumeInput::new_channels(
                frame,
                dimensions_xyz.ok_or_else(|| {
                    SessionError::LayerSource(
                        "direct portable volume has no channel dimensions".into(),
                    )
                })?,
                portable_scalar_type(&plan.request.source.dtype)?,
                channels,
            )
            .map_err(SessionError::from);
        }
        let mut dimensions_xyz = None;
        let mut scalar_type = None;
        let mut transfer = None;
        let mut loaded_offset = 0_usize;
        let mut uploads = Vec::new();
        for (descriptor, plan) in descriptors.iter().zip(plans) {
            if descriptor.layer_id != plan.request.layer.layer_id
                || descriptor.page_count as usize != plan.request.layer.channels.len()
            {
                return Err(SessionError::LayerSource(
                    "native descriptor does not match its local layer request".into(),
                ));
            }
            for (channel_offset, channel) in plan.request.layer.channels.iter().enumerate() {
                let chunk = plan
                    .chunks
                    .iter()
                    .find(|chunk| chunk.channel == channel.source_index)
                    .ok_or_else(|| {
                        SessionError::LayerSource(format!(
                            "layer {} has no chunk for selected channel {}",
                            descriptor.layer_id.0, channel.source_index
                        ))
                    })?;
                if plan
                    .chunks
                    .iter()
                    .filter(|candidate| candidate.channel == channel.source_index)
                    .count()
                    != 1
                {
                    return Err(SessionError::LayerSource(format!(
                        "layer {} channel {} needs multiple chunks; portable page admission accepts one spatial chunk per channel",
                        descriptor.layer_id.0, channel.source_index
                    )));
                }
                let loaded_chunk = loaded.get(loaded_offset).ok_or_else(|| {
                    SessionError::LayerSource(
                        "loaded chunk list is shorter than its local chunk plan".into(),
                    )
                })?;
                loaded_offset += 1;
                if loaded_chunk.address != *chunk {
                    return Err(SessionError::LayerSource(
                        "loaded chunks are not in the approved local chunk-plan order".into(),
                    ));
                }
                let words = portable_words_xyz(
                    &loaded_chunk.bytes,
                    &loaded_chunk.address,
                    &plan.request.source,
                )?;
                let chunk_dimensions = portable_dimensions_xyz(
                    &loaded_chunk.address,
                    &plan.request.source,
                    descriptor.layer_id,
                )?;
                let chunk_scalar = portable_scalar_type(&plan.request.source.dtype)?;
                let chunk_transfer = PortableChannelTransfer::from(channel);
                if dimensions_xyz.replace(chunk_dimensions).is_some()
                    || scalar_type.replace(chunk_scalar).is_some()
                    || transfer.replace(chunk_transfer).is_some()
                {
                    return Err(SessionError::LayerSource(
                        "direct portable admission currently accepts one selected image layer; ordered multi-layer composition needs its own scene packet".into(),
                    ));
                }
                uploads.push(PortablePageUpload {
                    page: descriptor.page_offset + channel_offset as u32,
                    words,
                });
            }
        }
        if loaded_offset != loaded.len() {
            return Err(SessionError::LayerSource(
                "loaded chunk list contains entries outside its approved local chunk plan".into(),
            ));
        }
        let submission = PortablePageSubmission::from_uploads(uploads)?;
        let frame = NativePortableFrameInput::new(descriptors, submission)?;
        NativePortableVolumeInput::new(
            frame,
            dimensions_xyz.ok_or_else(|| {
                SessionError::LayerSource("direct portable volume has no chunk dimensions".into())
            })?,
            scalar_type.ok_or_else(|| {
                SessionError::LayerSource("direct portable volume has no scalar type".into())
            })?,
            transfer.ok_or_else(|| {
                SessionError::LayerSource("direct portable volume has no channel transfer".into())
            })?,
        )
        .map_err(SessionError::from)
    }

    /// Admit every selected local image layer into one ordered scene packet for the world-ray
    /// recorder. Unlike the direct-volume specialization, each layer retains its own XYZ extent,
    /// voxel origin, transform, and channel ranges while all payloads share four static pages.
    pub fn native_portable_scene_page_admission(
        &self,
        descriptors: Vec<NativeLayerDescriptor>,
        plans: &[LocalLayerChunkPlan],
        loaded: &[LoadedLocalChunk],
    ) -> Result<NativePortableSceneInput, SessionError> {
        if descriptors.len() != plans.len() {
            return Err(SessionError::LayerSource(
                "native descriptors do not match local chunk plans".into(),
            ));
        }
        let page_words = (PortablePageSubmission::PAGE_BYTES / 4) as usize;
        let mut loaded_offset = 0_usize;
        let mut next_page = 0_u32;
        let mut uploads = Vec::new();
        let mut scene_descriptors = Vec::new();
        let mut layers = Vec::new();
        for (descriptor, plan) in descriptors.iter().zip(plans) {
            let plan_loaded = loaded
                .get(loaded_offset..loaded_offset + plan.chunks.len())
                .ok_or_else(|| {
                    SessionError::LayerSource(
                        "loaded chunk list is shorter than its approved local chunk plan".into(),
                    )
                })?;
            loaded_offset += plan.chunks.len();
            if descriptor.layer_id != plan.request.layer.layer_id
                || plan_loaded
                    .iter()
                    .zip(&plan.chunks)
                    .any(|(loaded, planned)| loaded.address != *planned)
            {
                return Err(SessionError::LayerSource(
                    "loaded chunks are not in approved local layer-plan order".into(),
                ));
            }
            let first_chunk = plan.chunks.first().ok_or_else(|| {
                SessionError::LayerSource("portable scene layer has no chunks".into())
            })?;
            let voxel_origin_xyz = std::array::from_fn(|axis| {
                first_chunk.spatial_chunk_xyz[axis]
                    .checked_mul(plan.request.source.spatial_chunk_shape(axis))
                    .ok_or_else(|| {
                        SessionError::LayerSource(
                            "portable scene voxel origin overflows u64".into(),
                        )
                    })
            });
            let [origin_x, origin_y, origin_z] = voxel_origin_xyz;
            let voxel_origin_xyz = [origin_x?, origin_y?, origin_z?];
            let mut dimensions_xyz = None;
            let mut channels = Vec::new();
            for channel in &plan.request.layer.channels {
                let tiles = plan_loaded
                    .iter()
                    .filter(|loaded| loaded.address.channel == channel.source_index)
                    .map(|loaded| {
                        Ok((
                            loaded.address.clone(),
                            portable_words_xyz(
                                &loaded.bytes,
                                &loaded.address,
                                &plan.request.source,
                            )?,
                        ))
                    })
                    .collect::<Result<Vec<_>, SessionError>>()?;
                let (words, dimensions, _) =
                    assemble_portable_xyz_tiles(&tiles, &plan.request.source)?;
                if dimensions_xyz
                    .replace(dimensions)
                    .is_some_and(|previous| previous != dimensions)
                {
                    return Err(SessionError::LayerSource(
                        "portable scene channels do not share one XYZ extent".into(),
                    ));
                }
                let page_count = u32::try_from(words.chunks(page_words).len()).map_err(|_| {
                    SessionError::LayerSource(
                        "portable scene channel page count overflows u32".into(),
                    )
                })?;
                let end = next_page.checked_add(page_count).ok_or_else(|| {
                    SessionError::LayerSource("portable scene pages overflow u32".into())
                })?;
                if page_count == 0 || end > PortablePageSubmission::PAGE_COUNT {
                    return Err(SessionError::LayerSource(
                        "selected portable scene exceeds four static pages".into(),
                    ));
                }
                uploads.extend(words.chunks(page_words).enumerate().map(|(offset, words)| {
                    PortablePageUpload {
                        page: next_page + offset as u32,
                        words: words.to_vec(),
                    }
                }));
                channels.push(PortableVolumeChannel {
                    page_offset: next_page,
                    page_count,
                    transfer: PortableChannelTransfer::from(channel),
                });
                next_page = end;
            }
            let dimensions_xyz = dimensions_xyz.ok_or_else(|| {
                SessionError::LayerSource("portable scene layer has no channel dimensions".into())
            })?;
            scene_descriptors.push(NativeLayerDescriptor {
                layer_id: descriptor.layer_id,
                page_offset: channels
                    .first()
                    .map(|channel| channel.page_offset)
                    .unwrap_or(next_page),
                page_count: channels.iter().map(|channel| channel.page_count).sum(),
                transform: descriptor.transform,
            });
            layers.push(PortableSceneLayerInput {
                layer_id: descriptor.layer_id,
                transform: descriptor.transform,
                voxel_origin_xyz,
                dimensions_xyz,
                scalar_type: portable_scalar_type(&plan.request.source.dtype)?,
                channels,
            });
        }
        if loaded_offset != loaded.len() {
            return Err(SessionError::LayerSource(
                "loaded chunks contain entries outside approved local chunk plans".into(),
            ));
        }
        NativePortableSceneInput::new(
            NativePortableFrameInput::new(
                scene_descriptors,
                PortablePageSubmission::from_uploads(uploads)?,
            )?,
            layers,
        )
        .map_err(SessionError::from)
    }

    /// Expand bound layer requests into a bounded set of concrete Zarr chunk assets.  `region`
    /// is expressed in XYZ chunk coordinates, while every resulting `coordinates` vector keeps
    /// the dataset's original axis order for direct use by a v2/v3 store adapter.
    pub fn local_layer_chunk_plan(
        &self,
        limits: LayerRenderLimits,
        region: SpatialChunkRegion,
        max_chunk_addresses: usize,
    ) -> Result<Vec<LocalLayerChunkPlan>, SessionError> {
        if region.extent_xyz.contains(&0) {
            return Err(SessionError::LayerSource(
                "spatial chunk region extent must be non-zero".into(),
            ));
        }
        if max_chunk_addresses == 0 {
            return Err(SessionError::LayerSource(
                "chunk-address capacity must be non-zero".into(),
            ));
        }
        let requests = self.local_layer_render_requests(limits)?;
        let mut remaining = max_chunk_addresses;
        requests
            .into_iter()
            .map(|request| {
                let source = &request.source;
                let spatial_counts: [u64; 3] = std::array::from_fn(|xyz| {
                    source.spatial_shape(xyz).div_ceil(source.spatial_chunk_shape(xyz))
                });
                let end_xyz = [
                    region.origin_xyz[0]
                        .checked_add(u64::from(region.extent_xyz[0]))
                        .ok_or_else(|| {
                            SessionError::LayerSource("spatial chunk region overflows u64".into())
                        })?,
                    region.origin_xyz[1]
                        .checked_add(u64::from(region.extent_xyz[1]))
                        .ok_or_else(|| {
                            SessionError::LayerSource("spatial chunk region overflows u64".into())
                        })?,
                    region.origin_xyz[2]
                        .checked_add(u64::from(region.extent_xyz[2]))
                        .ok_or_else(|| {
                            SessionError::LayerSource("spatial chunk region overflows u64".into())
                        })?,
                ];
                if region
                    .origin_xyz
                    .iter()
                    .zip(end_xyz.iter().zip(spatial_counts.iter()))
                    .any(|(origin, (end, count))| *origin >= *count || *end > *count)
                {
                    return Err(SessionError::LayerSource(format!(
                        "spatial chunk region {:?}+{:?} is outside source chunk grid {:?}",
                        region.origin_xyz, region.extent_xyz, spatial_counts
                    )));
                }
                let count = usize::try_from(region.extent_xyz[0])
                    .ok()
                    .and_then(|count| count.checked_mul(region.extent_xyz[1] as usize))
                    .and_then(|count| count.checked_mul(region.extent_xyz[2] as usize))
                    .and_then(|count| count.checked_mul(request.layer.channels.len()))
                    .ok_or_else(|| SessionError::LayerSource("chunk address count overflows usize".into()))?;
                if count > remaining {
                    return Err(SessionError::LayerSource(format!(
                        "chunk request needs {count} addresses but only {remaining} remain in its bound"
                    )));
                }
                remaining -= count;
                let mut chunks = Vec::with_capacity(count);
                for channel in &request.layer.channels {
                    for z in region.origin_xyz[2]..end_xyz[2] {
                        for y in region.origin_xyz[1]..end_xyz[1] {
                            for x in region.origin_xyz[0]..end_xyz[0] {
                                chunks.push(chunk_address(&request, channel, [x, y, z])?);
                            }
                        }
                    }
                }
                Ok(LocalLayerChunkPlan { request, chunks })
            })
            .collect()
    }

    /// Expand bound layer requests over an **explicit** set of XYZ chunk coordinates.
    ///
    /// The region planner can only describe a box, which is why the desktop scene route had to be
    /// told which chunks to render by its caller. Demand-driven planning produces whatever set the
    /// renderer actually missed, which is generally not a box. Both planners build their addresses
    /// through the same `chunk_address` helper, so path construction, axis order, channel and
    /// timepoint placement, and edge-aware logical extents cannot drift apart.
    pub fn local_layer_chunk_plan_for_chunks(
        &self,
        limits: LayerRenderLimits,
        chunks_xyz: &[[u64; 3]],
        max_chunk_addresses: usize,
    ) -> Result<Vec<LocalLayerChunkPlan>, SessionError> {
        if max_chunk_addresses == 0 {
            return Err(SessionError::LayerSource(
                "chunk-address capacity must be non-zero".into(),
            ));
        }
        if chunks_xyz.is_empty() {
            return Err(SessionError::LayerSource(
                "explicit chunk plan needs at least one chunk".into(),
            ));
        }
        self.chunk_plan_for_chunks(
            self.local_layer_render_requests(limits)?,
            chunks_xyz,
            max_chunk_addresses,
        )
    }

    fn chunk_plan_for_chunks(
        &self,
        requests: Vec<LocalLayerRenderRequest>,
        chunks_xyz: &[[u64; 3]],
        max_chunk_addresses: usize,
    ) -> Result<Vec<LocalLayerChunkPlan>, SessionError> {
        if max_chunk_addresses == 0 {
            return Err(SessionError::LayerSource(
                "chunk-address capacity must be non-zero".into(),
            ));
        }
        if chunks_xyz.is_empty() {
            return Err(SessionError::LayerSource(
                "explicit chunk plan needs at least one chunk".into(),
            ));
        }
        let mut remaining = max_chunk_addresses;
        requests
            .into_iter()
            .map(|request| {
                let source = &request.source;
                let spatial_counts: [u64; 3] = std::array::from_fn(|xyz| {
                    source.spatial_shape(xyz).div_ceil(source.spatial_chunk_shape(xyz))
                });
                let mut unique: Vec<[u64; 3]> = Vec::with_capacity(chunks_xyz.len());
                for chunk in chunks_xyz {
                    if chunk
                        .iter()
                        .zip(spatial_counts.iter())
                        .any(|(coordinate, count)| *coordinate >= *count)
                    {
                        return Err(SessionError::LayerSource(format!(
                            "chunk {chunk:?} is outside source chunk grid {spatial_counts:?}"
                        )));
                    }
                    if !unique.contains(chunk) {
                        unique.push(*chunk);
                    }
                }
                // Ascending order keeps this plan a pure function of the demanded set, matching
                // `PortableChunkPlan`, whose page ordinals are static binding slots.
                unique.sort_unstable();
                let count = unique
                    .len()
                    .checked_mul(request.layer.channels.len())
                    .ok_or_else(|| {
                        SessionError::LayerSource("chunk address count overflows usize".into())
                    })?;
                if count > remaining {
                    return Err(SessionError::LayerSource(format!(
                        "chunk request needs {count} addresses but only {remaining} remain in its bound"
                    )));
                }
                remaining -= count;
                let mut addresses = Vec::with_capacity(count);
                for channel in &request.layer.channels {
                    for chunk in &unique {
                        addresses.push(chunk_address(&request, channel, *chunk)?);
                    }
                }
                Ok(LocalLayerChunkPlan {
                    request,
                    chunks: addresses,
                })
            })
            .collect()
    }

    /// Physical voxel spacing of every declared pyramid level, finest first.
    ///
    /// This is the input `palace_core::gpu::select_portable_level` needs, and it must come from
    /// each dataset's own NGFF coordinate transformations: a pyramid can downsample its axes by
    /// different factors per level, which is exactly the case the committed anisotropic fixture
    /// covers, so reusing level zero's spacing would choose the wrong level.
    pub fn portable_level_spacings(&self) -> Result<Vec<[f32; 3]>, SessionError> {
        let metadata = self.metadata.as_ref().ok_or_else(|| {
            SessionError::LayerSource("open a local OME-Zarr dataset before reading levels".into())
        })?;
        let multiscale = metadata.multiscales.first().ok_or_else(|| {
            SessionError::LayerSource("dataset has no multiscale metadata".into())
        })?;
        (0..multiscale.datasets.len())
            .map(|level| {
                let transform = portable_axis_aligned_transform(multiscale, level)?;
                Ok(transform.scale.map(|value| value.abs() as f32))
            })
            .collect()
    }

    /// Assemble one channel's demanded chunks into the page layout `PortableChunkPlan` computed.
    ///
    /// [`Self::native_portable_page_admission`] builds a dense XYZ subvolume spanning a box. This
    /// instead concatenates each demanded chunk in ascending chunk-index order, which is the
    /// layout the residency map and the portable shader address, and which a demand-driven set
    /// generally cannot express as a box.
    ///
    /// Every chunk is checked against the plan's own offsets rather than trusted: a chunk whose
    /// word count or placement disagrees with what was planned is refused, because rendering it
    /// would silently read a neighbour's scalars through the residency map.
    /// The chunk cache's `(hits, misses, chunks, words)`.
    pub fn chunk_cache_stats(&self) -> (u64, u64, usize, usize) {
        let stats = self.pixels.cache.stats();
        (
            stats.hits(),
            stats.misses,
            stats.resident_chunks as usize,
            (stats.resident_bytes / 4) as usize,
        )
    }

    pub fn packed_pages_for_plan(
        &self,
        layer_id: LayerId,
        level: u32,
        channel: u32,
        plan: &palace_core::gpu::PortableChunkPlan,
    ) -> Result<Option<Vec<palace_core::gpu::PortableTensorPage>>, SessionError> {
        let timepoint = self
            .layer_sources
            .get(&layer_id)
            .map_or(0, |source| source.timepoint);
        let key = (
            self.layer_dataset(layer_id)?.0.to_path_buf(),
            layer_id.0,
            level,
            timepoint,
            channel,
        );
        self.packed_pages
            .lock()
            .map_err(|_| SessionError::LayerSource("page cache lock was poisoned".into()))
            .map(|mut cache| cache.get(&key, plan))
    }

    pub fn most_recent_packed_plan(
        &self,
        layer_id: LayerId,
        level: u32,
        channel: u32,
    ) -> Result<Option<palace_core::gpu::PortableChunkPlan>, SessionError> {
        let timepoint = self
            .layer_sources
            .get(&layer_id)
            .map_or(0, |source| source.timepoint);
        let key = (
            self.layer_dataset(layer_id)?.0.to_path_buf(),
            layer_id.0,
            level,
            timepoint,
            channel,
        );
        self.packed_pages
            .lock()
            .map_err(|_| SessionError::LayerSource("page cache lock was poisoned".into()))
            .map(|cache| cache.most_recent_plan(&key))
    }

    pub fn packed_plan_scalar_ranges(
        &self,
        layer_id: LayerId,
        level: u32,
        channel: u32,
        plan: &palace_core::gpu::PortableChunkPlan,
        pages: &[palace_core::gpu::PortableTensorPage],
        scalar_type: PortableScalarType,
    ) -> Result<Vec<Option<[f32; 2]>>, SessionError> {
        let timepoint = self
            .layer_sources
            .get(&layer_id)
            .map_or(0, |source| source.timepoint);
        let key = (
            self.layer_dataset(layer_id)?.0.to_path_buf(),
            layer_id.0,
            level,
            timepoint,
            channel,
        );
        self.packed_pages
            .lock()
            .map_err(|_| SessionError::LayerSource("page cache lock was poisoned".into()))?
            .scalar_ranges_for_plan(&key, plan, pages, scalar_type)
    }

    pub fn remember_packed_pages(
        &self,
        layer_id: LayerId,
        level: u32,
        channel: u32,
        plan: &palace_core::gpu::PortableChunkPlan,
        pages: &[palace_core::gpu::PortableTensorPage],
    ) -> Result<(), SessionError> {
        let timepoint = self
            .layer_sources
            .get(&layer_id)
            .map_or(0, |source| source.timepoint);
        let key = (
            self.layer_dataset(layer_id)?.0.to_path_buf(),
            layer_id.0,
            level,
            timepoint,
            channel,
        );
        let mut cache = self
            .packed_pages
            .lock()
            .map_err(|_| SessionError::LayerSource("page cache lock was poisoned".into()))?;
        let bytes = pages.iter().map(|page| page.words().len() as u64 * 4).sum();
        if let Some(lease) = self.pixels.cache_lease(bytes) {
            cache.insert(key, plan, pages, lease);
        }
        Ok(())
    }

    pub fn page_cache_stats(&self) -> (u64, u64, usize, usize) {
        self.packed_pages
            .lock()
            .map(|cache| cache.stats())
            .unwrap_or((0, 0, 0, 0))
    }

    /// Native-width X-fastest XYZ chunks from the shared decoded source cache.
    pub fn layer_chunk_native_cached(
        &self,
        limits: LayerRenderLimits,
        layer_id: LayerId,
        level: u32,
        channel: u32,
        chunk_indices: &[u32],
    ) -> Result<(NativeChunkScalar, Vec<Arc<Vec<u8>>>), SessionError> {
        let requests = self.local_layer_render_requests(limits)?;
        let levels = requests
            .iter()
            .map(|r| {
                if r.layer.layer_id == layer_id {
                    level
                } else {
                    0
                }
            })
            .collect::<Vec<_>>();
        let request = self
            .local_layer_render_requests_at_levels(limits, &levels)?
            .into_iter()
            .find(|request| request.layer.layer_id == layer_id)
            .ok_or_else(|| {
                SessionError::LayerSource(format!("layer {} is not in the render plan", layer_id.0))
            })?;
        let source = &request.source;
        let scalar = native_chunk_scalar(&source.dtype)?;
        let counts: [u64; 3] = std::array::from_fn(|axis| {
            source
                .spatial_shape(axis)
                .div_ceil(source.spatial_chunk_shape(axis).max(1))
        });
        let coordinates = chunk_indices
            .iter()
            .map(|&index| {
                let index = u64::from(index);
                [
                    index % counts[0],
                    (index / counts[0]) % counts[1],
                    index / (counts[0] * counts[1]),
                ]
            })
            .collect::<Vec<_>>();
        let plan = self.layer_chunk_plan_for_chunks_at_level(
            limits,
            layer_id,
            level,
            &coordinates,
            4_096,
        )?;
        let root = self.layer_dataset(layer_id)?.0.to_path_buf();
        // A path is not a content identity. Jobs may atomically replace an array in place while
        // retaining its shape, chunks and dtype; the registry's source revision is the explicit
        // invalidation boundary shared with browser caches. Include it here so neither an opened
        // codec pipeline nor decoded chunks can survive such a replacement under the old key.
        let source_revision = self
            .layer_datasets
            .get(&layer_id)
            .map_or("", |dataset| dataset.source_revision.as_str());
        let dtype = blockflow_dtype(&source.dtype)?;
        let identity = format!(
            "{}::{}::{source_revision}::{:?}::{:?}::{}",
            root.display(),
            source.array_path,
            source.shape,
            source.chunk_shape,
            source.dtype
        );
        let reader = self
            .pixels
            .local_reader(&identity, &root, &source.array_path)?;
        let array = self
            .pixels
            .cache
            .register_shared(
                &identity,
                &source
                    .shape
                    .iter()
                    .map(|&value| value as usize)
                    .collect::<Vec<_>>(),
                &source
                    .chunk_shape
                    .iter()
                    .map(|&value| value as usize)
                    .collect::<Vec<_>>(),
                dtype,
                ArrayPolicy::default(),
                Arc::new(LocalArrayFetcher { reader }),
            )
            .map_err(|error| SessionError::LayerSource(error.to_string()))?;
        let chunks = coordinates
            .iter()
            .map(|coordinate| {
                let address = plan
                    .chunks
                    .iter()
                    .find(|address| {
                        address.channel == channel && address.spatial_chunk_xyz == *coordinate
                    })
                    .ok_or_else(|| {
                        SessionError::LayerSource(format!(
                            "chunk {coordinate:?} of channel {channel} was not planned"
                        ))
                    })?;
                let start = address
                    .coordinates
                    .iter()
                    .zip(&source.chunk_shape)
                    .map(|(coordinate, chunk)| (coordinate * chunk) as usize)
                    .collect::<Vec<_>>();
                let shape = address
                    .logical_extent
                    .iter()
                    .map(|&value| value as usize)
                    .collect::<Vec<_>>();
                let region = Region::new(&start, &shape);
                let bytes = self
                    .pixels
                    .cache
                    .read_region_bytes(array, &region)
                    .map_err(|error| SessionError::LayerSource(error.to_string()))?;
                portable_native_bytes_xyz(&bytes, address, source, scalar).map(Arc::new)
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok((scalar, chunks))
    }

    /// The words of the named chunks (grid indices, X fastest) of one layer, level and source
    /// channel, in request order. Palace consumes one `u32` per scalar; the raw 2D path calls
    /// [`Self::layer_chunk_native_cached`] directly and never pays this widening cost.
    pub fn layer_chunk_words_cached(
        &self,
        limits: LayerRenderLimits,
        layer_id: LayerId,
        level: u32,
        channel: u32,
        chunk_indices: &[u32],
    ) -> Result<Vec<Arc<Vec<u32>>>, SessionError> {
        let (scalar, chunks) =
            self.layer_chunk_native_cached(limits, layer_id, level, channel, chunk_indices)?;
        chunks
            .iter()
            .map(|bytes| native_chunk_words(bytes, scalar).map(Arc::new))
            .collect()
    }

    /// One loaded chunk as X-fastest XYZ words: what a page holds for it. For the client
    /// residency route, which ships chunk words instead of pages.
    pub fn chunk_words_xyz(
        &self,
        plan: &LocalLayerChunkPlan,
        loaded: &LoadedLocalChunk,
    ) -> Result<Vec<u32>, SessionError> {
        portable_words_xyz(&loaded.bytes, &loaded.address, &plan.request.source)
    }

    pub fn portable_chunk_plan_pages(
        &self,
        plan: &LocalLayerChunkPlan,
        loaded: &[LoadedLocalChunk],
        chunk_plan: &palace_core::gpu::PortableChunkPlan,
        channel: u32,
    ) -> Result<Vec<Vec<u32>>, SessionError> {
        let source = &plan.request.source;
        let dimensions: [u32; 3] = std::array::from_fn(|axis| source.spatial_shape(axis) as u32);
        let chunk_shape: [u32; 3] =
            std::array::from_fn(|axis| source.spatial_chunk_shape(axis) as u32);
        if chunk_plan.grid().dimensions_xyz() != dimensions
            || chunk_plan.grid().chunk_shape_xyz() != chunk_shape
        {
            return Err(SessionError::LayerSource(format!(
                "portable chunk plan grid {:?}/{:?} does not match source grid {dimensions:?}/{chunk_shape:?}",
                chunk_plan.grid().dimensions_xyz(),
                chunk_plan.grid().chunk_shape_xyz()
            )));
        }
        let [x_count, y_count, _] = chunk_plan.grid().counts_xyz();
        let mut pages: Vec<Vec<u32>> = vec![Vec::new(); chunk_plan.page_words().len()];
        for planned in chunk_plan.chunks() {
            let located = loaded
                .iter()
                .find(|entry| {
                    entry.address.channel == channel
                        && linear_chunk_index(entry.address.spatial_chunk_xyz, x_count, y_count)
                            == Some(planned.chunk_index)
                })
                .ok_or_else(|| {
                    SessionError::LayerSource(format!(
                        "planned chunk {} of channel {channel} was not read",
                        planned.chunk_index
                    ))
                })?;
            let words = portable_words_xyz(&located.bytes, &located.address, source)?;
            let expected = planned
                .logical_xyz
                .iter()
                .try_fold(1_usize, |count, extent| count.checked_mul(*extent as usize))
                .ok_or_else(|| {
                    SessionError::LayerSource("planned chunk word count overflows usize".into())
                })?;
            if words.len() != expected {
                return Err(SessionError::LayerSource(format!(
                    "chunk {} holds {} words but the plan sized it at {expected}",
                    planned.chunk_index,
                    words.len()
                )));
            }
            let page = pages.get_mut(planned.page as usize).ok_or_else(|| {
                SessionError::LayerSource(format!(
                    "chunk {} names page {} outside the plan",
                    planned.chunk_index, planned.page
                ))
            })?;
            if page.len() != planned.first_word as usize {
                return Err(SessionError::LayerSource(format!(
                    "chunk {} starts at word {} of page {} but the plan placed it at {}",
                    planned.chunk_index,
                    page.len(),
                    planned.page,
                    planned.first_word
                )));
            }
            page.extend(words);
        }
        for (page, expected) in pages.iter().zip(chunk_plan.page_words()) {
            if page.len() != *expected as usize {
                return Err(SessionError::LayerSource(format!(
                    "assembled page holds {} words but the plan sized it at {expected}",
                    page.len()
                )));
            }
        }
        Ok(pages)
    }

    /// Read only addresses emitted by [`Self::local_layer_chunk_plan`].  The plan remains the
    /// authority for both path traversal protection and the edge-aware byte count expected from
    /// an uncompressed scalar chunk.
    pub fn read_local_layer_chunks(
        &self,
        plans: &[LocalLayerChunkPlan],
        max_asset_bytes: u64,
        max_total_bytes: u64,
    ) -> Result<Vec<LoadedLocalChunk>, SessionError> {
        if max_asset_bytes == 0 || max_total_bytes == 0 {
            return Err(SessionError::LayerSource(
                "chunk byte budgets must be non-zero".into(),
            ));
        }
        let mut remaining = max_total_bytes;
        let mut loaded = Vec::new();
        for plan in plans {
            let (root, _) = self.layer_dataset(plan.request.layer.layer_id)?;
            if plan.request.source.root != root.display().to_string() {
                return Err(SessionError::LayerSource(
                    "chunk plan source does not match its layer's canonical dataset root".into(),
                ));
            }
            let bytes_per_element = portable_dtype_width(&plan.request.source.dtype)? as u64;
            for address in &plan.chunks {
                let expected = address
                    .logical_extent
                    .iter()
                    .try_fold(bytes_per_element, |bytes, extent| {
                        bytes.checked_mul(*extent)
                    })
                    .ok_or_else(|| {
                        SessionError::LayerSource("chunk byte length overflows u64".into())
                    })?;
                if expected > max_asset_bytes || expected > remaining {
                    return Err(SessionError::LayerSource(format!(
                        "chunk {} requires {expected} bytes, exceeding remaining budget {} or per-asset budget {max_asset_bytes}",
                        address.asset_path, remaining
                    )));
                }
                // Decoded through `zarrs`: the array's own codec chain, whatever it is, and
                // exactly the chunk's logical region — so compressed stores read like raw ones.
                let start = address
                    .coordinates
                    .iter()
                    .zip(&plan.request.source.chunk_shape)
                    .map(|(coordinate, extent)| {
                        coordinate.checked_mul(*extent).ok_or_else(|| {
                            SessionError::LayerSource("chunk origin overflows u64".into())
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                let bytes = read_array_region(
                    root,
                    &plan.request.source.array_path,
                    &start,
                    &address.logical_extent,
                )
                .map_err(|error| {
                    SessionError::LayerSource(format!("chunk {}: {error}", address.asset_path))
                })?;
                if bytes.len() as u64 != expected {
                    return Err(SessionError::LayerSource(format!(
                        "chunk {} has {} bytes, expected edge-aware {expected}",
                        address.asset_path,
                        bytes.len()
                    )));
                }
                remaining -= expected;
                loaded.push(LoadedLocalChunk {
                    address: address.clone(),
                    bytes,
                });
            }
        }
        Ok(loaded)
    }

    /// Converts a unit Palace camera ray in the opened level-zero array's native axis order to
    /// physical annotation coordinates. Palace currently embeds an NGFF source with the first
    /// *dataset-local* scale operation; this bridge intentionally mirrors that representation,
    /// then applies the complete NGFF transform (including shared transforms and translation)
    /// before reordering to `[x, y, z]`.
    ///
    /// The returned distance factor is essential: the PFM attachment measures Palace-local
    /// world distance, while annotation picking runs in the physical NGFF coordinate system.
    /// A translated or anisotropic transform therefore cannot silently compare incompatible
    /// units.
    pub fn palace_ray_to_physical(
        &self,
        palace_origin: [f64; 3],
        palace_direction: [f64; 3],
    ) -> Result<PalacePhysicalRay, SessionError> {
        if palace_origin
            .iter()
            .chain(palace_direction.iter())
            .any(|value| !value.is_finite())
        {
            return Err(SessionError::Annotation(
                "Palace camera ray contains a non-finite component".into(),
            ));
        }
        let metadata = self.metadata.as_ref().ok_or_else(|| {
            SessionError::Annotation(
                "open an OME-Zarr dataset before converting a camera ray".into(),
            )
        })?;
        let multiscale = metadata
            .multiscales
            .first()
            .ok_or_else(|| SessionError::Annotation("dataset has no multiscale metadata".into()))?;
        if multiscale.axes.len() != 3 {
            return Err(SessionError::Annotation(format!(
                "Palace ray conversion requires exactly three array axes, found {}",
                multiscale.axes.len()
            )));
        }
        let dataset = multiscale.datasets.first().ok_or_else(|| {
            SessionError::Annotation("dataset has no level-zero array metadata".into())
        })?;
        fn scale_in(transform: &CoordinateTransformation) -> Option<&[f64]> {
            match transform {
                CoordinateTransformation::Scale { scale } => Some(scale),
                CoordinateTransformation::Sequence { transformations } => {
                    transformations.iter().find_map(scale_in)
                }
                _ => None,
            }
        }
        let spacing = dataset
            .coordinate_transformations
            .iter()
            .find_map(scale_in)
            .unwrap_or(&[1.0, 1.0, 1.0]);
        if spacing.len() != multiscale.axes.len()
            || spacing
                .iter()
                .any(|value| !value.is_finite() || *value <= 0.0)
        {
            return Err(SessionError::Annotation(
                "Palace level-zero scale must be finite, positive, and match the array axes".into(),
            ));
        }
        let axis_index = |name: &str| {
            multiscale
                .axes
                .iter()
                .position(|axis| axis.name.eq_ignore_ascii_case(name))
                .ok_or_else(|| SessionError::Annotation(format!("multiscale lacks a {name} axis")))
        };
        let x = axis_index("x")?;
        let y = axis_index("y")?;
        let z = axis_index("z")?;
        let voxel_origin = palace_origin
            .iter()
            .zip(spacing)
            .map(|(coordinate, scale)| coordinate / scale)
            .collect::<Vec<_>>();
        let voxel_endpoint = voxel_origin
            .iter()
            .zip(palace_direction.iter().zip(spacing))
            .map(|(origin, (direction, scale))| origin + direction / scale)
            .collect::<Vec<_>>();
        let transform = level_transform(multiscale, 0)
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        let physical_origin = transform
            .apply(&voxel_origin)
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        let physical_endpoint = transform
            .apply(&voxel_endpoint)
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        let origin = [physical_origin[x], physical_origin[y], physical_origin[z]];
        let direction = [
            physical_endpoint[x] - physical_origin[x],
            physical_endpoint[y] - physical_origin[y],
            physical_endpoint[z] - physical_origin[z],
        ];
        let physical_distance_per_palace_unit = direction
            .iter()
            .map(|value| value * value)
            .sum::<f64>()
            .sqrt();
        if physical_distance_per_palace_unit <= f64::EPSILON {
            return Err(SessionError::Annotation(
                "Palace camera ray collapses under the NGFF transform".into(),
            ));
        }
        Ok(PalacePhysicalRay {
            ray: PickRay::new(origin, direction)
                .map_err(|error| SessionError::Annotation(error.to_string()))?,
            physical_distance_per_palace_unit,
        })
    }

    /// Converts a normalized direct-portable XYZ voxel ray to physical annotation coordinates.
    /// Unlike Palace's source-local ray, this starts in level-zero voxel units already; its
    /// distance factor therefore converts one unit of the portable ray parameter to NGFF space.
    pub fn portable_voxel_ray_to_physical(
        &self,
        origin_xyz: [f64; 3],
        direction_xyz: [f64; 3],
    ) -> Result<PalacePhysicalRay, SessionError> {
        if origin_xyz
            .iter()
            .chain(direction_xyz.iter())
            .any(|value| !value.is_finite())
        {
            return Err(SessionError::Annotation(
                "portable camera ray contains a non-finite component".into(),
            ));
        }
        let length = direction_xyz
            .iter()
            .map(|value| value * value)
            .sum::<f64>()
            .sqrt();
        if !(0.999..=1.001).contains(&length) {
            return Err(SessionError::Annotation(
                "portable camera ray direction is not normalized".into(),
            ));
        }
        let metadata = self.metadata.as_ref().ok_or_else(|| {
            SessionError::Annotation(
                "open an OME-Zarr dataset before converting a camera ray".into(),
            )
        })?;
        let multiscale = metadata
            .multiscales
            .first()
            .ok_or_else(|| SessionError::Annotation("dataset has no multiscale metadata".into()))?;
        let axis = |name: &str| {
            multiscale
                .axes
                .iter()
                .position(|candidate| candidate.name.eq_ignore_ascii_case(name))
        };
        let xyz = [
            Some(
                axis("x")
                    .ok_or_else(|| SessionError::Annotation("multiscale lacks an x axis".into()))?,
            ),
            Some(
                axis("y")
                    .ok_or_else(|| SessionError::Annotation("multiscale lacks a y axis".into()))?,
            ),
            axis("z"),
        ];
        let mut voxel_origin = vec![0.0; multiscale.axes.len()];
        let mut voxel_endpoint = vec![0.0; multiscale.axes.len()];
        for component in 0..3 {
            if let Some(axis) = xyz[component] {
                voxel_origin[axis] = origin_xyz[component];
                voxel_endpoint[axis] = origin_xyz[component] + direction_xyz[component];
            }
        }
        let transform = level_transform(multiscale, 0)
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        let physical_origin = transform
            .apply(&voxel_origin)
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        let physical_endpoint = transform
            .apply(&voxel_endpoint)
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        let virtual_z_scale = portable_axis_aligned_transform(multiscale, 0)
            .map_err(|error| SessionError::Annotation(error.to_string()))?
            .scale[2];
        let origin = std::array::from_fn(|component| match xyz[component] {
            Some(axis) => physical_origin[axis],
            None => origin_xyz[component] * virtual_z_scale,
        });
        let direction = std::array::from_fn(|component| match xyz[component] {
            Some(axis) => physical_endpoint[axis] - physical_origin[axis],
            None => direction_xyz[component] * virtual_z_scale,
        });
        let physical_distance_per_palace_unit = direction
            .iter()
            .map(|value| value * value)
            .sum::<f64>()
            .sqrt();
        if physical_distance_per_palace_unit <= f64::EPSILON {
            return Err(SessionError::Annotation(
                "portable camera ray collapses under the NGFF transform".into(),
            ));
        }
        Ok(PalacePhysicalRay {
            ray: PickRay::new(origin, direction)
                .map_err(|error| SessionError::Annotation(error.to_string()))?,
            physical_distance_per_palace_unit,
        })
    }

    /// Converts one physical `[x, y, z]` coordinate into a nearest level-zero voxel for a
    /// display overlay. The physical coordinate remains the persisted authority.
    pub fn physical_point_voxel_xyz(&self, physical: [f64; 3]) -> Result<[u64; 3], SessionError> {
        Ok(self
            .physical_point_voxel_xyz_f64(physical)?
            .map(|value| value.round() as u64))
    }

    /// Converts one physical point into an unrounded level-zero voxel position. This is the
    /// camera-projection form: rounding first would visibly move an annotation before Palace's
    /// perspective transform is applied.
    pub fn physical_point_voxel_xyz_f64(
        &self,
        physical: [f64; 3],
    ) -> Result<[f64; 3], SessionError> {
        let metadata = self.metadata.as_ref().ok_or_else(|| {
            SessionError::Annotation(
                "open an OME-Zarr dataset before projecting annotations".into(),
            )
        })?;
        let multiscale = metadata
            .multiscales
            .first()
            .ok_or_else(|| SessionError::Annotation("dataset has no multiscale metadata".into()))?;
        let axis_index = |name: &str| {
            multiscale
                .axes
                .iter()
                .position(|axis| axis.name.eq_ignore_ascii_case(name))
        };
        let x = axis_index("x")
            .ok_or_else(|| SessionError::Annotation("multiscale lacks an x axis".into()))?;
        let y = axis_index("y")
            .ok_or_else(|| SessionError::Annotation("multiscale lacks a y axis".into()))?;
        let z = axis_index("z");
        let mut world = vec![0.0; multiscale.axes.len()];
        world[x] = physical[0];
        world[y] = physical[1];
        if let Some(z) = z {
            world[z] = physical[2];
        }
        let voxel = level_transform(multiscale, 0)
            .and_then(|transform| transform.inverse_apply(&world))
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        let voxel_z = match z {
            Some(z) => voxel[z],
            None => {
                physical[2]
                    / portable_axis_aligned_transform(multiscale, 0)
                        .map_err(|error| SessionError::Annotation(error.to_string()))?
                        .scale[2]
            }
        };
        let xyz = [voxel[x], voxel[y], voxel_z];
        if xyz.iter().any(|value| !value.is_finite() || *value < 0.0) {
            return Err(SessionError::Annotation(
                "physical point maps outside voxel space".into(),
            ));
        }
        if let Some(shape) = self.voxel_shape_xyz {
            if xyz
                .iter()
                .zip(shape)
                .any(|(value, extent)| *value > extent as f64)
            {
                return Err(SessionError::Annotation(
                    "physical point maps outside array bounds".into(),
                ));
            }
        }
        Ok(xyz)
    }

    /// Projects the visible perimeter of a persisted annotation to display-only level-zero voxel
    /// points. Rectangles and ellipses deliberately become their outlines here: physical scene
    /// geometry remains authoritative while the 2D canvas receives enough points to draw the
    /// same shape without inventing a voxel-aligned ROI.
    /// A caller must keep the physical geometry as the source of truth and avoid drawing a
    /// marker if any vertex cannot be inverted safely.
    pub fn annotation_voxel_points(
        &self,
        annotation: &Annotation,
    ) -> Result<Vec<[u64; 3]>, SessionError> {
        let points: Vec<[f64; 3]> = match &annotation.geometry {
            AnnotationGeometry::Point(point) => vec![*point],
            AnnotationGeometry::Polyline(points) | AnnotationGeometry::Polygon(points) => {
                points.clone()
            }
            // A mesh has topology, not a single perimeter: avoid joining vertices into a false 2D polygon.
            AnnotationGeometry::TriangleMesh { .. } => return Ok(Vec::new()),
            AnnotationGeometry::Rectangle { center, half_axes } => {
                let [first, second] = *half_axes;
                vec![
                    std::array::from_fn(|axis| center[axis] - first[axis] - second[axis]),
                    std::array::from_fn(|axis| center[axis] + first[axis] - second[axis]),
                    std::array::from_fn(|axis| center[axis] + first[axis] + second[axis]),
                    std::array::from_fn(|axis| center[axis] - first[axis] + second[axis]),
                ]
            }
            AnnotationGeometry::Ellipse { center, radii } => (0..32)
                .map(|index| {
                    let angle = std::f64::consts::TAU * index as f64 / 32.0;
                    std::array::from_fn(|axis| {
                        center[axis] + radii[0][axis] * angle.cos() + radii[1][axis] * angle.sin()
                    })
                })
                .collect(),
        };
        points
            .iter()
            .copied()
            .map(|physical| self.physical_point_voxel_xyz(physical))
            .collect()
    }

    /// Removes an annotation by its stable session-local identifier. Coordinates remain owned by
    /// the scene until this explicit operation; reopening a dataset is the other deliberate
    /// reset boundary.
    pub fn remove_annotation(&mut self, id: AnnotationId) -> Result<Annotation, SessionError> {
        let removed = self.scene.remove_annotation(id).ok_or_else(|| {
            SessionError::Annotation(format!("annotation {} does not exist", id.0))
        })?;
        self.refresh_annotation_overlays();
        Ok(removed)
    }

    /// Export only stable physical annotation state. This is an explicit desktop action; the
    /// app never writes annotations merely by opening a dataset.
    pub fn export_annotations(&self, path: impl AsRef<Path>) -> Result<(), SessionError> {
        let dataset_root = self.dataset_root.as_ref().ok_or_else(|| {
            SessionError::AnnotationDocument(
                "open an OME-Zarr dataset before exporting annotations".into(),
            )
        })?;
        let document = AnnotationDocument {
            format_version: if self
                .annotations()
                .iter()
                .any(|a| matches!(a.geometry, AnnotationGeometry::TriangleMesh { .. }))
            {
                ANNOTATION_DOCUMENT_VERSION
            } else {
                1
            },
            dataset_root: dataset_root.display().to_string(),
            coordinate_units: self.annotation_coordinate_units(),
            annotations: self.annotations().to_vec(),
        };
        let encoded = serde_json::to_vec_pretty(&document)
            .map_err(|error| SessionError::AnnotationDocument(error.to_string()))?;
        fs::write(path, encoded)
            .map_err(|error| SessionError::AnnotationDocument(error.to_string()))
    }

    /// Validate the entire document before changing session state. Importing annotations for a
    /// different canonical root is rejected rather than relying on coincidental voxel geometry.
    pub fn import_annotations(&mut self, path: impl AsRef<Path>) -> Result<(), SessionError> {
        self.import_annotation_document(path.as_ref(), false)
    }

    /// Merge a dataset-bound document atomically, assigning fresh IDs while retaining existing annotations.
    pub fn merge_annotations(&mut self, path: impl AsRef<Path>) -> Result<(), SessionError> {
        self.import_annotation_document(path.as_ref(), true)
    }

    fn annotation_coordinate_units(&self) -> Option<String> {
        let (_, units) = self.spatial_calibration().ok()?;
        let first = units[0].clone()?;
        units
            .iter()
            .all(|u| u.as_deref() == Some(first.as_str()))
            .then_some(first)
    }

    fn import_annotation_document(&mut self, path: &Path, merge: bool) -> Result<(), SessionError> {
        let bytes =
            fs::read(path).map_err(|error| SessionError::AnnotationDocument(error.to_string()))?;
        let document: AnnotationDocument = serde_json::from_slice(&bytes)
            .map_err(|error| SessionError::AnnotationDocument(error.to_string()))?;
        if !(1..=ANNOTATION_DOCUMENT_VERSION).contains(&document.format_version) {
            return Err(SessionError::AnnotationDocument(format!(
                "unsupported annotation document version {}",
                document.format_version
            )));
        }
        let dataset_root = self.dataset_root.as_ref().ok_or_else(|| {
            SessionError::AnnotationDocument(
                "open an OME-Zarr dataset before importing annotations".into(),
            )
        })?;
        if document.dataset_root != dataset_root.display().to_string() {
            return Err(SessionError::AnnotationDocument(
                "annotation document belongs to a different dataset root".into(),
            ));
        }
        let has_mesh = document
            .annotations
            .iter()
            .any(|a| matches!(a.geometry, AnnotationGeometry::TriangleMesh { .. }));
        if has_mesh
            && (document.format_version < 2
                || document.coordinate_units.is_none()
                || document.coordinate_units != self.annotation_coordinate_units())
        {
            return Err(SessionError::AnnotationDocument(
                "mesh document requires version 2 and matching explicit physical coordinate units"
                    .into(),
            ));
        }
        let mut scene = if merge {
            self.scene.clone()
        } else {
            Scene::default()
        };
        let mut next_annotation_id = if merge {
            self.next_annotation_id
        } else {
            0_u64
        };
        for mut annotation in document.annotations {
            if merge {
                annotation.id = AnnotationId(next_annotation_id);
            }
            annotation
                .geometry
                .validate()
                .map_err(|error| SessionError::AnnotationDocument(error.to_string()))?;
            next_annotation_id =
                next_annotation_id.max(annotation.id.0.checked_add(1).ok_or_else(|| {
                    SessionError::AnnotationDocument(
                        "annotation identifier space is exhausted".into(),
                    )
                })?);
            scene
                .insert_annotation(annotation)
                .map_err(|error| SessionError::AnnotationDocument(error.to_string()))?;
        }
        self.scene = scene;
        self.refresh_annotation_overlays();
        self.next_annotation_id = next_annotation_id;
        Ok(())
    }

    /// Test-only: a point at an exact physical position, bypassing voxel rounding. Pick tests
    /// place annotations on a pixel's own ray at a chosen distance from the first-opacity
    /// surface, which only means something if the point is *exactly* there.
    #[cfg(test)]
    pub fn add_point_annotation_physical(
        &mut self,
        label: impl Into<String>,
        physical: [f64; 3],
    ) -> Result<Annotation, SessionError> {
        let geometry = AnnotationGeometry::Point(physical);
        geometry
            .validate()
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        self.insert_annotation(label, geometry)
    }

    /// Add a point from the linked slice crosshair. `voxel_xyz` is converted through the first
    /// displayed NGFF level before being retained, so annotations never encode an accidental
    /// cubic-voxel assumption.
    pub fn add_point_annotation(
        &mut self,
        label: impl Into<String>,
        voxel_xyz: [u64; 3],
    ) -> Result<Annotation, SessionError> {
        self.validate_voxel_point(voxel_xyz)?;
        let physical = self.physical_point(voxel_xyz)?;
        self.insert_annotation(label, AnnotationGeometry::Point(physical))
    }

    /// Add a polygon from level-zero voxel vertices. The persisted geometry is converted through
    /// the declared NGFF transform point-by-point, so a planar 2D ROI remains physically correct
    /// on anisotropic data rather than storing display-pixel or cubic-voxel coordinates.
    pub fn add_polygon_annotation(
        &mut self,
        label: impl Into<String>,
        voxel_points: impl IntoIterator<Item = [u64; 3]>,
    ) -> Result<Annotation, SessionError> {
        // Stop consuming as soon as the bounded document format is exceeded.  This method is
        // also used below the Tauri command boundary, so callers passing a streaming iterator
        // cannot force an unbounded intermediate allocation before validation.
        let voxel_points = voxel_points
            .into_iter()
            .take(MAX_ANNOTATION_VERTICES + 1)
            .collect::<Vec<_>>();
        if voxel_points.len() > MAX_ANNOTATION_VERTICES {
            return Err(SessionError::Annotation(format!(
                "annotation has more than {MAX_ANNOTATION_VERTICES} vertices"
            )));
        }
        let physical = voxel_points
            .into_iter()
            .map(|point| {
                self.validate_voxel_point(point)?;
                self.physical_point(point)
            })
            .collect::<Result<Vec<_>, _>>()?;
        self.insert_annotation(label, AnnotationGeometry::Polygon(physical))
    }

    /// Add an axis-aligned-on-the-selected-slice rectangle from opposite level-zero voxel
    /// corners. The resulting centre and half axes remain fully physical, so anisotropic and
    /// affine NGFF datasets do not acquire display-pixel geometry.
    pub fn add_rectangle_annotation(
        &mut self,
        label: impl Into<String>,
        first: [u64; 3],
        opposite: [u64; 3],
    ) -> Result<Annotation, SessionError> {
        let (center, half_axes) = self.planar_roi_basis(first, opposite)?;
        self.insert_annotation(label, AnnotationGeometry::Rectangle { center, half_axes })
    }

    /// Add an ellipse inscribed in the rectangle defined by two opposite voxel corners.
    pub fn add_ellipse_annotation(
        &mut self,
        label: impl Into<String>,
        first: [u64; 3],
        opposite: [u64; 3],
    ) -> Result<Annotation, SessionError> {
        let (center, radii) = self.planar_roi_basis(first, opposite)?;
        self.insert_annotation(label, AnnotationGeometry::Ellipse { center, radii })
    }

    fn planar_roi_basis(
        &self,
        first: [u64; 3],
        opposite: [u64; 3],
    ) -> Result<([f64; 3], [[f64; 3]; 2]), SessionError> {
        self.validate_voxel_point(first)?;
        self.validate_voxel_point(opposite)?;
        let fixed_axes = (0..3).filter(|&axis| first[axis] == opposite[axis]).count();
        if fixed_axes != 1 {
            return Err(SessionError::Annotation(
                "rectangle and ellipse corners must share exactly one slice axis".into(),
            ));
        }
        let varying = (0..3)
            .filter(|&axis| first[axis] != opposite[axis])
            .collect::<Vec<_>>();
        let mut first_axis = first;
        first_axis[varying[0]] = opposite[varying[0]];
        let mut second_axis = first;
        second_axis[varying[1]] = opposite[varying[1]];
        let first_physical = self.physical_point(first)?;
        let opposite_physical = self.physical_point(opposite)?;
        let first_axis_physical = self.physical_point(first_axis)?;
        let second_axis_physical = self.physical_point(second_axis)?;
        Ok((
            std::array::from_fn(|axis| (first_physical[axis] + opposite_physical[axis]) * 0.5),
            [
                std::array::from_fn(|axis| {
                    (first_axis_physical[axis] - first_physical[axis]) * 0.5
                }),
                std::array::from_fn(|axis| {
                    (second_axis_physical[axis] - first_physical[axis]) * 0.5
                }),
            ],
        ))
    }

    fn insert_annotation(
        &mut self,
        label: impl Into<String>,
        geometry: AnnotationGeometry,
    ) -> Result<Annotation, SessionError> {
        let id = AnnotationId(self.next_annotation_id);
        let next_annotation_id = self.next_annotation_id.checked_add(1).ok_or_else(|| {
            SessionError::Annotation("annotation identifier space is exhausted".into())
        })?;
        let annotation = Annotation::new(id, label, geometry, [255, 216, 72])
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        self.scene
            .insert_annotation(annotation.clone())
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        self.refresh_annotation_overlays();
        self.next_annotation_id = next_annotation_id;
        Ok(annotation)
    }

    fn validate_voxel_point(&self, voxel_xyz: [u64; 3]) -> Result<(), SessionError> {
        if let Some(shape) = self.voxel_shape_xyz {
            if voxel_xyz
                .iter()
                .zip(shape)
                .any(|(value, extent)| *value >= extent)
            {
                return Err(SessionError::Annotation(
                    "annotation voxel point lies outside array bounds".into(),
                ));
            }
        }
        Ok(())
    }

    fn physical_point(&self, voxel_xyz: [u64; 3]) -> Result<[f64; 3], SessionError> {
        let metadata = self
            .metadata
            .as_ref()
            .ok_or_else(|| SessionError::Annotation("open an OME-Zarr dataset first".into()))?;
        let multiscale = metadata
            .multiscales
            .first()
            .ok_or_else(|| SessionError::Annotation("dataset has no multiscale metadata".into()))?;
        if multiscale.datasets.is_empty() {
            return Err(SessionError::Annotation(
                "dataset has no level-zero array metadata".into(),
            ));
        }
        let axis_index = |name: &str| {
            multiscale
                .axes
                .iter()
                .position(|axis| axis.name.eq_ignore_ascii_case(name))
        };
        let x = axis_index("x")
            .ok_or_else(|| SessionError::Annotation("multiscale lacks an x axis".into()))?;
        let y = axis_index("y")
            .ok_or_else(|| SessionError::Annotation("multiscale lacks a y axis".into()))?;
        let z = axis_index("z");
        let mut point = vec![0.0; multiscale.axes.len()];
        point[x] = voxel_xyz[0] as f64;
        point[y] = voxel_xyz[1] as f64;
        if let Some(z) = z {
            point[z] = voxel_xyz[2] as f64;
        }
        let transformed = level_transform(multiscale, 0)
            .and_then(|transform| transform.apply(&point))
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        let physical_z = match z {
            Some(z) => transformed[z],
            None => {
                voxel_xyz[2] as f64
                    * portable_axis_aligned_transform(multiscale, 0)
                        .map_err(|error| SessionError::Annotation(error.to_string()))?
                        .scale[2]
            }
        };
        Ok([transformed[x], transformed[y], physical_z])
    }
}

impl LocalOmeZarrSource {
    fn level_zero(root: &Path, metadata: &DatasetMetadata) -> Result<Self, SessionError> {
        Self::for_level(root, metadata, 0)
    }

    /// Admit one pyramid level of the first multiscale.
    ///
    /// The `level` field existed from the start but nothing ever set it to anything but zero, so
    /// the desktop could not express a level choice at all. Levels are ordered finest first, as
    /// NGFF declares them and as Palace's `LODTensorOperator::levels` is ordered.
    pub fn for_level(
        root: &Path,
        metadata: &DatasetMetadata,
        level: u32,
    ) -> Result<Self, SessionError> {
        let multiscale = metadata.multiscales.first().ok_or_else(|| {
            SessionError::LayerSource("dataset has no multiscale metadata".into())
        })?;
        let dataset = multiscale.datasets.get(level as usize).ok_or_else(|| {
            SessionError::LayerSource(format!(
                "dataset declares {} levels, so level {level} does not exist",
                multiscale.datasets.len()
            ))
        })?;
        let array = read_array_info(root, &dataset.path)?;
        let array_directory = root.join(&dataset.path);
        let chunk_key_encoding = if array_directory.join("zarr.json").is_file() {
            LocalChunkKeyEncoding::V3Slash
        } else if array_directory.join(".zarray").is_file() {
            match array.dimension_separator.as_deref() {
                None | Some(".") => LocalChunkKeyEncoding::V2Dot,
                Some("/") => LocalChunkKeyEncoding::V2Slash,
                Some(other) => {
                    return Err(SessionError::LayerSource(format!(
                        "array {} declares dimension_separator {other:?}; only \".\" and \"/\" exist",
                        dataset.path
                    )));
                }
            }
        } else {
            return Err(SessionError::LayerSource(format!(
                "array {} has neither zarr.json nor .zarray metadata",
                dataset.path
            )));
        };
        if array.shape.len() != multiscale.axes.len() {
            return Err(SessionError::LayerSource(format!(
                "array {} has {} dimensions but NGFF declares {} axes",
                dataset.path,
                array.shape.len(),
                multiscale.axes.len()
            )));
        }
        let axis_index = |name: &str| -> Result<u32, SessionError> {
            let matches = multiscale
                .axes
                .iter()
                .enumerate()
                .filter(|(_, axis)| axis.name.eq_ignore_ascii_case(name))
                .map(|(index, _)| index)
                .collect::<Vec<_>>();
            match matches.as_slice() {
                [index] => u32::try_from(*index).map_err(|_| {
                    SessionError::LayerSource(format!(
                        "{name} axis index cannot fit the wire contract"
                    ))
                }),
                [] => Err(SessionError::LayerSource(format!(
                    "multiscale lacks a {name} axis"
                ))),
                _ => Err(SessionError::LayerSource(format!(
                    "multiscale declares {name} more than once"
                ))),
            }
        };
        let optional_axis = |name: &str| -> Result<Option<u32>, SessionError> {
            let matches = multiscale
                .axes
                .iter()
                .enumerate()
                .filter(|(_, axis)| axis.name.eq_ignore_ascii_case(name))
                .map(|(index, _)| index)
                .collect::<Vec<_>>();
            match matches.as_slice() {
                [] => Ok(None),
                [index] => u32::try_from(*index).map(Some).map_err(|_| {
                    SessionError::LayerSource(format!(
                        "{name} axis index cannot fit the wire contract"
                    ))
                }),
                _ => Err(SessionError::LayerSource(format!(
                    "multiscale declares {name} more than once"
                ))),
            }
        };
        if multiscale.axes.iter().any(|axis| {
            !["x", "y", "z", "c", "t"]
                .iter()
                .any(|supported| axis.name.eq_ignore_ascii_case(supported))
        }) {
            return Err(SessionError::LayerSource(
                "local chunk planner supports only X/Y/Z/C/T NGFF axes".into(),
            ));
        }
        if array.chunks.len() != array.shape.len() || array.chunks.contains(&0) {
            return Err(SessionError::LayerSource(
                "array chunk shape must match array dimensions and be non-zero".into(),
            ));
        }
        Ok(Self {
            root: root.display().to_string(),
            multiscale_index: 0,
            level,
            array_path: dataset.path.clone(),
            axes: multiscale
                .axes
                .iter()
                .map(|axis| axis.name.clone())
                .collect(),
            shape: array.shape,
            chunk_shape: array.chunks,
            dtype: array.dtype,
            chunk_key_encoding,
            spatial_axes_xyz: [
                axis_index("x")?,
                axis_index("y")?,
                optional_axis("z")?.unwrap_or(VIRTUAL_SPATIAL_AXIS),
            ],
            channel_axis: optional_axis("c")?,
            time_axis: optional_axis("t")?,
            timepoint: 0,
        })
    }
}

/// The axis-aligned physical transform of one pyramid level.
///
/// NGFF declares coordinate transformations **per dataset**, composed with the multiscale's shared
/// ones, which `level_transform` already does. This previously hard-coded level zero, so admitting
/// a coarser level would have rendered it with the finest level's physical extent.
/// Build an image layer from a dataset's NGFF metadata at one level: the level's source, an
/// axis-aligned transform, and one channel state per source channel with `omero`'s active
/// channels enabled and their colours and windows applied.
fn image_layer_for_dataset(
    layer_id: LayerId,
    name: impl Into<String>,
    root: &Path,
    metadata: &DatasetMetadata,
    level: u32,
) -> Result<(Layer, LocalOmeZarrSource), SessionError> {
    let source = LocalOmeZarrSource::for_level(root, metadata, level)?;
    let multiscale = metadata
        .multiscales
        .first()
        .ok_or_else(|| SessionError::LayerSource("dataset has no multiscale metadata".into()))?;
    let transform = portable_axis_aligned_transform(multiscale, level as usize)?;
    let channel_count = source
        .channel_axis
        .map(|axis| source.shape[axis as usize])
        .unwrap_or(1);
    if channel_count == 0 {
        return Err(SessionError::LayerSource(
            "source has zero display channels".into(),
        ));
    }
    let mut active_channels = metadata
        .omero
        .as_ref()
        .map(|omero| {
            omero
                .channels
                .iter()
                .enumerate()
                .filter_map(|(index, channel)| channel.active.then_some(index))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if active_channels.is_empty() {
        active_channels.push(0);
    }
    let channel_count = usize::try_from(channel_count).map_err(|_| {
        SessionError::LayerSource("source channel count does not fit this platform".into())
    })?;
    if active_channels.iter().any(|&index| index >= channel_count) {
        return Err(SessionError::LayerSource(format!(
            "an OME display channel exceeds source channel count {channel_count}"
        )));
    }
    if active_channels.len() > 4 {
        return Err(SessionError::LayerSource(format!(
            "OME selects {} display channels but the portable pool has four page bindings",
            active_channels.len()
        )));
    }
    // This vector's position is the source C address. Preserve a disabled prefix rather
    // than collapsing the selected OME channel to slot zero.
    let dtype_max = match source.dtype.as_str() {
        "uint8" | "|u1" => 255.0,
        "uint16" | "<u2" => 65_535.0,
        "uint32" | "<u4" => u32::MAX as f64,
        _ => 1.0,
    };
    let mut used_colors = Vec::new();
    let channels = (0..channel_count)
        .map(|index| {
            let display = metadata
                .omero
                .as_ref()
                .and_then(|omero| omero.channels.get(index));
            let enabled = active_channels.contains(&index);
            let label = display
                .and_then(|channel| channel.label.as_deref())
                .unwrap_or("");
            let wanted = if channel_count == 1 {
                [255, 255, 255]
            } else {
                display
                    .and_then(|channel| channel.color.as_deref())
                    .and_then(parse_srgb_hex)
                    .or_else(|| color_from_channel_name(label))
                    .unwrap_or_else(|| default_channel_color(index))
            };
            let color_srgb = if used_colors.contains(&wanted) {
                (0..32)
                    .map(default_channel_color)
                    .find(|color| !used_colors.contains(color))
                    .unwrap_or(wanted)
            } else {
                wanted
            };
            used_colors.push(color_srgb);
            // A declared window spanning the whole integer dtype is what converters write when
            // they know nothing about the data; for camera data in a uint16 container it shows
            // an all-black image. Treat it like a missing window and sample instead.
            let window = display
                .and_then(|channel| channel.window)
                .map(|window| [window.start, window.end])
                .filter(|window| !(dtype_max > 1.0 && *window == [0.0, dtype_max]))
                .or_else(|| sampled_window(root, metadata, index))
                .unwrap_or([0.0, dtype_max]);
            let selected_window = ChannelWindow::new(window[0], window[1]).map_err(|error| {
                SessionError::LayerSource(format!("invalid OME display window: {error}"))
            })?;
            ChannelState::new(enabled, color_srgb, selected_window, 1.0)
                .map_err(|error| SessionError::LayerSource(error.to_string()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let name = multiscale
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| name.into());
    Ok((Layer::image(layer_id, name, transform, channels), source))
}

/// Choose a useful initial window when OMERO display metadata is absent or uninformative. Read
/// one bounded coarse level and use its 1st/99th percentiles, so float microscopy and tomography
/// data, and integer camera data far below its dtype maximum, do not start all black or white.
fn sampled_window(root: &Path, metadata: &DatasetMetadata, channel: usize) -> Option<[f64; 2]> {
    let levels = metadata.multiscales.first()?.datasets.len();
    let source = (0..levels)
        .rev()
        .filter_map(|level| LocalOmeZarrSource::for_level(root, metadata, level as u32).ok())
        .find(|source| {
            let samples = source
                .spatial_axes_xyz
                .iter()
                .filter(|axis| **axis != VIRTUAL_SPATIAL_AXIS)
                .try_fold(1_u64, |count, axis| {
                    count.checked_mul(source.shape[*axis as usize])
                });
            samples.is_some_and(|samples| (4_096..=1_048_576).contains(&samples))
        })?;
    let mut start = vec![0_u64; source.shape.len()];
    let mut shape = source.shape.clone();
    if let Some(axis) = source.channel_axis {
        start[axis as usize] = channel as u64;
        shape[axis as usize] = 1;
    }
    if let Some(axis) = source.time_axis {
        shape[axis as usize] = 1;
    }
    // Averaged pyramid levels may be floating point even when the native image
    // is integer. portable_words encodes according to the selected level, so
    // decode its words using that same scalar representation.
    let float = portable_scalar_type(&source.dtype).ok()? == PortableScalarType::Float32;
    let bytes = read_array_region(root, &source.array_path, &start, &shape).ok()?;
    let mut samples = portable_words(&bytes, &source.dtype)
        .ok()?
        .into_iter()
        .map(|word| {
            if float {
                f32::from_bits(word)
            } else {
                word as f32
            }
        })
        .filter(|value| value.is_finite())
        .collect::<Vec<_>>();
    if samples.is_empty() {
        return None;
    }
    samples.sort_unstable_by(f32::total_cmp);
    let percentile =
        |numerator: usize| samples[(samples.len().saturating_sub(1) * numerator) / 100] as f64;
    let mut window = [percentile(1), percentile(99)];
    if window[0] >= window[1] {
        window = [samples[0] as f64, *samples.last()? as f64];
    }
    if window[0] >= window[1] {
        let margin = window[0].abs().max(1.0) * 0.01;
        window = [window[0] - margin, window[1] + margin];
    }
    Some(window)
}

fn portable_axis_aligned_transform(
    multiscale: &Multiscale,
    level: usize,
) -> Result<LayerTransform, SessionError> {
    let transform = level_transform(multiscale, level)
        .map_err(|error| SessionError::LayerSource(error.to_string()))?;
    let axis = |name: &str| {
        multiscale
            .axes
            .iter()
            .position(|candidate| candidate.name.eq_ignore_ascii_case(name))
    };
    let xyz = [
        Some(
            axis("x")
                .ok_or_else(|| SessionError::LayerSource("multiscale lacks an x axis".into()))?,
        ),
        Some(
            axis("y")
                .ok_or_else(|| SessionError::LayerSource("multiscale lacks a y axis".into()))?,
        ),
        axis("z"),
    ];
    let matrix = transform.matrix();
    let mut scale = [0.0_f64; 3];
    let mut translation = [0.0_f64; 3];
    for (target, row) in xyz.iter().copied().enumerate() {
        let Some(row) = row else { continue };
        for (column, value) in matrix[row].iter().take(multiscale.axes.len()).enumerate() {
            if Some(column) != xyz[target] && value.abs() > 1e-10 {
                return Err(SessionError::LayerSource(
                    "native portable default layer requires an axis-aligned NGFF transform".into(),
                ));
            }
        }
        scale[target] = matrix[row][row];
        translation[target] = matrix[row][multiscale.axes.len()];
    }
    if xyz[2].is_none() {
        // Give a 2D image one physically meaningful voxel of thickness. Using the smaller
        // in-plane spacing avoids an exaggerated slab for non-square pixels.
        scale[2] = scale[0].abs().min(scale[1].abs());
        translation[2] = 0.0;
    }
    LayerTransform::new(scale, translation)
        .map_err(|error| SessionError::LayerSource(error.to_string()))
}

fn parse_srgb_hex(value: &str) -> Option<[u8; 3]> {
    let value = value.strip_prefix('#').unwrap_or(value);
    if value.len() != 6 || !value.as_bytes().iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    Some([
        u8::from_str_radix(&value[0..2], 16).ok()?,
        u8::from_str_radix(&value[2..4], 16).ok()?,
        u8::from_str_radix(&value[4..6], 16).ok()?,
    ])
}

fn default_channel_color(index: usize) -> [u8; 3] {
    const COLORS: [[u8; 3]; 6] = [
        [0, 255, 0],
        [255, 0, 255],
        [0, 255, 255],
        [255, 255, 0],
        [255, 0, 0],
        [0, 0, 255],
    ];
    COLORS[index % COLORS.len()]
}

fn color_from_channel_name(label: &str) -> Option<[u8; 3]> {
    let name = label.to_ascii_lowercase();
    const RULES: &[(&[&str], [u8; 3])] = &[
        (
            &[
                "dapi", "hoechst", "draq5", "draq 5", "to-pro-3", "topro3", "nucblue", "nuclear",
                "nuclei",
            ],
            [25, 63, 255],
        ),
        (
            &[
                "fitc",
                "gfp",
                "egfp",
                "yfp",
                "alexa 488",
                "alexa488",
                "af488",
                "fluor 488",
                "cy2",
            ],
            [0, 255, 0],
        ),
        (
            &[
                "cy3",
                "tritc",
                "alexa 555",
                "alexa555",
                "af555",
                "alexa 568",
                "alexa568",
                "af568",
                "fluor 555",
                "fluor 568",
            ],
            [255, 114, 0],
        ),
        (
            &[
                "rfp",
                "dsred",
                "mcherry",
                "tdtomato",
                "texas red",
                "alexa 594",
                "alexa594",
                "af594",
                "fluor 594",
            ],
            [255, 0, 0],
        ),
        (
            &[
                "cy5",
                "alexa 647",
                "alexa647",
                "af647",
                "fluor 647",
                "cy5.5",
                "alexa 660",
                "alexa660",
                "af660",
            ],
            [255, 0, 255],
        ),
        (&["hematoxylin", "haematoxylin"], [63, 89, 255]),
        (&["eosin"], [255, 89, 140]),
    ];
    RULES
        .iter()
        .find(|(needles, _)| needles.iter().any(|needle| name.contains(needle)))
        .map(|(_, color)| *color)
}

fn portable_words(bytes: &[u8], dtype: &str) -> Result<Vec<u32>, SessionError> {
    let width = portable_dtype_width(dtype)?;
    if !bytes.len().is_multiple_of(width) {
        return Err(SessionError::LayerSource(format!(
            "{dtype} chunk has {} bytes, not a multiple of {width}",
            bytes.len()
        )));
    }
    let words = match dtype {
        "uint8" | "|u1" | "bool" | "|b1" => bytes.iter().map(|&value| u32::from(value)).collect(),
        "int8" | "|i1" => bytes
            .iter()
            .map(|&value| f32::from(value as i8).to_bits())
            .collect(),
        "uint16" | "<u2" => bytes
            .chunks_exact(2)
            .map(|v| u32::from(u16::from_le_bytes([v[0], v[1]])))
            .collect(),
        ">u2" => bytes
            .chunks_exact(2)
            .map(|v| u32::from(u16::from_le_bytes([v[0], v[1]])))
            .collect(),
        "int16" | "<i2" | ">i2" => bytes
            .chunks_exact(2)
            .map(|v| {
                let value = i16::from_le_bytes([v[0], v[1]]);
                f32::from(value).to_bits()
            })
            .collect(),
        "uint32" | "<u4" | ">u4" => bytes
            .chunks_exact(4)
            .map(|v| u32::from_le_bytes([v[0], v[1], v[2], v[3]]))
            .collect(),
        "int32" | "<i4" | ">i4" => bytes
            .chunks_exact(4)
            .map(|v| {
                let value = i32::from_le_bytes([v[0], v[1], v[2], v[3]]);
                (value as f32).to_bits()
            })
            .collect(),
        "float32" | "<f4" | ">f4" => bytes
            .chunks_exact(4)
            .map(|v| {
                let bits = u32::from_le_bytes([v[0], v[1], v[2], v[3]]);
                f32::from_bits(bits).to_bits()
            })
            .collect(),
        "uint64" | "<u8" | ">u8" => bytes
            .chunks_exact(8)
            .map(|v| {
                let bytes: [u8; 8] = v.try_into().expect("eight-byte chunk");
                let value = u64::from_le_bytes(bytes);
                (value as f32).to_bits()
            })
            .collect(),
        "int64" | "<i8" | ">i8" => bytes
            .chunks_exact(8)
            .map(|v| {
                let bytes: [u8; 8] = v.try_into().expect("eight-byte chunk");
                let value = i64::from_le_bytes(bytes);
                (value as f32).to_bits()
            })
            .collect(),
        "float64" | "<f8" | ">f8" => bytes
            .chunks_exact(8)
            .map(|v| {
                let bytes: [u8; 8] = v.try_into().expect("eight-byte chunk");
                let bits = u64::from_le_bytes(bytes);
                (f64::from_bits(bits) as f32).to_bits()
            })
            .collect(),
        _ => unreachable!("validated portable dtype"),
    };
    Ok(words)
}

fn native_chunk_scalar(dtype: &str) -> Result<NativeChunkScalar, SessionError> {
    match dtype {
        "uint8" | "|u1" | "bool" | "|b1" => Ok(NativeChunkScalar::U8),
        "uint16" | "<u2" | ">u2" => Ok(NativeChunkScalar::U16),
        "uint32" | "<u4" | ">u4" => Ok(NativeChunkScalar::U32),
        "float32" | "<f4" | ">f4" => Ok(NativeChunkScalar::F32),
        // Signed integers and wider scalars already enter Palace as float32. Preserve that exact
        // conversion for the typed 2D route rather than inventing more browser texture kinds.
        other => {
            portable_dtype_width(other)?;
            Ok(NativeChunkScalar::F32)
        }
    }
}

fn native_chunk_words(bytes: &[u8], scalar: NativeChunkScalar) -> Result<Vec<u32>, SessionError> {
    if !bytes.len().is_multiple_of(scalar.bytes()) {
        return Err(SessionError::LayerSource(format!(
            "native {:?} chunk has {} incomplete bytes",
            scalar,
            bytes.len()
        )));
    }
    Ok(match scalar {
        NativeChunkScalar::U8 => bytes.iter().map(|&value| u32::from(value)).collect(),
        NativeChunkScalar::U16 => bytes
            .chunks_exact(2)
            .map(|value| u32::from(u16::from_le_bytes([value[0], value[1]])))
            .collect(),
        NativeChunkScalar::U32 | NativeChunkScalar::F32 => bytes
            .chunks_exact(4)
            .map(|value| u32::from_le_bytes(value.try_into().expect("four-byte scalar")))
            .collect(),
    })
}

pub(crate) fn portable_dtype_width(dtype: &str) -> Result<usize, SessionError> {
    match dtype {
        "uint8" | "|u1" | "int8" | "|i1" | "bool" | "|b1" => Ok(1),
        "uint16" | "<u2" | ">u2" | "int16" | "<i2" | ">i2" => Ok(2),
        "uint32" | "<u4" | ">u4" | "int32" | "<i4" | ">i4" | "float32" | "<f4" | ">f4" => Ok(4),
        "uint64" | "<u8" | ">u8" | "int64" | "<i8" | ">i8" | "float64" | "<f8" | ">f8" => Ok(8),
        dtype => Err(SessionError::LayerSource(format!(
            "portable chunk loader does not support scalar dtype {dtype}"
        ))),
    }
}

fn blockflow_dtype(dtype: &str) -> Result<Dtype, SessionError> {
    match dtype {
        "bool" | "|b1" => Ok(Dtype::Bool),
        "uint8" | "|u1" => Ok(Dtype::U8),
        "int8" | "|i1" => Ok(Dtype::I8),
        "uint16" | "<u2" | ">u2" => Ok(Dtype::U16),
        "int16" | "<i2" | ">i2" => Ok(Dtype::I16),
        "uint32" | "<u4" | ">u4" => Ok(Dtype::U32),
        "int32" | "<i4" | ">i4" => Ok(Dtype::I32),
        "uint64" | "<u8" | ">u8" => Ok(Dtype::U64),
        "int64" | "<i8" | ">i8" => Ok(Dtype::I64),
        "float32" | "<f4" | ">f4" => Ok(Dtype::F32),
        "float64" | "<f8" | ">f8" => Ok(Dtype::F64),
        dtype => Err(SessionError::LayerSource(format!(
            "Blockflow source cache does not support scalar dtype {dtype}"
        ))),
    }
}

pub(crate) fn portable_scalar_type(dtype: &str) -> Result<PortableScalarType, SessionError> {
    match dtype {
        "uint8" | "|u1" | "bool" | "|b1" => Ok(PortableScalarType::Uint8),
        "uint16" | "<u2" | ">u2" => Ok(PortableScalarType::Uint16),
        "uint32" | "<u4" | ">u4" => Ok(PortableScalarType::Uint32),
        "int8" | "|i1" | "int16" | "<i2" | ">i2" | "int32" | "<i4" | ">i4" | "int64" | "<i8"
        | ">i8" | "uint64" | "<u8" | ">u8" | "float32" | "<f4" | ">f4" | "float64" | "<f8"
        | ">f8" => Ok(PortableScalarType::Float32),
        dtype => Err(SessionError::LayerSource(format!(
            "portable volume admission does not support scalar dtype {dtype}"
        ))),
    }
}

fn portable_dimensions_xyz(
    address: &LocalChunkAddress,
    source: &LocalOmeZarrSource,
    layer_id: LayerId,
) -> Result<[u32; 3], SessionError> {
    let dimension = |xyz: usize| {
        u32::try_from(source.logical_extent_xyz(&address.logical_extent, xyz)).map_err(|_| {
            SessionError::LayerSource(format!(
                "layer {} chunk extent does not fit portable u32 dimensions",
                layer_id.0
            ))
        })
    };
    Ok([dimension(0)?, dimension(1)?, dimension(2)?])
}

/// Decode one array-order Zarr chunk into the portable recorder's X-fastest XYZ word order.
/// C/T axes have logical extent one for every admitted chunk, but remain in the stride
/// calculation so arbitrary declared X/Y/Z ordering cannot silently transpose a volume.
fn portable_words_xyz(
    bytes: &[u8],
    address: &LocalChunkAddress,
    source: &LocalOmeZarrSource,
) -> Result<Vec<u32>, SessionError> {
    let source_words = portable_words(bytes, &source.dtype)?;
    if address.logical_extent.len() != source.axes.len() {
        return Err(SessionError::LayerSource(
            "chunk logical extent does not match its declared source axes".into(),
        ));
    }
    let expected = address
        .logical_extent
        .iter()
        .try_fold(1_usize, |count, extent| count.checked_mul(*extent as usize))
        .ok_or_else(|| SessionError::LayerSource("chunk word count overflows usize".into()))?;
    if source_words.len() != expected {
        return Err(SessionError::LayerSource(format!(
            "chunk contains {} scalar words but declared logical extent requires {expected}",
            source_words.len()
        )));
    }
    let dimensions = portable_dimensions_xyz(address, source, LayerId(0))?;
    let mut strides = vec![1_usize; source.axes.len()];
    for axis in (0..source.axes.len()).rev().skip(1) {
        strides[axis] = strides[axis + 1]
            .checked_mul(address.logical_extent[axis + 1] as usize)
            .ok_or_else(|| SessionError::LayerSource("chunk stride overflows usize".into()))?;
    }
    let axes = source
        .spatial_axes_xyz
        .map(|axis| (axis != VIRTUAL_SPATIAL_AXIS).then_some(axis as usize));
    let mut result = Vec::with_capacity(expected);
    for z in 0..dimensions[2] as usize {
        for y in 0..dimensions[1] as usize {
            for x in 0..dimensions[0] as usize {
                let coordinate = [x, y, z];
                let index: usize = axes
                    .iter()
                    .enumerate()
                    .filter_map(|(xyz, axis)| axis.map(|axis| coordinate[xyz] * strides[axis]))
                    .sum();
                result.push(source_words[index]);
            }
        }
    }
    Ok(result)
}

/// Canonical X-fastest XYZ values at the narrowest browser texture width which preserves the
/// source contract. The source cache remains in native bytes; no `u32` expansion occurs here.
fn portable_native_bytes_xyz(
    bytes: &[u8],
    address: &LocalChunkAddress,
    source: &LocalOmeZarrSource,
    scalar: NativeChunkScalar,
) -> Result<Vec<u8>, SessionError> {
    let direct = matches!(
        (scalar, source.dtype.as_str()),
        (NativeChunkScalar::U8, "uint8" | "|u1" | "bool" | "|b1")
            | (NativeChunkScalar::U16, "uint16" | "<u2" | ">u2")
            | (NativeChunkScalar::U32, "uint32" | "<u4" | ">u4")
            | (NativeChunkScalar::F32, "float32" | "<f4" | ">f4")
    );
    if !direct {
        return portable_words_xyz(bytes, address, source).map(|words| {
            words
                .into_iter()
                .flat_map(u32::to_le_bytes)
                .collect::<Vec<_>>()
        });
    }
    if address.logical_extent.len() != source.axes.len() {
        return Err(SessionError::LayerSource(
            "chunk logical extent does not match its declared source axes".into(),
        ));
    }
    let expected = address
        .logical_extent
        .iter()
        .try_fold(1_usize, |count, extent| count.checked_mul(*extent as usize))
        .ok_or_else(|| SessionError::LayerSource("chunk scalar count overflows usize".into()))?;
    let width = scalar.bytes();
    if bytes.len() != expected.saturating_mul(width) {
        return Err(SessionError::LayerSource(format!(
            "chunk contains {} bytes but declared logical extent requires {}",
            bytes.len(),
            expected * width
        )));
    }
    let dimensions = portable_dimensions_xyz(address, source, LayerId(0))?;
    let mut strides = vec![1_usize; source.axes.len()];
    for axis in (0..source.axes.len()).rev().skip(1) {
        strides[axis] = strides[axis + 1]
            .checked_mul(address.logical_extent[axis + 1] as usize)
            .ok_or_else(|| SessionError::LayerSource("chunk stride overflows usize".into()))?;
    }
    let axes = source
        .spatial_axes_xyz
        .map(|axis| (axis != VIRTUAL_SPATIAL_AXIS).then_some(axis as usize));
    let mut result = Vec::with_capacity(expected * width);
    for z in 0..dimensions[2] as usize {
        for y in 0..dimensions[1] as usize {
            for x in 0..dimensions[0] as usize {
                let coordinate = [x, y, z];
                let index: usize = axes
                    .iter()
                    .enumerate()
                    .filter_map(|(xyz, axis)| axis.map(|axis| coordinate[xyz] * strides[axis]))
                    .sum();
                result.extend_from_slice(&bytes[index * width..(index + 1) * width]);
            }
        }
    }
    Ok(result)
}

/// Assemble canonical XYZ chunk words into one bounded X-fastest volume. Callers retain the
/// chunk plan as authority; this helper rejects a hole or overlap rather than guessing a fill.
type PortableTileAssembly = (Vec<u32>, [u32; 3], [u64; 3]);

fn assemble_portable_xyz_tiles(
    tiles: &[(LocalChunkAddress, Vec<u32>)],
    source: &LocalOmeZarrSource,
) -> Result<PortableTileAssembly, SessionError> {
    let first = tiles
        .first()
        .ok_or_else(|| SessionError::LayerSource("portable tile set is empty".into()))?;
    let chunk_shape: [u64; 3] = std::array::from_fn(|axis| source.spatial_chunk_shape(axis));
    let origin_chunk: [u64; 3] = std::array::from_fn(|axis| {
        tiles
            .iter()
            .map(|(address, _)| address.spatial_chunk_xyz[axis])
            .min()
            .unwrap()
    });
    let origin = std::array::from_fn(|axis| origin_chunk[axis] * chunk_shape[axis]);
    let end: [u64; 3] = std::array::from_fn(|axis| {
        tiles
            .iter()
            .map(|(address, _)| {
                address.spatial_chunk_xyz[axis] * chunk_shape[axis]
                    + source.logical_extent_xyz(&address.logical_extent, axis)
            })
            .max()
            .unwrap()
    });
    let dimensions: [u32; 3] =
        std::array::from_fn(|axis| u32::try_from(end[axis] - origin[axis]).unwrap_or(0));
    if dimensions.contains(&0) {
        return Err(SessionError::LayerSource(
            "portable tile extent is invalid".into(),
        ));
    }
    let count = dimensions
        .iter()
        .try_fold(1_usize, |n, &d| n.checked_mul(d as usize))
        .ok_or_else(|| SessionError::LayerSource("portable tile volume overflows usize".into()))?;
    if count > 4 * 1024 * 1024 {
        return Err(SessionError::LayerSource(
            "portable tile volume exceeds four-page word capacity".into(),
        ));
    }
    let mut words = vec![0; count];
    let mut covered = vec![false; count];
    for (address, tile) in tiles {
        let dims = portable_dimensions_xyz(address, source, LayerId(0))?;
        if tile.len()
            != dims
                .iter()
                .try_fold(1_usize, |n, &d| n.checked_mul(d as usize))
                .unwrap_or(usize::MAX)
        {
            return Err(SessionError::LayerSource(
                "portable tile word count disagrees with its dimensions".into(),
            ));
        }
        let offset: [usize; 3] = std::array::from_fn(|axis| {
            (address.spatial_chunk_xyz[axis] * chunk_shape[axis] - origin[axis]) as usize
        });
        for z in 0..dims[2] as usize {
            for y in 0..dims[1] as usize {
                for x in 0..dims[0] as usize {
                    let dst = (offset[2] + z) * dimensions[1] as usize * dimensions[0] as usize
                        + (offset[1] + y) * dimensions[0] as usize
                        + offset[0]
                        + x;
                    let src = z * dims[1] as usize * dims[0] as usize + y * dims[0] as usize + x;
                    if covered[dst] {
                        return Err(SessionError::LayerSource("portable tiles overlap".into()));
                    }
                    words[dst] = tile[src];
                    covered[dst] = true;
                }
            }
        }
    }
    if covered.iter().any(|covered| !covered) {
        return Err(SessionError::LayerSource(
            "portable tiles leave a spatial gap".into(),
        ));
    }
    let _ = first;
    Ok((words, dimensions, origin))
}

#[cfg(test)]
pub(crate) fn write_placement_test_store(
    root: &std::path::Path,
    channels: usize,
    levels: usize,
    spacing: [f64; 3],
) {
    write_placement_test_store_with_translation(root, channels, levels, spacing, [0.; 3]);
}

#[cfg(test)]
pub(crate) fn write_placement_test_store_with_translation(
    root: &std::path::Path,
    channels: usize,
    levels: usize,
    spacing: [f64; 3],
    translation: [f64; 3],
) {
    use serde_json::json;
    use std::fs;
    fs::create_dir_all(root).unwrap();
    let datasets=(0..levels).map(|l|json!({"path":l.to_string(),"coordinateTransformations":[{"type":"scale","scale":[1.,spacing[2],spacing[1]*(1<<l) as f64,spacing[0]*(1<<l) as f64]},{"type":"translation","translation":[0.,translation[2],translation[1],translation[0]]}]})).collect::<Vec<_>>();
    let metadata = json!({"zarr_format":3,"node_type":"group","attributes":{
        "multiscales":[{"version":"0.4","axes":[{"name":"c","type":"channel"},{"name":"z","type":"space","unit":"micrometer"},{"name":"y","type":"space","unit":"micrometer"},{"name":"x","type":"space","unit":"micrometer"}],"datasets":datasets}],
        "omero":{"channels":(0..channels).map(|_|json!({"active":true,"window":{"start":0,"end":4000,"min":0,"max":65535}})).collect::<Vec<_>>()}
    }});
    fs::write(
        root.join("zarr.json"),
        serde_json::to_vec(&metadata).unwrap(),
    )
    .unwrap();
    for level in 0..levels {
        let side = 8 >> level;
        let array = root.join(level.to_string());
        fs::create_dir_all(&array).unwrap();
        let md = json!({"zarr_format":3,"node_type":"array","shape":[channels,4,side,side],"data_type":"uint16","chunk_grid":{"name":"regular","configuration":{"chunk_shape":[1,4,side,side]}},"chunk_key_encoding":{"name":"default","configuration":{"separator":"/"}},"fill_value":0,"codecs":[{"name":"bytes","configuration":{"endian":"little"}}],"attributes":{}});
        fs::write(array.join("zarr.json"), serde_json::to_vec(&md).unwrap()).unwrap();
        for channel in 0..channels {
            let directory = array.join(format!("c/{channel}/0/0"));
            fs::create_dir_all(&directory).unwrap();
            let mut values = Vec::new();
            for _z in 0..4 {
                for y in 0..side {
                    for x in 0..side {
                        let v = 1000 + 200 * if channel == 0 { x } else { y };
                        values.extend_from_slice(&(v as u16).to_le_bytes());
                    }
                }
            }
            fs::write(directory.join("0"), values).unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn test_annotation_owner(annotation_id: u64) -> newvolim_protocol::ImageAnnotationOwner {
        newvolim_protocol::ImageAnnotationOwner {
            instance_id: "primary".into(),
            image_layer_id: 0,
            dataset_id: "fixture".into(),
            source_revision: "r1".into(),
            annotation_layer_id: 1,
            annotation_id,
        }
    }

    #[test]
    fn prepared_graph_binding_shares_all_revision_geometry_and_metadata() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("graph.zarr");
        write_placement_test_store(&root, 1, 1, [1., 2., 3.]);
        let mut prepared = LocalSession::default();
        prepared.open_local_omezarr(&root).unwrap();
        let graph = Annotation::new(
            AnnotationId(91),
            "vessel",
            AnnotationGeometry::Polyline(vec![[1., 2., 1.], [5., 4., 2.]]),
            [20, 220, 240],
        )
        .unwrap();
        prepared
            .set_instance_annotation_display(vec![(
                graph,
                false,
                Some(false),
                test_annotation_owner(91),
            )])
            .unwrap();
        let packet = prepared.world_graph_annotations().unwrap();
        assert_eq!(packet.primitive_count, 1);
        let portable = prepared.portable_world_annotations().unwrap();
        assert_eq!(portable.primitive_count(), 1);
        assert_eq!(&portable.words()[4..], &packet.words[4..]);

        let mut frame = LocalSession::default();
        frame.open_local_omezarr(&root).unwrap();
        frame.install_prepared_annotation_binding(&prepared);
        assert!(Arc::ptr_eq(
            frame.portable_world_annotations().unwrap().words(),
            portable.words()
        ));
        assert_eq!(
            frame.portable_world_annotations().unwrap().cache_id(),
            portable.cache_id()
        );

        assert!(Arc::ptr_eq(
            &frame.scene.shared_annotations(),
            &prepared.scene.shared_annotations()
        ));
        assert!(Arc::ptr_eq(
            &frame.annotation_overlays,
            &prepared.annotation_overlays
        ));
        assert!(Arc::ptr_eq(
            &frame.graph_volume_modes,
            &prepared.graph_volume_modes
        ));
        assert!(Arc::ptr_eq(
            &frame.source_annotation_ids,
            &prepared.source_annotation_ids
        ));
        assert!(Arc::ptr_eq(
            &frame.instance_annotation_owners,
            &prepared.instance_annotation_owners
        ));
        assert!(Arc::ptr_eq(
            &frame.world_graph_annotations().unwrap().words,
            &packet.words
        ));
        assert_eq!(
            frame.world_graph_annotations().unwrap().cache_id,
            packet.cache_id
        );
    }

    #[test]
    #[ignore = "requires a local WGPU adapter"]
    fn portable_renderer_context_is_shared_across_independent_sessions() {
        let before = PORTABLE_DEVICE_ACQUISITIONS.load(Ordering::Relaxed);
        let context = PortableRendererContext::default();
        let first = LocalSession::with_dataset_pixels_and_renderer(
            DatasetPixels::default(),
            context.clone(),
        );
        let second =
            LocalSession::with_dataset_pixels_and_renderer(DatasetPixels::default(), context);
        let recorder = first.portable_recorder().unwrap();
        recorder.prepare_frame_pipelines();
        assert!(std::ptr::eq(recorder, second.portable_recorder().unwrap()));
        assert_eq!(
            PORTABLE_DEVICE_ACQUISITIONS.load(Ordering::Relaxed) - before,
            1
        );
    }

    #[test]
    fn palace_native_capability_admits_coregistered_scalar_channels() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("two-channel.zarr");
        write_placement_test_store(&root, 2, 1, [1., 2., 3.]);
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();

        let selected = session.palace_native_scalar_channels().unwrap();
        assert_eq!(selected.len(), 2);
        assert_eq!(selected[0].source_index, 0);
        assert_eq!(selected[1].source_index, 1);
        assert!(session.palace_native_scalar_channel().is_none());

        // Label display is supplied to the 3-D route as a selected mask volume and composited
        // against Palace's paired depth attachment. A sidebar label layer therefore must not
        // evict an otherwise exact scalar scene from the native base-volume path.
        session
            .scene
            .insert_layer(newvolim_scene::Layer::labels(
                LayerId(7),
                "segmentation",
                newvolim_scene::LayerTransform::IDENTITY,
                newvolim_scene::LabelPalette::default(),
            ))
            .unwrap();
        assert_eq!(session.palace_native_scalar_channels().unwrap().len(), 2);

        let mut first = session.scene.layer(LayerId(0)).unwrap().channels[0].clone();
        first.enabled = false;
        session.set_channel_state(LayerId(0), 0, first).unwrap();
        let selected = session.palace_native_scalar_channel().unwrap();
        assert_eq!(selected.source_index, 1);
        assert_eq!(selected.channel_axis, Some(0));
        assert_eq!(selected.time_axis, None);
        assert_eq!(selected.spatial_axes_xyz, [3, 2, 1]);

        let mut second = selected.channel.clone();
        second.volume_mode = newvolim_scene::ChannelVolumeMode::Isosurface;
        session.set_channel_state(LayerId(0), 1, second).unwrap();
        assert_eq!(
            session
                .palace_native_scalar_channel()
                .unwrap()
                .channel
                .volume_mode,
            newvolim_scene::ChannelVolumeMode::Isosurface
        );

        let mut second = selected.channel;
        second.volume_mode = newvolim_scene::ChannelVolumeMode::Volume;
        session.set_channel_state(LayerId(0), 1, second).unwrap();
        session
            .set_image_layer_placement(
                LayerId(0),
                newvolim_scene::RigidPlacement::new([0., 0., 0., 1.], [1., 0., 0.]).unwrap(),
            )
            .unwrap();
        let placed = session.palace_native_scalar_channel().unwrap();
        assert_eq!(placed.placement.translation_xyz, [1., 0., 0.]);

        session
            .set_image_layer_placement(LayerId(0), newvolim_scene::RigidPlacement::IDENTITY)
            .unwrap();
        let aligned = temp.path().join("aligned.zarr");
        write_placement_test_store(&aligned, 1, 1, [1., 2., 3.]);
        let aligned_id = session
            .add_portable_image_layer_with_identity(&aligned, "aligned".into(), "aligned-r1".into())
            .unwrap();
        let aligned_sources = session.palace_native_scalar_channels().unwrap();
        assert_eq!(aligned_sources.len(), 2);
        assert_eq!(aligned_sources[0].root, root.canonicalize().unwrap());
        assert_eq!(aligned_sources[1].root, aligned.canonicalize().unwrap());
        session
            .set_image_layer_placement(
                aligned_id,
                newvolim_scene::RigidPlacement::new([0., 0., 0., 1.], [1., 0., 0.]).unwrap(),
            )
            .unwrap();
        assert!(session.palace_native_scalar_channels().is_none());
        session.set_layer_visible(aligned_id, false).unwrap();
        let moving = temp.path().join("moving.zarr");
        write_placement_test_store_with_translation(&moving, 1, 1, [1., 2., 3.], [5., 6., 7.]);
        let moving_id = session
            .add_portable_image_layer_with_identity(&moving, "moving".into(), "moving-r1".into())
            .unwrap();
        session.set_layer_visible(LayerId(0), false).unwrap();
        let secondary = session.palace_native_scalar_channel().unwrap();
        assert_eq!(secondary.root, moving.canonicalize().unwrap());
        assert_eq!(secondary.placement.translation_xyz, [5., 6., 7.]);
        session
            .set_image_layer_placement(
                moving_id,
                newvolim_scene::RigidPlacement::new([0., 0., 0., 1.], [10., 0., 0.]).unwrap(),
            )
            .unwrap();
        assert_eq!(
            session
                .palace_native_scalar_channel()
                .unwrap()
                .placement
                .translation_xyz,
            [15., 6., 7.]
        );
    }

    #[test]
    fn palace_native_capability_admits_ome_05_tczyx_channels() {
        let root = std::path::Path::new(
            "/husky/otherdataset/teresa/ahlgren/human/omezarr/\
BLAZE_pancreas_disc_alignment/Consecutive discs/h2760_5a_inspp_c00.ome.zarr",
        );
        if !root.is_dir() {
            return;
        }
        let mut session = LocalSession::default();
        session.open_local_omezarr(root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let layer = session.scene.layers().first().unwrap();
        let source = session.layer_sources.get(&layer.id).unwrap();
        assert!(
            session.palace_native_scalar_channels().is_some(),
            "OME 0.5 source axes={:?}, channel={:?}, time={:?}, spatial={:?}, channels={}",
            source.axes,
            source.channel_axis,
            source.time_axis,
            source.spatial_axes_xyz,
            layer.channels.len(),
        );
    }

    #[test]
    fn palace_native_capability_carries_time_and_channel_axis_selection() {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("zarr.json"),
            r#"{"zarr_format":3,"node_type":"group","attributes":{"multiscales":[{"axes":[{"name":"t","type":"time"},{"name":"c","type":"channel"},{"name":"z","type":"space"},{"name":"y","type":"space"},{"name":"x","type":"space"}],"datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":[1,1,2,1,1]}]}]}],"omero":{"channels":[{"active":false,"window":{"start":0,"end":100,"min":0,"max":65535}},{"active":true,"window":{"start":10,"end":200,"min":0,"max":65535}}]}}}"#,
        )
        .unwrap();
        fs::create_dir(root.path().join("0")).unwrap();
        fs::write(
            root.path().join("0/zarr.json"),
            r#"{"zarr_format":3,"node_type":"array","shape":[3,2,4,8,8],"data_type":"uint16","chunk_grid":{"name":"regular","configuration":{"chunk_shape":[1,1,4,8,8]}},"chunk_key_encoding":{"name":"default","configuration":{"separator":"/"}},"fill_value":0,"codecs":[{"name":"bytes","configuration":{"endian":"little"}}],"attributes":{}}"#,
        )
        .unwrap();
        let mut session = LocalSession::default();
        session.open_local_omezarr(root.path()).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        session.set_timepoint(2).unwrap();
        let selected = session.palace_native_scalar_channel().unwrap();
        assert_eq!(selected.timepoint, 2);
        assert_eq!(selected.source_index, 1);
        assert_eq!(selected.time_axis, Some(0));
        assert_eq!(selected.channel_axis, Some(1));
        assert_eq!(selected.spatial_axes_xyz, [4, 3, 2]);
    }

    #[test]
    fn compatible_units_are_normalized_without_rewriting_source_metadata() {
        let temp = tempfile::tempdir().unwrap();
        let reference = temp.path().join("reference.zarr");
        let moving = temp.path().join("moving.zarr");
        write_placement_test_store(&reference, 1, 1, [1., 2., 3.]);
        write_placement_test_store(&moving, 1, 2, [0.001, 0.002, 0.003]);
        let path = moving.join("zarr.json");
        let authored = std::fs::read_to_string(&path)
            .unwrap()
            .replace("micrometer", "millimeter");
        std::fs::write(&path, &authored).unwrap();
        let mut session = LocalSession::default();
        session.open_local_omezarr(&reference).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let id = session
            .add_portable_image_layer_with_identity(&moving, "moving".into(), "rev".into())
            .unwrap();
        for (level, expected) in [(0, [1., 2., 3.]), (1, [2., 4., 3.])] {
            let actual = session
                .portable_layer_level_transform(id, level)
                .unwrap()
                .scale;
            for d in 0..3 {
                assert!(
                    (actual[d] - expected[d]).abs() < 1e-12,
                    "{actual:?} != {expected:?}"
                );
            }
        }
        assert_eq!(std::fs::read_to_string(path).unwrap(), authored);
    }

    #[test]
    fn declared_dtype_range_window_is_replaced_by_sampled_percentiles() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("camera.zarr");
        fs::create_dir_all(root.join("0")).unwrap();
        fs::write(root.join(".zgroup"), r#"{"zarr_format":2}"#).unwrap();
        fs::write(
            root.join(".zattrs"),
            r#"{"multiscales":[{"axes":[{"name":"y","type":"space"},{"name":"x","type":"space"}],"datasets":[{"path":"0"}]}],"omero":{"channels":[{"active":true,"window":{"start":0,"end":65535,"min":0,"max":65535}}]}}"#,
        )
        .unwrap();
        fs::write(
            root.join("0/.zarray"),
            r#"{"zarr_format":2,"shape":[64,64],"chunks":[64,64],"dtype":"<u2","compressor":null,"fill_value":0,"order":"C","filters":null}"#,
        )
        .unwrap();
        // camera data far below the uint16 maximum: 100..=499
        let values = (0..64 * 64).map(|i| 100 + (i % 400) as u16);
        fs::write(
            root.join("0/0.0"),
            values.flat_map(u16::to_le_bytes).collect::<Vec<_>>(),
        )
        .unwrap();

        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let channel = &session.layer_channels()[0].channels[0];
        assert!(channel.window_start >= 100.0 && channel.window_start < 120.0);
        assert!(channel.window_end > 480.0 && channel.window_end <= 499.0);
    }

    fn mixed_dtype_contrast_fixture(native: &str, coarse: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir(root.join("0")).unwrap();
        fs::create_dir(root.join("1")).unwrap();
        fs::write(root.join(".zgroup"), r#"{"zarr_format":2}"#).unwrap();
        fs::write(root.join(".zattrs"), r#"{"multiscales":[{"axes":[{"name":"y","type":"space"},{"name":"x","type":"space"}],"datasets":[{"path":"0"},{"path":"1"}]}]}"#).unwrap();
        for (level, dtype, n) in [("0", native, 128), ("1", coarse, 64)] {
            fs::write(root.join(level).join(".zarray"), serde_json::to_vec(&serde_json::json!({"zarr_format":2,"shape":[n,n],"chunks":[n,n],"dtype":dtype,"compressor":null,"fill_value":0,"order":"C","filters":null})).unwrap()).unwrap();
        }
        let bytes: Vec<u8> = (0..4096)
            .flat_map(|i| {
                let value = 100 + (i % 400);
                match coarse {
                    "<f4" => (value as f32 + 0.25).to_le_bytes().to_vec(),
                    "<i2" => ((value - 600) as i16).to_le_bytes().to_vec(),
                    "<u2" => (value as u16).to_le_bytes().to_vec(),
                    _ => unreachable!(),
                }
            })
            .collect();
        fs::write(root.join("1/0.0"), bytes).unwrap();
        dir
    }

    #[test]
    fn sampled_contrast_decodes_the_selected_pyramid_dtype() {
        for (native, coarse, offset) in [
            ("<u2", "<f4", 0.25),
            ("<f4", "<u2", 0.0),
            ("<u2", "<i2", -600.0),
        ] {
            let dir = mixed_dtype_contrast_fixture(native, coarse);
            let mut session = LocalSession::default();
            session.open_local_omezarr(dir.path()).unwrap();
            session.prepare_default_portable_image_layer().unwrap();
            let channels = session.layer_channels();
            let channel = &channels[0].channels[0];
            // Independent order-statistic oracle from known numeric intensities.
            let mut values: Vec<f64> = (0..4096).map(|i| (100 + i % 400) as f64 + offset).collect();
            values.sort_by(f64::total_cmp);
            assert_eq!(
                [channel.window_start, channel.window_end],
                [values[4095 / 100], values[4095 * 99 / 100]],
                "native={native}, coarse={coarse}"
            );
        }
    }

    #[test]
    fn sampled_contrast_preserves_authored_mixed_pyramid_window() {
        let dir = mixed_dtype_contrast_fixture("<u2", "<f4");
        let path = dir.path().join(".zattrs");
        let mut meta: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        meta["omero"] = serde_json::json!({"channels":[{"active":true,"window":{"min":0,"max":65535,"start":321,"end":654}}]});
        fs::write(path, serde_json::to_vec(&meta).unwrap()).unwrap();
        let mut session = LocalSession::default();
        session.open_local_omezarr(dir.path()).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let channels = session.layer_channels();
        assert_eq!(
            [
                channels[0].channels[0].window_start,
                channels[0].channels[0].window_end
            ],
            [321.0, 654.0]
        );
    }

    #[test]
    #[ignore = "manual read-only validation against the supplied real dataset"]
    fn sampled_contrast_real_dataset_matches_expected_windows() {
        let root = std::env::var("ROZT_CONTRAST_TEST_DATASET").unwrap();
        let expected: Vec<[f64; 2]> =
            serde_json::from_str(&std::env::var("ROZT_CONTRAST_EXPECTED_WINDOWS").unwrap())
                .unwrap();
        let mut session = LocalSession::default();
        session
            .open_local_omezarr(std::path::Path::new(&root))
            .unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let channels = session.layer_channels();
        assert_eq!(channels[0].channels.len(), expected.len());
        for (channel, expected) in channels[0].channels.iter().zip(expected) {
            assert_eq!([channel.window_start, channel.window_end], expected);
            println!(
                "{:?}: {}..{}",
                channel.label, channel.window_start, channel.window_end
            );
        }
    }

    #[test]
    fn timepoints_have_distinct_cache_entries_and_missing_windows_use_dtype_range() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("time-series.zarr");
        fs::create_dir_all(root.join("0")).unwrap();
        fs::create_dir_all(root.join("1")).unwrap();
        fs::write(root.join(".zgroup"), r#"{"zarr_format":2}"#).unwrap();
        fs::write(
            root.join(".zattrs"),
            r#"{"multiscales":[{"axes":[{"name":"t","type":"time"},{"name":"c","type":"channel"},{"name":"y","type":"space","unit":"micrometer"},{"name":"x","type":"space","unit":"micrometer"}],"datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":[1,1,0.25,0.5]}]},{"path":"1","coordinateTransformations":[{"type":"scale","scale":[1,1,0.5,1.0]}]}]}],"omero":{"channels":[{"active":true,"label":"signal"}]}}"#,
        )
        .unwrap();
        fs::write(
            root.join("0/.zarray"),
            r#"{"zarr_format":2,"shape":[2,1,2,2],"chunks":[1,1,2,2],"dtype":"<u2","compressor":null,"fill_value":0,"order":"C","filters":null}"#,
        )
        .unwrap();
        fs::write(
            root.join("1/.zarray"),
            r#"{"zarr_format":2,"shape":[2,1,2,2],"chunks":[1,1,2,2],"dtype":"<u2","compressor":null,"fill_value":0,"order":"C","filters":null}"#,
        )
        .unwrap();
        let bytes = |values: [u16; 4]| {
            values
                .into_iter()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>()
        };
        fs::write(root.join("0/0.0.0.0"), bytes([1000, 1010, 1020, 1030])).unwrap();
        fs::write(root.join("0/1.0.0.0"), bytes([1100, 1110, 1120, 1130])).unwrap();
        fs::write(root.join("1/0.0.0.0"), bytes([0, 10, 20, 30])).unwrap();
        fs::write(root.join("1/1.0.0.0"), bytes([100, 110, 120, 130])).unwrap();

        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        assert_eq!(session.timepoint_count(), 2);
        assert_eq!(session.timepoint(), 0);
        let channel = &session.layer_channels()[0].channels[0];
        assert_eq!([channel.window_start, channel.window_end], [0.0, 65_535.0]);
        assert_eq!(
            session.spatial_calibration().unwrap(),
            (
                [0.5, 0.25, 1.0],
                [Some("micrometer".into()), Some("micrometer".into()), None]
            )
        );

        let limits = LayerRenderLimits::new(4, 4);
        let first = session
            .layer_chunk_words_cached(limits, LayerId(0), 0, 0, &[0])
            .unwrap();
        assert_eq!(&**first[0], &[1000, 1010, 1020, 1030]);
        session.set_timepoint(1).unwrap();
        let second = session
            .layer_chunk_words_cached(limits, LayerId(0), 0, 0, &[0])
            .unwrap();
        assert_eq!(&**second[0], &[1100, 1110, 1120, 1130]);
        assert_eq!(
            session.chunk_cache_stats().1,
            2,
            "each timepoint is read once"
        );
        assert!(session.set_timepoint(2).is_err());
        assert_eq!(session.timepoint(), 1);
    }

    /// A Zarr v2 store in the IDR layout (`.zarray`, blosc lz4 with byte shuffle, `/` key
    /// separator, one chunk per z slice, `<u2`) is decoded through the same path. The chunk
    /// on disk is a blosc frame, not raw bytes.
    #[test]
    fn zarr_v2_blosc_chunks_are_decoded_through_zarrs() {
        use std::sync::Arc;
        use zarrs::{
            array::{Array, ArrayMetadata},
            array_subset::ArraySubset,
            filesystem::FilesystemStore,
        };
        let shape = [2_u64, 3, 5, 7];
        let chunk = [1_u64, 1, 5, 7];
        let value = |c: u64, z: u64, y: u64, x: u64| (c * 1000 + z * 100 + y * 10 + x) as u16;
        let mut values = Vec::new();
        for c in 0..shape[0] {
            for z in 0..shape[1] {
                for y in 0..shape[2] {
                    for x in 0..shape[3] {
                        values.push(value(c, z, y, x));
                    }
                }
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("6001240.zarr");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join(".zgroup"), r#"{"zarr_format":2}"#).unwrap();
        std::fs::write(
            root.join(".zattrs"),
            r#"{"multiscales":[{"axes":[{"name":"c","type":"channel"},{"name":"z","type":"space","unit":"micrometer"},{"name":"y","type":"space","unit":"micrometer"},{"name":"x","type":"space","unit":"micrometer"}],"datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":[1.0,0.5,0.36,0.36]}]}],"version":"0.4"}],"omero":{"channels":[{"active":true,"color":"0000FF","label":"DAPI","window":{"start":0,"end":1500,"min":0,"max":65535}},{"active":true,"color":"FFFF00","label":"FITC","window":{"start":0,"end":1500,"min":0,"max":65535}}]}}"#,
        )
        .unwrap();
        // The `.zarray` is the IDR one, key for key. `zarrs` writes the chunks; its own
        // `store_metadata` would add a `node_type` key that real v2 stores never carry.
        let zarray = r#"{"zarr_format":2,"shape":[2,3,5,7],"chunks":[1,1,5,7],"dtype":"<u2","compressor":{"id":"blosc","cname":"lz4","clevel":5,"shuffle":1,"blocksize":0},"fill_value":0,"order":"C","filters":null,"dimension_separator":"/"}"#;
        let metadata = ArrayMetadata::V2(serde_json::from_str(zarray).unwrap());
        let store = Arc::new(FilesystemStore::new(&root).unwrap());
        let array = Array::new_with_metadata(store, "/0", metadata).unwrap();
        array
            .store_array_subset_elements::<u16>(
                &ArraySubset::new_with_shape(shape.to_vec()),
                &values,
            )
            .unwrap();
        std::fs::write(root.join("0/.zarray"), zarray).unwrap();
        assert!(
            root.join("0/.zarray").is_file(),
            "v2 array metadata must be written"
        );
        let chunk_file = root.join("0/1/2/0/0");
        assert!(chunk_file.is_file(), "v2 slash-separated chunk key");
        assert_ne!(
            std::fs::metadata(&chunk_file).unwrap().len(),
            2 * chunk.iter().product::<u64>(),
            "the chunk on disk must not be raw"
        );

        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        assert_eq!(
            session.layer_channels()[0]
                .channels
                .iter()
                .map(|channel| channel.label.as_deref())
                .collect::<Vec<_>>(),
            [Some("DAPI"), Some("FITC")]
        );
        let profile = crate::routes::portable_xy_line_profile(
            &session,
            0,
            [0.0, 2.0],
            [6.0, 2.0],
            1.0,
            &[0, 1],
            1024,
        )
        .unwrap();
        assert_eq!(profile.samples.len(), 7);
        assert_eq!(profile.samples.last().unwrap().distance, 6.0);
        assert_eq!(profile.pixel_length, 6.0);
        assert_eq!(profile.physical_length, Some(2.16));
        assert_eq!(profile.physical_unit.as_deref(), Some("micrometer"));
        assert_eq!(
            profile.channels[0].values,
            vec![120.0, 121.0, 122.0, 123.0, 124.0, 125.0, 126.0]
        );
        assert_eq!(
            profile.channels[1].values,
            vec![1120.0, 1121.0, 1122.0, 1123.0, 1124.0, 1125.0, 1126.0]
        );
        let limits = LayerRenderLimits::new(4, 4);
        let chunks = [[0_u64, 0, 0], [0, 0, 1], [0, 0, 2]];
        let plans = session
            .local_layer_chunk_plan_for_chunks_at_level(limits, 0, &chunks, 64)
            .unwrap();
        let loaded = session
            .read_local_layer_chunks(&plans, 1 << 20, 1 << 24)
            .unwrap();
        assert_eq!(loaded.len(), chunks.len() * 2);
        assert_eq!(
            plans[0].request.source.chunk_key_encoding,
            LocalChunkKeyEncoding::V2Slash
        );
        for chunk_read in &loaded {
            let address = &chunk_read.address;
            let (c, z) = (address.coordinates[0], address.coordinates[1]);
            assert_eq!(address.logical_extent, vec![1, 1, 5, 7]);
            assert_eq!(
                address.asset_path,
                format!("0/{c}/{z}/0/0"),
                "v2 slash-separated key"
            );
            assert!(
                root.join(&address.asset_path).is_file(),
                "asset path names the chunk file"
            );
            let mut expected = Vec::new();
            for y in 0..5 {
                for x in 0..7 {
                    expected.extend_from_slice(&value(c, z, y, x).to_le_bytes());
                }
            }
            assert_eq!(
                chunk_read.bytes, expected,
                "chunk {:?}",
                address.coordinates
            );
        }
    }

    /// Compressed stores read like raw ones. A small NGFF 0.5 store in the ome-zarr-scivis
    /// layout (`attributes.ome`, arrays nested under `scale0/<name>`) is written with `zarrs`
    /// under three codec chains — zstd, blosc (shuffled, zstd inside) and gzip + crc32c — and
    /// the session's chunk reads must return the analytic values for every planned chunk, edge
    /// chunks included. The raw asset reader would have returned the compressed bytes, which
    /// fail the length check.
    #[test]
    fn compressed_chunks_are_decoded_through_zarrs() {
        use std::sync::Arc;
        use zarrs::{
            array::{codec, ArrayBuilder, DataType, FillValue},
            array_subset::ArraySubset,
            filesystem::FilesystemStore,
        };
        let shape = [2_u64, 4, 6, 10]; // c, z, y, x
        let chunk = [1_u64, 2, 4, 4]; // edge chunks along y and x
        let value = |c: u64, z: u64, y: u64, x: u64| (c * 1000 + z * 100 + y * 10 + x) as u16;
        let mut values = Vec::new();
        for c in 0..shape[0] {
            for z in 0..shape[1] {
                for y in 0..shape[2] {
                    for x in 0..shape[3] {
                        values.push(value(c, z, y, x));
                    }
                }
            }
        }
        type Chain = Vec<Arc<dyn codec::BytesToBytesCodecTraits>>;
        let chains: Vec<(&str, Chain)> = vec![
            ("zstd", vec![Arc::new(codec::ZstdCodec::new(5, false))]),
            (
                "blosc",
                vec![Arc::new(
                    codec::BloscCodec::new(
                        zarrs::metadata::v3::array::codec::blosc::BloscCompressor::Zstd,
                        5.try_into().unwrap(),
                        None,
                        zarrs::metadata::v3::array::codec::blosc::BloscShuffleMode::Shuffle,
                        Some(2),
                    )
                    .unwrap(),
                )],
            ),
            (
                "gzip+crc32c",
                vec![
                    Arc::new(codec::GzipCodec::new(6).unwrap()),
                    Arc::new(codec::Crc32cCodec::new()),
                ],
            ),
        ];
        for (name, chain) in chains {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join(format!("{name}.ome.zarr"));
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(
                root.join("zarr.json"),
                r#"{"zarr_format":3,"node_type":"group","attributes":{"ome":{"version":"0.5","multiscales":[{"axes":[{"name":"c","type":"channel"},{"name":"z","type":"space","unit":"micrometer"},{"name":"y","type":"space","unit":"micrometer"},{"name":"x","type":"space","unit":"micrometer"}],"datasets":[{"path":"scale0/image","coordinateTransformations":[{"type":"scale","scale":[1.0,1.0,1.0,1.0]}]}]}],"omero":{"channels":[{"active":true,"color":"FF0000","window":{"start":0,"end":4000,"min":0,"max":65535}},{"active":true,"color":"00FF00","window":{"start":0,"end":4000,"min":0,"max":65535}}]}}}}"#,
            )
            .unwrap();
            std::fs::create_dir_all(root.join("scale0")).unwrap();
            std::fs::write(
                root.join("scale0/zarr.json"),
                r#"{"zarr_format":3,"node_type":"group","attributes":{}}"#,
            )
            .unwrap();
            let store = Arc::new(FilesystemStore::new(&root).unwrap());
            let mut builder = ArrayBuilder::new(
                shape.to_vec(),
                DataType::UInt16,
                chunk.to_vec().try_into().unwrap(),
                FillValue::from(0_u16),
            );
            builder.bytes_to_bytes_codecs(chain);
            let array = builder.build(store, "/scale0/image").unwrap();
            array.store_metadata().unwrap();
            array
                .store_array_subset_elements::<u16>(
                    &ArraySubset::new_with_shape(shape.to_vec()),
                    &values,
                )
                .unwrap();
            // The stored chunks are not the raw bytes.
            let chunk_file = root.join("scale0/image/c/0/0/0/0");
            assert!(chunk_file.is_file(), "{name}: chunk file missing");
            assert_ne!(
                std::fs::metadata(&chunk_file).unwrap().len(),
                2 * chunk.iter().product::<u64>(),
                "{name}: the chunk on disk must not be raw"
            );

            let mut session = LocalSession::default();
            session.open_local_omezarr(&root).unwrap();
            session.prepare_default_portable_image_layer().unwrap();
            let limits = LayerRenderLimits::new(4, 4);
            // Every spatial chunk, including the y and x edges.
            let chunks = [[0_u64, 0, 0], [1, 0, 0], [2, 0, 0], [2, 1, 1], [1, 1, 0]];
            let plans = session
                .local_layer_chunk_plan_for_chunks_at_level(limits, 0, &chunks, 64)
                .unwrap();
            let loaded = session
                .read_local_layer_chunks(&plans, 1 << 20, 1 << 24)
                .unwrap();
            assert_eq!(
                loaded.len(),
                chunks.len() * 2,
                "{name}: one read per chunk per channel"
            );
            for chunk_read in &loaded {
                let address = &chunk_read.address;
                let c = address.coordinates[0];
                let extent = &address.logical_extent;
                let start: Vec<u64> = address
                    .coordinates
                    .iter()
                    .zip(&chunk)
                    .map(|(coordinate, extent)| coordinate * extent)
                    .collect();
                let mut expected = Vec::new();
                for z in start[1]..start[1] + extent[1] {
                    for y in start[2]..start[2] + extent[2] {
                        for x in start[3]..start[3] + extent[3] {
                            expected.extend_from_slice(&value(c, z, y, x).to_le_bytes());
                        }
                    }
                }
                assert_eq!(
                    chunk_read.bytes, expected,
                    "{name}: chunk {:?} decoded wrongly",
                    address.coordinates
                );
            }
        }
    }

    #[test]
    fn added_channel_source_inherits_current_timepoint() {
        let dir = tempfile::tempdir().unwrap();
        let primary = dir.path().join("0");
        let companion = dir.path().join("1");
        for root in [&primary, &companion] {
            write_placement_test_store(root, 1, 1, [1., 1., 1.]);
            let path = root.join("zarr.json");
            let mut metadata: serde_json::Value =
                serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            metadata["attributes"]["multiscales"][0]["axes"][1] =
                serde_json::json!({"name":"t","type":"time","unit":"second"});
            fs::write(path, serde_json::to_vec(&metadata).unwrap()).unwrap();
        }
        let mut session = LocalSession::default();
        session.open_local_omezarr(&primary).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        session.set_timepoint(3).unwrap();
        let added = session.add_portable_image_layer(&companion).unwrap();
        assert_eq!(session.layer_sources[&added].timepoint, 3);
        assert_eq!(session.timepoint(), 3);
        let path = companion.join("0/zarr.json");
        let mut metadata: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        metadata["shape"][1] = 2.into();
        fs::write(path, serde_json::to_vec(&metadata).unwrap()).unwrap();
        assert!(session.add_portable_image_layer(&companion).is_err());
    }

    #[test]
    fn sibling_phase_layer_preserves_uint8_alongside_uint16_fluorescence() {
        let fixtures = tempfile::tempdir().unwrap();
        let fluorescence = fixtures.path().join("0");
        let phase = fixtures.path().join("1");
        write_placement_test_store(&fluorescence, 2, 1, [1.244, 1.244, 1.]);
        write_placement_test_store(&phase, 1, 1, [1.244, 1.244, 1.]);
        for (root, name) in [
            (&fluorescence, "Site 1 Fluorescence"),
            (&phase, "Site 1 Phase"),
        ] {
            let path = root.join("zarr.json");
            let mut metadata: serde_json::Value =
                serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            metadata["attributes"]["multiscales"][0]["name"] = name.into();
            if root == &phase {
                metadata["attributes"]["omero"]["channels"][0]["label"] = "Phase".into();
                metadata["attributes"]["omero"]["channels"][0]["window"] =
                    serde_json::json!({"start":0,"end":255,"min":0,"max":255});
            }
            fs::write(path, serde_json::to_vec(&metadata).unwrap()).unwrap();
        }
        let array_path = phase.join("0/zarr.json");
        let mut array: serde_json::Value =
            serde_json::from_slice(&fs::read(&array_path).unwrap()).unwrap();
        array["data_type"] = "uint8".into();
        fs::write(array_path, serde_json::to_vec(&array).unwrap()).unwrap();
        let phase_bytes: Vec<u8> = (0..256).map(|v| v as u8).collect();
        fs::write(phase.join("0/c/0/0/0/0"), &phase_bytes).unwrap();
        let mut session = LocalSession::default();
        session.open_local_omezarr(&fluorescence).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let phase_layer = session
            .add_portable_image_layer_with_identity(&phase, "phase".into(), "phase-r1".into())
            .unwrap();
        let layers = session.layer_channels();
        assert_eq!(layers[0].name, "Site 1 Fluorescence");
        assert_eq!(layers[0].channels.len(), 2);
        assert_eq!(layers[1].name, "Site 1 Phase");
        assert_eq!(layers[1].channels[0].label.as_deref(), Some("Phase"));
        assert_eq!(layers[1].channels[0].window_end, 255.);
        let limits = LayerRenderLimits::new(4, 4);
        let requests = session
            .local_layer_render_requests_at_levels(limits, &[0, 0])
            .unwrap();
        assert_eq!(
            portable_scalar_type(&requests[0].source.dtype).unwrap(),
            PortableScalarType::Uint16
        );
        assert_eq!(
            portable_scalar_type(&requests[1].source.dtype).unwrap(),
            PortableScalarType::Uint8
        );
        let plan = session
            .layer_chunk_plan_for_chunks_at_level(limits, phase_layer, 0, &[[0, 0, 0]], 8)
            .unwrap();
        let loaded = session
            .read_local_layer_chunks(&[plan], 1 << 20, 1 << 24)
            .unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].bytes, phase_bytes);
        assert_eq!(
            session
                .portable_layer_level_transform(phase_layer, 0)
                .unwrap()
                .scale,
            [1.244, 1.244, 1.]
        );
    }

    /// A second layer reads its own dataset: the render plan carries two requests with distinct
    /// roots, chunk plans and reads resolve per layer, and the page budget is enforced across the
    /// scene.
    #[test]
    fn image_instance_is_bound_to_its_own_dataset_with_rigid_placement() {
        // Synthetic analytic gradients: this regression does not depend on the
        // optional downloaded cells3d fixture or any of the user's source volumes.
        let fixtures = tempfile::tempdir().unwrap();
        let cells = fixtures.path().join("reference-anisotropic.ome.zarr");
        let gradient = fixtures.path().join("two-channel-gradient.ome.zarr");
        write_placement_test_store(&cells, 1, 3, [0.5, 0.5, 1.5]);
        write_placement_test_store(&gradient, 2, 2, [0.25, 0.25, 0.5]);
        let mut session = LocalSession::default();
        assert!(
            session.add_portable_image_layer(&gradient).is_err(),
            "open first"
        );
        session.open_local_omezarr(&cells).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        session
            .bind_image_layer_identity(LayerId(0), "cells", "cells-r1")
            .unwrap();
        let second = session
            .add_portable_image_layer_instance(
                &gradient,
                "gradient".into(),
                "gradient-r2".into(),
                "comparison".into(),
            )
            .unwrap();
        assert_eq!(second, LayerId(1));
        let limits = LayerRenderLimits::new(4, 4);
        let requests = session
            .local_layer_render_requests_at_levels(limits, &[0, 1])
            .unwrap();
        assert_eq!(requests.len(), 2);
        assert!(requests[0]
            .source
            .root
            .ends_with("reference-anisotropic.ome.zarr"));
        assert!(requests[1]
            .source
            .root
            .ends_with("two-channel-gradient.ome.zarr"));
        assert_eq!(requests[1].source.level, 1);
        assert_eq!(
            requests[1].layer.channels.len(),
            2,
            "both gradient channels are active"
        );
        assert!(session
            .local_layer_render_requests_at_levels(limits, &[0])
            .is_err());
        // Per-layer geometry comes from the layer's dataset.
        assert_eq!(
            session
                .portable_layer_level_transform(second, 0)
                .unwrap()
                .scale,
            [0.25, 0.25, 0.5]
        );
        assert_eq!(
            session.portable_layer_level_spacings(second).unwrap().len(),
            2
        );
        assert_eq!(
            session
                .portable_layer_level_spacings(LayerId(0))
                .unwrap()
                .len(),
            3
        );
        // A chunk plan and read for the second layer alone, at its own level.
        let plan = session
            .layer_chunk_plan_for_chunks_at_level(limits, second, 0, &[[0, 0, 0]], 8)
            .unwrap();
        assert_eq!(plan.request.layer.layer_id, second);
        let loaded = session
            .read_local_layer_chunks(std::slice::from_ref(&plan), 1 << 20, 1 << 24)
            .unwrap();
        assert_eq!(loaded.len(), 2, "one chunk per enabled channel");
        // The channel panel lists both layers.
        let summaries = session.layer_channels();
        assert_eq!(summaries.len(), 2);
        assert_eq!(summaries[0].dataset_id, "cells");
        assert_eq!(summaries[0].source_revision, "cells-r1");
        assert_eq!(summaries[1].instance_id, "comparison");
        assert_eq!(summaries[1].dataset_id, "gradient");
        assert_eq!(summaries[1].source_revision, "gradient-r2");
        assert!(summaries[1]
            .source_path
            .ends_with("two-channel-gradient.ome.zarr"));
        let authored = summaries[1].source_transform;
        session
            .set_image_layer_translation(second, [10.0, 20.0, 30.0])
            .unwrap();
        let placed = &session.layer_channels()[1];
        assert_eq!(placed.transform.translation, [10.0, 20.0, 30.0]);
        assert_eq!(placed.source_transform, authored);
        let original_source = session.layer_sources.get(&second).unwrap().clone();
        let q = std::f64::consts::FRAC_1_SQRT_2;
        let pose = newvolim_scene::RigidPlacement::new([0., 0., q, q], [12., 13., 14.]).unwrap();
        session.set_image_layer_placement(second, pose).unwrap();
        let placed = session.layer_channels()[1].clone();
        assert_eq!(placed.source_transform, authored);
        assert_eq!(placed.transform.translation, authored.translation);
        assert_eq!(placed.transform.placement, pose);
        assert_eq!(
            session.layer_sources.get(&second).unwrap(),
            &original_source
        );
        assert_eq!(
            session.portable_layer_level_transform(second, 0).unwrap(),
            placed.transform
        );
        assert_eq!(
            session.layer_channels()[0].transform.placement,
            newvolim_scene::RigidPlacement::IDENTITY
        );
        session
            .set_image_layer_placement(second, newvolim_scene::RigidPlacement::IDENTITY)
            .unwrap();
        session.move_image_layer(second, -1).unwrap();
        assert_eq!(session.layer_channels()[0].instance_id, "comparison");
        session.move_image_layer(second, 1).unwrap();
        assert_eq!(session.layer_channels()[1].instance_id, "comparison");
        // Four page bindings: cells (1 channel) + gradient (2) is three. A repeated dataset is
        // admitted as a distinct instance, but only the one remaining channel slot starts on.
        let third = session.add_portable_image_layer(&gradient).unwrap();
        assert_eq!(
            session.layer_channels()[2]
                .channels
                .iter()
                .filter(|channel| channel.enabled)
                .count(),
            1
        );
        session.remove_image_layer(third).unwrap();
        session.remove_image_layer(second).unwrap();
        assert_eq!(session.layer_channels().len(), 1);
        assert!(session.remove_image_layer(LayerId(0)).is_err());
        let replacement = session.add_portable_image_layer(&gradient).unwrap();
        assert_eq!(
            replacement,
            LayerId(3),
            "removed instance IDs are never reused"
        );
    }

    #[test]
    fn channel_state_edits_reach_the_render_plan_and_refuse_an_unrenderable_layer() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let before = session.layer_channels();
        assert_eq!(before.len(), 1);
        let layer = LayerId(before[0].layer_id);
        assert_eq!(before[0].channels.len(), 1);
        assert_eq!(
            (
                before[0].channels[0].window_start,
                before[0].channels[0].window_end
            ),
            (0.0, 65535.0)
        );

        let state = ChannelState {
            enabled: true,
            color_srgb: [10, 200, 30],
            window: ChannelWindow::new(1000.0, 4000.0).unwrap(),
            opacity: 0.25,
            inverted: false,
            volume_mode: newvolim_scene::ChannelVolumeMode::Volume,
            isosurface_value: 2500.0,
        };
        session.set_channel_state(layer, 0, state.clone()).unwrap();
        let after = session.layer_channels();
        assert_eq!(after[0].channels[0].color_srgb, [10, 200, 30]);
        assert_eq!(
            (
                after[0].channels[0].window_start,
                after[0].channels[0].window_end
            ),
            (1000.0, 4000.0)
        );
        assert_eq!(after[0].channels[0].opacity, 0.25);
        // The render plan is derived from the scene, so the edit is what every route renders.
        let plan = session
            .layer_render_plan(LayerRenderLimits::new(4, 4))
            .unwrap();
        assert_eq!(plan.image_layers[0].channels[0].state, state);

        // Invalid states and addresses are refused without touching the scene.
        let mut bad_window = state.clone();
        bad_window.window = ChannelWindow {
            start: 5.0,
            end: 1.0,
        };
        assert!(session.set_channel_state(layer, 0, bad_window).is_err());
        let mut bad_opacity = state.clone();
        bad_opacity.opacity = 1.5;
        assert!(session.set_channel_state(layer, 0, bad_opacity).is_err());
        assert!(session.set_channel_state(layer, 1, state.clone()).is_err());
        assert!(session
            .set_channel_state(LayerId(999), 0, state.clone())
            .is_err());
        assert_eq!(
            session
                .layer_render_plan(LayerRenderLimits::new(4, 4))
                .unwrap()
                .image_layers[0]
                .channels[0]
                .state,
            state
        );
        // Regression: switching off the only enabled channel must take the layer off screen
        // (it used to be refused, so the last channel kept rendering while its box showed off).
        let mut disabled = state.clone();
        disabled.enabled = false;
        session.set_channel_state(layer, 0, disabled).unwrap();
        assert!(!session.layer_channels()[0].channels[0].enabled);
        assert!(!session.has_visible_image_layer());
        assert!(session
            .layer_render_plan(LayerRenderLimits::new(4, 4))
            .unwrap()
            .image_layers
            .is_empty());
        // Re-enabling brings it back.
        session.set_channel_state(layer, 0, state.clone()).unwrap();
        assert!(session.has_visible_image_layer());
    }

    #[test]
    fn local_open_reports_metadata_without_claiming_a_renderer() {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join(".zattrs"),
            r#"{"multiscales":[{"axes":[],"datasets":[]}],"omero":{"channels":[{},{}]}}"#,
        )
        .unwrap();

        let mut session = LocalSession::default();
        let summary = session.open_local_omezarr(root.path()).unwrap();

        assert_eq!(summary.multiscale_count, 1);
        assert_eq!(summary.channel_count, 2);
        assert!(!summary.renderer_connected);
        assert!(summary.dataset_root.is_some());
    }

    #[test]
    fn local_open_maps_ngff_axis_order_to_xyz_shape() {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join(".zattrs"),
            r#"{"multiscales":[{"axes":[{"name":"z"},{"name":"y"},{"name":"x"}],"datasets":[{"path":"0"}]}]}"#,
        )
        .unwrap();
        fs::create_dir(root.path().join("0")).unwrap();
        fs::write(
            root.path().join("0/zarr.json"),
            r#"{"shape":[7,11,13],"data_type":"uint8","chunk_grid":{"configuration":{"chunk_shape":[1,2,3]}}}"#,
        )
        .unwrap();

        let mut session = LocalSession::default();
        let summary = session.open_local_omezarr(root.path()).unwrap();
        assert_eq!(summary.voxel_shape_xyz, Some([13, 11, 7]));
        assert_eq!(session.summary().voxel_shape_xyz, Some([13, 11, 7]));
    }

    #[test]
    fn two_dimensional_ngff_is_admitted_as_a_singleton_z_volume() {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("zarr.json"),
            r#"{"zarr_format":3,"node_type":"group","attributes":{"ome":{"version":"0.5","multiscales":[{"axes":[{"name":"c","type":"channel"},{"name":"y","type":"space","unit":"micrometer"},{"name":"x","type":"space","unit":"micrometer"}],"datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":[1.0,0.325,0.325]}]}]}],"omero":{"channels":[{"active":true}]}}}}"#,
        ).unwrap();
        fs::create_dir(root.path().join("0")).unwrap();
        fs::write(
            root.path().join("0/zarr.json"),
            r#"{"zarr_format":3,"node_type":"array","shape":[4,307,129],"data_type":"uint8","chunk_grid":{"name":"regular","configuration":{"chunk_shape":[1,307,129]}},"chunk_key_encoding":{"name":"default","configuration":{"separator":"/"}},"fill_value":0,"codecs":[{"name":"bytes","configuration":{"endian":"little"}}]}"#,
        ).unwrap();

        let mut session = LocalSession::default();
        let summary = session.open_local_omezarr(root.path()).unwrap();
        assert_eq!(summary.voxel_shape_xyz, Some([129, 307, 1]));
        let source = session.prepare_default_portable_image_layer().unwrap();
        assert_eq!(source.spatial_axes_xyz, [2, 1, VIRTUAL_SPATIAL_AXIS]);
        assert_eq!(
            [
                source.spatial_shape(0),
                source.spatial_shape(1),
                source.spatial_shape(2)
            ],
            [129, 307, 1]
        );
        assert_eq!(
            [
                source.spatial_chunk_shape(0),
                source.spatial_chunk_shape(1),
                source.spatial_chunk_shape(2)
            ],
            [129, 307, 1]
        );
        assert_eq!(
            session.scene.layers()[0].transform.scale,
            [0.325, 0.325, 0.325]
        );
        assert_eq!(session.layer_channels()[0].channels[0].window_end, 255.0);
        assert_eq!(
            session.layer_channels()[0]
                .channels
                .iter()
                .map(|channel| channel.color_srgb)
                .collect::<Vec<_>>(),
            vec![[0, 255, 0], [255, 0, 255], [0, 255, 255], [255, 255, 0]]
        );
    }

    #[test]
    fn channel_color_defaults_match_the_reference_viewer() {
        assert_eq!(default_channel_color(0), [0, 255, 0]);
        assert_eq!(default_channel_color(1), [255, 0, 255]);
        assert_eq!(default_channel_color(6), [0, 255, 0]);
        assert_eq!(color_from_channel_name("DAPI nuclei"), Some([25, 63, 255]));
        assert_eq!(color_from_channel_name("Alexa 488"), Some([0, 255, 0]));
        assert_eq!(color_from_channel_name("Cy3"), Some([255, 114, 0]));
        assert_eq!(color_from_channel_name("Cy5"), Some([255, 0, 255]));
        assert_eq!(color_from_channel_name("Hematoxylin"), Some([63, 89, 255]));
        assert_eq!(color_from_channel_name("Eosin"), Some([255, 89, 140]));
    }

    #[test]
    fn portable_words_reorders_declared_non_xyz_storage_axes() {
        let source = LocalOmeZarrSource {
            root: "fixture".into(),
            multiscale_index: 0,
            level: 0,
            array_path: "0".into(),
            axes: vec!["x".into(), "z".into(), "y".into()],
            shape: vec![2, 2, 2],
            chunk_shape: vec![2, 2, 2],
            dtype: "uint16".into(),
            chunk_key_encoding: LocalChunkKeyEncoding::V3Slash,
            spatial_axes_xyz: [0, 2, 1],
            channel_axis: None,
            time_axis: None,
            timepoint: 0,
        };
        let address = LocalChunkAddress {
            asset_path: "0/c/0/0/0".into(),
            coordinates: vec![0, 0, 0],
            channel: 0,
            timepoint: 0,
            spatial_chunk_xyz: [0, 0, 0],
            logical_extent: vec![2, 2, 2],
        };
        // Storage order is X,Z,Y, so Y is contiguous. Portable order must be X,Y,Z.
        let bytes = [0_u16, 1, 2, 3, 4, 5, 6, 7]
            .into_iter()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>();
        let words = portable_words_xyz(&bytes, &address, &source).unwrap();
        assert_eq!(words, vec![0, 4, 1, 5, 2, 6, 3, 7]);
        let (assembled, dimensions, origin) =
            assemble_portable_xyz_tiles(&[(address, words)], &source).unwrap();
        assert_eq!(assembled, vec![0, 4, 1, 5, 2, 6, 3, 7]);
        assert_eq!(dimensions, [2, 2, 2]);
        assert_eq!(origin, [0, 0, 0]);
    }

    #[test]
    fn portable_words_preserve_float_samples_and_convert_signed_and_wide_scalars() {
        let floats = [0.25_f32, -3.5, 1024.125];
        let bytes = floats
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect::<Vec<_>>();
        let words = portable_words(&bytes, "float32").unwrap();
        assert_eq!(
            words
                .iter()
                .copied()
                .map(f32::from_bits)
                .collect::<Vec<_>>(),
            floats
        );
        assert_eq!(
            portable_scalar_type("float32").unwrap(),
            PortableScalarType::Float32
        );

        let signed = [-2_i16, 7];
        let bytes = signed
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect::<Vec<_>>();
        let words = portable_words(&bytes, "int16").unwrap();
        assert_eq!(
            words.into_iter().map(f32::from_bits).collect::<Vec<_>>(),
            [-2.0, 7.0]
        );

        let wide = [1.5_f64, 2.25];
        let bytes = wide
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect::<Vec<_>>();
        let words = portable_words(&bytes, "float64").unwrap();
        assert_eq!(
            words.into_iter().map(f32::from_bits).collect::<Vec<_>>(),
            [1.5, 2.25]
        );
    }

    #[test]
    fn annotation_crosshair_is_stored_in_physical_ngff_coordinates() {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join(".zattrs"),
            r#"{"multiscales":[{"axes":[{"name":"z"},{"name":"y"},{"name":"x"}],"datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":[5.0,0.5,0.25]},{"type":"translation","translation":[10.0,20.0,30.0]}]}]}]}"#,
        )
        .unwrap();

        let mut session = LocalSession::default();
        session.open_local_omezarr(root.path()).unwrap();
        let annotation = session.add_point_annotation("landmark", [4, 6, 2]).unwrap();

        assert_eq!(annotation.id, AnnotationId(0));
        assert_eq!(
            annotation.geometry,
            AnnotationGeometry::Point([31.0, 23.0, 20.0])
        );
        assert_eq!(
            session.annotation_voxel_points(&annotation).unwrap(),
            [[4, 6, 2]]
        );
        let polygon = session
            .add_polygon_annotation("roi", [[4, 6, 2], [5, 6, 2], [5, 7, 2]])
            .unwrap();
        assert_eq!(polygon.id, AnnotationId(1));
        assert_eq!(
            polygon.geometry,
            AnnotationGeometry::Polygon(vec![
                [31.0, 23.0, 20.0],
                [31.25, 23.0, 20.0],
                [31.25, 23.5, 20.0],
            ])
        );
        assert_eq!(
            session.annotation_voxel_points(&polygon).unwrap(),
            vec![[4, 6, 2], [5, 6, 2], [5, 7, 2]]
        );
        assert!(session
            .add_polygon_annotation("too few", [[4, 6, 2], [5, 6, 2]])
            .is_err());
        let too_many = session
            .add_polygon_annotation("too many", std::iter::repeat([4, 6, 2]))
            .unwrap_err();
        assert!(too_many.to_string().contains(&format!(
            "annotation has more than {MAX_ANNOTATION_VERTICES} vertices"
        )));
        assert_eq!(
            session.annotations(),
            &[annotation.clone(), polygon.clone()]
        );
        let line = Annotation::new(
            AnnotationId(9),
            "segment",
            AnnotationGeometry::Polyline(vec![[31.0, 23.0, 20.0], [31.25, 23.5, 25.0]]),
            [255, 0, 0],
        )
        .unwrap();
        assert_eq!(
            session.annotation_voxel_points(&line).unwrap(),
            vec![[4, 6, 2], [5, 7, 3]]
        );
        let rectangle = Annotation::new(
            AnnotationId(10),
            "rectangle",
            AnnotationGeometry::Rectangle {
                center: [31.0, 23.0, 20.0],
                half_axes: [[0.25, 0.0, 0.0], [0.0, 0.5, 0.0]],
            },
            [255, 0, 0],
        )
        .unwrap();
        assert_eq!(
            session.annotation_voxel_points(&rectangle).unwrap(),
            vec![[3, 5, 2], [5, 5, 2], [5, 7, 2], [3, 7, 2]]
        );
        let ellipse = Annotation::new(
            AnnotationId(11),
            "ellipse",
            AnnotationGeometry::Ellipse {
                center: [31.0, 23.0, 20.0],
                radii: [[0.25, 0.0, 0.0], [0.0, 0.5, 0.0]],
            },
            [255, 0, 0],
        )
        .unwrap();
        let ellipse_points = session.annotation_voxel_points(&ellipse).unwrap();
        assert_eq!(ellipse_points.len(), 32);
        assert_eq!(ellipse_points[0], [5, 6, 2]);
        assert_eq!(session.annotations(), &[annotation, polygon]);
    }

    #[test]
    fn slice_rois_keep_anisotropic_physical_half_axes() {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join(".zattrs"),
            r#"{"multiscales":[{"axes":[{"name":"z"},{"name":"y"},{"name":"x"}],"datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":[5.0,0.5,0.25]},{"type":"translation","translation":[10.0,20.0,30.0]}]}]}]}"#,
        )
        .unwrap();
        let mut session = LocalSession::default();
        session.open_local_omezarr(root.path()).unwrap();

        let rectangle = session
            .add_rectangle_annotation("roi", [4, 6, 2], [8, 10, 2])
            .unwrap();
        assert_eq!(
            rectangle.geometry,
            AnnotationGeometry::Rectangle {
                center: [31.5, 24.0, 20.0],
                half_axes: [[0.5, 0.0, 0.0], [0.0, 1.0, 0.0]],
            }
        );
        assert_eq!(
            session.annotation_voxel_points(&rectangle).unwrap().len(),
            4
        );
        let ellipse = session
            .add_ellipse_annotation("ellipse", [4, 6, 2], [8, 10, 2])
            .unwrap();
        assert!(matches!(
            ellipse.geometry,
            AnnotationGeometry::Ellipse { .. }
        ));
        assert_eq!(session.annotation_voxel_points(&ellipse).unwrap().len(), 32);
        let xz_ellipse = session
            .add_ellipse_annotation("xz ellipse", [4, 6, 2], [8, 6, 5])
            .unwrap();
        assert_eq!(
            xz_ellipse.geometry,
            AnnotationGeometry::Ellipse {
                center: [31.5, 23.0, 27.5],
                radii: [[0.5, 0.0, 0.0], [0.0, 0.0, 7.5]],
            }
        );
        assert!(session
            .add_rectangle_annotation("invalid", [4, 6, 2], [4, 10, 2])
            .is_err());
    }

    #[test]
    fn palace_ray_bridge_reorders_axes_and_converts_depth_distance() {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join(".zattrs"),
            r#"{"multiscales":[{"axes":[{"name":"z"},{"name":"y"},{"name":"x"}],"coordinateTransformations":[{"type":"scale","scale":[2.0,2.0,2.0]}],"datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":[5.0,0.5,0.25]},{"type":"translation","translation":[10.0,20.0,30.0]}]}]}]}"#,
        )
        .unwrap();
        let mut session = LocalSession::default();
        session.open_local_omezarr(root.path()).unwrap();

        // Palace coordinates follow the Z/Y/X source axis order and use only its local scale.
        // The session restores both the shared scale and translation before yielding X/Y/Z.
        let bridge = session
            .palace_ray_to_physical([10.0, 3.0, 1.0], [0.0, 0.0, 1.0])
            .unwrap();
        assert_eq!(bridge.ray.origin, [62.0, 46.0, 40.0]);
        assert_eq!(bridge.ray.direction, [1.0, 0.0, 0.0]);
        assert_eq!(bridge.physical_distance_per_palace_unit, 2.0);
    }

    #[test]
    fn portable_voxel_ray_bridge_preserves_xyz_origin_and_anisotropic_distance() {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join(".zattrs"),
            r#"{"multiscales":[{"axes":[{"name":"z"},{"name":"y"},{"name":"x"}],"datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":[5.0,0.5,0.25]},{"type":"translation","translation":[10.0,20.0,30.0]}]}]}]}"#,
        )
        .unwrap();
        let mut session = LocalSession::default();
        session.open_local_omezarr(root.path()).unwrap();

        let physical = session
            .portable_voxel_ray_to_physical([2.0, 6.0, 4.0], [1.0, 0.0, 0.0])
            .unwrap();
        assert_eq!(physical.ray.origin, [30.5, 23.0, 30.0]);
        assert_eq!(physical.ray.direction, [1.0, 0.0, 0.0]);
        assert_eq!(physical.physical_distance_per_palace_unit, 0.25);
    }

    #[test]
    fn annotation_deletion_uses_the_stable_scene_identifier() {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join(".zattrs"),
            r#"{"multiscales":[{"axes":[{"name":"z"},{"name":"y"},{"name":"x"}],"datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":[1,1,1]}]}]}]}"#,
        )
        .unwrap();
        let mut session = LocalSession::default();
        session.open_local_omezarr(root.path()).unwrap();
        session.add_point_annotation("first", [1, 2, 3]).unwrap();
        let second = session.add_point_annotation("second", [4, 5, 6]).unwrap();

        let removed = session.remove_annotation(AnnotationId(0)).unwrap();
        assert_eq!(removed.label, "first");
        assert_eq!(session.annotations(), &[second]);
        assert!(session.remove_annotation(AnnotationId(0)).is_err());
    }

    #[test]
    fn session_exposes_the_shared_bounded_layer_render_plan() {
        use newvolim_scene::{ChannelState, ChannelWindow, Layer, LayerId, LayerTransform};

        let mut session = LocalSession::default();
        session
            .scene
            .insert_layer(Layer::image(
                LayerId(42),
                "raw",
                LayerTransform::new([0.5, 0.5, 2.0], [10.0, 20.0, 30.0]).unwrap(),
                vec![
                    ChannelState::new(false, [0, 0, 0], ChannelWindow::new(0.0, 1.0).unwrap(), 1.0)
                        .unwrap(),
                    ChannelState::new(true, [1, 2, 3], ChannelWindow::new(4.0, 5.0).unwrap(), 0.5)
                        .unwrap(),
                ],
            ))
            .unwrap();

        let plan = session
            .layer_render_plan(LayerRenderLimits::new(4, 4))
            .unwrap();
        assert_eq!(plan.image_layers.len(), 1);
        assert_eq!(plan.image_layers[0].layer_id, LayerId(42));
        assert_eq!(plan.image_layers[0].channels[0].source_index, 1);
        assert_eq!(
            plan.image_layers[0].transform.translation,
            [10.0, 20.0, 30.0]
        );
    }

    #[test]
    fn local_layer_request_binds_c_axis_and_rejects_an_unbound_layer() {
        use newvolim_scene::{ChannelState, ChannelWindow, Layer, LayerId, LayerTransform};

        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join(".zattrs"),
            r#"{"multiscales":[{"axes":[{"name":"c"},{"name":"z"},{"name":"y"},{"name":"x"}],"datasets":[{"path":"0"}]}]}"#,
        )
        .unwrap();
        fs::create_dir(root.path().join("0")).unwrap();
        fs::write(
            root.path().join("0/zarr.json"),
            r#"{"zarr_format":3,"node_type":"array","shape":[2,5,7,11],"data_type":"uint16","chunk_grid":{"name":"regular","configuration":{"chunk_shape":[1,1,7,11]}},"chunk_key_encoding":{"name":"default","configuration":{"separator":"/"}},"fill_value":0,"codecs":[{"name":"bytes","configuration":{"endian":"little"}}]}"#,
        )
        .unwrap();
        let mut session = LocalSession::default();
        session.open_local_omezarr(root.path()).unwrap();
        session
            .scene
            .insert_layer(Layer::image(
                LayerId(17),
                "bound raw",
                LayerTransform::IDENTITY,
                vec![
                    ChannelState::new(false, [1, 2, 3], ChannelWindow::new(0.0, 1.0).unwrap(), 1.0)
                        .unwrap(),
                    ChannelState::new(true, [4, 5, 6], ChannelWindow::new(2.0, 9.0).unwrap(), 0.5)
                        .unwrap(),
                ],
            ))
            .unwrap();
        assert!(matches!(
            session.local_layer_render_requests(LayerRenderLimits::new(4, 4)),
            Err(SessionError::LayerSource(message)) if message.contains("has no bound")
        ));

        session.bind_layer_to_open_dataset(LayerId(17)).unwrap();
        let requests = session
            .local_layer_render_requests(LayerRenderLimits::new(4, 4))
            .unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].layer.layer_id, LayerId(17));
        assert_eq!(requests[0].layer.channels[0].source_index, 1);
        assert_eq!(requests[0].source.array_path, "0");
        assert_eq!(requests[0].source.spatial_axes_xyz, [3, 2, 1]);
        assert_eq!(requests[0].source.channel_axis, Some(0));
        assert_eq!(requests[0].source.shape, vec![2, 5, 7, 11]);
        assert_eq!(requests[0].source.chunk_shape, vec![1, 1, 7, 11]);
        assert_eq!(
            requests[0].source.chunk_key_encoding,
            LocalChunkKeyEncoding::V3Slash
        );

        let plans = session
            .local_layer_chunk_plan(
                LayerRenderLimits::new(4, 4),
                SpatialChunkRegion::new([0, 0, 0], [1, 1, 1]),
                1,
            )
            .unwrap();
        assert_eq!(plans.len(), 1);
        assert_eq!(plans[0].chunks.len(), 1);
        assert_eq!(plans[0].chunks[0].coordinates, vec![1, 0, 0, 0]);
        assert_eq!(plans[0].chunks[0].asset_path, "0/c/1/0/0/0");
        assert_eq!(plans[0].chunks[0].spatial_chunk_xyz, [0, 0, 0]);
        assert_eq!(plans[0].chunks[0].logical_extent, vec![1, 1, 7, 11]);
        fs::create_dir_all(root.path().join("0/c/1/0/0")).unwrap();
        fs::write(root.path().join("0/c/1/0/0/0"), vec![9_u8; 154]).unwrap();
        let loaded = session.read_local_layer_chunks(&plans, 154, 154).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].bytes, vec![9_u8; 154]);
        let (descriptors, _) = session
            .native_layer_admission(LayerRenderLimits::new(4, 4))
            .unwrap();
        let portable = session
            .native_portable_page_admission(descriptors.clone(), &plans, &loaded)
            .unwrap();
        let scene = session
            .native_portable_scene_page_admission(descriptors, &plans, &loaded)
            .unwrap();
        assert_eq!(portable.frame.descriptors[0].page_offset, 0);
        assert_eq!(portable.frame.descriptors[0].page_count, 1);
        assert_eq!(portable.frame.page_submission.pages[0], vec![0x0909; 77]);
        assert!(portable.frame.page_submission.pages[1].is_empty());
        assert_eq!(portable.dimensions_xyz, [11, 7, 1]);
        assert_eq!(portable.scalar_type, PortableScalarType::Uint16);
        assert_eq!(portable.channels.len(), 1);
        assert_eq!(portable.channels[0].transfer.color_srgb, [4, 5, 6]);
        assert_eq!(portable.channels[0].transfer.window_start, 2.0);
        assert_eq!(portable.channels[0].transfer.window_end, 9.0);
        assert_eq!(scene.layers.len(), 1);
        assert_eq!(scene.layers[0].dimensions_xyz, [11, 7, 1]);
        assert_eq!(scene.layers[0].channels[0].page_offset, 0);
        assert_eq!(portable.channels[0].transfer.opacity, 0.5);
        assert!(matches!(
            session.read_local_layer_chunks(&plans, 153, 154),
            Err(SessionError::LayerSource(message)) if message.contains("per-asset budget")
        ));
        // A truncated chunk file is rejected by the codec pipeline (zarrs), never padded.
        fs::write(root.path().join("0/c/1/0/0/0"), vec![9_u8; 153]).unwrap();
        assert!(matches!(
            session.read_local_layer_chunks(&plans, 154, 154),
            Err(SessionError::LayerSource(message)) if message.starts_with("chunk 0/c/1/0/0/0:")
        ));
        assert!(matches!(
            session.local_layer_chunk_plan(
                LayerRenderLimits::new(4, 4),
                SpatialChunkRegion::new([0, 0, 0], [1, 1, 1]),
                0,
            ),
            Err(SessionError::LayerSource(message)) if message.contains("capacity")
        ));
        assert!(matches!(
            session.local_layer_chunk_plan(
                LayerRenderLimits::new(4, 4),
                SpatialChunkRegion::new([1, 0, 0], [1, 1, 1]),
                4,
            ),
            Err(SessionError::LayerSource(message)) if message.contains("outside source chunk grid")
        ));
    }

    #[test]
    fn annotation_document_round_trip_is_dataset_bound_and_preserves_next_id() {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join(".zattrs"),
            r#"{"multiscales":[{"axes":[{"name":"z"},{"name":"y"},{"name":"x"}],"datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":[1,1,1]}]}]}]}"#,
        )
        .unwrap();
        let document_path = root.path().join("annotations.newvolim.json");
        let mut source = LocalSession::default();
        source.open_local_omezarr(root.path()).unwrap();
        let annotation = source.add_point_annotation("saved", [3, 4, 5]).unwrap();
        let rectangle = source
            .add_rectangle_annotation("rectangle", [1, 1, 2], [4, 5, 2])
            .unwrap();
        let ellipse = source
            .add_ellipse_annotation("ellipse", [1, 1, 2], [4, 5, 2])
            .unwrap();
        source.export_annotations(&document_path).unwrap();

        let mut restored = LocalSession::default();
        restored.open_local_omezarr(root.path()).unwrap();
        restored.import_annotations(&document_path).unwrap();
        assert_eq!(restored.annotations(), &[annotation, rectangle, ellipse]);
        assert_eq!(
            restored
                .annotation_voxel_points(&restored.annotations()[0])
                .unwrap(),
            [[3, 4, 5]]
        );
        assert_eq!(
            restored.add_point_annotation("next", [1, 1, 1]).unwrap().id,
            AnnotationId(3)
        );

        let other = tempfile::tempdir().unwrap();
        fs::write(other.path().join(".zattrs"), r#"{"multiscales":[]}"#).unwrap();
        let mut wrong_dataset = LocalSession::default();
        wrong_dataset.open_local_omezarr(other.path()).unwrap();
        assert!(wrong_dataset.import_annotations(&document_path).is_err());
    }

    #[test]
    fn committed_cells3d_fixture_opens_with_its_real_xyz_extent() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let mut session = LocalSession::default();

        let summary = session.open_local_omezarr(root).unwrap();

        assert_eq!(summary.voxel_shape_xyz, Some([128, 128, 32]));
        assert_eq!(summary.channel_count, 1);
        assert_eq!(summary.multiscale_count, 1);
    }

    #[test]
    fn qupath_annotations_project_from_level_zero_pixels_into_anisotropic_physical_space() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let mut session = LocalSession::default();
        session.open_local_omezarr(root).unwrap();
        let point = QuPathAnnotation::point(8.0, 6.0, newvolim_scene::qupath::Plane::at(2, 0));
        session.set_qupath_annotations(&[point]).unwrap();
        assert_eq!(session.annotations().len(), 1);
        let AnnotationGeometry::Point(actual) = session.annotations()[0].geometry else {
            panic!("point")
        };
        for (value, expected) in actual.into_iter().zip([2.08, 1.56, 0.725]) {
            assert!((value - expected).abs() < 1e-10, "{value} vs {expected}");
        }
        let polygon = QuPathAnnotation {
            geometry: QuPathGeometry::Polygon(vec![
                vec![
                    [0.0, 0.0],
                    [10.0, 0.0],
                    [10.0, 10.0],
                    [0.0, 10.0],
                    [0.0, 0.0],
                ],
                vec![[2.0, 2.0], [2.0, 4.0], [4.0, 4.0], [2.0, 2.0]],
            ]),
            plane: newvolim_scene::qupath::Plane::at(2, 0),
            ..QuPathAnnotation::default()
        };
        session.set_qupath_annotations(&[polygon]).unwrap();
        assert!(matches!(
            session.annotations()[0].geometry,
            AnnotationGeometry::Polygon(_)
        ));
        assert!(
            matches!(
                session.annotations()[1].geometry,
                AnnotationGeometry::Polyline(_)
            ),
            "a hole keeps its outline in 3D"
        );

        let span = QuPathAnnotation {
            geometry: QuPathGeometry::Point([8.0, 6.0]),
            plane: newvolim_scene::qupath::Plane::at(2, 0),
            z_extent: 3,
            ..QuPathAnnotation::default()
        };
        session.set_qupath_annotations(&[span]).unwrap();
        assert_eq!(
            session.annotations().len(),
            3,
            "start, end and depth connector"
        );
        let AnnotationGeometry::Point(end) = session.annotations()[1].geometry else {
            panic!("end point")
        };
        assert!((end[2] - 1.595).abs() < 1e-10);
        let AnnotationGeometry::Polyline(ref connector) = session.annotations()[2].geometry else {
            panic!("span connector")
        };
        assert_eq!(connector.len(), 2);
        assert!((connector[0][2] - 0.725).abs() < 1e-10);
        assert!((connector[1][2] - 1.595).abs() < 1e-10);
    }

    #[test]
    fn explicit_portable_preparation_binds_one_metadata_derived_image_layer() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let mut session = LocalSession::default();
        session.open_local_omezarr(root).unwrap();

        session.prepare_default_portable_image_layer().unwrap();
        let (descriptors, requests) = session
            .native_layer_admission(LayerRenderLimits::new(4, 4))
            .unwrap();
        assert_eq!(descriptors.len(), 1);
        assert_eq!(requests.len(), 1);
        assert_eq!(descriptors[0].layer_id, LayerId(0));
        assert!(session.prepare_default_portable_image_layer().is_err());
    }

    #[test]
    fn portable_preparation_and_admission_keep_two_active_ome_channels_separate() {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join(".zattrs"),
            r#"{"multiscales":[{"axes":[{"name":"c"},{"name":"z"},{"name":"y"},{"name":"x"}],"datasets":[{"path":"0"}]}],"omero":{"channels":[{"active":true,"color":"FF0000","window":{"start":0,"end":1,"min":0,"max":1}},{"active":true,"color":"00FF00","window":{"start":0,"end":1,"min":0,"max":1}}]}}"#,
        )
        .unwrap();
        fs::create_dir(root.path().join("0")).unwrap();
        fs::write(
            root.path().join("0/zarr.json"),
            r#"{"zarr_format":3,"node_type":"array","shape":[2,1,2,2],"data_type":"uint16","chunk_grid":{"name":"regular","configuration":{"chunk_shape":[1,1,2,2]}},"chunk_key_encoding":{"name":"default","configuration":{"separator":"/"}},"fill_value":0,"codecs":[{"name":"bytes","configuration":{"endian":"little"}}]}"#,
        )
        .unwrap();
        for (channel, value) in [(0, 1_u8), (1, 2_u8)] {
            let directory = root.path().join(format!("0/c/{channel}/0/0"));
            fs::create_dir_all(&directory).unwrap();
            fs::write(
                directory.join("0"),
                vec![value, 0, value, 0, value, 0, value, 0],
            )
            .unwrap();
        }
        let mut session = LocalSession::default();
        session.open_local_omezarr(root.path()).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let limits = LayerRenderLimits::new(4, 4);
        let (descriptors, requests) = session.native_layer_admission(limits).unwrap();
        assert_eq!(requests[0].layer.channels.len(), 2);
        assert_eq!(descriptors[0].page_count, 2);
        let plans = session
            .local_layer_chunk_plan(limits, SpatialChunkRegion::new([0, 0, 0], [1, 1, 1]), 2)
            .unwrap();
        let loaded = session.read_local_layer_chunks(&plans, 8, 16).unwrap();
        let volume = session
            .native_portable_page_admission(descriptors, &plans, &loaded)
            .unwrap();
        assert_eq!(volume.dimensions_xyz, [2, 2, 1]);
        assert_eq!(volume.channels.len(), 2);
        assert_eq!(volume.channels[0].page_offset, 0);
        assert_eq!(volume.channels[1].page_offset, 1);
        assert_eq!(volume.frame.page_submission.pages[0], vec![1; 4]);
        assert_eq!(volume.frame.page_submission.pages[1], vec![2; 4]);
        assert_eq!(volume.channels[0].transfer.color_srgb, [255, 0, 0]);
        assert_eq!(volume.channels[1].transfer.color_srgb, [0, 255, 0]);

        session
            .retain_isosurface_target(LayerId(0), 1, 0.625)
            .unwrap();
        let layer = &session.scene.layers()[0];
        assert!(layer.visible);
        assert!(!layer.channels[0].enabled);
        assert!(layer.channels[1].enabled);
        assert_eq!(
            layer.channels[1].volume_mode,
            newvolim_scene::ChannelVolumeMode::Isosurface
        );
        assert_eq!(layer.channels[1].isosurface_value, 0.625);
        assert_eq!(layer.channels[1].opacity, 1.0);
        assert!(session
            .retain_isosurface_target(LayerId(0), 2, 0.5)
            .is_err());
    }

    /// Admitting a level must move the source array *and* its physical transform together. The
    /// fixture's level one halves x and y but keeps z, so a layer admitted there must report half
    /// the voxel extent in x and y at twice the spacing, leaving the physical extent unchanged.
    #[test]
    fn portable_layer_admission_follows_the_chosen_level_in_both_array_and_transform() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let physical_extent = |level: u32| {
            let mut session = LocalSession::default();
            session.open_local_omezarr(&root).unwrap();
            let source = session
                .prepare_portable_image_layer_at_level(level)
                .unwrap();
            let spatial: [usize; 3] = source.spatial_axes_xyz.map(|axis| axis as usize);
            let voxels: [u64; 3] = std::array::from_fn(|axis| source.shape[spatial[axis]]);
            let layer = session.scene.layers().first().unwrap().clone();
            let scale = layer.transform.scale;
            (
                voxels,
                std::array::from_fn::<f64, 3, _>(|axis| voxels[axis] as f64 * scale[axis].abs()),
                scale,
            )
        };
        let (fine_voxels, fine_extent, fine_scale) = physical_extent(0);
        let (coarse_voxels, coarse_extent, coarse_scale) = physical_extent(1);
        assert_eq!(fine_voxels, [128, 128, 32]);
        assert_eq!(coarse_voxels, [64, 64, 32]);
        // Half the voxels at twice the spacing in x and y; z untouched in both.
        assert!((coarse_scale[0] - fine_scale[0] * 2.0).abs() < 1e-9);
        assert!((coarse_scale[2] - fine_scale[2]).abs() < 1e-9);
        // The physical extent the layer occupies must be identical at both levels, which is the
        // property a level-zero transform on a coarser array would break.
        for axis in 0..3 {
            assert!(
                (fine_extent[axis] - coarse_extent[axis]).abs() < 1e-6,
                "axis {axis} extent moved: {fine_extent:?} versus {coarse_extent:?}"
            );
        }
    }

    /// Per-level spacings come from each dataset's own NGFF transform. The committed fixture is
    /// deliberately anisotropic per level: level one halves x and y but keeps z, and only level
    /// two halves z. Deriving every level's spacing from level zero would therefore pick the wrong
    /// level for a camera looking along z.
    #[test]
    fn portable_level_spacings_follow_each_datasets_own_ngff_transform() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        let spacings = session.portable_level_spacings().unwrap();
        assert_eq!(spacings.len(), 3);
        let close = |actual: [f32; 3], expected: [f32; 3]| {
            actual
                .iter()
                .zip(expected)
                .all(|(actual, expected)| (actual - expected).abs() < 1e-6)
        };
        assert!(close(spacings[0], [0.26, 0.26, 0.29]), "{:?}", spacings[0]);
        assert!(close(spacings[1], [0.52, 0.52, 0.29]), "{:?}", spacings[1]);
        assert!(close(spacings[2], [1.04, 1.04, 0.58]), "{:?}", spacings[2]);
        // z is unchanged between levels zero and one, which is the property a shared level-zero
        // spacing would destroy.
        assert_eq!(spacings[0][2], spacings[1][2]);
        assert_ne!(spacings[0][0], spacings[1][0]);

        // The selection rule consumes these directly. Looking along x, a 0.6-unit footprint
        // admits level one; looking along z it admits level two, because z stays fine longer.
        let along_x = [[1.0, 0.0, 0.0]];
        let along_z = [[0.0, 0.0, 1.0]];
        assert_eq!(
            palace_core::gpu::select_portable_level(&spacings, &along_x, 0.6, 1.0),
            Some(1)
        );
        assert_eq!(
            palace_core::gpu::select_portable_level(&spacings, &along_z, 0.6, 1.0),
            Some(2)
        );
    }

    /// The pyramid is now addressable. Nothing previously set `LocalOmeZarrSource::level` to
    /// anything but zero, so the desktop could not express a level choice; camera-driven level
    /// selection has nothing to select from without this.
    #[test]
    fn local_source_admits_each_declared_pyramid_level() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        let metadata = session.metadata.as_ref().unwrap();
        let fine = LocalOmeZarrSource::for_level(&root, metadata, 0).unwrap();
        let coarse = LocalOmeZarrSource::for_level(&root, metadata, 1).unwrap();
        assert_eq!(fine.level, 0);
        assert_eq!(coarse.level, 1);
        assert_eq!(fine.array_path, "0");
        assert_eq!(coarse.array_path, "1");
        // The committed fixture halves x and y between these levels but keeps z, which is what
        // makes it an anisotropic pyramid worth selecting between.
        let spatial = |source: &LocalOmeZarrSource| -> [u64; 3] {
            source
                .spatial_axes_xyz
                .map(|axis| source.shape[axis as usize])
        };
        assert_eq!(spatial(&fine), [128, 128, 32]);
        assert_eq!(spatial(&coarse), [64, 64, 32]);
        // Chunk shape is declared per array and happens to match here; assert it rather than
        // assume a planner can reuse the finest level's grid.
        assert_eq!(fine.chunk_shape, coarse.chunk_shape);
        // Level zero still goes through the same path.
        assert_eq!(
            LocalOmeZarrSource::level_zero(&root, metadata).unwrap(),
            fine
        );
        // A level the dataset does not declare is refused rather than clamped.
        assert!(LocalOmeZarrSource::for_level(&root, metadata, 99).is_err());
    }

    /// Plan-ordered page assembly. The existing admission builds a dense box; this concatenates
    /// demanded chunks in the exact layout `PortableChunkPlan` computed, which is what the
    /// residency map and the portable shader address. Each chunk's placement is pinned, so a
    /// concatenation in read order rather than plan order would be caught.
    #[test]
    fn portable_chunk_plan_pages_place_each_demanded_chunk_where_the_plan_says() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let mut session = LocalSession::default();
        session.open_local_omezarr(root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let limits = LayerRenderLimits::new(4, 4);
        let demanded = [[0, 0, 0], [1, 0, 0], [0, 1, 0]];
        let plans = session
            .local_layer_chunk_plan_for_chunks(limits, &demanded, 64)
            .unwrap();
        let plan = &plans[0];
        let loaded = session
            .read_local_layer_chunks(&plans, 16 * 1024 * 1024, 64 * 1024 * 1024)
            .unwrap();

        let source = &plan.request.source;
        let spatial: [usize; 3] = source.spatial_axes_xyz.map(|axis| axis as usize);
        let dimensions: [u32; 3] = std::array::from_fn(|axis| source.shape[spatial[axis]] as u32);
        let chunk_shape: [u32; 3] =
            std::array::from_fn(|axis| source.chunk_shape[spatial[axis]] as u32);
        let grid = palace_core::gpu::PortableChunkGrid::new(dimensions, chunk_shape).unwrap();
        let [x_count, y_count, _] = grid.counts_xyz();
        let indices = demanded
            .iter()
            .map(|chunk| {
                palace_core::gpu::PortableFeedbackKey::new(
                    linear_chunk_index(*chunk, x_count, y_count).unwrap(),
                    0,
                )
                .unwrap()
            })
            .collect::<Vec<_>>();
        let palace_core::gpu::PortableChunkPlanOutcome::Planned(chunk_plan) =
            palace_core::gpu::PortableChunkPlan::from_demand(0, grid, indices, 1).unwrap()
        else {
            panic!("three fixture chunks must fit the portable bound");
        };

        let channel = plan.request.layer.channels[0].source_index;
        let pages = session
            .portable_chunk_plan_pages(plan, &loaded, &chunk_plan, channel)
            .unwrap();
        assert_eq!(pages.len(), chunk_plan.page_words().len());
        let voxels_per_chunk = chunk_shape.iter().product::<u32>() as usize;
        assert_eq!(
            pages.iter().map(Vec::len).sum::<usize>(),
            voxels_per_chunk * demanded.len(),
            "every demanded chunk must contribute its whole logical extent"
        );

        // Each chunk's own scalars must appear at the page and word the plan assigned it.
        for planned in chunk_plan.chunks() {
            let located = loaded
                .iter()
                .find(|entry| {
                    entry.address.channel == channel
                        && linear_chunk_index(entry.address.spatial_chunk_xyz, x_count, y_count)
                            == Some(planned.chunk_index)
                })
                .unwrap();
            let words = portable_words_xyz(&located.bytes, &located.address, source).unwrap();
            let start = planned.first_word as usize;
            assert_eq!(
                &pages[planned.page as usize][start..start + words.len()],
                words.as_slice(),
                "chunk {} was not placed at page {} word {}",
                planned.chunk_index,
                planned.page,
                planned.first_word
            );
        }
    }

    #[test]
    fn portable_chunk_plan_pages_refuse_a_mismatched_grid_or_an_unread_chunk() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let mut session = LocalSession::default();
        session.open_local_omezarr(root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let limits = LayerRenderLimits::new(4, 4);
        let plans = session
            .local_layer_chunk_plan_for_chunks(limits, &[[0, 0, 0]], 64)
            .unwrap();
        let plan = &plans[0];
        let loaded = session
            .read_local_layer_chunks(&plans, 16 * 1024 * 1024, 64 * 1024 * 1024)
            .unwrap();
        let channel = plan.request.layer.channels[0].source_index;
        let source = &plan.request.source;
        let spatial: [usize; 3] = source.spatial_axes_xyz.map(|axis| axis as usize);
        let dimensions: [u32; 3] = std::array::from_fn(|axis| source.shape[spatial[axis]] as u32);
        let chunk_shape: [u32; 3] =
            std::array::from_fn(|axis| source.chunk_shape[spatial[axis]] as u32);

        // A grid that disagrees with the source would compute different offsets, so it is refused
        // rather than producing pages the residency map would address incorrectly.
        let wrong = palace_core::gpu::PortableChunkGrid::new(
            dimensions,
            [chunk_shape[0] / 2, chunk_shape[1], chunk_shape[2]],
        )
        .unwrap();
        let palace_core::gpu::PortableChunkPlanOutcome::Planned(mismatched) =
            palace_core::gpu::PortableChunkPlan::from_demand(
                0,
                wrong,
                [palace_core::gpu::PortableFeedbackKey::new(0, 0).unwrap()],
                1,
            )
            .unwrap()
        else {
            panic!("one chunk must plan");
        };
        assert!(session
            .portable_chunk_plan_pages(plan, &loaded, &mismatched, channel)
            .is_err());

        // A plan demanding a chunk that was never read must be refused, not silently short.
        let grid = palace_core::gpu::PortableChunkGrid::new(dimensions, chunk_shape).unwrap();
        let palace_core::gpu::PortableChunkPlanOutcome::Planned(unread) =
            palace_core::gpu::PortableChunkPlan::from_demand(
                0,
                grid,
                [
                    palace_core::gpu::PortableFeedbackKey::new(0, 0).unwrap(),
                    palace_core::gpu::PortableFeedbackKey::new(1, 0).unwrap(),
                ],
                1,
            )
            .unwrap()
        else {
            panic!("two chunks must plan");
        };
        assert!(session
            .portable_chunk_plan_pages(plan, &loaded, &unread, channel)
            .is_err());
    }

    /// Demand-driven planning produces whatever set the renderer missed, which is generally not
    /// a box. This proves the explicit planner is address-identical to the region planner over a
    /// box, so the two cannot drift apart in path encoding, axis order or edge extents.
    #[test]
    fn explicit_chunk_plan_matches_the_region_plan_over_the_same_box() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let mut session = LocalSession::default();
        session.open_local_omezarr(root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let limits = LayerRenderLimits::new(4, 4);
        let region = session
            .local_layer_chunk_plan(limits, SpatialChunkRegion::new([0, 0, 0], [2, 1, 1]), 64)
            .unwrap();
        let explicit = session
            .local_layer_chunk_plan_for_chunks(limits, &[[0, 0, 0], [1, 0, 0]], 64)
            .unwrap();
        assert_eq!(region, explicit);
        assert!(!region.is_empty() && !region[0].chunks.is_empty());
    }

    #[test]
    fn explicit_chunk_plan_is_order_independent_deduplicated_and_bounded() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let mut session = LocalSession::default();
        session.open_local_omezarr(root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let limits = LayerRenderLimits::new(4, 4);
        let ascending = session
            .local_layer_chunk_plan_for_chunks(limits, &[[0, 0, 0], [1, 0, 0]], 64)
            .unwrap();
        // A demanded set arrives in whatever order the request table happened to hold it, and
        // repeats are normal because several pixels miss the same chunk.
        let shuffled = session
            .local_layer_chunk_plan_for_chunks(
                limits,
                &[[1, 0, 0], [0, 0, 0], [1, 0, 0], [0, 0, 0]],
                64,
            )
            .unwrap();
        assert_eq!(ascending, shuffled);
        // A chunk outside the source grid is rejected rather than clamped.
        assert!(session
            .local_layer_chunk_plan_for_chunks(limits, &[[9_999, 0, 0]], 64)
            .is_err());
        // The address bound is enforced, and an empty demand is not a plan.
        assert!(session
            .local_layer_chunk_plan_for_chunks(limits, &[[0, 0, 0], [1, 0, 0]], 1)
            .is_err());
        assert!(session
            .local_layer_chunk_plan_for_chunks(limits, &[], 64)
            .is_err());
    }

    #[test]
    fn portable_admission_assembles_adjacent_authorized_spatial_chunks() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let mut session = LocalSession::default();
        session.open_local_omezarr(root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let limits = LayerRenderLimits::new(4, 4);
        let (descriptors, _) = session.native_layer_admission(limits).unwrap();
        let plans = session
            .local_layer_chunk_plan(limits, SpatialChunkRegion::new([0, 0, 0], [2, 1, 1]), 4)
            .unwrap();
        let loaded = session
            .read_local_layer_chunks(&plans, 16 * 1024 * 1024, 64 * 1024 * 1024)
            .unwrap();
        let volume = session
            .native_portable_page_admission(descriptors, &plans, &loaded)
            .unwrap();
        assert_eq!(volume.dimensions_xyz, [64, 32, 8]);
        assert_eq!(volume.frame.descriptors[0].page_count, 1);
    }

    #[test]
    fn opened_fixture_clamps_direct_slice_crosshairs_to_its_declared_extent() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let mut session = LocalSession::default();
        session.open_local_omezarr(root).unwrap();

        assert_eq!(
            session.clamp_crosshair_xyz([15, 31, 16]).unwrap(),
            [15, 31, 16]
        );
        assert_eq!(
            session.clamp_crosshair_xyz([u32::MAX, 128, 32]).unwrap(),
            [127, 127, 31]
        );
    }

    #[test]
    fn opened_fixture_reports_physical_aspect_ratios_for_linked_slice_panes() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let mut session = LocalSession::default();
        session.open_local_omezarr(root).unwrap();

        let [xy, xz, yz] = session.orthogonal_physical_aspect_ratios();
        assert!((xy - 1.0).abs() < 1e-12);
        assert!((xz - (128.0 * 0.26 / (32.0 * 0.29))).abs() < 1e-12);
        assert!((yz - (128.0 * 0.26 / (32.0 * 0.29))).abs() < 1e-12);
    }
    #[test]
    fn mesh_document_merge_preserves_existing_scene_and_is_transactional() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join(".zattrs"), r#"{"multiscales":[{"axes":[{"name":"z","unit":"micrometer"},{"name":"y","unit":"micrometer"},{"name":"x","unit":"micrometer"}],"datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":[5,2,0.5]},{"type":"translation","translation":[30,20,10]}]}]}]}"#).unwrap();
        let mut session = LocalSession::default();
        session.open_local_omezarr(root.path()).unwrap();
        let existing = session.add_point_annotation("keep", [0, 0, 0]).unwrap();
        let path = root.path().join("mesh.json");
        let mut document = serde_json::json!({
            "formatVersion":2,"datasetRoot":root.path().canonicalize().unwrap().display().to_string(),"coordinateUnits":"micrometer",
            "annotations":[{"id":0,"label":"fit","geometry":{"TriangleMesh":{"vertices":[[10.,20.,30.],[11.,20.,30.],[10.,22.,35.]],"triangles":[[0,1,2]],"wireframe":true}},"color_srgb":[0,255,255],"visible":true}]
        });
        fs::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();
        session.merge_annotations(&path).unwrap();
        assert_eq!(session.annotations()[0], existing);
        assert_eq!(session.annotations()[1].id, AnnotationId(1));
        let AnnotationGeometry::TriangleMesh { vertices, .. } = &session.annotations()[1].geometry
        else {
            panic!("mesh")
        };
        assert_eq!(vertices[2], [10., 22., 35.]); // physical coordinates receive no second scale/origin
        assert!(session
            .annotation_voxel_points(&session.annotations()[1])
            .unwrap()
            .is_empty());
        session.export_annotations(&path).unwrap();
        let encoded: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(encoded["formatVersion"], 2);
        assert_eq!(encoded["coordinateUnits"], "micrometer");
        let mut restored = LocalSession::default();
        restored.open_local_omezarr(root.path()).unwrap();
        restored.import_annotations(&path).unwrap();
        assert_eq!(restored.annotations(), session.annotations());
        for invalid in ["nanometer", ""] {
            document["coordinateUnits"] = serde_json::json!(invalid);
            fs::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();
            let before = session.annotations().to_vec();
            assert!(session.merge_annotations(&path).is_err());
            assert_eq!(before, session.annotations());
        }
        document["coordinateUnits"] = serde_json::json!("micrometer");
        document["annotations"][0]["geometry"]["TriangleMesh"]["triangles"] =
            serde_json::json!([[0, 1, 99]]);
        fs::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();
        let before = session.annotations().to_vec();
        assert!(session.merge_annotations(&path).is_err());
        assert_eq!(before, session.annotations());
    }
}
