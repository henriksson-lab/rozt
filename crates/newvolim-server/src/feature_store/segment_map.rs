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

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use blockflow::ops::rag::Rag;
use blockflow::ops::segment_split::{split_segment, RagIndex, SplitOptions};

use blockflow_label_edit::{
    dirty_tiles, pixel_bounds, rasterize_brush, BrushStroke, ConflictPolicy, Plane,
};
use newvolim_protocol::{LabelPaintRequest, LabelPaintResponse, LabelPaintTarget, OrthogonalPlane};
use ngff_label_map::store::{self, SegmentMapStore};
use ngff_label_map::{
    EditMeta, EditRecord, IdentityResolver, LoadedSegmentMap, SegmentMap, SegmentMapState,
};
use serde::{Deserialize, Serialize};

use super::{FeatureStore, LabelLayer};

type Slot = Arc<Mutex<Option<CachedMap>>>;

/// Loaded maps by `(dataset root, label name)`. Each map has its own lock, so tiles of
/// different labels never wait for each other; tiles of one label hold it only to refresh
/// (one `stat` when nothing changed) and remap their distinct ids.
#[derive(Clone, Default)]
pub(super) struct SegmentMapCache {
    slots: Arc<Mutex<HashMap<(PathBuf, String), Slot>>>,
}

struct CachedMap {
    dir: PathBuf,
    loaded: LoadedSegmentMap,
}

impl SegmentMapCache {
    pub(super) fn clear(&self) -> Result<(), String> {
        self.slots
            .lock()
            .map_err(|_| "segment map cache lock was poisoned")?
            .clear();
        Ok(())
    }

    pub(super) fn remove_roots(
        &self,
        roots: &std::collections::HashSet<PathBuf>,
    ) -> Result<(), String> {
        self.slots
            .lock()
            .map_err(|_| "segment map cache lock was poisoned")?
            .retain(|(root, _), _| !roots.contains(root));
        Ok(())
    }

    fn slot(&self, root: &Path, name: &str) -> Result<Slot, String> {
        Ok(self
            .slots
            .lock()
            .map_err(|_| "segment map cache lock was poisoned")?
            .entry((root.to_owned(), name.to_owned()))
            .or_default()
            .clone())
    }
}

/// The `attributes.region_graph` of a label group, resolved to the file, if declared and valid.
pub(super) fn discover_region_graph(label_dir: &Path) -> Option<PathBuf> {
    let attributes = [label_dir.join("zarr.json"), label_dir.join(".zattrs")]
        .into_iter()
        .filter_map(|path| std::fs::read(path).ok())
        .filter_map(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .find_map(|json| {
            json.get("attributes")
                .unwrap_or(&json)
                .get("region_graph")
                .cloned()
        })?;
    let version = attributes.get("version").and_then(|v| v.as_u64());
    let format = attributes.get("format").and_then(|v| v.as_str());
    let path = attributes.get("path").and_then(|v| v.as_str())?;
    let relative = Path::new(path);
    if version != Some(1)
        || format.is_some_and(|f| f != "blockflow-rag")
        || relative.is_absolute()
        || relative
            .components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        eprintln!(
            "label {}: ignoring its region graph declaration {attributes}",
            label_dir.display()
        );
        return None;
    }
    Some(label_dir.join(relative))
}

/// A loaded region graph with its adjacency index.
pub(super) struct RegionGraph {
    rag: Rag,
    index: RagIndex,
    stamp: (u64, Option<SystemTime>),
}

type GraphSlot = Arc<Mutex<Option<Arc<RegionGraph>>>>;

/// Region graphs by file. Each has its own lock, so loading one (seconds for gigabytes) does
/// not block another layer; a changed file (size or mtime) is reloaded on next use.
#[derive(Clone, Default)]
pub(super) struct RegionGraphCache {
    slots: Arc<Mutex<HashMap<PathBuf, GraphSlot>>>,
}

impl RegionGraphCache {
    pub(super) fn remove_roots(
        &self,
        roots: &std::collections::HashSet<PathBuf>,
    ) -> Result<(), String> {
        self.slots
            .lock()
            .map_err(|_| "region graph cache lock was poisoned")?
            .retain(|path, _| !roots.iter().any(|root| path.starts_with(root)));
        Ok(())
    }

    fn get(&self, path: &Path) -> Result<Arc<RegionGraph>, String> {
        let slot = self
            .slots
            .lock()
            .map_err(|_| "region graph cache lock was poisoned")?
            .entry(path.to_owned())
            .or_default()
            .clone();
        let mut graph = slot.lock().map_err(|_| "region graph lock was poisoned")?;
        let metadata = std::fs::metadata(path)
            .map_err(|error| format!("region graph {}: {error}", path.display()))?;
        let stamp = (metadata.len(), metadata.modified().ok());
        if let Some(loaded) = graph.as_ref().filter(|g| g.stamp == stamp) {
            return Ok(loaded.clone());
        }
        let started = std::time::Instant::now();
        let bytes = std::fs::read(path)
            .map_err(|error| format!("region graph {}: {error}", path.display()))?;
        let rag = Rag::from_bytes(&bytes)
            .map_err(|error| format!("region graph {}: {error}", path.display()))?;
        drop(bytes);
        let index = RagIndex::new(&rag).map_err(|error| error.to_string())?;
        eprintln!(
            "region graph {}: {} nodes, {} edges loaded in {:.1} s",
            path.display(),
            rag.node_count(),
            rag.edge_count(),
            started.elapsed().as_secs_f64()
        );
        let loaded = Arc::new(RegionGraph { rag, index, stamp });
        *graph = Some(loaded.clone());
        Ok(loaded)
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SegmentMapStatus {
    /// Whether a map exists (in the dataset or the state directory).
    pub present: bool,
    /// Number of applied edits; send it back as `expectedRevision`.
    pub revision: u64,
    pub can_undo: bool,
    /// The revision an undo would revert.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub undo_revision: Option<u64>,
    pub can_redo: bool,
    /// The undo record a redo would revert.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub redo_revision: Option<u64>,
    /// The label declares a region graph, so split is available.
    pub region_graph: bool,
    /// Fragments with an explicit entry.
    pub fragments: usize,
    /// `dataset`, `state` or `none`: where the map in use lives.
    pub storage: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_edit: Option<SegmentMapEdit>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SegmentMapEdit {
    pub revision: u64,
    pub op: ngff_label_map::EditOp,
    /// Merge: `[survivor, absorbed]`; assign: `[target]`; undo: those of the reverted edit.
    pub segments: Vec<u64>,
    pub moved_fragments: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub undoes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub redoes: Option<u64>,
}

impl From<&EditRecord> for SegmentMapEdit {
    fn from(record: &EditRecord) -> Self {
        Self {
            revision: record.revision,
            op: record.op,
            segments: record.segments.clone(),
            moved_fragments: record.moves.len(),
            undoes: record.undoes,
            redoes: record.redoes,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SegmentMergeRequest {
    pub expected_revision: u64,
    /// Segment ids as shown (for example from label inspection). The smaller segment takes the
    /// larger one's id.
    pub a: u64,
    pub b: u64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SegmentUndoRequest {
    pub expected_revision: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SegmentMapEditResponse {
    pub edit: SegmentMapEdit,
    pub status: SegmentMapStatus,
}

/// A seed of a split: a fragment id, or a level-0 voxel `[z, y, x]` whose fragment is used.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum SeedRef {
    Fragment(u64),
    Voxel([u32; 3]),
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SegmentSplitRequest {
    pub expected_revision: u64,
    /// The segment to split; when absent, the segment of the first seed of A.
    #[serde(default)]
    pub segment: Option<u64>,
    pub seeds_a: Vec<SeedRef>,
    pub seeds_b: Vec<SeedRef>,
    /// Timepoint the voxel seeds are read at.
    #[serde(default)]
    pub t: u32,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SegmentSplitResponse {
    pub edit: SegmentMapEdit,
    pub status: SegmentMapStatus,
    /// The segment id side A keeps (the split segment's id).
    pub segment_a: u64,
    /// The new segment id of side B.
    pub segment_b: u64,
    pub fragments_a: usize,
    pub fragments_b: usize,
    /// RAG edges the cut separates.
    pub cut_edges: usize,
    /// Fragments without a RAG path to any seed, given to the larger side.
    pub unseeded: usize,
}

/// Detach one fragment into a new segment of its own.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SegmentDetachRequest {
    pub expected_revision: u64,
    #[serde(default)]
    pub fragment: Option<u64>,
    /// Level-0 voxel `[z, y, x]`, when `fragment` is not given.
    #[serde(default)]
    pub point: Option<[u32; 3]>,
    #[serde(default)]
    pub t: u32,
}

/// `GET .../segment-map/segments/{segment}`.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SegmentInfo {
    pub segment: u64,
    pub fragment_count: usize,
    /// The first fragments, ascending (at most [`SEGMENT_INFO_FRAGMENTS`]).
    pub fragments: Vec<u64>,
    pub truncated: bool,
    pub revision: u64,
}

pub const SEGMENT_INFO_FRAGMENTS: usize = 1000;

fn invalid(message: impl Into<String>) -> ngff_label_map::Error {
    ngff_label_map::Error::Invalid(message.into())
}

impl FeatureStore {
    /// Paint a fragment partition by collecting the exact stored fragments under one continuous
    /// brush path and assigning them in one append-only map transaction.
    pub fn paint_fragments(
        &self,
        root: &Path,
        name: &str,
        request: LabelPaintRequest,
        author: Option<String>,
    ) -> Result<LabelPaintResponse, String> {
        if request.points.is_empty() || request.points.len() > 100_000 {
            return Err("a label paint stroke needs 1 to 100000 points".into());
        }
        if !request.diameter_level_zero.is_finite()
            || !(0.25..=4096.0).contains(&request.diameter_level_zero)
        {
            return Err(
                "label paint diameter must be between 0.25 and 4096 level-zero voxels".into(),
            );
        }
        let label = self.label_layer(root, name)?;
        if label.segment_map.is_none() && label.region_graph.is_none() {
            return self.paint_dense_label(root, &label, request);
        }
        if request.timepoint >= label.timepoints {
            return Err(format!(
                "timepoint {} lies outside the label",
                request.timepoint
            ));
        }
        let shape = label.levels[0];
        let (plane, plane_shape) = match request.plane {
            OrthogonalPlane::Xy => (Plane::Xy, [shape[0], shape[1]]),
            OrthogonalPlane::Xz => (Plane::Xz, [shape[0], shape[2]]),
            OrthogonalPlane::Yz => (Plane::Yz, [shape[1], shape[2]]),
        };
        let cut_axis = plane.axes()[2];
        if request.cut >= shape[cut_axis] {
            return Err(format!("cut {} lies outside the label", request.cut));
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
            return Err(format!(
                "revision conflict: expected {}, current {}",
                request.expected_revision, current_revision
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
                self.resolve_paint_entity(root, &label, entity, target_domain, request.timepoint)?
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
        let (stored, stored_width, _) = super::read_label_plane_region(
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
                if request.conflict_policy == ConflictPolicy::PreserveExisting {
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
    ) -> Result<LabelPaintResponse, String> {
        if request.timepoint >= label.timepoints {
            return Err(format!(
                "timepoint {} lies outside the label",
                request.timepoint
            ));
        }
        let shape = label.levels[0];
        let (plane, plane_shape) = match request.plane {
            OrthogonalPlane::Xy => (Plane::Xy, [shape[0], shape[1]]),
            OrthogonalPlane::Xz => (Plane::Xz, [shape[0], shape[2]]),
            OrthogonalPlane::Yz => (Plane::Yz, [shape[1], shape[2]]),
        };
        let cut_axis = plane.axes()[2];
        if request.cut >= shape[cut_axis] {
            return Err(format!("cut {} lies outside the label", request.cut));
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
        let sampled = self.dense_label_edits.value(
            self,
            root,
            label,
            request.timepoint,
            request.sample_xyz,
            sample_base,
        )?;
        let current_revision = self.dense_label_edits.revision(self, root, label)?;
        if current_revision != request.expected_revision {
            return Err(format!(
                "revision conflict: expected {}, current {current_revision}",
                request.expected_revision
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
                    entity,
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
        let (base, width, _) = super::read_label_plane_region(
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
        self.dense_label_edits.apply_plane(
            self,
            root,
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
            if request.conflict_policy == ConflictPolicy::PreserveExisting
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
        let (revision, changed) =
            self.dense_label_edits
                .commit(self, root, label, request.expected_revision, &edits)?;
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
        let data = self.dataset(root)?;
        let authoritative = data
            .labels
            .iter()
            .find(|item| item.name == label.name)
            .ok_or("unknown label layer")?;
        let resolver = super::LabelIdentityResolver {
            store: self,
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
        self.state_dataset_dir(root).map(|dir| {
            SegmentMapStore::new(
                dir.join(Self::label_review_name(&label.name))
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
    pub(super) fn with_segment_map<R>(
        &self,
        root: &Path,
        label: &LabelLayer,
        f: impl FnOnce(&LoadedSegmentMap) -> R,
    ) -> Result<Option<R>, String> {
        let Some((store, _)) = self.active_segment_map(root, label) else {
            return Ok(None);
        };
        let slot = self.segment_maps.slot(root, &label.name)?;
        let mut cached = slot.lock().map_err(|_| "segment map lock was poisoned")?;
        let loaded = Self::current(&mut cached, &store)?;
        Ok(Some(f(loaded)))
    }

    /// The cached map for `store`, loaded or refreshed from disk.
    fn current<'a>(
        cached: &'a mut Option<CachedMap>,
        store: &SegmentMapStore,
    ) -> Result<&'a mut LoadedSegmentMap, String> {
        match cached {
            Some(entry) if entry.dir == store.dir() => {
                store
                    .refresh(&mut entry.loaded)
                    .map_err(|error| error.to_string())?;
            }
            _ => {
                *cached = Some(CachedMap {
                    dir: store.dir().to_owned(),
                    loaded: store.load().map_err(|error| error.to_string())?,
                });
            }
        }
        Ok(&mut cached.as_mut().expect("just filled").loaded)
    }

    fn label_layer(&self, root: &Path, name: &str) -> Result<LabelLayer, String> {
        Self::validate_feature_name(name)?;
        self.dataset(root)?
            .labels
            .iter()
            .find(|label| label.name == name)
            .cloned()
            .ok_or_else(|| "unknown label layer".into())
    }

    pub fn segment_map_status(&self, root: &Path, name: &str) -> Result<SegmentMapStatus, String> {
        let label = self.label_layer(root, name)?;
        let storage = self.active_segment_map(root, &label).map(|(_, s)| s);
        let region_graph = label.region_graph.is_some();
        let status = self.with_segment_map(root, &label, |loaded| {
            Self::status_of(loaded.state(), storage.unwrap_or("none"), region_graph)
        })?;
        let dense_status = if status.is_none() {
            self.dense_label_edits.status(self, root, &label)?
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
            storage: if dense_status.0 == 0 { "none" } else { "dense" },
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
            fragments: state.map().len(),
            storage,
            last_edit: state.records().last().map(SegmentMapEdit::from),
        }
    }

    /// Merge two segments of label `name` if its map is at `expected_revision`.
    pub fn merge_segments(
        &self,
        root: &Path,
        name: &str,
        request: SegmentMergeRequest,
        author: Option<String>,
    ) -> Result<SegmentMapEditResponse, String> {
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
    ) -> Result<SegmentMapEditResponse, String> {
        let label = self.label_layer(root, name)?;
        if label.segment_map.is_none() && label.region_graph.is_none() {
            return self.dense_history(root, &label, request.expected_revision, false);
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
    ) -> Result<SegmentMapEditResponse, String> {
        let label = self.label_layer(root, name)?;
        let (store, storage) = self.writable_segment_map(root, &label)?;
        let slot = self.segment_maps.slot(root, &label.name)?;
        let mut cached = slot.lock().map_err(|_| "segment map lock was poisoned")?;
        let loaded = Self::current(&mut cached, &store)?;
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
            .map_err(|error| error.to_string())?;
        Ok(SegmentMapEditResponse {
            edit: SegmentMapEdit::from(&record),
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
    ) -> Result<SegmentMapEditResponse, String> {
        let label = self.label_layer(root, name)?;
        if label.segment_map.is_none() && label.region_graph.is_none() {
            return self.dense_history(root, &label, request.expected_revision, true);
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
    ) -> Result<SegmentMapEditResponse, String> {
        let (revision, changed) = self
            .dense_label_edits
            .history(self, root, label, expected, redo)?;
        let status = self.segment_map_status(root, &label.name)?;
        Ok(SegmentMapEditResponse {
            edit: SegmentMapEdit {
                revision,
                op: if redo {
                    ngff_label_map::EditOp::Redo
                } else {
                    ngff_label_map::EditOp::Undo
                },
                segments: Vec::new(),
                moved_fragments: changed,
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
        let (values, _, _) = super::read_label_region(label, 0, x, y, 1, 1, z, t)?;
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
    fn unused_segment_id(state: &SegmentMapState, graph_max: u64) -> u64 {
        state
            .map()
            .entries()
            .map(|(fragment, segment)| fragment.max(segment))
            .chain([graph_max])
            .max()
            .unwrap_or(0)
            .saturating_add(1)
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
                fragment_count,
                fragments,
                truncated,
                revision: loaded.revision(),
            }
        })?;
        // Without a map every id is its own single fragment.
        Ok(info.unwrap_or(SegmentInfo {
            segment,
            fragment_count: usize::from(segment != 0),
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
    ) -> Result<SegmentSplitResponse, String> {
        let label = self.label_layer(root, name)?;
        let graph_path = label.region_graph.clone().ok_or(
            "this label declares no region graph (attributes.region_graph), so it cannot be split",
        )?;
        let seeds_a = Self::resolve_seeds(&label, &request.seeds_a, request.t)?;
        let seeds_b = Self::resolve_seeds(&label, &request.seeds_b, request.t)?;
        if seeds_a.is_empty() || seeds_b.is_empty() {
            return Err("a split needs at least one seed on each side".into());
        }
        let graph = self.region_graphs.get(&graph_path)?;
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
                let new_id = Self::unused_segment_id(state, graph_max);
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
            fragments_a: split.parts[0].len(),
            fragments_b: split.parts[1].len(),
            cut_edges: split.cut_edges,
            unseeded: split.unseeded.len(),
        })
    }

    /// Move one fragment into a new segment of its own.
    pub fn detach_fragment(
        &self,
        root: &Path,
        name: &str,
        request: SegmentDetachRequest,
        author: Option<String>,
    ) -> Result<SegmentMapEditResponse, String> {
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
            Some(path) => u64::from(self.region_graphs.get(path)?.index.max_label()),
            None => 0,
        };
        self.edit_segment_map(root, name, request.expected_revision, author, |state| {
            let segment = state.map().get(fragment);
            if state.map().segment_size(segment) <= 1 {
                return Err(invalid(format!(
                    "fragment {fragment} is already the only fragment of segment {segment}"
                )));
            }
            let new_id = Self::unused_segment_id(state, graph_max.max(fragment));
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
        self.datasets
            .lock()
            .map_err(|_| "feature cache lock was poisoned")?
            .remove(&root.to_owned());
        Ok((created, "dataset"))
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

#[cfg(test)]
mod tests {
    use super::*;
    use newvolim_protocol::OrthogonalPlane;

    fn split(a: Vec<SeedRef>, b: Vec<SeedRef>, expected_revision: u64) -> SegmentSplitRequest {
        SegmentSplitRequest {
            expected_revision,
            segment: None,
            seeds_a: a,
            seeds_b: b,
            t: 0,
        }
    }

    #[test]
    fn split_cuts_the_strong_membrane_and_redo_reapplies_it() {
        let root = split_fixture();
        let store = FeatureStore::default();
        let status = store.segment_map_status(root.path(), "frag").unwrap();
        assert!(status.region_graph);
        assert!(store.manifest(root.path()).unwrap().labels[0].has_region_graph);
        assert_eq!(
            store
                .segment_info(root.path(), "frag", 10)
                .unwrap()
                .fragment_count,
            5
        );
        // seeds: fragment 1 by id, and the voxel z=0, y=0, x=6 (fragment 4)
        let response = store
            .split_segment(
                root.path(),
                "frag",
                split(
                    vec![SeedRef::Fragment(1)],
                    vec![SeedRef::Voxel([0, 0, 6])],
                    0,
                ),
                None,
            )
            .unwrap();
        assert_eq!(response.segment_a, 10);
        assert_eq!(
            response.segment_b, 11,
            "an id above every fragment and segment"
        );
        // fragment 9 touches only fragment 4, so it follows side B
        assert_eq!((response.fragments_a, response.fragments_b), (2, 3));
        assert_eq!(response.status.revision, 1);
        let at = |x, y| {
            store
                .inspect_label(root.path(), "frag", x, y, 0)
                .unwrap()
                .id
        };
        assert_eq!((at(0, 0), at(3, 0), at(4, 0), at(7, 3)), (10, 10, 11, 11));
        // stale revision is a conflict
        let stale = store
            .split_segment(
                root.path(),
                "frag",
                split(vec![SeedRef::Fragment(1)], vec![SeedRef::Fragment(2)], 0),
                None,
            )
            .unwrap_err();
        assert!(stale.contains("revision conflict"), "{stale}");
        // seeds in different segments are refused
        let mixed = store
            .split_segment(
                root.path(),
                "frag",
                split(vec![SeedRef::Fragment(1)], vec![SeedRef::Fragment(4)], 1),
                None,
            )
            .unwrap_err();
        assert!(mixed.contains("belongs to segment 11"), "{mixed}");
        let undone = store
            .undo_segment_map(
                root.path(),
                "frag",
                SegmentUndoRequest {
                    expected_revision: 1,
                },
                None,
            )
            .unwrap();
        assert!(undone.status.can_redo);
        assert_eq!(at(4, 0), 10);
        let redone = store
            .redo_segment_map(
                root.path(),
                "frag",
                SegmentUndoRequest {
                    expected_revision: 2,
                },
                None,
            )
            .unwrap();
        assert_eq!(redone.edit.redoes, Some(2));
        assert!(!redone.status.can_redo);
        assert_eq!(at(4, 0), 11);
    }

    #[test]
    fn detach_moves_one_fragment_to_a_new_segment() {
        let root = split_fixture();
        let store = FeatureStore::default();
        let response = store
            .detach_fragment(
                root.path(),
                "frag",
                SegmentDetachRequest {
                    expected_revision: 0,
                    fragment: None,
                    point: Some([0, 1, 2]),
                    t: 0,
                },
                None,
            )
            .unwrap();
        assert_eq!(response.edit.segments, vec![11]);
        let at = |x, y| {
            store
                .inspect_label(root.path(), "frag", x, y, 0)
                .unwrap()
                .id
        };
        assert_eq!((at(1, 1), at(2, 1), at(4, 1)), (10, 11, 10));
        let info = store.segment_info(root.path(), "frag", 11).unwrap();
        assert_eq!((info.fragment_count, info.fragments), (1, vec![2]));
        // a lone fragment cannot be detached from itself
        let alone = store
            .detach_fragment(
                root.path(),
                "frag",
                SegmentDetachRequest {
                    expected_revision: 1,
                    fragment: Some(2),
                    point: None,
                    t: 0,
                },
                None,
            )
            .unwrap_err();
        assert!(alone.contains("only fragment"), "{alone}");
    }

    #[test]
    fn fragment_outlines_are_drawn_inside_a_segment_on_request() {
        let root = split_fixture();
        let store = FeatureStore::default();
        let plain = rgba_with(&store, root.path(), true, false, 8, 4);
        let fragments = rgba_with(&store, root.path(), true, true, 8, 4);
        // Both sides of the fragment 1 | 2 seam are drawn for a clear two-pixel boundary.
        assert_eq!(plain[8 + 2][3], 0);
        assert_ne!(fragments[8 + 2][3], 0);
        assert_ne!(fragments[8 + 3][3], 0);
        assert_ne!(fragments[8 + 2], fragments[8 + 3]);
        // without a split request nothing else changed: segment outlines are the same pixels
        assert_eq!(plain[0][3] != 0, fragments[0][3] != 0);

        // Filled mode also makes fragment interiors visibly distinct without changing the
        // segment's base hue into unrelated per-fragment colours.
        let filled = rgba_with(&store, root.path(), false, true, 8, 4);
        assert_ne!(filled[0], filled[5]);
    }

    fn rgba(store: &FeatureStore, root: &Path, outline: bool) -> Vec<[u8; 4]> {
        rgba_with(store, root, outline, false, 6, 4)
    }

    fn rgba_with(
        store: &FeatureStore,
        root: &Path,
        outline: bool,
        fragments: bool,
        width: u32,
        height: u32,
    ) -> Vec<[u8; 4]> {
        let frame = store
            .label_plane_rgba_at(
                root,
                "frag",
                OrthogonalPlane::Xy,
                0,
                0,
                0,
                0,
                512,
                outline,
                fragments,
                None,
                None,
                1.0,
                0,
                None,
                None,
                None,
            )
            .unwrap();
        assert_eq!((frame.width(), frame.height()), (width, height));
        frame.pixels().as_chunks::<4>().0.to_vec()
    }

    fn at(pixels: &[[u8; 4]], x: usize, y: usize) -> [u8; 4] {
        pixels[y * 6 + x]
    }

    #[test]
    fn tiles_colour_and_outline_segments_not_fragments() {
        let root = fixture(true);
        let store = FeatureStore::default();
        let filled = rgba(&store, root.path(), false);
        let colour = |id| super::super::hashed_color(id);
        assert_eq!(at(&filled, 0, 0), colour(10));
        assert_eq!(
            at(&filled, 5, 0),
            colour(10),
            "fragment 2 is drawn as segment 10"
        );
        assert_eq!(at(&filled, 0, 3), colour(20));
        assert_eq!(at(&filled, 5, 3), colour(30));
        // (2, 1) and (3, 1) sit on the fragment 1 | 2 seam inside segment 10: no outline.
        let outline = rgba(&store, root.path(), true);
        assert_eq!(at(&outline, 2, 1)[3], 0);
        assert_eq!(at(&outline, 3, 1)[3], 0);
        assert_ne!(
            at(&outline, 2, 2)[3],
            0,
            "segment 10 meets segment 20 below"
        );
        // Without a map the same seam is an outline between ids 1 and 2.
        let plain = fixture(false);
        let outline = rgba(&store, plain.path(), true);
        assert_ne!(at(&outline, 2, 1)[3], 0);
        assert_eq!(at(&rgba(&store, plain.path(), false), 5, 0), colour(2));
    }

    #[test]
    fn inspection_reports_fragment_and_segment() {
        let root = fixture(true);
        let store = FeatureStore::default();
        let picked = store.inspect_label(root.path(), "frag", 4, 1, 0).unwrap();
        assert_eq!(
            (picked.id, picked.fragment, picked.segment_map_revision),
            (10, Some(2), Some(0))
        );
        let plain = fixture(false);
        let picked = store.inspect_label(plain.path(), "frag", 4, 1, 0).unwrap();
        assert_eq!((picked.id, picked.fragment), (2, None));
        let manifest = store.manifest(root.path()).unwrap();
        assert!(manifest.labels[0].has_segment_map);
    }

    #[test]
    fn merge_conflict_and_undo_in_the_dataset_redraw_tiles() {
        let root = fixture(true);
        let store = FeatureStore::default();
        let status = store.segment_map_status(root.path(), "frag").unwrap();
        assert_eq!(
            (status.present, status.revision, status.storage),
            (true, 0, "dataset")
        );
        let before = rgba(&store, root.path(), true);
        let merged = store
            .merge_segments(
                root.path(),
                "frag",
                SegmentMergeRequest {
                    expected_revision: 0,
                    a: 20,
                    b: 30,
                },
                Some("tester".into()),
            )
            .unwrap();
        assert_eq!(merged.status.revision, 1);
        assert_eq!(merged.edit.moved_fragments, 1);
        let survivor = merged.edit.segments[0];
        let after = rgba(&store, root.path(), false);
        assert_eq!(at(&after, 0, 3), at(&after, 5, 3));
        assert_eq!(at(&after, 0, 3), super::super::hashed_color(survivor));
        assert_ne!(
            rgba(&store, root.path(), true),
            before,
            "the 20 | 30 outline is gone"
        );
        // A second client still at revision 0 is refused.
        let stale = store
            .merge_segments(
                root.path(),
                "frag",
                SegmentMergeRequest {
                    expected_revision: 0,
                    a: 10,
                    b: survivor,
                },
                None,
            )
            .unwrap_err();
        assert!(stale.contains("revision conflict"), "{stale}");
        let undone = store
            .undo_segment_map(
                root.path(),
                "frag",
                SegmentUndoRequest {
                    expected_revision: 1,
                },
                None,
            )
            .unwrap();
        assert_eq!(undone.status.revision, 2);
        assert!(!undone.status.can_undo);
        assert_eq!(rgba(&store, root.path(), true), before);
        // The edit is in the dataset's log, readable by a fresh process.
        let log = std::fs::read_to_string(root.path().join("labels/frag/segment-map/edits.jsonl"))
            .unwrap();
        assert_eq!(log.lines().count(), 2);
        assert!(log.contains("\"author\":\"tester\""));
        let fresh = FeatureStore::default();
        assert_eq!(
            fresh
                .segment_map_status(root.path(), "frag")
                .unwrap()
                .revision,
            2
        );
    }

    #[test]
    fn a_state_root_keeps_edits_out_of_the_dataset() {
        let root = fixture(true);
        let state = tempfile::tempdir().unwrap();
        let store = FeatureStore::with_state_root(Some(state.path().to_owned()));
        assert_eq!(
            store
                .segment_map_status(root.path(), "frag")
                .unwrap()
                .storage,
            "dataset"
        );
        store
            .merge_segments(
                root.path(),
                "frag",
                SegmentMergeRequest {
                    expected_revision: 0,
                    a: 10,
                    b: 20,
                },
                None,
            )
            .unwrap();
        let status = store.segment_map_status(root.path(), "frag").unwrap();
        assert_eq!((status.revision, status.storage), (1, "state"));
        let dataset_log =
            std::fs::read(root.path().join("labels/frag/segment-map/edits.jsonl")).unwrap();
        assert!(dataset_log.is_empty(), "the dataset map is untouched");
        let picked = store.inspect_label(root.path(), "frag", 0, 3, 0).unwrap();
        assert_eq!(
            picked.id, 10,
            "segment 20 merged into the larger segment 10"
        );
        // A server without the state root still sees the dataset's original map.
        let plain = FeatureStore::default();
        assert_eq!(
            plain
                .inspect_label(root.path(), "frag", 0, 3, 0)
                .unwrap()
                .id,
            20
        );
    }

    #[test]
    fn the_first_merge_on_a_plain_label_creates_its_map() {
        let root = fixture(false);
        let store = FeatureStore::default();
        let status = store.segment_map_status(root.path(), "frag").unwrap();
        assert_eq!((status.present, status.storage), (false, "none"));
        store
            .merge_segments(
                root.path(),
                "frag",
                SegmentMergeRequest {
                    expected_revision: 0,
                    a: 3,
                    b: 4,
                },
                None,
            )
            .unwrap();
        assert!(store::discover(&root.path().join("labels/frag"))
            .unwrap()
            .is_some());
        assert!(store.manifest(root.path()).unwrap().labels[0].has_segment_map);
        let picked = store.inspect_label(root.path(), "frag", 5, 3, 0).unwrap();
        assert_eq!((picked.id, picked.fragment), (3, Some(4)));
        assert!(store
            .merge_segments(
                root.path(),
                "frag",
                SegmentMergeRequest {
                    expected_revision: 1,
                    a: 0,
                    b: 4
                },
                None,
            )
            .unwrap_err()
            .contains("background"));
    }
}
