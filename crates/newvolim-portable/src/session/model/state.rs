use std::{path::PathBuf, sync::atomic::AtomicUsize};

use newvolim_io::DatasetMetadata;
use newvolim_protocol::{DatasetVersion, PinnedDatasetVersion};
use newvolim_render::PickRay;
use newvolim_scene::{ChannelState, LayerTransform};
use serde::Serialize;

/// How far light penetrates the volume, as a multiplier on the scene's opacity reference.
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

/// Proof controlling whether decoded values may enter a reusable cache.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::session) enum CachePublicationProof {
    UnpinnedSnapshot,
    PinnedPublication,
}

/// One image layer's canonical dataset root and parsed NGFF metadata.
#[derive(Clone, Debug)]
pub(in crate::session) struct LayerDataset {
    pub(in crate::session) root: PathBuf,
    pub(in crate::session) metadata: DatasetMetadata,
    pub(in crate::session) instance_id: String,
    pub(in crate::session) dataset_id: String,
    pub(in crate::session) publication: PinnedDatasetVersion,
    pub(in crate::session) source_revision: String,
    pub(in crate::session) cache_publication: CachePublicationProof,
    pub(in crate::session) source_transform: LayerTransform,
    /// Unit conversion into the reference scene; original NGFF metadata is untouched.
    pub(in crate::session) scene_unit_scale: [f64; 3],
    pub(in crate::session) timeline: Vec<f64>,
    pub(in crate::session) time_unit: Option<String>,
    pub(in crate::session) time_visible: bool,
    /// Optional B-spline displacement in this layer's own physical frame.
    pub(in crate::session) deformation: Option<newvolim_protocol::LayerDeformation>,
}

/// Process-wide monotonic deformation revisions. Seeding from wall-clock time keeps revisions
/// unique across server restarts, so browser resources keyed by revision never alias.
pub(in crate::session) fn next_deformation_revision() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::OnceLock;
    static NEXT: OnceLock<AtomicU64> = OnceLock::new();
    NEXT.get_or_init(|| {
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis() as u64)
            .unwrap_or(1)
            .saturating_mul(1000);
        AtomicU64::new(seed.max(1))
    })
    .fetch_add(1, Ordering::Relaxed)
}

/// Read a dataset's `bspline_displacement_v1` sidecar: `<root>/bspline_displacement_v1.json`,
/// else the root group attribute `bspline_displacement_v1` (Zarr v3 `zarr.json` or v2
/// `.zattrs`). An invalid document is reported and ignored rather than failing the layer.
pub(in crate::session) fn load_deformation_sidecar(
    root: &std::path::Path,
) -> Option<newvolim_protocol::LayerDeformation> {
    use newvolim_protocol::{BSplineDisplacementV1, BSPLINE_DISPLACEMENT_V1};
    let file = root.join(format!("{BSPLINE_DISPLACEMENT_V1}.json"));
    let value: Option<serde_json::Value> = if file.is_file() {
        std::fs::read(&file)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
    } else {
        ["zarr.json", ".zattrs"].iter().find_map(|name| {
            let bytes = std::fs::read(root.join(name)).ok()?;
            let document: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
            let attributes = document.get("attributes").unwrap_or(&document);
            attributes.get(BSPLINE_DISPLACEMENT_V1).cloned()
        })
    };
    let value = value?;
    let field = match serde_json::from_value::<BSplineDisplacementV1>(value)
        .map_err(|error| error.to_string())
        .and_then(|field| field.validate().map(|()| field))
    {
        Ok(field) => field,
        Err(error) => {
            eprintln!(
                "ignoring invalid {BSPLINE_DISPLACEMENT_V1} sidecar for {}: {error}",
                root.display()
            );
            return None;
        }
    };
    Some(newvolim_protocol::LayerDeformation {
        revision: next_deformation_revision(),
        origin: "sidecar".into(),
        field,
    })
}

pub(in crate::session) fn default_publication() -> PinnedDatasetVersion {
    PinnedDatasetVersion::try_from(DatasetVersion(1))
        .expect("the compatibility publication is nonzero")
}

/// Number of times a WGPU device has actually been acquired in this process.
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
/// persisted annotations.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PalacePhysicalRay {
    pub ray: PickRay,
    pub physical_distance_per_palace_unit: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PalaceNativeScalarChannel {
    pub root: PathBuf,
    pub channel: ChannelState,
    pub placement: newvolim_scene::RigidPlacement,
    pub source_revision: String,
    pub opacity_reference_scale: f32,
    pub source_index: u32,
    pub timepoint: u32,
    pub channel_axis: Option<u32>,
    pub time_axis: Option<u32>,
    pub spatial_axes_xyz: [u32; 3],
    /// Optional B-spline displacement of this source, in Palace source-physical terms.
    pub displacement: Option<NativeDisplacement>,
}

/// A layer's `bspline_displacement_v1` field expressed for Palace's raycaster: Palace samples
/// sources in zero-origin physical coordinates (voxel centre `i` at `i * spacing`), so the field
/// frame is that point plus the authored level-0 origin; field micrometres are converted into the
/// source's authored unit.
#[derive(Clone, Debug, PartialEq)]
pub struct NativeDisplacement {
    pub field: newvolim_protocol::BSplineDisplacementV1,
    pub physical_offset_xyz: [f64; 3],
    pub unit_scale: f64,
}
