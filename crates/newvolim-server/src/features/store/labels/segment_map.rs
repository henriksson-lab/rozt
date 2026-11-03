//! Proofreading: a label layer's fragment -> segment map (`ngff-label-map`).
//!
//! A label group may declare a segment map (`attributes.segment_map` in its `zarr.json`). Its
//! tiles and inspection then show segment ids, and merges and undos edit only the map.
//!
//! Storage mirrors label review state: with a server state root, edits live in
//! `<state>/<dataset hash>/label--<name>/segment-map`, created on the first edit as a copy of
//! the dataset's map (or empty, when the label has none), so read-only datasets can be
//! proofread. Without a state root, edits go to the map inside the dataset; a label without
//! one gets `labels/<name>/segment-map` and the attribute on its first edit.
//!
//! Splitting needs the supervoxel region adjacency graph a pipeline publishes next to the
//! fragments (`attributes.region_graph = {"version": 1, "path": "region-graph.bin", "format":
//! "blockflow-rag", "value": "boundary probability"}`, blockflow `Rag::to_bytes`). It is loaded
//! on the first split of a layer and kept (with its adjacency index) until the file changes; a
//! split is then an exact minimum cut over the segment's subgraph
//! (`blockflow::ops::segment_split`), and side B is assigned to a new segment id.

use std::path::Path;

use blockflow::ops::segment_split::{split_segment, SplitOptions};

use crate::features::model::LabelLayer;
use blockflow_label_edit::{dirty_tiles, pixel_bounds, rasterize_brush, BrushStroke, Plane};
use newvolim_protocol::{
    LabelPaintConflictPolicy, LabelPaintRequest, LabelPaintResponse, LabelPaintTarget,
    OrthogonalPlane,
};
use newvolim_protocol::{
    SegmentDetachRequest, SegmentInfo, SegmentMapEdit, SegmentMapEditResponse, SegmentMapStatus,
    SegmentMergeRequest, SegmentSeedRef as SeedRef, SegmentSplitRequest, SegmentSplitResponse,
    SegmentUndoRequest,
};
use ngff_label_map::store::{self, SegmentMapStore};
use ngff_label_map::{
    EditMeta, EditRecord, IdentityResolver, LoadedSegmentMap, SegmentMap, SegmentMapState,
};

use super::{identity_segment_maps::current, proofreading_context::ProofreadingContext};
use crate::features::label_map_adapter::{edit_op_to_wire, entity_to_engine};

fn segment_map_edit(record: &EditRecord) -> SegmentMapEdit {
    SegmentMapEdit {
        revision: record.revision,
        op: edit_op_to_wire(record.op),
        segments: record.segments.clone(),
        moved_fragments: record.moves.len() as u64,
        undoes: record.undoes,
        redoes: record.redoes,
    }
}

pub const SEGMENT_INFO_FRAGMENTS: usize = 1000;

fn invalid(message: impl Into<String>) -> ngff_label_map::Error {
    ngff_label_map::Error::Invalid(message.into())
}

pub(crate) struct SegmentMapFeatures {
    context: ProofreadingContext,
}

impl SegmentMapFeatures {
    pub(in crate::features::store) fn new(context: ProofreadingContext) -> Self {
        Self { context }
    }
}

impl SegmentMapFeatures {
    /// Paint a fragment partition by collecting the exact stored fragments under one continuous
    /// brush path and assigning them in one append-only map transaction.
    pub fn paint_fragments(
        &self,
        root: &Path,
        name: &str,
        request: LabelPaintRequest,
        author: Option<String>,
    ) -> Result<LabelPaintResponse, crate::features::FeatureMutationError> {
        if request.points.is_empty() || request.points.len() > 100_000 {
            return Err(crate::features::FeatureMutationError::invalid(
                "a label paint stroke needs 1 to 100000 points",
            ));
        }
        if !request.diameter_level_zero.is_finite()
            || !(0.25..=4096.0).contains(&request.diameter_level_zero)
        {
            return Err(crate::features::FeatureMutationError::invalid(
                "label paint diameter must be between 0.25 and 4096 level-zero voxels",
            ));
        }
        let label = self.label_layer(root, name)?;
        if label.segment_map.is_none() && label.region_graph.is_none() {
            return Ok(self.paint_dense_label(root, &label, request)?);
        }
        if request.timepoint >= label.timepoints {
            return Err(crate::features::FeatureMutationError::invalid(format!(
                "timepoint {} lies outside the label",
                request.timepoint
            )));
        }
        let shape = label.levels[0];
        let (plane, plane_shape) = match request.plane {
            OrthogonalPlane::Xy => (Plane::Xy, [shape[0], shape[1]]),
            OrthogonalPlane::Xz => (Plane::Xz, [shape[0], shape[2]]),
            OrthogonalPlane::Yz => (Plane::Yz, [shape[1], shape[2]]),
        };
        let cut_axis = plane.axes()[2];
        if request.cut >= shape[cut_axis] {
            return Err(crate::features::FeatureMutationError::invalid(format!(
                "cut {} lies outside the label",
                request.cut
            )));
        }
        let sample_fragment = Self::fragment_at(
            &label,
            [
                request.sample_xyz[2],
                request.sample_xyz[1],
                request.sample_xyz[0],
            ],
            request.timepoint,
        )?;
        let current = self.with_segment_map(root, &label, |loaded| {
            (loaded.revision(), loaded.map().get(sample_fragment))
        })?;
        let (current_revision, sampled_target) = current.unwrap_or((0, sample_fragment));
        if current_revision != request.expected_revision {
            return Err(crate::features::FeatureMutationError::revision_conflict(
                request.expected_revision,
                current_revision,
            ));
        }
        let target = match &request.target {
            LabelPaintTarget::PickAtStart => sampled_target,
            LabelPaintTarget::Background => 0,
            LabelPaintTarget::Entity { entity } => {
                let metadata = label
                    .identity_graph
                    .as_ref()
                    .expect("discovered labels have identity graphs")
                    .metadata();
                let target_domain = metadata
                    .relations
                    .iter()
                    .find(|relation| relation.kind == ngff_label_map::RelationKind::Partition)
                    .map_or(&metadata.default_display_domain, |relation| &relation.to);
                self.resolve_paint_entity(
                    root,
                    &label,
                    &entity_to_engine(entity.clone()),
                    target_domain,
                    request.timepoint,
                )?
            }
        };
        if matches!(request.target, LabelPaintTarget::PickAtStart)
            && request.sample_xyz
                != plane.point_to_xyz(
                    [
                        request.points[0][0].floor().max(0.0) as u32,
                        request.points[0][1].floor().max(0.0) as u32,
                    ],
                    request.cut,
                )
        {
            return Err("sample voxel does not match the first brush point".into());
        }

        let pixels = rasterize_brush(
            plane_shape,
            &BrushStroke {
                points: request.points,
                diameter: request.diameter_level_zero,
            },
        );
        let bounds = pixel_bounds(&pixels).ok_or("the brush lies outside the label")?;
        let width = bounds.max[0] - bounds.min[0];
        let height = bounds.max[1] - bounds.min[1];
        let (stored, stored_width, _) = super::super::super::discovery::read_label_plane_region(
            &label,
            0,
            request.plane,
            bounds.min[0],
            bounds.min[1],
            width,
            height,
            request.cut,
            request.timepoint,
        )?;
        let mut fragments = pixels
            .iter()
            .filter_map(|point| {
                let x = point[0].checked_sub(bounds.min[0])? as usize;
                let y = point[1].checked_sub(bounds.min[1])? as usize;
                stored.get(y * stored_width as usize + x).copied()
            })
            .filter(|fragment| *fragment != 0)
            .collect::<Vec<_>>();
        fragments.sort_unstable();
        fragments.dedup();

        if fragments.is_empty() {
            let min = plane.point_to_xyz(bounds.min, request.cut);
            let max_inclusive =
                plane.point_to_xyz([bounds.max[0] - 1, bounds.max[1] - 1], request.cut);
            return Ok(LabelPaintResponse {
                revision: current_revision,
                target_id: target,
                changed: 0,
                dirty_min_xyz: min,
                dirty_max_xyz: max_inclusive.map(|v| v + 1),
                dirty_tiles: dirty_tiles(&pixels, 256),
            });
        }
        let mut moved = 0usize;
        let response =
            self.edit_segment_map(root, name, request.expected_revision, author, |state| {
                if request.conflict_policy == LabelPaintConflictPolicy::PreserveExisting {
                    fragments.retain(|fragment| {
                        let owner = state.map().get(*fragment);
                        owner == 0 || owner == target
                    });
                }
                fragments.retain(|fragment| state.map().get(*fragment) != target);
                if fragments.is_empty() {
                    return Err(invalid("the stroke does not change any fragments"));
                }
                moved = fragments.len();
                state.plan_assign(&fragments, target)
            })?;
        let min = plane.point_to_xyz(bounds.min, request.cut);
        let max_inclusive = plane.point_to_xyz([bounds.max[0] - 1, bounds.max[1] - 1], request.cut);
        Ok(LabelPaintResponse {
            revision: response.status.revision,
            target_id: target,
            changed: moved as u64,
            dirty_min_xyz: min,
            dirty_max_xyz: max_inclusive.map(|v| v + 1),
            dirty_tiles: dirty_tiles(&pixels, 256),
        })
    }

    fn paint_dense_label(
        &self,
        root: &Path,
        label: &LabelLayer,
        request: LabelPaintRequest,
    ) -> Result<LabelPaintResponse, crate::features::FeatureMutationError> {
        if request.timepoint >= label.timepoints {
            return Err(format!(
                "timepoint {} lies outside the label",
                request.timepoint
            )
            .into());
        }
        let shape = label.levels[0];
        let (plane, plane_shape) = match request.plane {
            OrthogonalPlane::Xy => (Plane::Xy, [shape[0], shape[1]]),
            OrthogonalPlane::Xz => (Plane::Xz, [shape[0], shape[2]]),
            OrthogonalPlane::Yz => (Plane::Yz, [shape[1], shape[2]]),
        };
        let cut_axis = plane.axes()[2];
        if request.cut >= shape[cut_axis] {
            return Err(format!("cut {} lies outside the label", request.cut).into());
        }
        let first_xyz = plane.point_to_xyz(
            [
                request.points[0][0].floor().max(0.0) as u32,
                request.points[0][1].floor().max(0.0) as u32,
            ],
            request.cut,
        );
        if matches!(request.target, LabelPaintTarget::PickAtStart)
            && request.sample_xyz != first_xyz
        {
            return Err("sample voxel does not match the first brush point".into());
        }
        let sample_base = Self::fragment_at(
            label,
            [
                request.sample_xyz[2],
                request.sample_xyz[1],
                request.sample_xyz[0],
            ],
            request.timepoint,
        )?;
        let sampled = self.context.labels.dense_edits.value(
            self.context.state_dataset_dir(root),
            label,
            request.timepoint,
            request.sample_xyz,
            sample_base,
        )?;
        let current_revision = self
            .context
            .labels
            .dense_edits
            .revision(self.context.state_dataset_dir(root), label)?;
        if current_revision != request.expected_revision {
            return Err(crate::features::FeatureMutationError::revision_conflict(
                request.expected_revision,
                current_revision,
            ));
        }
        let target = match &request.target {
            LabelPaintTarget::PickAtStart => sampled,
            LabelPaintTarget::Background => 0,
            LabelPaintTarget::Entity { entity } => {
                let metadata = label
                    .identity_graph
                    .as_ref()
                    .expect("discovered labels have identity graphs")
                    .metadata();
                self.resolve_paint_entity(
                    root,
                    label,
                    &entity_to_engine(entity.clone()),
                    &metadata.stored_domain,
                    request.timepoint,
                )?
            }
        };
        let pixels = rasterize_brush(
            plane_shape,
            &BrushStroke {
                points: request.points,
                diameter: request.diameter_level_zero,
            },
        );
        let bounds = pixel_bounds(&pixels).ok_or("the brush lies outside the label")?;
        let size = [bounds.max[0] - bounds.min[0], bounds.max[1] - bounds.min[1]];
        let (base, width, _) = super::super::super::discovery::read_label_plane_region(
            label,
            0,
            request.plane,
            bounds.min[0],
            bounds.min[1],
            size[0],
            size[1],
            request.cut,
            request.timepoint,
        )?;
        let mut current = base.clone();
        self.context.labels.dense_edits.apply_plane(
            self.context.state_dataset_dir(root),
            label,
            request.plane,
            0,
            bounds.min,
            size,
            request.cut,
            request.timepoint,
            &mut current,
        )?;
        let mut edits = Vec::new();
        for point in &pixels {
            let local = [point[0] - bounds.min[0], point[1] - bounds.min[1]];
            let index = local[1] as usize * width as usize + local[0] as usize;
            let Some((&source, &old)) = base.get(index).zip(current.get(index)) else {
                continue;
            };
            if old == target {
                continue;
            }
            if request.conflict_policy == LabelPaintConflictPolicy::PreserveExisting
                && target != 0
                && old != 0
                && old != target
            {
                continue;
            }
            edits.push((
                request.timepoint,
                plane.point_to_xyz(*point, request.cut),
                source,
                target,
            ));
        }
        let (revision, changed) = self.context.labels.dense_edits.commit(
            self.context.state_dataset_dir(root),
            label,
            request.expected_revision,
            &edits,
        )?;
        let min = plane.point_to_xyz(bounds.min, request.cut);
        let max = plane
            .point_to_xyz([bounds.max[0] - 1, bounds.max[1] - 1], request.cut)
            .map(|value| value + 1);
        Ok(LabelPaintResponse {
            revision,
            target_id: target,
            changed: changed as u64,
            dirty_min_xyz: min,
            dirty_max_xyz: max,
            dirty_tiles: dirty_tiles(&pixels, 256),
        })
    }

    /// Resolve a locked detection, track, or lineage to exactly one writable identity at the
    /// current frame. A population that is absent or ambiguous is refused.
    fn resolve_paint_entity(
        &self,
        root: &Path,
        label: &LabelLayer,
        entity: &ngff_label_map::EntityKey,
        target_domain: &ngff_label_map::DomainId,
        timepoint: u32,
    ) -> Result<u64, String> {
        if entity.id.timepoint.is_some_and(|time| time != timepoint) {
            return Err("the locked target belongs to another timepoint".into());
        }
        let data = self.context.dataset(root)?;
        let authoritative = data
            .labels
            .iter()
            .find(|item| item.name == label.name)
            .ok_or("unknown label layer")?;
        let resolver = super::identity::LabelIdentityResolver {
            segment_maps: self.context.identity_maps.clone(),
            root,
            data: &data,
            label: authoritative,
        };
        let mut ids = resolver
            .members(entity.clone(), target_domain)
            .map_err(|error| error.to_string())?
            .members
            .into_iter()
            .filter(|member| member.id.timepoint.is_none_or(|time| time == timepoint))
            .map(|member| member.id.local_id)
            .collect::<Vec<_>>();
        ids.sort_unstable();
        ids.dedup();
        match ids.as_slice() {
            [id] => Ok(*id),
            [] => Err(format!(
                "the locked target has no member in {} at timepoint {timepoint}",
                target_domain.as_str()
            )),
            _ => Err(format!(
                "the locked target resolves to {} writable objects at timepoint {timepoint}; select one detection",
                ids.len()
            )),
        }
    }

    /// The writable location in the state root (when configured).
    fn state_segment_map(&self, root: &Path, label: &LabelLayer) -> Option<SegmentMapStore> {
        self.context.state_dataset_dir(root).map(|dir| {
            SegmentMapStore::new(
                dir.join(format!("label--{}", label.name))
                    .join(store::DEFAULT_DIR),
            )
        })
    }

    /// The map tiles are drawn with: the state copy once one exists, else the dataset's.
    fn active_segment_map(
        &self,
        root: &Path,
        label: &LabelLayer,
    ) -> Option<(SegmentMapStore, &'static str)> {
        if let Some(state) = self.state_segment_map(root, label) {
            if state.exists() {
                return Some((state, "state"));
            }
        }
        let dataset = SegmentMapStore::new(label.segment_map.clone()?);
        dataset.exists().then_some((dataset, "dataset"))
    }

    /// Run `f` on the label's current segment map; `None` when it has none.
    pub(in crate::features) fn with_segment_map<R>(
        &self,
        root: &Path,
        label: &LabelLayer,
        f: impl FnOnce(&LoadedSegmentMap) -> R,
    ) -> Result<Option<R>, String> {
        self.context.identity_maps.with_segment_map(root, label, f)
    }

    fn label_layer(&self, root: &Path, name: &str) -> Result<LabelLayer, String> {
        self.context.label_layer(root, name)
    }

    pub fn segment_map_status(&self, root: &Path, name: &str) -> Result<SegmentMapStatus, String> {
        let label = self.label_layer(root, name)?;
        let storage = self.active_segment_map(root, &label).map(|(_, s)| s);
        let region_graph = label.region_graph.is_some();
        let status = self.with_segment_map(root, &label, |loaded| {
            Self::status_of(loaded.state(), storage.unwrap_or("none"), region_graph)
        })?;
        let dense_status = if status.is_none() {
            self.context
                .labels
                .dense_edits
                .status(self.context.state_dataset_dir(root), &label)?
        } else {
            (0, false, false)
        };
        Ok(status.unwrap_or(SegmentMapStatus {
            present: false,
            revision: dense_status.0,
            can_undo: dense_status.1,
            undo_revision: dense_status.1.then_some(dense_status.0),
            can_redo: dense_status.2,
            redo_revision: dense_status.2.then_some(dense_status.0),
            region_graph,
            fragments: 0,
            storage: if dense_status.0 == 0 { "none" } else { "dense" }.into(),
            last_edit: None,
        }))
    }

    fn status_of(
        state: &SegmentMapState,
        storage: &'static str,
        region_graph: bool,
    ) -> SegmentMapStatus {
        SegmentMapStatus {
            present: true,
            revision: state.revision(),
            can_undo: state.can_undo(),
            undo_revision: state.undo_target(),
            can_redo: state.can_redo(),
            redo_revision: state.redo_target(),
            region_graph,
            fragments: state.map().len() as u64,
            storage: storage.into(),
            last_edit: state.records().last().map(segment_map_edit),
        }
    }

    /// Merge two segments of label `name` if its map is at `expected_revision`.
    pub fn merge_segments(
        &self,
        root: &Path,
        name: &str,
        request: SegmentMergeRequest,
        author: Option<String>,
    ) -> Result<SegmentMapEditResponse, crate::features::FeatureMutationError> {
        self.edit_segment_map(root, name, request.expected_revision, author, |state| {
            state.plan_merge(request.a, request.b)
        })
    }

    /// Undo the latest live edit of label `name`'s map if it is at `expected_revision`.
    pub fn undo_segment_map(
        &self,
        root: &Path,
        name: &str,
        request: SegmentUndoRequest,
        author: Option<String>,
    ) -> Result<SegmentMapEditResponse, crate::features::FeatureMutationError> {
        let label = self.label_layer(root, name)?;
        if label.segment_map.is_none() && label.region_graph.is_none() {
            return Ok(self.dense_history(root, &label, request.expected_revision, false)?);
        }
        self.edit_segment_map(
            root,
            name,
            request.expected_revision,
            author,
            SegmentMapState::plan_undo,
        )
    }

    /// The edit transaction shared by every map operation. A conflict reads
    /// "segment map revision conflict: ..." (answered with 409).
    fn edit_segment_map(
        &self,
        root: &Path,
        name: &str,
        expected_revision: u64,
        author: Option<String>,
        plan: impl FnOnce(&SegmentMapState) -> ngff_label_map::Result<EditRecord>,
    ) -> Result<SegmentMapEditResponse, crate::features::FeatureMutationError> {
        let label = self.label_layer(root, name)?;
        let (store, storage) = self.writable_segment_map(root, &label)?;
        let slot = self.context.labels.segment_maps.slot(root, &label.name)?;
        let mut cached = slot.lock().map_err(|_| "segment map lock was poisoned")?;
        let loaded = current(&mut cached, &store)?;
        let record = store
            .edit(
                loaded,
                expected_revision,
                EditMeta {
                    author,
                    time_ms: None,
                },
                plan,
            )
            .map_err(|error| match error {
                ngff_label_map::Error::Conflict { expected, current } => {
                    crate::features::FeatureMutationError::revision_conflict(expected, current)
                }
                _ => crate::features::FeatureMutationError::invalid(error.to_string()),
            })?;
        Ok(SegmentMapEditResponse {
            edit: segment_map_edit(&record),
            status: Self::status_of(loaded.state(), storage, label.region_graph.is_some()),
        })
    }

    /// Redo the latest undone edit of label `name`'s map if it is at `expected_revision`.
    pub fn redo_segment_map(
        &self,
        root: &Path,
        name: &str,
        request: SegmentUndoRequest,
        author: Option<String>,
    ) -> Result<SegmentMapEditResponse, crate::features::FeatureMutationError> {
        let label = self.label_layer(root, name)?;
        if label.segment_map.is_none() && label.region_graph.is_none() {
            return Ok(self.dense_history(root, &label, request.expected_revision, true)?);
        }
        self.edit_segment_map(
            root,
            name,
            request.expected_revision,
            author,
            SegmentMapState::plan_redo,
        )
    }

    fn dense_history(
        &self,
        root: &Path,
        label: &LabelLayer,
        expected: u64,
        redo: bool,
    ) -> Result<SegmentMapEditResponse, crate::features::FeatureMutationError> {
        let (revision, changed) = self.context.labels.dense_edits.history(
            self.context.state_dataset_dir(root),
            label,
            expected,
            redo,
        )?;
        let status = self.segment_map_status(root, &label.name)?;
        Ok(SegmentMapEditResponse {
            edit: SegmentMapEdit {
                revision,
                op: if redo {
                    newvolim_protocol::label_map::EditOp::Redo
                } else {
                    newvolim_protocol::label_map::EditOp::Undo
                },
                segments: Vec::new(),
                moved_fragments: changed as u64,
                undoes: (!redo).then_some(expected),
                redoes: redo.then_some(expected),
            },
            status,
        })
    }

    /// The fragment stored at level-0 voxel `[z, y, x]`.
    fn fragment_at(label: &LabelLayer, [z, y, x]: [u32; 3], t: u32) -> Result<u64, String> {
        let shape = label.levels[0];
        if x >= shape[0] || y >= shape[1] || z >= shape[2] {
            return Err(format!("voxel [{z}, {y}, {x}] lies outside the label"));
        }
        let (values, _, _) =
            super::super::super::discovery::read_label_region(label, 0, x, y, 1, 1, z, t)?;
        Ok(values[0])
    }

    fn resolve_seeds(label: &LabelLayer, seeds: &[SeedRef], t: u32) -> Result<Vec<u64>, String> {
        seeds
            .iter()
            .map(|seed| match *seed {
                SeedRef::Fragment(fragment) => Ok(fragment),
                SeedRef::Voxel(voxel) => Self::fragment_at(label, voxel, t),
            })
            .collect()
    }

    /// An id above every fragment and segment the map or the region graph knows.
    fn unused_segment_id(state: &SegmentMapState, graph_max: u64) -> ngff_label_map::Result<u64> {
        state
            .map()
            .entries()
            .map(|(fragment, segment)| fragment.max(segment))
            .chain([graph_max])
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or_else(|| invalid("segment id space is exhausted"))
    }

    /// Fragment count (and the first fragments) of one segment.
    pub fn segment_info(
        &self,
        root: &Path,
        name: &str,
        segment: u64,
    ) -> Result<SegmentInfo, String> {
        let label = self.label_layer(root, name)?;
        let info = self.with_segment_map(root, &label, |loaded| {
            let map = loaded.map();
            let mut fragments = map.fragments_of(segment);
            let fragment_count = fragments.len();
            let truncated = fragments.len() > SEGMENT_INFO_FRAGMENTS;
            fragments.truncate(SEGMENT_INFO_FRAGMENTS);
            SegmentInfo {
                segment,
                fragment_count: fragment_count as u64,
                fragments,
                truncated,
                revision: loaded.revision(),
            }
        })?;
        // Without a map every id is its own single fragment.
        Ok(info.unwrap_or(SegmentInfo {
            segment,
            fragment_count: u64::from(segment != 0),
            fragments: if segment == 0 { vec![] } else { vec![segment] },
            truncated: false,
            revision: 0,
        }))
    }

    /// Split a segment between seed sets A and B along the minimum cut of its region graph;
    /// side B moves to a new segment id.
    pub fn split_segment(
        &self,
        root: &Path,
        name: &str,
        request: SegmentSplitRequest,
        author: Option<String>,
    ) -> Result<SegmentSplitResponse, crate::features::FeatureMutationError> {
        let label = self.label_layer(root, name)?;
        let graph_path = label.region_graph.clone().ok_or(
            "this label declares no region graph (attributes.region_graph), so it cannot be split",
        )?;
        let seeds_a = Self::resolve_seeds(&label, &request.seeds_a, request.t)?;
        let seeds_b = Self::resolve_seeds(&label, &request.seeds_b, request.t)?;
        if seeds_a.is_empty() || seeds_b.is_empty() {
            return Err("a split needs at least one seed on each side".into());
        }
        let graph = self.context.labels.region_graphs.get(&graph_path)?;
        let graph_max = u64::from(graph.index.max_label());
        let mut outcome = None;
        let response = self.edit_segment_map(
            root,
            name,
            request.expected_revision,
            author,
            |state| {
                let map = state.map();
                let segment = match request.segment {
                    Some(segment) => segment,
                    None => map.get(seeds_a[0]),
                };
                if segment == 0 {
                    return Err(invalid("background cannot be split"));
                }
                for &seed in seeds_a.iter().chain(&seeds_b) {
                    let owner = map.get(seed);
                    if seed == 0 || owner != segment {
                        return Err(invalid(format!(
                            "seed fragment {seed} belongs to segment {owner}, not to segment {segment}"
                        )));
                    }
                }
                let fragments = map.fragments_of(segment);
                let split = split_segment(
                    &graph.rag,
                    &graph.index,
                    &fragments,
                    &seeds_a,
                    &seeds_b,
                    &SplitOptions::default(),
                )
                .map_err(|error| invalid(error.to_string()))?;
                let new_id = Self::unused_segment_id(state, graph_max)?;
                let record = state.plan_assign(&split.parts[1], new_id)?;
                outcome = Some((segment, new_id, split));
                Ok(record)
            },
        )?;
        let (segment_a, segment_b, split) = outcome.expect("the plan ran");
        Ok(SegmentSplitResponse {
            edit: response.edit,
            status: response.status,
            segment_a,
            segment_b,
            fragments_a: split.parts[0].len() as u64,
            fragments_b: split.parts[1].len() as u64,
            cut_edges: split.cut_edges as u64,
            unseeded: split.unseeded.len() as u64,
        })
    }

    /// Move one fragment into a new segment of its own.
    pub fn detach_fragment(
        &self,
        root: &Path,
        name: &str,
        request: SegmentDetachRequest,
        author: Option<String>,
    ) -> Result<SegmentMapEditResponse, crate::features::FeatureMutationError> {
        let label = self.label_layer(root, name)?;
        let fragment = match (request.fragment, request.point) {
            (Some(fragment), _) => fragment,
            (None, Some(point)) => Self::fragment_at(&label, point, request.t)?,
            (None, None) => return Err("give a fragment id or a point".into()),
        };
        if fragment == 0 {
            return Err("background cannot be detached".into());
        }
        let graph_max = match &label.region_graph {
            Some(path) => u64::from(
                self.context
                    .labels
                    .region_graphs
                    .get(path)?
                    .index
                    .max_label(),
            ),
            None => 0,
        };
        self.edit_segment_map(root, name, request.expected_revision, author, |state| {
            let segment = state.map().get(fragment);
            if state.map().segment_size(segment) <= 1 {
                return Err(invalid(format!(
                    "fragment {fragment} is already the only fragment of segment {segment}"
                )));
            }
            let new_id = Self::unused_segment_id(state, graph_max.max(fragment))?;
            state.plan_assign(&[fragment], new_id)
        })
    }

    /// Where edits go, created on first use (see the module docs).
    fn writable_segment_map(
        &self,
        root: &Path,
        label: &LabelLayer,
    ) -> Result<(SegmentMapStore, &'static str), String> {
        let dataset = label.segment_map.clone().map(SegmentMapStore::new);
        if let Some(state) = self.state_segment_map(root, label) {
            match dataset.filter(SegmentMapStore::exists) {
                Some(dataset) => state.copy_if_missing(&dataset),
                None => state.create_if_missing(|| Ok(SegmentMap::new())),
            }
            .map_err(|error| error.to_string())?;
            return Ok((state, "state"));
        }
        if let Some(dataset) = dataset {
            dataset
                .create_if_missing(|| Ok(SegmentMap::new()))
                .map_err(|error| error.to_string())?;
            return Ok((dataset, "dataset"));
        }
        let created = SegmentMapStore::new(label.root.join(store::DEFAULT_DIR));
        created
            .create_if_missing(|| Ok(SegmentMap::new()))
            .and_then(|_| store::write_attribute(&label.root, store::DEFAULT_DIR))
            .map_err(|error| error.to_string())?;
        // The label's metadata now declares the map: rediscover so tiles and the manifest see it.
        self.context.invalidate_dataset(root)?;
        Ok((created, "dataset"))
    }
}

#[cfg(test)]
mod id_allocation_tests {
    use super::*;

    #[test]
    fn fresh_segment_id_rejects_exhaustion_instead_of_reusing_the_maximum() {
        let state = SegmentMapState::new(SegmentMap::new());
        let error = SegmentMapFeatures::unused_segment_id(&state, u64::MAX).unwrap_err();
        assert!(error.to_string().contains("segment id space is exhausted"));
        assert_eq!(
            SegmentMapFeatures::unused_segment_id(&state, 41).unwrap(),
            42
        );
    }
}

/// A 6 x 4 label of four fragments with a complete map grouping them into three segments:
///
/// ```text
/// fragments        segments
/// 1 1 1 2 2 2      10 10 10 10 10 10
/// 1 1 1 2 2 2      10 10 10 10 10 10
/// 1 1 1 2 2 2      10 10 10 10 10 10
/// 3 3 3 4 4 4      20 20 20 30 30 30
/// ```
///
/// With `with_map = false` the label declares no map.
#[cfg(test)]
pub(crate) fn fixture(with_map: bool) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join(".zgroup"), r#"{"zarr_format":2}"#).unwrap();
    let label = root.path().join("labels/frag");
    std::fs::create_dir_all(label.join("0")).unwrap();
    let mut attributes = serde_json::json!({
        "multiscales": [{"axes": [{"name": "y"}, {"name": "x"}], "datasets": [{"path": "0"}]}]
    });
    if with_map {
        attributes["segment_map"] = serde_json::json!({"version": 1, "path": "segment-map"});
        let map = SegmentMap::from_pairs([(1, 10), (2, 10), (3, 20), (4, 30)])
            .unwrap()
            .with_complete(true);
        SegmentMapStore::create(label.join("segment-map"), &map).unwrap();
    }
    std::fs::write(label.join(".zattrs"), attributes.to_string()).unwrap();
    std::fs::write(
        label.join("0/.zarray"),
        r#"{"zarr_format":2,"shape":[4,6],"chunks":[4,6],"dtype":"<u8","compressor":null,"fill_value":0,"order":"C","filters":null}"#,
    )
    .unwrap();
    let ids: [u64; 24] = [
        1, 1, 1, 2, 2, 2, //
        1, 1, 1, 2, 2, 2, //
        1, 1, 1, 2, 2, 2, //
        3, 3, 3, 4, 4, 4,
    ];
    std::fs::write(
        label.join("0/0.0"),
        ids.into_iter()
            .flat_map(u64::to_le_bytes)
            .collect::<Vec<_>>(),
    )
    .unwrap();
    root
}

/// A 4 x 8 label of four fragments, two columns each, all in segment 10, with a region graph
/// whose only strong membrane is between fragments 2 and 3:
///
/// ```text
/// 1 1 2 2 3 3 4 4      boundary probability: 1|2 0.05, 2|3 0.9, 3|4 0.05
/// ```
///
/// Fragment 9 (one voxel at the bottom right corner instead of a 4) is in segment 10 too.
#[cfg(test)]
pub(crate) fn split_fixture() -> tempfile::TempDir {
    use blockflow::ops::rag::{rag, RagOptions};
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join(".zgroup"), r#"{"zarr_format":2}"#).unwrap();
    let label = root.path().join("labels/frag");
    std::fs::create_dir_all(label.join("0")).unwrap();
    let attributes = serde_json::json!({
        "multiscales": [{"axes": [{"name": "y"}, {"name": "x"}], "datasets": [{"path": "0"}]}],
        "segment_map": {"version": 1, "path": "segment-map"},
        "region_graph": {"version": 1, "path": "region-graph.bin", "format": "blockflow-rag",
                         "value": "boundary probability"},
    });
    std::fs::write(label.join(".zattrs"), attributes.to_string()).unwrap();
    let map = SegmentMap::from_pairs([(1, 10), (2, 10), (3, 10), (4, 10), (9, 10)])
        .unwrap()
        .with_complete(true);
    SegmentMapStore::create(label.join("segment-map"), &map).unwrap();
    std::fs::write(
        label.join("0/.zarray"),
        r#"{"zarr_format":2,"shape":[4,8],"chunks":[4,8],"dtype":"<u8","compressor":null,"fill_value":0,"order":"C","filters":null}"#,
    )
    .unwrap();
    let mut ids = ndarray::Array3::<u32>::zeros((1, 4, 8));
    let mut evidence = ndarray::Array3::<f64>::from_elem((1, 4, 8), 0.05);
    for y in 0..4 {
        for x in 0..8 {
            ids[[0, y, x]] = (x / 2) as u32 + 1;
            if x == 3 || x == 4 {
                evidence[[0, y, x]] = 0.9;
            }
        }
    }
    ids[[0, 3, 7]] = 9;
    let graph = rag(
        ids.view(),
        evidence.view(),
        None,
        &RagOptions::new([1.0, 1.0, 1.0], 0, (0.0, 1.0)),
    )
    .unwrap();
    std::fs::write(label.join("region-graph.bin"), graph.to_bytes()).unwrap();
    std::fs::write(
        label.join("0/0.0"),
        ids.iter()
            .flat_map(|&v| u64::from(v).to_le_bytes())
            .collect::<Vec<_>>(),
    )
    .unwrap();
    root
}
