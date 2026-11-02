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
};
use newvolim_scene::qupath::{Annotation as QuPathAnnotation, Geometry as QuPathGeometry};
use newvolim_scene::{
    Annotation, AnnotationGeometry, AnnotationId, ChannelState, ChannelWindow, Layer, LayerId,
    LayerTransform, Scene,
};
use serde::{Deserialize, Serialize};
#[cfg(feature = "gpu-runtime")]
use std::sync::OnceLock;
use std::sync::{
    atomic::{AtomicU64, AtomicUsize, Ordering},
    Arc,
};

mod annotations;
mod cache;
mod chunks;
mod model;
mod open;
mod orchestration;

pub use chunks::DatasetPixels;
pub use model::LocalSession;
pub use open::LocalOmeZarrSource;

#[cfg(feature = "gpu-runtime")]
mod renderer_context;
#[cfg(not(feature = "gpu-runtime"))]
mod renderer_context_disabled;
#[cfg(feature = "gpu-runtime")]
pub use renderer_context::PortableRendererContext;
#[cfg(not(feature = "gpu-runtime"))]
pub use renderer_context_disabled::PortableRendererContext;

use cache::{PackedPageKey, SessionPageCache};
use chunks::LocalArrayReaderPool;

struct LocalArrayFetcher {
    readers: LocalArrayReaderPool,
    identity: String,
    root: PathBuf,
    array_path: String,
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

/// Exact pre-IO charge for a set of source chunks. `decoded_bytes` covers the regions admitted to
/// the shared decoded cache; `response_bytes` is the widest supported browser representation
/// (one u32 per spatial scalar). Routes may send a narrower plane/native representation, but
/// admission deliberately uses the conservative bound.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ChunkTransportBudget {
    pub decoded_bytes: usize,
    pub response_bytes: usize,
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
        self.readers
            .read_region(&self.identity, &self.root, &self.array_path, &start, &shape)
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

/// Proof controlling whether decoded values may enter a reusable cache.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CachePublicationProof {
    /// Directly opened data has no publication gate. It remains readable, but cache publication
    /// is bypassed because another process could replace chunk payloads in place.
    UnpinnedSnapshot,
    /// The host supplied a version and revision protected by its publication gate.
    PinnedPublication,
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
    cache_publication: CachePublicationProof,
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

/// Stable-enough local publication identity for callers that have not yet bound catalogue
/// identity. It changes when either NGFF root metadata document changes and never aliases two
/// canonical roots; catalogue-backed hosts replace it with their immutable revision.
fn local_source_identity(root: &Path) -> (String, String) {
    let dataset_id = root.display().to_string();
    let mut parts = Vec::new();
    for name in ["zarr.json", ".zattrs", ".zgroup"] {
        let path = root.join(name);
        if let Ok(metadata) = fs::metadata(path) {
            let modified = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok());
            parts.push(format!(
                "{name}:{}:{}",
                metadata.len(),
                modified.map_or(0, |value| value.as_nanos())
            ));
        }
    }
    (dataset_id, parts.join("|"))
}

/// Number of times a WGPU device has actually been acquired in this process.
///
/// Exposed so a test can prove the cache below, rather than inferring it from timing.
pub static PORTABLE_DEVICE_ACQUISITIONS: AtomicUsize = AtomicUsize::new(0);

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

/// A missing Z axis is represented as a virtual singleton dimension. NGFF permits 2D
/// multiscales (`c,y,x`), while the renderer always consumes XYZ volumes.
const VIRTUAL_SPATIAL_AXIS: u32 = u32::MAX;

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
mod tests;
