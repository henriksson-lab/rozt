//! Immutable raw-plane display identity and tile/state values.

use crate::dataset_workspace::DatasetTabId;
use crate::lifecycle::CancellationToken;
use crate::plane_loading::{
    RawChunkCache, RawChunkKey, RawLabelTileCache, RawLabelTileKey, RawSourcePlanCache,
};
use newvolim_protocol::{LabelSummary, LayerChannelSummary, SourceChunkValues};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(in crate::app) struct PlaneDisplayKey {
    pub(in crate::app) channels: Vec<PlaneChannelDisplayKey>,
    pub(in crate::app) labels: Vec<PlaneLabelDisplayKey>,
    pub(in crate::app) label_content_revision: u64,
    pub(in crate::app) label_presentation_revision: u64,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(in crate::app) struct PlaneChannelDisplayKey {
    pub(super) layer_id: u64,
    pub(super) instance_id: String,
    pub(super) dataset_id: String,
    pub(super) publication: newvolim_protocol::PinnedDatasetVersion,
    pub(super) source_revision: String,
    pub(super) source_index: u32,
    pub(super) visible: bool,
    pub(super) enabled: bool,
    pub(super) color: [u8; 3],
    pub(super) window: [u64; 2],
    pub(super) opacity: u32,
    pub(super) inverted: bool,
    pub(super) rotation: [u64; 4],
    pub(super) translation: [u64; 3],
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(in crate::app) struct PlaneLabelDisplayKey {
    pub(super) name: String,
    pub(super) opacity: u32,
    pub(super) outline: bool,
    pub(super) isolate: bool,
    pub(super) selected: Vec<u64>,
    pub(super) hovered: Vec<u64>,
    pub(super) color_domain: Option<crate::label_map_compat::DomainId>,
    pub(super) identity_generation: Vec<(String, u64)>,
}

#[derive(Clone)]
pub(in crate::app) enum RawTextureValues {
    Source(Arc<SourceChunkValues>),
    Label(Option<Arc<[u32]>>),
}

#[derive(Clone)]
pub(in crate::app) struct RawPlaneTile {
    pub(in crate::app) key: RawTextureKey,
    pub(in crate::app) values: RawTextureValues,
    pub(in crate::app) width: u32,
    pub(in crate::app) height: u32,
    pub(in crate::app) world_frame: [f64; 6],
    pub(in crate::app) screen_frame: [f32; 6],
    pub(in crate::app) window: [f32; 2],
    pub(in crate::app) color: [f32; 3],
    pub(in crate::app) opacity: f32,
    pub(in crate::app) inverted: bool,
    pub(in crate::app) uv_rect: [f32; 4],
    pub(in crate::app) outline: bool,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(in crate::app) enum RawTextureKey {
    Source {
        chunk: RawChunkKey,
        local_cut: u32,
    },
    Label {
        tile: RawLabelTileKey,
        presentation_revision: u64,
    },
}

impl RawTextureKey {
    pub(in crate::app) fn webgl_key(&self) -> String {
        format!("{self:?}")
    }
}

#[derive(Clone)]
pub(in crate::app) struct RawPlaneState {
    pub(in crate::app) tab_id: DatasetTabId,
    pub(in crate::app) origin: String,
    pub(in crate::app) dataset: String,
    pub(in crate::app) canonical_dataset_id: newvolim_protocol::CanonicalDatasetId,
    pub(in crate::app) publication: newvolim_protocol::PinnedDatasetVersion,
    pub(in crate::app) source_revision: String,
    pub(in crate::app) render_client: newvolim_protocol::RenderClientId,
    pub(in crate::app) label_content_revision: u64,
    pub(in crate::app) label_presentation_revision: u64,
    pub(in crate::app) shape_xyz: [u32; 3],
    pub(in crate::app) pyramid_shapes_xyz: Vec<[u32; 3]>,
    pub(in crate::app) spacing_xyz: [f64; 3],
    pub(in crate::app) layers: Vec<LayerChannelSummary>,
    pub(in crate::app) windows: HashMap<(u64, u32), [f64; 2]>,
    pub(in crate::app) focus: [f64; 3],
    pub(in crate::app) zoom: f64,
    pub(in crate::app) timepoint: u32,
    pub(in crate::app) batch_generation: u64,
    pub(in crate::app) render_stream: newvolim_protocol::RenderStreamId,
    pub(in crate::app) owner_token: Option<CancellationToken>,
    pub(in crate::app) cache: RawChunkCache,
    pub(in crate::app) labels: Vec<RawLabelLayer>,
    pub(in crate::app) label_cache: RawLabelTileCache,
    pub(in crate::app) source_plan_cache: RawSourcePlanCache,
}

#[derive(Clone)]
pub(in crate::app) struct RawLabelLayer {
    pub(in crate::app) summary: LabelSummary,
    pub(in crate::app) opacity: f32,
    pub(in crate::app) outline: bool,
    pub(in crate::app) isolate: bool,
    pub(in crate::app) selected: HashSet<u64>,
    pub(in crate::app) hovered: HashSet<u64>,
    pub(in crate::app) color_domain: Option<crate::label_map_compat::DomainId>,
    pub(in crate::app) identity_generation: Option<crate::label_map_compat::Generation>,
}
