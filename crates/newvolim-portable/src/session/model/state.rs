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
}
