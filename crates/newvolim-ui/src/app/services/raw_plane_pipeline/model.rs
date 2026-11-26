//! Immutable raw-plane display identity and tile/state values.

use crate::dataset_workspace::DatasetTabId;
use crate::lifecycle::CancellationToken;
use crate::plane_loading::{
    RawChunkCache, RawChunkKey, RawLabelTileCache, RawLabelTileKey, RawSourcePlanCache,
};
use newvolim_protocol::{LabelSummary, LayerChannelSummary, SourceChunkValues};
use std::collections::{HashMap, HashSet};
use std::ops::Deref;
use std::rc::Rc;
use std::sync::Arc;

/// Semantic identity of one admitted plane scene. Presentation recipes and camera state are
/// intentionally absent. Keeping this tag beside the retained scene lets diagnostics and the
/// renderer reject accidental source/cut/level mixing without reverse-engineering semantics from
/// whatever subset of tiles happens to be resident.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::app) struct RawPlaneSceneTag {
    pub(in crate::app) dataset_id: String,
    pub(in crate::app) publication: u64,
    pub(in crate::app) source_revision: String,
    pub(in crate::app) plane: String,
    pub(in crate::app) timepoint: u32,
    pub(in crate::app) cut: u32,
    pub(in crate::app) level: usize,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(in crate::app) struct PlaneDisplayKey {
    pub(in crate::app) channels: Vec<PlaneChannelDisplayKey>,
    pub(in crate::app) labels: Vec<PlaneLabelDisplayKey>,
    pub(in crate::app) label_content_revision: u64,
    pub(in crate::app) label_presentation_revision: u64,
    /// Presentation-only |D| tint of warped layers (f32 bits).
    pub(in crate::app) warp_magnitude: u32,
}

impl PlaneDisplayKey {
    /// Whether already-decoded intensity values and their geometry remain reusable. LUT and
    /// label presentation are deliberately excluded: those can be rebuilt from the immutable
    /// source values without refetching pixels.
    pub(in crate::app) fn same_intensity_content(&self, other: &Self) -> bool {
        self.channels.len() == other.channels.len()
            && self
                .channels
                .iter()
                .zip(&other.channels)
                .all(|(left, right)| left.same_content(right))
    }

    /// Whether immutable label IDs remain valid. Selection, hover, isolation, opacity and outline
    /// are presentation resources and must never invalidate scientific tile textures.
    pub(in crate::app) fn same_label_content(&self, other: &Self) -> bool {
        self.labels.len() == other.labels.len()
            && self
                .labels
                .iter()
                .zip(&other.labels)
                .all(|(left, right)| left.same_content(right))
            && self.label_content_revision == other.label_content_revision
    }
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
    /// Presentation-only: a knot edit restyles retained warp tiles with the new control grid.
    pub(super) deformation_revision: Option<u64>,
    /// Content: the quantised displacement bound the warp resources were planned against.
    pub(super) deformation_bound: Option<[u64; 6]>,
}

impl PlaneChannelDisplayKey {
    fn same_content(&self, other: &Self) -> bool {
        self.layer_id == other.layer_id
            && self.instance_id == other.instance_id
            && self.dataset_id == other.dataset_id
            && self.publication == other.publication
            && self.source_revision == other.source_revision
            && self.source_index == other.source_index
            && self.visible == other.visible
            && self.enabled == other.enabled
            && self.rotation == other.rotation
            && self.translation == other.translation
            && self.deformation_bound == other.deformation_bound
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(in crate::app) struct PlaneLabelDisplayKey {
    pub(super) name: String,
    pub(super) content_revision: String,
    pub(super) shape_xyz: [u32; 3],
    pub(super) levels: Vec<[u32; 3]>,
    pub(super) opacity: u32,
    pub(super) outline: bool,
    pub(super) isolate: bool,
    pub(super) selected: Vec<u64>,
    pub(super) hovered: Vec<u64>,
    pub(super) color_domain: Option<crate::label_map_compat::DomainId>,
    pub(super) identity_generation: Vec<(String, u64)>,
}

impl PlaneLabelDisplayKey {
    fn same_content(&self, other: &Self) -> bool {
        self.name == other.name
            && self.content_revision == other.content_revision
            && self.shape_xyz == other.shape_xyz
            && self.levels == other.levels
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(in crate::app) struct RawLabelPresentationKey {
    pub(in crate::app) tab_id: DatasetTabId,
    pub(in crate::app) label: String,
    pub(in crate::app) revision: u64,
}

/// Mutable label styling kept separate from immutable label-ID tile payloads. One compact lookup
/// is shared by every visible tile of a label layer and can be replaced without uploading IDs.
#[derive(Clone)]
pub(in crate::app) struct RawLabelPresentation {
    pub(in crate::app) key: RawLabelPresentationKey,
    pub(in crate::app) selected: Arc<[u64]>,
    pub(in crate::app) hovered: Arc<[u64]>,
    pub(in crate::app) isolate: bool,
}

#[derive(Clone)]
pub(in crate::app) enum RawTextureValues {
    Source(Arc<SourceChunkValues>),
    Label(Option<Arc<[u32]>>),
}

#[derive(Clone)]
pub(in crate::app) struct RawPlaneTile {
    pub(in crate::app) key: RawTextureKey,
    /// Image layer the tile shows (`u64::MAX` for label overlays): live pose previews re-place
    /// one layer's resident tiles on the GPU.
    pub(in crate::app) layer_id: u64,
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
    pub(in crate::app) label_presentation: Option<RawLabelPresentation>,
    /// Present only for a B-spline-displaced layer: `values` then hold a 3D source sub-box and
    /// the renderer evaluates the full pane -> layer-physical -> displaced -> voxel mapping per
    /// fragment. `world_frame` is a conservative pane-space quad around the box's footprint.
    pub(in crate::app) warp: Option<Arc<RawWarpSpec>>,
}

/// GPU-evaluated mapping of one warped source box. All affine parts are exact values computed
/// on the CPU in f64; only the B-spline sum is evaluated per fragment.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::app) struct RawWarpSpec {
    /// Texture extent `[x, y, z]` and the level voxel index of its first texel.
    pub(in crate::app) box_size: [u32; 3],
    pub(in crate::app) box_origin: [u32; 3],
    /// `phys = origin + h_axis * h + v_axis * v`: pane (reference voxel) coordinates to the
    /// layer's NGFF physical frame, in scene units (micrometres).
    pub(in crate::app) phys_origin: [f64; 3],
    pub(in crate::app) phys_h: [f64; 3],
    pub(in crate::app) phys_v: [f64; 3],
    /// Row-major `voxel = linear * phys + offset`, continuous corner-based level voxels.
    pub(in crate::app) vox_linear: [[f64; 3]; 3],
    pub(in crate::app) vox_offset: [f64; 3],
    pub(in crate::app) field: Option<Arc<RawWarpField>>,
    /// Optional |D| tint: 0 disables it, otherwise micrometres mapped to full colour.
    pub(in crate::app) magnitude_um: f32,
}

/// Immutable control grid uploaded once per layer revision.
#[derive(Debug, PartialEq)]
pub(in crate::app) struct RawWarpField {
    /// `instance:dataset:revision`; unique because revisions are process-unique on the server
    /// and locally edited revisions are drawn from a disjoint browser counter.
    pub(in crate::app) key: String,
    /// Field axes (x = 0, y = 1, z = 2): two or three; component `c` displaces `axes[c]`.
    pub(in crate::app) axes: Vec<usize>,
    /// Physical axes the grids are evaluated over: `axes`, or for a three-axis field collapsed
    /// to one pane (its third axis constant there) the two in-plane field axes.
    pub(in crate::app) eval_axes: Vec<usize>,
    /// Summed control grids (the base grid first).
    pub(in crate::app) levels: Vec<RawWarpLevel>,
}

/// One control grid of a [`RawWarpField`].
#[derive(Debug, PartialEq)]
pub(in crate::app) struct RawWarpLevel {
    /// Origin and spacing along the field axes (third 0 / 1 for two axes).
    pub(in crate::app) origin: [f64; 3],
    pub(in crate::app) spacing: [f64; 3],
    /// `[n_first, n_second, n_third]`.
    pub(in crate::app) counts: [u32; 3],
    /// Row-major `(n_third, n_second, n_first)`, three interleaved components per knot.
    pub(in crate::app) values: Arc<[f32]>,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(in crate::app) enum RawTextureKey {
    Source { chunk: RawChunkKey, local_cut: u32 },
    Label { tile: RawLabelTileKey },
}

#[derive(Clone)]
pub(in crate::app) struct RawPlaneState {
    pub(in crate::app) content: Rc<RawPlaneContent>,
    pub(in crate::app) focus: [f64; 3],
    pub(in crate::app) zoom: f64,
    /// Thick-slab projection of this pane, in reference slices.
    pub(in crate::app) slab: newvolim_protocol::PlaneSlab,
}

impl Deref for RawPlaneState {
    type Target = RawPlaneContent;

    fn deref(&self) -> &Self::Target {
        self.content.as_ref()
    }
}

/// Immutable scientific/cache authority shared by all camera frames for one pane. Camera motion
/// clones only the `Rc` in `RawPlaneState`; layer, label and window collections are rebuilt only
/// when their own reactive inputs change.
pub(in crate::app) struct RawPlaneContent {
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
    pub(in crate::app) timepoint: u32,
    pub(in crate::app) batch_generation: u64,
    pub(in crate::app) interaction_active: bool,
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::num::NonZeroU64;

    fn display_key() -> PlaneDisplayKey {
        PlaneDisplayKey {
            channels: vec![PlaneChannelDisplayKey {
                layer_id: 2,
                instance_id: "primary".into(),
                dataset_id: "image".into(),
                publication: newvolim_protocol::PinnedDatasetVersion::new(
                    NonZeroU64::new(7).unwrap(),
                ),
                source_revision: "source-r7".into(),
                source_index: 1,
                visible: true,
                enabled: true,
                color: [255, 0, 0],
                window: [0, 1],
                opacity: 1.0_f32.to_bits(),
                inverted: false,
                rotation: [0, 0, 0, 1.0_f64.to_bits()],
                translation: [0; 3],
                deformation_revision: None,
                deformation_bound: None,
            }],
            labels: Vec::new(),
            label_content_revision: 3,
            label_presentation_revision: 4,
            warp_magnitude: 0,
        }
    }

    #[test]
    fn intensity_content_ignores_lut_and_label_presentation() {
        let original = display_key();
        let mut changed = original.clone();
        changed.channels[0].color = [0, 255, 255];
        changed.channels[0].window = [9, 12];
        changed.channels[0].opacity = 0.25_f32.to_bits();
        changed.channels[0].inverted = true;
        changed.label_content_revision += 1;
        changed.label_presentation_revision += 1;
        assert!(original.same_intensity_content(&changed));
    }

    #[test]
    fn label_content_ignores_presentation_but_rejects_content_revision() {
        let mut original = display_key();
        original.labels.push(PlaneLabelDisplayKey {
            name: "cells".into(),
            content_revision: "labels-r3".into(),
            shape_xyz: [64, 64, 1],
            levels: vec![[64, 64, 1]],
            opacity: 1.0_f32.to_bits(),
            outline: false,
            isolate: false,
            selected: Vec::new(),
            hovered: Vec::new(),
            color_domain: None,
            identity_generation: Vec::new(),
        });
        let mut changed = original.clone();
        assert!(original.same_label_content(&changed));
        changed.label_presentation_revision += 1;
        changed.labels[0].opacity = 0.25_f32.to_bits();
        changed.labels[0].outline = true;
        changed.labels[0].isolate = true;
        changed.labels[0].selected = vec![7, 11];
        changed.labels[0].hovered = vec![13];
        assert!(original.same_label_content(&changed));
        changed = original.clone();
        changed.label_content_revision += 1;
        assert!(!original.same_label_content(&changed));
        changed = original.clone();
        changed.labels[0].content_revision = "labels-r4".into();
        assert!(!original.same_label_content(&changed));
    }

    #[test]
    fn intensity_content_rejects_source_or_geometry_changes() {
        let original = display_key();
        let mut changed = original.clone();
        changed.channels[0].source_revision = "source-r8".into();
        assert!(!original.same_intensity_content(&changed));

        changed = original.clone();
        changed.channels[0].translation[0] = 1.0_f64.to_bits();
        assert!(!original.same_intensity_content(&changed));
    }
}
