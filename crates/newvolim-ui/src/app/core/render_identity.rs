//! Typed semantic identities for volume presentation and adaptive quality.
//! These identities are GUI-independent.

use crate::app::services::feature_store::{LabelContentRevision, LabelPresentationRevision};
use newvolim_protocol::CanonicalDatasetId;

pub(in crate::app) type VolumePresentationKey =
    crate::volume_presentation::FramePresentationKey<VolumeSceneKey, VolumeCameraKey>;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(in crate::app) struct VolumeCameraKey {
    pub orientation: [u32; 4],
    pub focus: [u64; 3],
    pub zoom: u32,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(in crate::app) struct VolumeSceneKey {
    pub refresh_revision: u64,
    pub display_recipe: std::sync::Arc<str>,
    pub dataset: Option<String>,
    pub source_revision: String,
    pub workspace_token: u64,
    pub projection: u8,
    pub timepoint: u32,
    pub depth_scale: u32,
    pub tile_revision: u64,
    pub label_content_revision: LabelContentRevision,
    pub label_presentation_revision: LabelPresentationRevision,
    pub object_presentation_revision: u64,
    pub image_volume_visible: bool,
    pub instance_overlay_revision: u64,
}

impl VolumeSceneKey {
    /// Whether pixels can safely be retained as a progressive placeholder for this source.
    /// Presentation-only revisions may differ, but data must never cross dataset, publication,
    /// or workspace authority boundaries.
    pub(in crate::app) fn same_source(&self, other: &Self) -> bool {
        self.dataset == other.dataset
            && self.source_revision == other.source_revision
            && self.workspace_token == other.workspace_token
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(in crate::app) struct VolumeProfileKey {
    pub dataset: Option<String>,
    pub browser: bool,
    pub image_volume_visible: bool,
    pub depth_scale: u32,
    pub channels: Vec<VolumeChannelProfileKey>,
    pub selected_labels: usize,
    pub object_overlays: usize,
    pub instance_overlays: usize,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(in crate::app) struct VolumeLayerProfileId(pub String);

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(in crate::app) enum VolumeRenderingMode {
    Hidden,
    Volume,
    Isosurface,
}

impl VolumeRenderingMode {
    pub fn from_wire(value: &str) -> Self {
        match value {
            "hidden" => Self::Hidden,
            "isosurface" => Self::Isosurface,
            _ => Self::Volume,
        }
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(in crate::app) struct VolumeChannelProfileKey {
    pub dataset_id: CanonicalDatasetId,
    pub layer: VolumeLayerProfileId,
    pub source_index: u32,
    pub rendering_mode: VolumeRenderingMode,
    pub isosurface: Option<u32>,
    pub opacity: u32,
}
