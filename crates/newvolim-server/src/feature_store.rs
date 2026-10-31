//! Dataset-local label images, object tables, and atlas metadata.
//!
//! The image renderer treats intensities as floats. Labels deliberately use a separate path so
//! an id above 2^24 is never rounded on its way to picking, outlining, or an atlas lookup.

use std::hash::Hash;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    fs::{self, File, OpenOptions},
    io::{BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use fs2::FileExt;
use newvolim_io::{
    read_array_info, read_array_region, read_dataset_metadata, ArrayInfo, LocalArrayReader,
};
use newvolim_protocol::{
    DaughterOutcome, DivisionAnnotation, DivisionOutcome, LineageAnnotationMutation,
    LineageAnnotationOperation, LineageAnnotationSnapshot, LineagePropertyTarget,
    ObjectOverlayRequest, OrthogonalPlane, ReviewMutation, ReviewOperation, SelectedLabel3dRequest,
    TrackingEditRequest, TrackingEditResponse,
};
pub use newvolim_protocol::{
    ExportPopulation, ExportRequest, FeatureManifest, GateClause, GateDefinition,
    GateEvaluateRequest, GateEvaluateResponse, GatePlotKind, GatePlotRequest, GatePlotResponse,
    GateReviewMutation, GateReviewOperation, HistogramBin, LabelInspection, LabelSummary,
    MeasurementSummary, ObjectColumn, ObjectPoint, ObjectQueryResult, ObjectSummary, RegionCount,
    ReviewSummary, ScatterPoint, SegmentationSummary, TrashEntry, TypedPopulation,
};
#[cfg(test)]
use newvolim_protocol::{FrameGate, PolygonGate, RangeGate, TrackGate};
use newvolim_residency::points::{
    MarkerLayerStats, MarkerPoint, MarkerSegment, MarkerSet, MaskVolume,
};
use ngff_label_map::{
    DomainId, EntityKey, Error as IdentityError, Generation, IdScope, IdentityDomain,
    IdentityGraph, IdentityGraphMetadata, IdentityResolver, LoadedSegmentMap, RelationDescriptor,
    RelationKind, RelationPath, ScopedId, ScopedRelation, TrackingIdentityState, UnmappedBehavior,
};
use ngff_object_table::{DType as NativeDType, TableReader as NativeTableReader};
use serde::{Deserialize, Serialize};

mod dense_label_edits;
mod measured_features;
pub use measured_features::FeatureSeries;
pub use newvolim_protocol::FeatureMetadata;
mod segment_map;

/// Stable only for this server process, exactly matching the lifetime of Palace's GPU caches.
/// Zero remains reserved for masks decoded from an external wire payload without cache identity.
static NEXT_MASK_CACHE_ID: AtomicU64 = AtomicU64::new(1);
#[cfg(test)]
pub(crate) use segment_map::fixture as segment_map_fixture;
#[cfg(test)]
pub(crate) use segment_map::split_fixture as segment_map_split_fixture;
pub use segment_map::{
    SegmentDetachRequest, SegmentInfo, SegmentMapEditResponse, SegmentMapStatus,
    SegmentMergeRequest, SegmentSplitRequest, SegmentSplitResponse, SegmentUndoRequest,
};

#[derive(Clone, Debug)]
struct LabelLayer {
    name: String,
    root: PathBuf,
    paths: Vec<String>,
    levels: Vec<[u32; 3]>,
    axes: Vec<String>,
    /// Extent of the `t` axis, equal at every level; 1 when the label has none.
    timepoints: u32,
    colors: HashMap<u64, [u8; 4]>,
    properties: HashMap<u64, AtlasEntry>,
    /// The fragment -> segment map store the label group declares, if any.
    segment_map: Option<PathBuf>,
    /// The supervoxel region adjacency graph (`attributes.region_graph`), if declared.
    region_graph: Option<PathBuf>,
    identity_graph: Option<IdentityGraph>,
    /// Explicit compound-key relations for timepoint-scoped external IDs.
    scoped_relations: BTreeMap<String, ScopedRelation>,
}

#[derive(Clone, Debug)]
enum ColumnValues {
    Number(Vec<f64>),
    Text(Vec<String>),
}

impl ColumnValues {
    fn as_numbers(&self) -> Option<&[f64]> {
        match self {
            Self::Number(values) => Some(values),
            Self::Text(_) => None,
        }
    }
}

fn source_flag(
    columns: &[(String, ColumnValues)],
    name: &str,
    rows: usize,
    default: bool,
) -> Vec<bool> {
    columns
        .iter()
        .find(|(column, _)| column.eq_ignore_ascii_case(name))
        .map(|(_, values)| match values {
            ColumnValues::Number(values) => values.iter().map(|value| *value != 0.0).collect(),
            ColumnValues::Text(values) => values
                .iter()
                .map(|value| {
                    matches!(
                        value.trim().to_ascii_lowercase().as_str(),
                        "1" | "true" | "yes"
                    )
                })
                .collect(),
        })
        .filter(|values: &Vec<bool>| values.len() == rows)
        .unwrap_or_else(|| vec![default; rows])
}

fn logical_review_flags(table: &ObjectTable, review: &ReviewDisk, row: usize) -> (bool, bool) {
    if let (Some(toggled), Some(deleted)) =
        (review.toggled_dense.get(row), review.deleted_dense.get(row))
    {
        return (*toggled, *deleted);
    }
    let overlay = table
        .ids
        .as_ref()
        .and_then(|ids| ids.get(row))
        .and_then(|id| review.states.get(id))
        .copied()
        .unwrap_or_default();
    (
        overlay.toggled.unwrap_or(table.source_toggled[row]),
        overlay.deleted.unwrap_or(table.source_deleted[row]),
    )
}

fn rebuild_review_bitsets(table: &ObjectTable, review: &mut ReviewDisk) {
    review.toggled_dense.clone_from(&table.source_toggled);
    review.deleted_dense.clone_from(&table.source_deleted);
    let Some(ids) = &table.ids else { return };
    for (row, id) in ids.iter().enumerate() {
        if let Some(flags) = review.states.get(id) {
            if let Some(toggled) = flags.toggled {
                review.toggled_dense[row] = toggled;
            }
            if let Some(deleted) = flags.deleted {
                review.deleted_dense[row] = deleted;
            }
        }
    }
}

fn normalize_review_overlay(table: &ObjectTable, review: &mut ReviewDisk) {
    let Some(ids) = &table.ids else { return };
    for (row, id) in ids.iter().copied().enumerate() {
        let Some(flags) = review.states.get_mut(&id) else {
            continue;
        };
        let toggled = *flags.toggled.get_or_insert(table.source_toggled[row]);
        let deleted = *flags.deleted.get_or_insert(table.source_deleted[row]);
        if toggled == table.source_toggled[row] && deleted == table.source_deleted[row] {
            review.states.remove(&id);
        }
    }
}

fn point_in_polygon(point: [f64; 2], vertices: &[[f64; 2]]) -> bool {
    let mut inside = false;
    let mut previous = vertices.len() - 1;
    for current in 0..vertices.len() {
        let a = vertices[current];
        let b = vertices[previous];
        if (a[1] > point[1]) != (b[1] > point[1])
            && point[0] < (b[0] - a[0]) * (point[1] - a[1]) / (b[1] - a[1]) + a[0]
        {
            inside = !inside;
        }
        previous = current;
    }
    inside
}

#[derive(Clone, Debug)]
struct ObjectTable {
    name: String,
    positions: Vec<[f64; 3]>,
    has_z: bool,
    columns: Vec<(String, ColumnValues)>,
    identity_column: Option<String>,
    identity_domain: Option<DomainId>,
    ids: Option<Vec<u64>>,
    rows_by_id: HashMap<u64, usize>,
    source_toggled: Vec<bool>,
    source_deleted: Vec<bool>,
    grid: ObjectGrid,
    /// The length unit of `positions` as read, when the source declared physical coordinates
    /// (`x_um`-style column names, or a native coordinate column with a length unit). Discovery
    /// converts such positions to level-zero voxels and clears this.
    position_unit: Option<String>,
    /// The column holding each row's timepoint: a native table's `t` index coordinate, or a
    /// `t` / `t_index` column of a CSV or Parquet table. Set at read time.
    time_column: Option<String>,
    /// Each row's timepoint, derived from `time_column` by discovery ([`assign_times`]). `None`
    /// for a table without time: it is shown at every timepoint, as before.
    times: Option<Vec<u32>>,
    /// The table's declared tracking role (`extensions["tracking"]` of a native table).
    extension: Option<crate::tracking::TrackingExtension>,
    /// For a detections table: its tracks, lineage and drift, attached by discovery.
    tracking: Option<Arc<crate::tracking::TrackingSet>>,
}

#[derive(Clone, Debug)]
struct ObjectGrid {
    origin: [f64; 2],
    cell: [f64; 2],
    shape: [usize; 2],
    offsets: Vec<u32>,
    rows: Vec<u32>,
}

impl ObjectGrid {
    fn build(positions: &[[f64; 3]]) -> Self {
        let mut lo = [f64::INFINITY; 2];
        let mut hi = [f64::NEG_INFINITY; 2];
        for p in positions {
            lo[0] = lo[0].min(p[1]);
            lo[1] = lo[1].min(p[2]);
            hi[0] = hi[0].max(p[1]);
            hi[1] = hi[1].max(p[2]);
        }
        if !lo[0].is_finite() {
            lo = [0.0; 2];
            hi = [1.0; 2]
        }
        let target = ((positions.len() as f64 / 64.0).sqrt().ceil() as usize).clamp(1, 512);
        let cell = [
            ((hi[0] - lo[0]).max(1.0)) / target as f64,
            ((hi[1] - lo[1]).max(1.0)) / target as f64,
        ];
        let shape = [target, target];
        let bucket_count = target * target;
        let mut offsets = vec![0u32; bucket_count + 1];
        for p in positions {
            let (by, bx) = Self::bucket(lo, cell, shape, p[1], p[2]);
            offsets[by * target + bx + 1] += 1;
        }
        for bucket in 0..bucket_count {
            offsets[bucket + 1] += offsets[bucket];
        }
        let mut cursor = offsets[..bucket_count].to_vec();
        let mut rows = vec![0u32; positions.len()];
        for (row, p) in positions.iter().enumerate() {
            let (by, bx) = Self::bucket(lo, cell, shape, p[1], p[2]);
            let bucket = by * target + bx;
            rows[cursor[bucket] as usize] = row as u32;
            cursor[bucket] += 1;
        }
        Self {
            origin: lo,
            cell,
            shape,
            offsets,
            rows,
        }
    }
    fn bucket(
        origin: [f64; 2],
        cell: [f64; 2],
        shape: [usize; 2],
        y: f64,
        x: f64,
    ) -> (usize, usize) {
        (
            (((y - origin[0]) / cell[0]).floor().max(0.0) as usize).min(shape[0] - 1),
            (((x - origin[1]) / cell[1]).floor().max(0.0) as usize).min(shape[1] - 1),
        )
    }
    fn candidates(&self, y0: f64, y1: f64, x0: f64, x1: f64) -> impl Iterator<Item = u32> + '_ {
        let (by0, bx0) = Self::bucket(self.origin, self.cell, self.shape, y0, x0);
        let (by1, bx1) = Self::bucket(self.origin, self.cell, self.shape, y1, x1);
        (by0..=by1).flat_map(move |by| {
            (bx0..=bx1).flat_map(move |bx| {
                let bucket = by * self.shape[1] + bx;
                self.rows[self.offsets[bucket] as usize..self.offsets[bucket + 1] as usize]
                    .iter()
                    .copied()
            })
        })
    }
}

#[derive(Clone, Debug)]
struct MeasurementTable {
    name: String,
    region: Option<String>,
    ids: Vec<u64>,
    rows_by_id: HashMap<u64, usize>,
    columns: Vec<(String, Vec<Option<f64>>)>,
}

#[derive(Clone, Debug, Default)]
struct AtlasEntry {
    name: Option<String>,
    acronym: Option<String>,
}

#[derive(Clone, Debug, Default)]
struct DatasetFeatures {
    labels: Vec<LabelLayer>,
    objects: Vec<ObjectTable>,
    tables: Vec<MeasurementTable>,
    atlas: HashMap<u64, AtlasEntry>,
    feature_metadata: HashMap<(String, String), FeatureMetadata>,
    /// Tracking results, one per detections table (which also carries it).
    tracking: Vec<Arc<crate::tracking::TrackingSet>>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReviewDisk {
    revision: u64,
    /// Domain of every numeric ID in this store. Missing only in legacy stores until rewritten.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    domain: Option<DomainId>,
    states: HashMap<u64, ReviewFlags>,
    #[serde(skip)]
    scoped_states: HashMap<ScopedId, ReviewFlags>,
    #[serde(default)]
    deleted_order: Vec<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    undo_states: Option<HashMap<u64, ReviewFlags>>,
    #[serde(skip)]
    toggled_dense: Vec<bool>,
    #[serde(skip)]
    deleted_dense: Vec<bool>,
}

impl ReviewDisk {
    fn flags(&self, id: u64, timepoint: Option<u32>) -> ReviewFlags {
        timepoint
            .and_then(|timepoint| {
                self.scoped_states
                    .get(&ScopedId::at_time(timepoint, id))
                    .copied()
            })
            .or_else(|| self.states.get(&id).copied())
            .unwrap_or_default()
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
struct ReviewFlags {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    toggled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    deleted: Option<bool>,
}

enum LabelReviewFilter<'a> {
    Objects(
        &'a ObjectTable,
        ReviewDisk,
        bool,
        Option<Vec<bool>>,
        Option<Vec<bool>>,
    ),
    Labels(ReviewDisk, bool),
}

struct LabelIdentityResolver<'a> {
    store: &'a FeatureStore,
    root: &'a Path,
    data: &'a DatasetFeatures,
    label: &'a LabelLayer,
}

impl LabelIdentityResolver<'_> {
    fn invalid(error: impl std::fmt::Display) -> IdentityError {
        IdentityError::Invalid(error.to_string())
    }

    fn tracking(&self) -> Option<(&crate::tracking::TrackingSet, Option<&ObjectTable>)> {
        let tracking = self.data.tracking.iter().find(|set| {
            set.label.as_deref() == Some(self.label.name.as_str())
                || set.track_label.as_deref() == Some(self.label.name.as_str())
        })?;
        let detections = if tracking.track_label.as_deref() == Some(self.label.name.as_str()) {
            None
        } else {
            self.data
                .objects
                .iter()
                .find(|table| table.name == tracking.detections)
        };
        Some((tracking, detections))
    }

    fn in_target_scope(
        &self,
        relation: &RelationDescriptor,
        source: ScopedId,
        local_id: u64,
    ) -> ScopedId {
        match self.graph().metadata().domains[&relation.to].scope {
            IdScope::Dataset => ScopedId::dataset(local_id),
            IdScope::Timepoint => ScopedId {
                local_id,
                timepoint: source.timepoint,
            },
        }
    }

    fn resolve_tile_ids_with_map(
        &self,
        ids: &mut [u64],
        timepoint: u32,
        path: &RelationPath,
        segment_map: Option<&LoadedSegmentMap>,
    ) -> Result<(), String> {
        let stored = &self.graph().metadata().stored_domain;
        let scope = self.graph().metadata().domains[stored].scope;
        let mut mapped = HashMap::<u64, u64>::new();
        for id in ids {
            if *id == 0 {
                continue;
            }
            let original = *id;
            *id = if let Some(value) = mapped.get(&original) {
                *value
            } else {
                let source = EntityKey {
                    domain: stored.clone(),
                    id: match scope {
                        IdScope::Dataset => ScopedId::dataset(original),
                        IdScope::Timepoint => ScopedId::at_time(timepoint, original),
                    },
                };
                let value = self
                    .graph()
                    .resolve(path, source, |relation, source| {
                        if relation.kind == RelationKind::Partition
                            && !self.label.scoped_relations.contains_key(&relation.name)
                        {
                            // The segment-map cache was refreshed once for this complete tile.
                            // Calling `apply_relation` here would stat the same map once for every
                            // distinct fragment (seconds on network filesystems).
                            let local_id = segment_map.map_or(source.local_id, |loaded| {
                                loaded.map().get(source.local_id)
                            });
                            Ok(Some(self.in_target_scope(relation, source, local_id)))
                        } else {
                            self.apply_relation(relation, source)
                        }
                    })
                    .map_err(|error| error.to_string())?
                    .map_or(0, |entity| entity.id.local_id);
                mapped.insert(original, value);
                value
            };
        }
        Ok(())
    }

    fn resolve_tile_ids(
        &self,
        ids: &mut [u64],
        target: &DomainId,
        timepoint: u32,
    ) -> Result<(), String> {
        let stored = &self.graph().metadata().stored_domain;
        let path = self
            .graph()
            .path(stored, target)
            .map_err(|error| error.to_string())?;
        let needs_map = path.relations.iter().any(|index| {
            self.graph().metadata().relations[*index].kind == RelationKind::Partition
                && !self
                    .label
                    .scoped_relations
                    .contains_key(&self.graph().metadata().relations[*index].name)
        });
        if needs_map {
            if let Some(result) = self
                .store
                .with_segment_map(self.root, self.label, |loaded| {
                    self.resolve_tile_ids_with_map(ids, timepoint, &path, Some(loaded))
                })?
            {
                return result;
            }
        }
        self.resolve_tile_ids_with_map(ids, timepoint, &path, None)
    }
}

impl IdentityResolver for LabelIdentityResolver<'_> {
    fn graph(&self) -> &IdentityGraph {
        self.label
            .identity_graph
            .as_ref()
            .expect("every discovered label has an identity graph")
    }

    fn relation_revision(&self, relation: &RelationDescriptor) -> ngff_label_map::Result<u64> {
        if let Some(stored) = self.label.scoped_relations.get(&relation.name) {
            return Ok(stored.revision);
        }
        match relation.kind {
            RelationKind::Partition => self
                .store
                .with_segment_map(self.root, self.label, |map| map.revision())
                .map_err(Self::invalid)
                .map(|revision| revision.unwrap_or(0)),
            RelationKind::Column | RelationKind::GraphComponent => self
                .tracking()
                .map(|(tracking, _)| tracking.generation)
                .ok_or_else(|| Self::invalid("identity relation has no tracking result")),
            RelationKind::Identity | RelationKind::Lookup => Ok(0),
        }
    }

    fn apply_relation(
        &self,
        relation: &RelationDescriptor,
        source: ScopedId,
    ) -> ngff_label_map::Result<Option<ScopedId>> {
        if let Some(stored) = self.label.scoped_relations.get(&relation.name) {
            return stored.resolve(source);
        }
        let mapped = match relation.kind {
            RelationKind::Partition => self
                .store
                .with_segment_map(self.root, self.label, |map| map.map().get(source.local_id))
                .map_err(Self::invalid)?
                .unwrap_or(source.local_id),
            RelationKind::Column => {
                let (tracking, Some(table)) = self.tracking().ok_or_else(|| {
                    Self::invalid("tracking relation or detections table is unavailable")
                })?
                else {
                    return Ok(None);
                };
                let Some(row) = table.rows_by_id.get(&source.local_id).copied() else {
                    return Ok(None);
                };
                let Some(track) = tracking.track_of(row) else {
                    return Ok(None);
                };
                track
            }
            RelationKind::GraphComponent => {
                let (tracking, _) = self
                    .tracking()
                    .ok_or_else(|| Self::invalid("lineage relation is unavailable"))?;
                let Some(lineage) = tracking.lineage_of(source.local_id) else {
                    return Ok(None);
                };
                lineage
            }
            RelationKind::Identity => source.local_id,
            RelationKind::Lookup => {
                return Err(Self::invalid(
                    "lookup identity relations are not loaded yet",
                ));
            }
        };
        Ok(Some(self.in_target_scope(relation, source, mapped)))
    }

    fn relation_members(
        &self,
        relation: &RelationDescriptor,
        target: ScopedId,
    ) -> ngff_label_map::Result<Vec<ScopedId>> {
        if let Some(stored) = self.label.scoped_relations.get(&relation.name) {
            return stored.members(target);
        }
        let ids = match relation.kind {
            RelationKind::Partition => self
                .store
                .with_segment_map(self.root, self.label, |map| {
                    map.map().fragments_of(target.local_id)
                })
                .map_err(Self::invalid)?
                .unwrap_or_else(|| vec![target.local_id]),
            RelationKind::Column => {
                let (tracking, Some(table)) = self.tracking().ok_or_else(|| {
                    Self::invalid("tracking relation or detections table is unavailable")
                })?
                else {
                    return Ok(Vec::new());
                };
                let Some(row_ids) = table.ids.as_ref() else {
                    return Ok(Vec::new());
                };
                tracking
                    .track_of_row
                    .iter()
                    .enumerate()
                    .filter_map(|(row, track)| (*track == target.local_id).then_some(row_ids[row]))
                    .collect()
            }
            RelationKind::GraphComponent => self
                .tracking()
                .into_iter()
                .flat_map(|(tracking, _)| &tracking.lineage_of_track)
                .filter_map(|(track, lineage)| (*lineage == target.local_id).then_some(*track))
                .collect(),
            RelationKind::Identity => vec![target.local_id],
            RelationKind::Lookup => {
                return Err(Self::invalid(
                    "lookup identity relations are not loaded yet",
                ));
            }
        };
        let source_scope = self.graph().metadata().domains[&relation.from].scope;
        Ok(ids
            .into_iter()
            .map(|local_id| ScopedId {
                local_id,
                timepoint: if source_scope == IdScope::Timepoint {
                    target.timepoint
                } else {
                    None
                },
            })
            .collect())
    }
}

#[derive(Clone)]
struct EvaluatedGate {
    dataset: PathBuf,
    result: String,
    review_revision: u64,
    gate: GateDefinition,
    expires: Instant,
}

struct CachedLabelArray {
    info: ArrayInfo,
    reader: LocalArrayReader,
}

type DatasetFeatureSlot = Arc<Mutex<Option<Arc<DatasetFeatures>>>>;

/// Small exact LRU used for caches whose values may retain complete object tables or 3D masks.
/// Values are generally `Arc`s: eviction only removes the cache's ownership, while requests that
/// already cloned a value remain valid. Keeping this implementation local also makes the limits
/// visible beside the data they protect instead of hiding policy in a general cache dependency.
struct BoundedLru<K, V> {
    entries: HashMap<K, V>,
    order: VecDeque<K>,
    capacity: usize,
}

impl<K: Clone + Eq + Hash, V> BoundedLru<K, V> {
    fn new(capacity: usize) -> Self {
        assert!(capacity > 0);
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            capacity,
        }
    }

    fn get_cloned(&mut self, key: &K) -> Option<V>
    where
        V: Clone,
    {
        let value = self.entries.get(key).cloned()?;
        self.order.retain(|held| held != key);
        self.order.push_back(key.clone());
        Some(value)
    }

    fn insert(&mut self, key: K, value: V) {
        if self.entries.remove(&key).is_some() {
            self.order.retain(|held| held != &key);
        }
        while self.entries.len() >= self.capacity {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.entries.remove(&oldest);
        }
        self.order.push_back(key.clone());
        self.entries.insert(key, value);
    }

    fn remove(&mut self, key: &K) {
        self.entries.remove(key);
        self.order.retain(|held| held != key);
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
    }

    fn retain(&mut self, mut keep: impl FnMut(&K) -> bool) {
        self.entries.retain(|key, _| keep(key));
        self.order.retain(|key| self.entries.contains_key(key));
    }
}

mod store;
pub use store::FeatureStore;

#[allow(clippy::too_many_arguments)]
fn render_staged_label_plane_tile(
    label: &LabelLayer,
    plane: OrthogonalPlane,
    level: usize,
    cut: u32,
    tile_u: u32,
    tile_v: u32,
    edge: u32,
    outline: bool,
    opacity: f32,
) -> Result<Vec<u8>, String> {
    let level = level.min(label.paths.len().saturating_sub(1));
    let shape = label.levels[level];
    let (h_axis, v_axis, cut_axis) = plane.axes();
    let x0 = tile_u.saturating_mul(edge);
    let y0 = tile_v.saturating_mul(edge);
    if x0 >= shape[h_axis] || y0 >= shape[v_axis] {
        return Err("label tile lies outside the staged array".into());
    }
    let width = edge.min(shape[h_axis] - x0);
    let height = edge.min(shape[v_axis] - y0);
    let halo_x0 = x0.saturating_sub(1);
    let halo_y0 = y0.saturating_sub(1);
    let halo_x1 = (x0 + width + 1).min(shape[h_axis]);
    let halo_y1 = (y0 + height + 1).min(shape[v_axis]);
    let scaled_cut =
        ((cut as u64 * shape[cut_axis] as u64) / label.levels[0][cut_axis].max(1) as u64) as u32;
    let (ids, halo_width, _) = read_label_plane_region(
        label,
        level,
        plane,
        halo_x0,
        halo_y0,
        halo_x1 - halo_x0,
        halo_y1 - halo_y0,
        scaled_cut,
        0,
    )?;
    let alpha = (opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
    let mut rgba = vec![0_u8; width as usize * height as usize * 4];
    for y in 0..height {
        for x in 0..width {
            let hx = (x0 + x - halo_x0) as usize;
            let hy = (y0 + y - halo_y0) as usize;
            let id = ids[hy * halo_width as usize + hx];
            if id == 0 {
                continue;
            }
            if outline {
                let at = |xx: isize, yy: isize| -> u64 {
                    if xx < 0 || yy < 0 || xx >= halo_width as isize {
                        0
                    } else {
                        ids.get(yy as usize * halo_width as usize + xx as usize)
                            .copied()
                            .unwrap_or(0)
                    }
                };
                if at(hx as isize - 1, hy as isize) == id
                    && at(hx as isize + 1, hy as isize) == id
                    && at(hx as isize, hy as isize - 1) == id
                    && at(hx as isize, hy as isize + 1) == id
                {
                    continue;
                }
            }
            let color = label
                .colors
                .get(&id)
                .copied()
                .unwrap_or_else(|| hashed_color(id));
            let out = (y as usize * width as usize + x as usize) * 4;
            rgba[out..out + 3].copy_from_slice(&color[..3]);
            rgba[out + 3] = ((alpha as u16 * color[3] as u16) / 255) as u8;
        }
    }
    let frame = palace_png::RgbaFrame::new(width, height, rgba).map_err(|e| e.to_string())?;
    Ok(palace_png::encode_rgba(&frame))
}

/// SplitMix64 finalizer: a well-mixed 64-bit hash of an object identity.
fn splitmix64(value: u64) -> u64 {
    let mut z = value.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// The decimation key of one row: the hash of its stable object identity (the table's ID
/// column, or the row number for a table without one). It does not depend on position, so a
/// threshold on it selects an unbiased sample in space and in every measurement.
fn decimation_key(table: &ObjectTable, row: usize) -> u64 {
    splitmix64(
        table
            .ids
            .as_ref()
            .and_then(|ids| ids.get(row).copied())
            .unwrap_or(row as u64),
    )
}

/// The key threshold that keeps about `budget` of `total` objects, or `None` to keep all.
///
/// The keep fraction is quantized to quarter octaves (`2^(-j/4)`, the largest not above
/// `budget / total`), so small changes in what is in view do not change the threshold and the
/// displayed subset does not flicker while panning; and because a smaller threshold selects a
/// subset of a larger one, zooming in only ever adds objects. The expected count lies between
/// 84% and 100% of the budget; callers still truncate at the budget.
pub(crate) fn decimation_threshold(total: usize, budget: usize) -> Option<u64> {
    if total <= budget {
        return None;
    }
    if budget == 0 {
        return Some(0);
    }
    let target = budget as f64 / total as f64;
    let steps = (-4.0 * target.log2()).ceil().max(1.0);
    let fraction = (-steps / 4.0).exp2();
    Some((fraction * u64::MAX as f64) as u64)
}

fn object_measurement_color(value: f64) -> [u8; 3] {
    let value = value.clamp(0.0, 1.0);
    let stops = [[42., 24., 98.], [33., 145., 140.], [246., 211., 69.]];
    let (left, right, t) = if value < 0.5 {
        (stops[0], stops[1], value * 2.0)
    } else {
        (stops[1], stops[2], (value - 0.5) * 2.0)
    };
    std::array::from_fn(|axis| (left[axis] + (right[axis] - left[axis]) * t).round() as u8)
}

impl ObjectTable {
    fn identity_domain(&self) -> DomainId {
        self.identity_domain.clone().unwrap_or_else(|| {
            let safe = self
                .name
                .bytes()
                .map(|byte| {
                    if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-') {
                        byte as char
                    } else {
                        '_'
                    }
                })
                .collect::<String>();
            DomainId::new(format!("objects.{safe}")).expect("sanitized table domain is valid")
        })
    }

    fn population_generation(&self, review_revision: u64) -> ngff_label_map::Generation {
        let mut revision = 0xcbf2_9ce4_8422_2325_u64;
        let mut mix = |value: u64| {
            revision = (revision ^ value).wrapping_mul(0x100_0000_01b3);
        };
        for id in self.ids.iter().flatten() {
            mix(*id);
        }
        for (_, values) in &self.columns {
            match values {
                ColumnValues::Number(values) => {
                    values.iter().for_each(|value| mix(value.to_bits()))
                }
                ColumnValues::Text(values) => values
                    .iter()
                    .flat_map(|value| value.bytes())
                    .for_each(|byte| mix(u64::from(byte))),
            }
        }
        ngff_label_map::Generation(vec![
            ngff_label_map::RelationGeneration {
                relation: format!("table.{}", self.name),
                revision,
            },
            ngff_label_map::RelationGeneration {
                relation: "review".into(),
                revision: review_revision,
            },
        ])
    }

    fn summary(&self) -> ObjectSummary {
        ObjectSummary {
            name: self.name.clone(),
            count: self.positions.len(),
            has_z: self.has_z,
            identity_column: self.identity_column.clone(),
            identity_domain: self.ids.as_ref().map(|_| self.identity_domain()),
            time_column: self.times.as_ref().and(self.time_column.clone()),
            timepoints: self
                .times
                .as_ref()
                .map(|times| times.iter().copied().max().map_or(0, |t| t + 1)),
            columns: self
                .columns
                .iter()
                .map(|(name, v)| match v {
                    ColumnValues::Number(values) => {
                        let mut lo = f64::INFINITY;
                        let mut hi = f64::NEG_INFINITY;
                        for n in values.iter().filter(|v| v.is_finite()) {
                            lo = lo.min(*n);
                            hi = hi.max(*n)
                        }
                        ObjectColumn {
                            feature: None,
                            name: name.clone(),
                            numeric: true,
                            range: (lo <= hi).then_some([lo, hi]),
                        }
                    }
                    ColumnValues::Text(_) => ObjectColumn {
                        feature: None,
                        name: name.clone(),
                        numeric: false,
                        range: None,
                    },
                })
                .collect(),
        }
    }
}

impl MeasurementTable {
    fn summary(&self) -> MeasurementSummary {
        MeasurementSummary {
            name: self.name.clone(),
            count: self.ids.len(),
            region: self.region.clone(),
            columns: self
                .columns
                .iter()
                .map(|(name, values)| {
                    let mut lo = f64::INFINITY;
                    let mut hi = f64::NEG_INFINITY;
                    for v in values.iter().flatten().filter(|v| v.is_finite()) {
                        lo = lo.min(*v);
                        hi = hi.max(*v)
                    }
                    ObjectColumn {
                        feature: None,
                        name: name.clone(),
                        numeric: true,
                        range: (lo <= hi).then_some([lo, hi]),
                    }
                })
                .collect(),
        }
    }
}

fn segmentation_summaries(root: &Path, data: &DatasetFeatures) -> Vec<SegmentationSummary> {
    let mut metadata_files = vec![root.join("zarr.json"), root.join(".zattrs")];
    for parent in [root.join("labels"), root.join("tables")] {
        if let Ok(entries) = fs::read_dir(parent) {
            for entry in entries.flatten().filter(|entry| entry.path().is_dir()) {
                metadata_files.push(entry.path().join("zarr.json"));
                metadata_files.push(entry.path().join(".zattrs"));
            }
        }
    }
    let basename = |value: &str| {
        Path::new(value)
            .file_name()
            .and_then(|value| value.to_str())
            .map(str::to_owned)
    };
    let mut explicit = Vec::<(
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    )>::new();
    for path in metadata_files {
        let Ok(bytes) = fs::read(path) else { continue };
        let Ok(json) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            continue;
        };
        let attrs = json.get("attributes").unwrap_or(&json);
        let Some(result) = attrs.get("segmentation_result") else {
            continue;
        };
        let label = result
            .get("labels")
            .and_then(|value| value.as_str())
            .and_then(basename);
        let objects = result
            .get("objects")
            .and_then(|value| value.as_str())
            .and_then(basename);
        let identity = result
            .get("identity")
            .and_then(|value| value.as_str())
            .map(str::to_owned);
        let label_identity = result
            .get("label_value")
            .and_then(|value| value.as_str())
            .map(str::to_owned);
        let name = result
            .get("id")
            .or_else(|| result.get("name"))
            .and_then(|value| value.as_str())
            .map(str::to_owned)
            .or_else(|| objects.clone())
            .or_else(|| label.clone());
        if let Some(name) = name {
            if !explicit
                .iter()
                .any(|(existing, _, _, _, _)| existing == &name)
            {
                explicit.push((name, label, objects, identity, label_identity));
            }
        }
    }
    let mut used_labels = std::collections::HashSet::new();
    let mut used_objects = std::collections::HashSet::new();
    let mut summaries = Vec::new();
    for (name, label, objects, identity, label_identity) in explicit {
        let label =
            label.filter(|candidate| data.labels.iter().any(|item| &item.name == candidate));
        let objects =
            objects.filter(|candidate| data.objects.iter().any(|item| &item.name == candidate));
        if label.is_none() && objects.is_none() {
            continue;
        }
        used_labels.extend(label.iter().cloned());
        used_objects.extend(objects.iter().cloned());
        let object_table = objects
            .as_ref()
            .and_then(|name| data.objects.iter().find(|item| &item.name == name));
        let actual_identity = object_table.and_then(|item| item.identity_column.clone());
        let identity_column = identity.or(actual_identity);
        let mapping_valid = label_identity
            .as_ref()
            .is_none_or(|label_value| identity_column.as_ref() == Some(label_value));
        let reviewable = object_table.is_some_and(|item| item.ids.is_some()) && mapping_valid;
        summaries.push(SegmentationSummary {
            name,
            label,
            objects,
            reviewable,
            identity_column,
            label_identity,
        });
    }
    let mut names = data
        .labels
        .iter()
        .filter(|item| !used_labels.contains(&item.name))
        .map(|item| item.name.clone())
        .chain(
            data.objects
                .iter()
                .filter(|item| !used_objects.contains(&item.name))
                .map(|item| item.name.clone()),
        )
        .collect::<Vec<_>>();
    names.sort();
    names.dedup();
    for name in names {
        let label = data
            .labels
            .iter()
            .find(|item| item.name == name && !used_labels.contains(&item.name))
            .map(|item| item.name.clone());
        let objects = data
            .objects
            .iter()
            .find(|item| item.name == name && !used_objects.contains(&item.name));
        summaries.push(SegmentationSummary {
            name,
            label,
            objects: objects.map(|item| item.name.clone()),
            reviewable: objects.is_some_and(|item| item.ids.is_some()),
            identity_column: objects.and_then(|item| item.identity_column.clone()),
            label_identity: objects.and_then(|item| item.identity_column.clone()),
        });
    }
    summaries.sort_by(|a, b| a.name.cmp(&b.name));
    summaries
}

fn discover(root: &Path) -> Result<DatasetFeatures, String> {
    let mut out = DatasetFeatures::default();
    let label_dir = root.join("labels");
    if label_dir.is_dir() {
        for entry in fs::read_dir(&label_dir).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            if entry.path().is_dir() {
                if let Ok(label) = open_label(
                    &entry.path(),
                    entry.file_name().to_string_lossy().into_owned(),
                ) {
                    out.labels.push(label)
                }
            }
        }
    }
    let table_dir = root.join("tables");
    if table_dir.is_dir() {
        for entry in fs::read_dir(&table_dir).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let csv = if path.is_dir() {
                path.join("table.csv")
            } else {
                path.clone()
            };
            let parquet = path.join("table.parquet");
            if measured_features::binding(&path)?.is_some() {
                let table = if parquet.is_file() {
                    read_measurement_parquet(&parquet, name, &path)?
                } else {
                    read_measurement_csv(&csv, name, &path)?
                };
                out.tables.push(table);
                continue;
            }
            let identity_hint = table_identity_hint(&path);
            if path.join("zarr.json").is_file() {
                if let Ok(table) = read_native_object_table(&path, name.clone()) {
                    if let Some(table) = positions_to_voxels(root, table) {
                        out.objects.push(table);
                    }
                    continue;
                }
            }
            if csv.extension().and_then(|v| v.to_str()) == Some("csv") && csv.is_file() {
                match read_csv_table_with_identity(&csv, name.clone(), identity_hint.as_deref()) {
                    Ok(table) => out.objects.extend(positions_to_voxels(root, table)),
                    Err(_) => {
                        if let Ok(table) = read_measurement_csv(&csv, name, &path) {
                            out.tables.push(table)
                        }
                    }
                }
            } else if parquet.is_file() {
                match read_parquet_table_with_identity(
                    &parquet,
                    name.clone(),
                    identity_hint.as_deref(),
                ) {
                    Ok(table) => out.objects.extend(positions_to_voxels(root, table)),
                    Err(_) => {
                        if let Ok(table) = read_measurement_parquet(&parquet, name, &path) {
                            out.tables.push(table)
                        }
                    }
                }
            } else {
                continue;
            }
        }
    }
    for candidate in [
        root.join("atlas.jsonl"),
        root.join("ontology.jsonl"),
        root.join("ABA_annotation_last.jsonl"),
    ] {
        if candidate.is_file() {
            read_atlas(&candidate, &mut out.atlas)?;
            break;
        }
    }
    measured_features::attach(root, &mut out)?;
    attach_tracking(root, &mut out);
    attach_identity_graphs(&mut out);
    out.labels.sort_by(|a, b| a.name.cmp(&b.name));
    out.objects.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// Read an explicitly published identity graph. Existing datasets generally have none and are
/// adapted in memory by [`attach_identity_graphs`].
fn read_declared_identity_graph(root: &Path) -> Result<Option<IdentityGraph>, String> {
    let metadata = [root.join("zarr.json"), root.join(".zattrs")]
        .into_iter()
        .filter_map(|path| fs::read(path).ok())
        .filter_map(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .find_map(|json| {
            json.get("attributes")
                .unwrap_or(&json)
                .get("identity_graph")
                .cloned()
        });
    let Some(metadata) = metadata else {
        return Ok(None);
    };
    let metadata: IdentityGraphMetadata = serde_json::from_value(metadata)
        .map_err(|error| format!("invalid identity_graph in {}: {error}", root.display()))?;
    IdentityGraph::new(metadata)
        .map(Some)
        .map_err(|error| format!("invalid identity_graph in {}: {error}", root.display()))
}

fn read_scoped_relations(
    root: &Path,
    graph: Option<&IdentityGraph>,
) -> Result<BTreeMap<String, ScopedRelation>, String> {
    let mut loaded = BTreeMap::new();
    let Some(graph) = graph else {
        return Ok(loaded);
    };
    for relation in &graph.metadata().relations {
        let storage = relation
            .parameters
            .get("storage")
            .and_then(serde_json::Value::as_str);
        let source_scope = graph.metadata().domains[&relation.from].scope;
        if relation.kind == RelationKind::Partition
            && relation.editable
            && source_scope == IdScope::Timepoint
            && !matches!(storage, Some("compound_key") | Some("per_timepoint"))
        {
            return Err(format!(
                "identity relation {:?} is editable over timepoint-scoped IDs but has no time-aware storage",
                relation.name
            ));
        }
        let Some(storage @ ("compound_key" | "per_timepoint")) = storage else {
            continue;
        };
        let relative = relation
            .parameters
            .get("path")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| format!("identity relation {:?} has no path", relation.name))?;
        let path = root.join(relative);
        let bytes = fs::read(&path).map_err(|error| format!("{}: {error}", path.display()))?;
        let relation_store: ScopedRelation = if storage == "compound_key" {
            serde_json::from_slice(&bytes)
                .map_err(|error| format!("{}: {error}", path.display()))?
        } else {
            #[derive(Deserialize)]
            struct PerTimepoint {
                #[serde(default)]
                revision: u64,
                maps: BTreeMap<u32, BTreeMap<u64, u64>>,
            }
            let maps: PerTimepoint = serde_json::from_slice(&bytes)
                .map_err(|error| format!("{}: {error}", path.display()))?;
            ScopedRelation::from_timepoint_maps(
                maps.revision,
                maps.maps,
                graph.metadata().domains[&relation.to].scope,
            )
            .map_err(|error| error.to_string())?
        };
        if relation_store.source_scope != source_scope
            || relation_store.target_scope != graph.metadata().domains[&relation.to].scope
        {
            return Err(format!(
                "identity relation {:?} storage scopes disagree with its domains",
                relation.name
            ));
        }
        loaded.insert(relation.name.clone(), relation_store);
    }
    Ok(loaded)
}

fn identity_domain_base(name: &str) -> String {
    let slug = name
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-') {
                char::from(byte)
            } else {
                '_'
            }
        })
        .collect::<String>();
    format!("label.{}", if slug.is_empty() { "unnamed" } else { &slug })
}

fn declared_domain(base: &str, role: &str) -> DomainId {
    DomainId::new(format!("{base}.{role}")).expect("sanitised identity domain")
}

/// Turn the current segment-map and tracking contracts into one typed graph without rewriting the
/// dataset. Explicit identity-graph metadata always wins.
fn attach_identity_graphs(out: &mut DatasetFeatures) {
    for label in &mut out.labels {
        if label.identity_graph.is_some() {
            continue;
        }
        let tracking = out.tracking.iter().find(|set| {
            set.label.as_deref() == Some(label.name.as_str())
                || set.track_label.as_deref() == Some(label.name.as_str())
        });
        let is_track_raster =
            tracking.is_some_and(|set| set.track_label.as_deref() == Some(label.name.as_str()));
        let base = identity_domain_base(&label.name);
        let fragment = declared_domain(&base, "fragments");
        let detection = declared_domain(&base, "detections");
        let track = declared_domain(&base, "tracks");
        let lineage = declared_domain(&base, "lineages");
        // A legacy timed raster with no stronger declaration may reuse IDs per frame. Blockflow
        // tracking output and a global segment map both establish dataset-wide IDs.
        let stored_scope =
            if label.timepoints > 1 && label.segment_map.is_none() && tracking.is_none() {
                IdScope::Timepoint
            } else {
                IdScope::Dataset
            };
        let stored = if is_track_raster {
            track.clone()
        } else if label.segment_map.is_some() {
            fragment.clone()
        } else {
            detection.clone()
        };
        let display = if is_track_raster {
            track.clone()
        } else {
            detection.clone()
        };
        let mut domains = BTreeMap::new();
        let mut insert = |id: DomainId, role: &str, scope| {
            domains.insert(
                id,
                IdentityDomain {
                    role: role.into(),
                    scope,
                },
            );
        };
        insert(
            stored.clone(),
            if is_track_raster {
                "track"
            } else if label.segment_map.is_some() {
                "fragment"
            } else {
                "detection"
            },
            stored_scope,
        );
        if stored != detection && !is_track_raster {
            insert(detection.clone(), "detection", IdScope::Dataset);
        }
        if tracking.is_some() {
            if stored != track {
                insert(track.clone(), "track", IdScope::Dataset);
            }
            insert(lineage.clone(), "lineage", IdScope::Dataset);
        }
        let mut relations = Vec::new();
        if label.segment_map.is_some() {
            relations.push(RelationDescriptor {
                name: "segmentation".into(),
                kind: RelationKind::Partition,
                from: fragment,
                to: detection.clone(),
                editable: true,
                unmapped: UnmappedBehavior::Identity,
                parameters: serde_json::from_value(serde_json::json!({"path":"segment-map"}))
                    .expect("object parameters"),
            });
        }
        if let Some(set) = tracking {
            if !is_track_raster {
                relations.push(RelationDescriptor {
                    name: "tracking".into(),
                    kind: RelationKind::Column,
                    from: detection,
                    to: track.clone(),
                    editable: false,
                    unmapped: UnmappedBehavior::Missing,
                    parameters: serde_json::from_value(serde_json::json!({
                        "table": set.detections,
                        "sourceColumn": "detection_id",
                        "targetColumn": set.track_column,
                    }))
                    .expect("object parameters"),
                });
            }
            relations.push(RelationDescriptor {
                name: "lineage".into(),
                kind: RelationKind::GraphComponent,
                from: track,
                to: lineage,
                editable: false,
                unmapped: UnmappedBehavior::Missing,
                parameters: serde_json::Map::new(),
            });
        }
        match IdentityGraph::new(IdentityGraphMetadata {
            version: IdentityGraph::VERSION,
            stored_domain: stored,
            default_display_domain: display,
            domains,
            relations,
        }) {
            Ok(graph) => label.identity_graph = Some(graph),
            Err(error) => eprintln!(
                "label {}: cannot synthesize identity graph: {error}",
                label.name
            ),
        }
    }
}

/// The last path component of a relative reference such as `../cells-tracks`.
fn reference_name(reference: &str) -> Option<String> {
    Path::new(reference)
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::to_owned)
}

/// Recognise tracking results among the discovered object tables and attach a lineage index to
/// each detections table. A table's role comes from its `tracking` extension; a table without
/// one is a detections table only if `tracking/<name>/tracking-summary.json` exists beside the
/// tables and `<name>-tracks` and `<name>-links` do too (outputs written before the extension
/// existed). Tracks and links tables are then removed from the overlay list: they are lineage,
/// not objects to draw. A malformed result is reported and left as plain tables.
fn attach_tracking(root: &Path, out: &mut DatasetFeatures) {
    use crate::tracking::TrackingExtension;
    let mut plans: Vec<(String, TrackingExtension, Option<PathBuf>)> = Vec::new();
    for table in &out.objects {
        match &table.extension {
            Some(extension) if extension.role == "detections" => {
                let summary = extension
                    .summary
                    .as_deref()
                    .map(|reference| root.join("tables").join(&table.name).join(reference));
                plans.push((table.name.clone(), extension.clone(), summary));
            }
            Some(_) => {}
            None => {
                let summary = root
                    .join("tracking")
                    .join(&table.name)
                    .join("tracking-summary.json");
                let tracks = format!("{}-tracks", table.name);
                let links = format!("{}-links", table.name);
                let present = |name: &str| out.objects.iter().any(|t| t.name == name);
                if summary.is_file() && present(&tracks) && present(&links) {
                    let label = out.labels.iter().any(|l| l.name == table.name);
                    let track_label = format!("{}-tracks", table.name);
                    let track_label = out.labels.iter().any(|l| l.name == track_label);
                    plans.push((
                        table.name.clone(),
                        TrackingExtension {
                            version: 1,
                            role: "detections".into(),
                            track_column: Some("track_id".into()),
                            time_column: Some("t_index".into()),
                            elapsed_column: Some("elapsed_seconds".into()),
                            tracks: Some(format!("../{tracks}")),
                            links: Some(format!("../{links}")),
                            label: label.then(|| format!("../../labels/{}", table.name)),
                            track_label: track_label
                                .then(|| format!("../../labels/{}-tracks", table.name)),
                            ..TrackingExtension::default()
                        },
                        Some(summary),
                    ));
                }
            }
        }
    }
    let mut hidden: BTreeSet<String> = BTreeSet::new();
    let mut sets = Vec::new();
    for (name, extension, summary_path) in plans {
        match build_tracking(root, out, &name, &extension, summary_path.as_deref()) {
            Ok((set, tracks, links)) => {
                hidden.extend(tracks);
                hidden.extend(links);
                let set = Arc::new(set);
                if let Some(table) = out.objects.iter_mut().find(|t| t.name == name) {
                    table.tracking = Some(set.clone());
                }
                sets.push(set);
            }
            Err(message) => eprintln!("tracking result {name} in {}: {message}", root.display()),
        }
    }
    // Tables that declare themselves tracks or links are lineage even when their detections
    // table failed to load.
    for table in &out.objects {
        if table
            .extension
            .as_ref()
            .is_some_and(|extension| extension.role == "tracks" || extension.role == "links")
        {
            hidden.insert(table.name.clone());
        }
    }
    out.objects.retain(|table| !hidden.contains(&table.name));
    out.tracking = sets;
}

#[allow(clippy::type_complexity)]
fn build_tracking(
    root: &Path,
    out: &DatasetFeatures,
    name: &str,
    extension: &crate::tracking::TrackingExtension,
    summary_path: Option<&Path>,
) -> Result<(crate::tracking::TrackingSet, Option<String>, Option<String>), String> {
    use crate::tracking::{TrackingInput, TrackingSet};
    let table = out
        .objects
        .iter()
        .find(|t| t.name == name)
        .ok_or("detections table vanished")?;
    let ids = table
        .ids
        .as_ref()
        .ok_or("detections table has no identity column")?;
    let track_column = extension
        .track_column
        .clone()
        .unwrap_or_else(|| "track_id".into());
    let track_ids = table
        .columns
        .iter()
        .find(|(column, _)| *column == track_column)
        .and_then(|(_, values)| values.as_numbers())
        .ok_or_else(|| format!("detections table has no numeric `{track_column}` column"))?;
    let times = table.times.clone().unwrap_or_else(|| vec![0; ids.len()]);
    let numbers = |table: &ObjectTable, column: &str| -> Option<Vec<f64>> {
        if table.identity_column.as_deref() == Some(column) {
            return table
                .ids
                .as_ref()
                .map(|ids| ids.iter().map(|id| *id as f64).collect());
        }
        table
            .columns
            .iter()
            .find(|(name, _)| name == column)
            .and_then(|(_, values)| values.as_numbers())
            .map(<[f64]>::to_vec)
    };
    let tracks_name = extension.tracks.as_deref().and_then(reference_name);
    let links_name = extension.links.as_deref().and_then(reference_name);
    let mut links = Vec::new();
    if let Some(links_table) = links_name
        .as_ref()
        .and_then(|n| out.objects.iter().find(|t| &t.name == n))
    {
        let from = numbers(links_table, "from_id").ok_or("links table has no from_id")?;
        let to = numbers(links_table, "to_id").ok_or("links table has no to_id")?;
        let kind = numbers(links_table, "kind").unwrap_or_else(|| vec![0.0; from.len()]);
        for ((from, to), kind) in from.into_iter().zip(to).zip(kind) {
            if from.is_finite() && to.is_finite() {
                links.push((from as u64, to as u64, kind as u8));
            }
        }
    }
    let mut reasons = HashMap::new();
    let mut declared_lineages = BTreeMap::new();
    let mut names = BTreeMap::new();
    if let Some(tracks_table) = tracks_name
        .as_ref()
        .and_then(|n| out.objects.iter().find(|t| &t.name == n))
    {
        if let Some(declared) = tracks_table.extension.as_ref().map(|e| &e.names) {
            names.extend(
                declared
                    .iter()
                    .filter_map(|(track, name)| Some((track.parse::<u64>().ok()?, name.clone()))),
            );
        }
        if let (Some(id), Some(start), Some(end)) = (
            numbers(tracks_table, "track_id"),
            numbers(tracks_table, "start_reason"),
            numbers(tracks_table, "end_reason"),
        ) {
            for ((id, start), end) in id.into_iter().zip(start).zip(end) {
                reasons.insert(id as u64, (start as u8, end as u8));
            }
        }
        if let (Some(ids), Some(lineages)) = (
            numbers(tracks_table, "track_id"),
            numbers(tracks_table, "lineage_id"),
        ) {
            for (track, lineage) in ids.into_iter().zip(lineages) {
                if track.is_finite() && lineage.is_finite() && track > 0.0 && lineage > 0.0 {
                    declared_lineages.insert(track as u64, lineage as u64);
                }
            }
        }
    }
    let summary: Option<serde_json::Value> = summary_path
        .and_then(|path| fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());
    let linker = summary
        .as_ref()
        .and_then(|s| s.pointer("/tracking/linker"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    let drift_voxels = summary
        .as_ref()
        .and_then(|s| s.pointer("/tracking/drift_offsets_physical"))
        .and_then(serde_json::Value::as_array)
        .and_then(|offsets| {
            // Physical offsets to level-0 voxels; without image metadata the scale is 1.
            let scale = level0_physical_transform(root).map_or([1.0; 3], |(scale, _, _)| scale);
            offsets
                .iter()
                .map(|o| {
                    let dy = o.get(0)?.as_f64()?;
                    let dx = o.get(1)?.as_f64()?;
                    Some([dy / scale[1], dx / scale[0]])
                })
                .collect::<Option<Vec<_>>>()
        });
    let label = extension
        .label
        .as_deref()
        .and_then(reference_name)
        .filter(|n| out.labels.iter().any(|l| &l.name == n));
    let track_label = extension
        .track_label
        .as_deref()
        .and_then(reference_name)
        .filter(|n| out.labels.iter().any(|l| &l.name == n));
    let mut set = TrackingSet::build(TrackingInput {
        detections: name.to_owned(),
        track_column,
        time_column: table.time_column.clone(),
        elapsed_column: extension.elapsed_column.clone(),
        label,
        track_label,
        linker,
        drift_voxels,
        ids,
        track_ids,
        times: &times,
        links,
        reasons,
    })?;
    if !declared_lineages.is_empty() {
        if set
            .tracks
            .keys()
            .any(|track| !declared_lineages.contains_key(track))
        {
            return Err("tracks table lineage_id does not cover every track".into());
        }
        for (&track, &lineage) in &declared_lineages {
            set.generation = (set.generation ^ track).wrapping_mul(0x100_0000_01b3);
            set.generation = (set.generation ^ lineage).wrapping_mul(0x100_0000_01b3);
        }
        set.lineage_of_track = declared_lineages;
    }
    set.names = names;
    Ok((set, tracks_name, links_name))
}

/// The length unit a coordinate column name declares by its suffix (`x_um`, `centroid_x_µm`,
/// `x_micrometer`), or `None` for the default of level-zero voxel indices.
fn physical_column_unit(name: &str) -> Option<&'static str> {
    let lower = name.to_lowercase();
    [
        "_um",
        "_µm",
        "_μm",
        "_micrometer",
        "_micrometre",
        "_micron",
        "_microns",
    ]
    .iter()
    .any(|suffix| lower.ends_with(suffix))
    .then_some("micrometer")
}

/// Metres per one of a declared length unit; `None` for anything that is not a length.
fn length_unit_meters(unit: &str) -> Option<f64> {
    Some(match unit.trim().to_lowercase().as_str() {
        "m" | "meter" | "metre" => 1.0,
        "mm" | "millimeter" | "millimetre" => 1e-3,
        "um" | "µm" | "μm" | "micrometer" | "micrometre" | "micron" | "microns" => 1e-6,
        "nm" | "nanometer" | "nanometre" => 1e-9,
        "pm" | "picometer" | "picometre" => 1e-12,
        _ => return None,
    })
}

/// Level-zero voxel = (physical − translation) / scale, per XYZ axis, from the dataset's NGFF
/// scale/translation transforms (dataset-level, then multiscale-level), with physical values
/// expressed in each axis's declared unit (micrometres when undeclared).
/// The `overlay` attribute of a Zarr group, if it declares one.
fn overlay_attribute(root: &Path) -> Option<serde_json::Value> {
    for (file, nested) in [("zarr.json", true), (".zattrs", false)] {
        let Ok(bytes) = fs::read(root.join(file)) else {
            continue;
        };
        let Ok(metadata) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            continue;
        };
        let attributes = if nested {
            metadata
                .get("attributes")
                .cloned()
                .unwrap_or(serde_json::Value::Null)
        } else {
            metadata
        };
        if let Some(overlay) = attributes.get("overlay") {
            return Some(overlay.clone());
        }
    }
    None
}

/// Whether `root` is an overlay dataset: a group with an `overlay` attribute of version 1.
pub fn declares_overlay(root: &Path) -> bool {
    overlay_attribute(root)
        .and_then(|overlay| overlay.get("version").and_then(serde_json::Value::as_u64))
        == Some(1)
}

/// The image an overlay dataset at `root` overlays: its `source`, relative to `root` unless
/// absolute, canonicalised. `None` for a group that is not an overlay or whose source does not
/// exist. Authorising the path is the caller's job.
pub fn overlay_source(root: &Path) -> Option<PathBuf> {
    if !declares_overlay(root) {
        return None;
    }
    let source = overlay_attribute(root)?
        .get("source")?
        .as_str()
        .map(PathBuf::from)?;
    let source = if source.is_absolute() {
        source
    } else {
        root.join(source)
    };
    source.canonicalize().ok()
}

/// Where a dataset's pixels and their metadata live: an overlay's source, else `root`.
fn image_root(root: &Path) -> PathBuf {
    overlay_source(root).unwrap_or_else(|| root.to_owned())
}

fn level0_physical_transform(root: &Path) -> Result<([f64; 3], [f64; 3], [f64; 3]), String> {
    let metadata = read_dataset_metadata(&image_root(root)).map_err(|e| e.to_string())?;
    let multiscale = metadata
        .multiscales
        .first()
        .ok_or("dataset has no multiscales")?;
    let rank = multiscale.axes.len();
    let transform = newvolim_io::level_transform(multiscale, 0).map_err(|e| e.to_string())?;
    let matrix = transform.matrix();
    let mut out_scale = [1.0; 3];
    let mut out_translation = [0.0; 3];
    let mut unit_meters = [1e-6; 3];
    for (axis, name) in ["x", "y", "z"].into_iter().enumerate() {
        if let Some(index) = multiscale
            .axes
            .iter()
            .position(|item| item.name.eq_ignore_ascii_case(name))
        {
            if (0..rank).any(|other| other != index && matrix[index][other].abs() > 1e-12) {
                return Err(
                    "rotated/sheared transforms cannot convert axis-aligned physical tables".into(),
                );
            }
            out_scale[axis] = matrix[index][index];
            out_translation[axis] = matrix[index][rank];
            unit_meters[axis] = multiscale.axes[index]
                .unit
                .as_deref()
                .and_then(length_unit_meters)
                .unwrap_or(1e-6);
        }
    }
    if out_scale
        .iter()
        .any(|value| !value.is_finite() || *value == 0.0)
    {
        return Err("dataset level zero has a degenerate scale".into());
    }
    Ok((out_scale, out_translation, unit_meters))
}

/// Convert a table that declared physical positions into level-zero voxels (positions only;
/// the coordinate columns a native table keeps stay as written). A table that cannot be
/// converted is dropped from discovery rather than drawn in the wrong place.
/// Each row's timepoint from the table's time column: the declared one, else a numeric `t` or
/// `t_index` column. A column with a negative or non-finite value is not a time column, and the
/// table stays timeless rather than guessing which frame such a row belongs to.
fn assign_times(table: &mut ObjectTable) {
    let candidates = match &table.time_column {
        Some(column) => vec![column.clone()],
        None => vec!["t".to_owned(), "t_index".to_owned()],
    };
    for name in candidates {
        let Some(values) = table
            .columns
            .iter()
            .find(|(column, _)| *column == name)
            .and_then(|(_, values)| values.as_numbers())
        else {
            continue;
        };
        if values
            .iter()
            .all(|v| v.is_finite() && *v >= 0.0 && *v <= u32::MAX as f64)
        {
            table.times = Some(values.iter().map(|v| v.round() as u32).collect());
            table.time_column = Some(name);
            return;
        }
    }
    table.times = None;
    table.time_column = None;
}

fn positions_to_voxels(root: &Path, mut table: ObjectTable) -> Option<ObjectTable> {
    assign_times(&mut table);
    let Some(unit) = table.position_unit.take() else {
        return Some(table);
    };
    let (Some(meters), Ok((scale, translation, axis_meters))) =
        (length_unit_meters(&unit), level0_physical_transform(root))
    else {
        return None;
    };
    // Column units to each axis's own unit, in which NGFF scale and translation are written.
    let factor = axis_meters.map(|axis| meters / axis);
    for position in &mut table.positions {
        // Positions are ZYX; the transform is XYZ.
        for (zyx, xyz) in [(0, 2), (1, 1), (2, 0)] {
            position[zyx] = (position[zyx] * factor[xyz] - translation[xyz]) / scale[xyz];
        }
    }
    table.grid = ObjectGrid::build(&table.positions);
    Some(table)
}

fn table_identity_hint(group: &Path) -> Option<String> {
    [group.join("zarr.json"), group.join(".zattrs")]
        .into_iter()
        .filter_map(|path| fs::read(path).ok())
        .filter_map(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .find_map(|json| {
            let attrs = json.get("attributes").unwrap_or(&json);
            attrs
                .pointer("/segmentation_result/identity")
                .or_else(|| attrs.pointer("/object_table/identity"))
                .and_then(|value| value.as_str())
                .and_then(|path| Path::new(path).file_name())
                .map(|name| name.to_string_lossy().into_owned())
        })
}

fn open_label(root: &Path, name: String) -> Result<LabelLayer, String> {
    let metadata = read_dataset_metadata(root).map_err(|e| e.to_string())?;
    let scale = metadata
        .multiscales
        .first()
        .ok_or("label has no multiscales")?;
    let axes = scale
        .axes
        .iter()
        .map(|a| a.name.to_ascii_lowercase())
        .collect::<Vec<_>>();
    let mut paths = Vec::new();
    let mut levels = Vec::new();
    for d in &scale.datasets {
        let info = read_array_info(root, &d.path).map_err(|e| e.to_string())?;
        levels.push(shape_xyz(&info.shape, &axes)?);
        paths.push(d.path.clone())
    }
    if paths.is_empty() {
        return Err("label has no arrays".into());
    }
    let timepoints = match axes.iter().position(|axis| axis == "t") {
        None => 1,
        Some(axis) => {
            let mut extent = None;
            for path in &paths {
                let shape = read_array_info(root, path)
                    .map_err(|e| e.to_string())?
                    .shape;
                let length = *shape
                    .get(axis)
                    .ok_or("label time axis is outside its array")?;
                if extent.is_some_and(|previous| previous != length) {
                    return Err("label pyramid changes its t extent between levels".into());
                }
                extent = Some(length);
            }
            u32::try_from(extent.unwrap_or(1).max(1)).map_err(|_| "label t extent is too large")?
        }
    };
    let colors = read_label_colors(root);
    let properties = read_label_properties(root);
    let segment_map = match ngff_label_map::store::discover(root) {
        Ok(found) => found.map(|store| store.dir().to_owned()),
        Err(error) => {
            eprintln!(
                "label {}: ignoring its segment map: {error}",
                root.display()
            );
            None
        }
    };
    let identity_graph = read_declared_identity_graph(root)?;
    let scoped_relations = read_scoped_relations(root, identity_graph.as_ref())?;
    Ok(LabelLayer {
        name,
        root: root.to_owned(),
        paths,
        levels,
        axes,
        timepoints,
        colors,
        properties,
        segment_map,
        region_graph: segment_map::discover_region_graph(root),
        identity_graph,
        scoped_relations,
    })
}

fn open_staged_label(root: &Path) -> Result<LabelLayer, String> {
    if let Ok(label) = open_label(root, "job preview".into()) {
        return Ok(label);
    }
    // A streaming whole-image writer creates level zero before it writes group multiscale
    // metadata. Reading that one array is enough for a bounded live preview; the completed review
    // path above discovers the full pyramid once it exists.
    let info = read_array_info(root, "0").map_err(|error| error.to_string())?;
    let axes = vec!["z".into(), "y".into(), "x".into()];
    let level = shape_xyz(&info.shape, &axes)?;
    Ok(LabelLayer {
        name: "job preview".into(),
        root: root.to_owned(),
        paths: vec!["0".into()],
        levels: vec![level],
        axes,
        timepoints: 1,
        colors: HashMap::new(),
        properties: HashMap::new(),
        segment_map: None,
        region_graph: None,
        identity_graph: None,
        scoped_relations: BTreeMap::new(),
    })
}
fn shape_xyz(shape: &[u64], axes: &[String]) -> Result<[u32; 3], String> {
    let axis = |name: &str| axes.iter().position(|v| v == name);
    let get = |name: &str, default: u64| {
        axis(name)
            .and_then(|i| shape.get(i).copied())
            .unwrap_or(default)
    };
    Ok([
        u32::try_from(get("x", 1)).map_err(|_| "label x dimension is too large")?,
        u32::try_from(get("y", 1)).map_err(|_| "label y dimension is too large")?,
        u32::try_from(get("z", 1)).map_err(|_| "label z dimension is too large")?,
    ])
}

fn read_label_region(
    label: &LabelLayer,
    level: usize,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    z: u32,
    t: u32,
) -> Result<(Vec<u64>, u32, u32), String> {
    read_label_plane_region(label, level, OrthogonalPlane::Xy, x, y, width, height, z, t)
}

#[allow(clippy::too_many_arguments)]
fn read_label_plane_region(
    label: &LabelLayer,
    level: usize,
    plane: OrthogonalPlane,
    u: u32,
    v: u32,
    width: u32,
    height: u32,
    cut: u32,
    t: u32,
) -> Result<(Vec<u64>, u32, u32), String> {
    let info = read_array_info(&label.root, &label.paths[level]).map_err(|e| e.to_string())?;
    let mut start = vec![0; info.shape.len()];
    let mut shape = vec![1; info.shape.len()];
    let (h_axis, v_axis, cut_axis) = plane.axes();
    for (i, axis) in label.axes.iter().enumerate() {
        let spatial_axis = match axis.as_str() {
            "x" => Some(0),
            "y" => Some(1),
            "z" => Some(2),
            "t" => {
                start[i] = t.min(label.timepoints.saturating_sub(1)) as u64;
                None
            }
            _ => None,
        };
        if spatial_axis == Some(h_axis) {
            start[i] = u as u64;
            shape[i] = width as u64;
        } else if spatial_axis == Some(v_axis) {
            start[i] = v as u64;
            shape[i] = height as u64;
        } else if spatial_axis == Some(cut_axis) {
            start[i] = cut.min(label.levels[level][cut_axis].saturating_sub(1)) as u64;
        }
    }
    let bytes = read_array_region(&label.root, &label.paths[level], &start, &shape)?;
    let values = decode_ids(&bytes, &info.dtype)?;
    Ok((values, width, height))
}
fn decode_ids(bytes: &[u8], dtype: &str) -> Result<Vec<u64>, String> {
    let little = !dtype.starts_with('>');
    let width = if dtype.contains("uint8") || dtype.ends_with("u1") {
        1
    } else if dtype.contains("uint16") || dtype.ends_with("u2") {
        2
    } else if dtype.contains("uint32") || dtype.ends_with("u4") {
        4
    } else if dtype.contains("uint64") || dtype.ends_with("u8") {
        8
    } else {
        return Err(format!("label dtype {dtype} is not an unsigned integer"));
    };
    if bytes.len() % width != 0 {
        return Err("label byte length is not a whole number of values".into());
    }
    Ok(bytes
        .chunks_exact(width)
        .map(|b| {
            let mut a = [0u8; 8];
            a[..width].copy_from_slice(b);
            if little {
                u64::from_le_bytes(a)
            } else {
                a[..width].reverse();
                u64::from_le_bytes(a)
            }
        })
        .collect())
}
fn hashed_color(id: u64) -> [u8; 4] {
    hashed_seed_color(id)
}

fn hashed_domain_color(domain: &DomainId, id: u64) -> [u8; 4] {
    let salt = domain
        .as_str()
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
        });
    hashed_seed_color(id ^ salt.rotate_left(17))
}

fn hashed_seed_color(seed: u64) -> [u8; 4] {
    let mut x = seed.wrapping_mul(0x9E3779B97F4A7C15);
    x ^= x >> 30;
    x = x.wrapping_mul(0xBF58476D1CE4E5B9);
    x ^= x >> 27;
    [
        (80 + (x & 127)) as u8,
        (80 + ((x >> 8) & 127)) as u8,
        (80 + ((x >> 16) & 127)) as u8,
        255,
    ]
}
fn measurement_color(value: f64) -> [u8; 4] {
    let t = value.clamp(0.0, 1.0);
    let stops = [
        [68., 1., 84.],
        [59., 82., 139.],
        [33., 145., 140.],
        [94., 201., 98.],
        [253., 231., 37.],
    ];
    let s = t * 4.;
    let i = (s.floor() as usize).min(3);
    let f = s - i as f64;
    [
        (stops[i][0] * (1. - f) + stops[i + 1][0] * f) as u8,
        (stops[i][1] * (1. - f) + stops[i + 1][1] * f) as u8,
        (stops[i][2] * (1. - f) + stops[i + 1][2] * f) as u8,
        255,
    ]
}
fn read_label_colors(root: &Path) -> HashMap<u64, [u8; 4]> {
    let path = if root.join("zarr.json").is_file() {
        root.join("zarr.json")
    } else {
        root.join(".zattrs")
    };
    let Ok(bytes) = fs::read(path) else {
        return HashMap::new();
    };
    let Ok(json) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return HashMap::new();
    };
    let attrs = json.get("attributes").unwrap_or(&json);
    let colors = attrs
        .pointer("/image-label/colors")
        .or_else(|| attrs.pointer("/image-label/colormap"));
    let mut out = HashMap::new();
    if let Some(rows) = colors.and_then(|v| v.as_array()) {
        for row in rows {
            if let Some(a) = row.as_array() {
                if a.len() >= 4 {
                    if let (Some(id), Some(r), Some(g), Some(b)) =
                        (a[0].as_u64(), a[1].as_u64(), a[2].as_u64(), a[3].as_u64())
                    {
                        out.insert(
                            id,
                            [
                                r as u8,
                                g as u8,
                                b as u8,
                                a.get(4).and_then(|v| v.as_u64()).unwrap_or(255) as u8,
                            ],
                        );
                    }
                }
            } else if let Some(o) = row.as_object() {
                if let (Some(id), Some(c)) = (
                    o.get("label-value").and_then(|v| v.as_u64()),
                    o.get("rgba").and_then(|v| v.as_array()),
                ) {
                    if c.len() >= 3 {
                        out.insert(
                            id,
                            [
                                c[0].as_u64().unwrap_or(0) as u8,
                                c[1].as_u64().unwrap_or(0) as u8,
                                c[2].as_u64().unwrap_or(0) as u8,
                                c.get(3).and_then(|v| v.as_u64()).unwrap_or(255) as u8,
                            ],
                        );
                    }
                }
            }
        }
    }
    out
}
fn read_label_properties(root: &Path) -> HashMap<u64, AtlasEntry> {
    let path = if root.join("zarr.json").is_file() {
        root.join("zarr.json")
    } else {
        root.join(".zattrs")
    };
    let Ok(bytes) = fs::read(path) else {
        return HashMap::new();
    };
    let Ok(json) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return HashMap::new();
    };
    let attrs = json.get("attributes").unwrap_or(&json);
    let Some(properties) = attrs.pointer("/image-label/properties") else {
        return HashMap::new();
    };
    let mut out = HashMap::new();
    if let Some(rows) = properties.as_array() {
        for row in rows {
            let Some(object) = row.as_object() else {
                continue;
            };
            let Some(id) = object
                .get("label-value")
                .or_else(|| object.get("id"))
                .and_then(|v| v.as_u64())
            else {
                continue;
            };
            out.insert(
                id,
                AtlasEntry {
                    name: object
                        .get("name")
                        .and_then(|v| v.as_str())
                        .map(str::to_owned),
                    acronym: object
                        .get("acronym")
                        .and_then(|v| v.as_str())
                        .map(str::to_owned),
                },
            );
        }
    } else if let Some(rows) = properties.as_object() {
        for (id, row) in rows {
            let Ok(id) = id.parse() else { continue };
            out.insert(
                id,
                AtlasEntry {
                    name: row.get("name").and_then(|v| v.as_str()).map(str::to_owned),
                    acronym: row
                        .get("acronym")
                        .and_then(|v| v.as_str())
                        .map(str::to_owned),
                },
            );
        }
    }
    out
}

fn native_column_numbers(
    reader: &NativeTableReader,
    column: &ngff_object_table::ColumnSpec,
    rows: u64,
) -> Result<Vec<f64>, String> {
    let error = |error| format!("native column {}: {error:?}", column.name);
    match column.dtype {
        NativeDType::U8 => reader
            .read_u8(&column.name, 0..rows)
            .map(|values| values.into_iter().map(f64::from).collect())
            .map_err(error),
        NativeDType::U16 => reader
            .read_u16(&column.name, 0..rows)
            .map(|values| values.into_iter().map(f64::from).collect())
            .map_err(error),
        NativeDType::U32 => reader
            .read_u32(&column.name, 0..rows)
            .map(|values| values.into_iter().map(f64::from).collect())
            .map_err(error),
        NativeDType::U64 => reader
            .read_u64(&column.name, 0..rows)
            .map(|values| values.into_iter().map(|value| value as f64).collect())
            .map_err(error),
        NativeDType::I32 => reader
            .read_i32(&column.name, 0..rows)
            .map(|values| values.into_iter().map(f64::from).collect())
            .map_err(error),
        NativeDType::I64 => reader
            .read_i64(&column.name, 0..rows)
            .map(|values| values.into_iter().map(|value| value as f64).collect())
            .map_err(error),
        NativeDType::F32 => reader
            .read_f32(&column.name, 0..rows)
            .map(|values| values.into_iter().map(f64::from).collect())
            .map_err(error),
        NativeDType::F64 => reader.read_f64(&column.name, 0..rows).map_err(error),
    }
}

fn read_native_object_table(path: &Path, name: String) -> Result<ObjectTable, String> {
    let reader = NativeTableReader::open(path).map_err(|error| format!("{error:?}"))?;
    let spec = reader.spec();
    let rows = spec.row_count;
    let column_name = |path: &str| {
        Path::new(path)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(path)
            .to_owned()
    };
    let coordinate = |axis: &str| {
        spec.spatial_index
            .coordinates
            .iter()
            .find(|coordinate| coordinate.axis.eq_ignore_ascii_case(axis))
            .map(|coordinate| column_name(&coordinate.column))
    };
    let x_name = coordinate("x").ok_or("native object table has no X coordinate")?;
    let y_name = coordinate("y").ok_or("native object table has no Y coordinate")?;
    let z_name = coordinate("z");
    let mut columns = Vec::with_capacity(spec.columns.len());
    for column in &spec.columns {
        columns.push((
            column.name.clone(),
            ColumnValues::Number(native_column_numbers(&reader, column, rows)?),
        ));
    }
    let numbers = |name: &str| -> Result<&[f64], String> {
        columns
            .iter()
            .find_map(|(column, values)| (column == name).then(|| values.as_numbers()).flatten())
            .ok_or_else(|| format!("native object table is missing column {name}"))
    };
    let xs = numbers(&x_name)?;
    let ys = numbers(&y_name)?;
    let zs = z_name.as_deref().map(numbers).transpose()?;
    let positions = (0..rows as usize)
        .map(|row| [zs.map_or(0.0, |values| values[row]), ys[row], xs[row]])
        .collect::<Vec<_>>();
    let identity_column = column_name(&spec.identity);
    let identity = spec
        .columns
        .iter()
        .find(|column| column.name == identity_column)
        .ok_or("native object table identity column is not declared")?;
    let ids = match identity.dtype {
        NativeDType::U8 => reader
            .read_u8(&identity.name, 0..rows)
            .map(|values| values.into_iter().map(u64::from).collect()),
        NativeDType::U16 => reader
            .read_u16(&identity.name, 0..rows)
            .map(|values| values.into_iter().map(u64::from).collect()),
        NativeDType::U32 => reader
            .read_u32(&identity.name, 0..rows)
            .map(|values| values.into_iter().map(u64::from).collect()),
        NativeDType::U64 => reader.read_u64(&identity.name, 0..rows),
        NativeDType::I32 => reader.read_i32(&identity.name, 0..rows).and_then(|values| {
            values
                .into_iter()
                .map(|value| {
                    u64::try_from(value)
                        .map_err(|_| ngff_object_table::Error::Invalid("negative identity".into()))
                })
                .collect()
        }),
        NativeDType::I64 => reader.read_i64(&identity.name, 0..rows).and_then(|values| {
            values
                .into_iter()
                .map(|value| {
                    u64::try_from(value)
                        .map_err(|_| ngff_object_table::Error::Invalid("negative identity".into()))
                })
                .collect()
        }),
        NativeDType::F32 | NativeDType::F64 => {
            return Err("native object identity must use an integer type".into());
        }
    }
    .map_err(|error| format!("native identity: {error:?}"))?;
    let rows_by_id = ids
        .iter()
        .copied()
        .enumerate()
        .map(|(row, id)| (id, row))
        .collect::<HashMap<_, _>>();
    if rows_by_id.len() != ids.len() {
        return Err("native object identity values are not unique".into());
    }
    let source_toggled = source_flag(&columns, "toggled", positions.len(), true);
    let source_deleted = source_flag(&columns, "deleted", positions.len(), false);
    let grid = ObjectGrid::build(&positions);
    let position_unit = spec
        .columns
        .iter()
        .find(|column| column.name == x_name)
        .and_then(|column| column.unit.as_deref())
        .filter(|unit| length_unit_meters(unit).is_some())
        .map(str::to_owned);
    let time_column = coordinate("t");
    let extension = spec
        .extensions
        .get("tracking")
        .and_then(|value| {
            serde_json::from_value::<crate::tracking::TrackingExtension>(value.clone()).ok()
        })
        .filter(|extension| extension.version == 1);
    let identity_domain = spec
        .extensions
        .get("identity_graph")
        .and_then(|value| serde_json::from_value::<IdentityGraphMetadata>(value.clone()).ok())
        .and_then(|metadata| {
            IdentityGraph::new(metadata.clone())
                .ok()
                .map(|_| metadata.default_display_domain)
        });
    Ok(ObjectTable {
        time_column,
        times: None,
        extension,
        tracking: None,
        name,
        positions,
        has_z: z_name.is_some(),
        columns,
        identity_column: Some(identity_column),
        identity_domain,
        ids: Some(ids),
        rows_by_id,
        source_toggled,
        source_deleted,
        grid,
        position_unit,
    })
}

/// Division (kind 1) and merge (kind 2) markers, the same in the 2D and 3D views: amber and
/// magenta, apart from any track colour's typical saturation.
pub fn trail_event_color(kind: u8) -> [u8; 3] {
    if kind == 2 {
        [255, 80, 220]
    } else {
        [255, 200, 40]
    }
}

#[cfg(test)]
fn read_csv_table(path: &Path, name: String) -> Result<ObjectTable, String> {
    read_csv_table_with_identity(path, name, None)
}

fn read_csv_table_with_identity(
    path: &Path,
    name: String,
    identity: Option<&str>,
) -> Result<ObjectTable, String> {
    let cache = path.with_extension("rozt-object-cache");
    if let Ok(table) = read_object_cache(&cache, path, name.clone()) {
        if identity.is_none_or(|wanted| table.identity_column.as_deref() == Some(wanted)) {
            return Ok(table);
        }
    }
    let table =
        read_csv_bytes_with_identity(&fs::read(path).map_err(|e| e.to_string())?, name, identity)?;
    // A read-only dataset is valid; it merely misses the startup optimization.
    let _ = write_object_cache(&cache, path, &table);
    Ok(table)
}

const OBJECT_CACHE_MAGIC: &[u8; 8] = b"ROZTOBJ3";

fn source_stamp(path: &Path) -> Result<(u64, u64, u32), String> {
    let metadata = fs::metadata(path).map_err(|e| e.to_string())?;
    let modified = metadata
        .modified()
        .map_err(|e| e.to_string())?
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| e.to_string())?;
    Ok((metadata.len(), modified.as_secs(), modified.subsec_nanos()))
}

fn write_object_cache(path: &Path, source: &Path, table: &ObjectTable) -> Result<(), String> {
    if table.positions.len() > u32::MAX as usize
        || table
            .columns
            .iter()
            .any(|(_, values)| !matches!(values, ColumnValues::Number(_)))
    {
        return Err(
            "binary object cache currently requires numeric columns and at most 2^32 rows".into(),
        );
    }
    let (source_len, source_secs, source_nanos) = source_stamp(source)?;
    let temporary = path.with_extension(format!("rozt-object-cache.{}.tmp", std::process::id()));
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|e| e.to_string())?;
    let mut out = BufWriter::new(file);
    out.write_all(OBJECT_CACHE_MAGIC)
        .map_err(|e| e.to_string())?;
    write_u64(&mut out, source_len)?;
    write_u64(&mut out, source_secs)?;
    write_u32(&mut out, source_nanos)?;
    write_u64(&mut out, table.positions.len() as u64)?;
    out.write_all(&[u8::from(table.has_z)])
        .map_err(|e| e.to_string())?;
    let unit = table.position_unit.as_deref().unwrap_or("");
    write_u32(&mut out, unit.len() as u32)?;
    out.write_all(unit.as_bytes()).map_err(|e| e.to_string())?;
    let identity = table.identity_column.as_deref().unwrap_or("");
    write_u32(&mut out, identity.len() as u32)?;
    out.write_all(identity.as_bytes())
        .map_err(|e| e.to_string())?;
    write_u64(&mut out, table.ids.as_ref().map_or(0, Vec::len) as u64)?;
    if let Some(ids) = &table.ids {
        for id in ids {
            write_u64(&mut out, *id)?;
        }
    }
    write_u32(&mut out, table.columns.len() as u32)?;
    for (name, _) in &table.columns {
        write_u32(&mut out, name.len() as u32)?;
        out.write_all(name.as_bytes()).map_err(|e| e.to_string())?;
    }
    for position in &table.positions {
        for value in position {
            write_f64(&mut out, *value)?;
        }
    }
    for (_, values) in &table.columns {
        let ColumnValues::Number(values) = values else {
            unreachable!()
        };
        for value in values {
            write_f64(&mut out, *value)?;
        }
    }
    for value in table.grid.origin.into_iter().chain(table.grid.cell) {
        write_f64(&mut out, value)?;
    }
    write_u32(&mut out, table.grid.shape[0] as u32)?;
    write_u32(&mut out, table.grid.shape[1] as u32)?;
    write_u32(&mut out, table.grid.offsets.len() as u32)?;
    for value in &table.grid.offsets {
        write_u32(&mut out, *value)?;
    }
    for value in &table.grid.rows {
        write_u32(&mut out, *value)?;
    }
    out.flush().map_err(|e| e.to_string())?;
    out.get_ref().sync_all().map_err(|e| e.to_string())?;
    fs::rename(&temporary, path).map_err(|e| e.to_string())
}

fn read_object_cache(path: &Path, source: &Path, name: String) -> Result<ObjectTable, String> {
    let mut input = BufReader::new(File::open(path).map_err(|e| e.to_string())?);
    let mut magic = [0u8; 8];
    input.read_exact(&mut magic).map_err(|e| e.to_string())?;
    if &magic != OBJECT_CACHE_MAGIC {
        return Err("unrecognized object cache".into());
    }
    let expected = source_stamp(source)?;
    let actual = (
        read_u64(&mut input)?,
        read_u64(&mut input)?,
        read_u32(&mut input)?,
    );
    if actual != expected {
        return Err("stale object cache".into());
    }
    let rows = usize::try_from(read_u64(&mut input)?).map_err(|_| "object count is too large")?;
    if rows > u32::MAX as usize {
        return Err("object cache has too many rows".into());
    }
    let mut flag = [0u8; 1];
    input.read_exact(&mut flag).map_err(|e| e.to_string())?;
    let has_z = flag[0] != 0;
    let unit_len = read_u32(&mut input)? as usize;
    if unit_len > 256 {
        return Err("object cache position unit is too long".into());
    }
    let mut unit_bytes = vec![0; unit_len];
    input
        .read_exact(&mut unit_bytes)
        .map_err(|e| e.to_string())?;
    let position_unit = (unit_len > 0)
        .then(|| String::from_utf8(unit_bytes).map_err(|e| e.to_string()))
        .transpose()?;
    let identity_len = read_u32(&mut input)? as usize;
    if identity_len > 1_048_576 {
        return Err("object cache identity name is too long".into());
    }
    let mut identity_bytes = vec![0; identity_len];
    input
        .read_exact(&mut identity_bytes)
        .map_err(|e| e.to_string())?;
    let identity_column = (identity_len > 0)
        .then(|| String::from_utf8(identity_bytes).map_err(|e| e.to_string()))
        .transpose()?;
    let id_count = usize::try_from(read_u64(&mut input)?).map_err(|_| "ID count is too large")?;
    if id_count != 0 && id_count != rows {
        return Err("object cache ID count does not match its rows".into());
    }
    let ids = (id_count > 0)
        .then(|| {
            (0..id_count)
                .map(|_| read_u64(&mut input))
                .collect::<Result<Vec<_>, _>>()
        })
        .transpose()?;
    let column_count = read_u32(&mut input)? as usize;
    if column_count > 4096 {
        return Err("object cache has too many columns".into());
    }
    let mut names = Vec::with_capacity(column_count);
    for _ in 0..column_count {
        let len = read_u32(&mut input)? as usize;
        if len > 1_048_576 {
            return Err("object cache column name is too long".into());
        }
        let mut bytes = vec![0; len];
        input.read_exact(&mut bytes).map_err(|e| e.to_string())?;
        names.push(String::from_utf8(bytes).map_err(|e| e.to_string())?);
    }
    let mut positions = Vec::with_capacity(rows);
    for _ in 0..rows {
        positions.push([
            read_f64(&mut input)?,
            read_f64(&mut input)?,
            read_f64(&mut input)?,
        ]);
    }
    let mut columns = Vec::with_capacity(column_count);
    for column_name in names {
        let mut values = Vec::with_capacity(rows);
        for _ in 0..rows {
            values.push(read_f64(&mut input)?);
        }
        columns.push((column_name, ColumnValues::Number(values)));
    }
    let origin = [read_f64(&mut input)?, read_f64(&mut input)?];
    let cell = [read_f64(&mut input)?, read_f64(&mut input)?];
    let shape = [
        read_u32(&mut input)? as usize,
        read_u32(&mut input)? as usize,
    ];
    let expected_offsets = shape[0]
        .checked_mul(shape[1])
        .and_then(|v| v.checked_add(1))
        .ok_or("object cache grid is too large")?;
    let offset_count = read_u32(&mut input)? as usize;
    if offset_count != expected_offsets || shape.contains(&0) {
        return Err("object cache grid shape is invalid".into());
    }
    let mut offsets = Vec::with_capacity(offset_count);
    for _ in 0..offset_count {
        offsets.push(read_u32(&mut input)?);
    }
    let mut indexed_rows = Vec::with_capacity(rows);
    for _ in 0..rows {
        indexed_rows.push(read_u32(&mut input)?);
    }
    if offsets.last().copied() != Some(rows as u32)
        || indexed_rows.iter().any(|row| *row as usize >= rows)
    {
        return Err("object cache index is invalid".into());
    }
    let rows_by_id = ids
        .as_ref()
        .map(|ids| {
            ids.iter()
                .copied()
                .enumerate()
                .map(|(row, id)| (id, row))
                .collect()
        })
        .unwrap_or_default();
    let source_toggled = source_flag(&columns, "toggled", rows, true);
    let source_deleted = source_flag(&columns, "deleted", rows, false);
    Ok(ObjectTable {
        time_column: None,
        times: None,
        extension: None,
        tracking: None,
        name,
        positions,
        has_z,
        columns,
        identity_column,
        identity_domain: None,
        ids,
        rows_by_id,
        source_toggled,
        source_deleted,
        grid: ObjectGrid {
            origin,
            cell,
            shape,
            offsets,
            rows: indexed_rows,
        },
        position_unit,
    })
}

fn write_u32(out: &mut impl Write, value: u32) -> Result<(), String> {
    out.write_all(&value.to_le_bytes())
        .map_err(|e| e.to_string())
}
fn write_u64(out: &mut impl Write, value: u64) -> Result<(), String> {
    out.write_all(&value.to_le_bytes())
        .map_err(|e| e.to_string())
}
fn write_f64(out: &mut impl Write, value: f64) -> Result<(), String> {
    out.write_all(&value.to_le_bytes())
        .map_err(|e| e.to_string())
}
fn read_u32(input: &mut impl Read) -> Result<u32, String> {
    let mut bytes = [0; 4];
    input.read_exact(&mut bytes).map_err(|e| e.to_string())?;
    Ok(u32::from_le_bytes(bytes))
}
fn read_u64(input: &mut impl Read) -> Result<u64, String> {
    let mut bytes = [0; 8];
    input.read_exact(&mut bytes).map_err(|e| e.to_string())?;
    Ok(u64::from_le_bytes(bytes))
}
fn read_f64(input: &mut impl Read) -> Result<f64, String> {
    Ok(f64::from_bits(read_u64(input)?))
}

fn read_measurement_csv(
    path: &Path,
    name: String,
    group: &Path,
) -> Result<MeasurementTable, String> {
    read_measurement_bytes(&fs::read(path).map_err(|e| e.to_string())?, name, group)
}
fn read_measurement_parquet(
    path: &Path,
    name: String,
    group: &Path,
) -> Result<MeasurementTable, String> {
    read_measurement_bytes(&parquet_csv_bytes(path)?, name, group)
}
fn read_measurement_bytes(
    bytes: &[u8],
    name: String,
    group: &Path,
) -> Result<MeasurementTable, String> {
    let mut reader = csv::Reader::from_reader(bytes);
    let headers = reader
        .headers()
        .map_err(|e| e.to_string())?
        .iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let key = headers
        .iter()
        .position(|h| {
            [
                "label",
                "label_id",
                "instance_id",
                "id",
                "detection_id",
                "phase_detection_id",
            ]
            .iter()
            .any(|n| h.eq_ignore_ascii_case(n))
        })
        .ok_or("measurement table has no label ID column")?;
    let mut ids = Vec::new();
    let mut seen = BTreeSet::new();
    let bound = measured_features::binding(group)?.is_some();
    let mut raw = vec![Vec::<Option<f64>>::new(); headers.len()];
    for record in reader.records() {
        let record = record.map_err(|e| e.to_string())?;
        let Some(id) = record.get(key).and_then(|v| v.trim().parse::<u64>().ok()) else {
            return Err(format!("invalid measurement identity in {name}"));
        };
        if !seen.insert(id) {
            return Err(format!("duplicate measurement identity {id} in {name}"));
        }
        ids.push(id);
        for (i, column) in raw.iter_mut().enumerate() {
            column.push(record.get(i).and_then(|v| v.trim().parse().ok()))
        }
    }
    let columns = headers
        .into_iter()
        .enumerate()
        .filter(|(i, _)| *i != key && (bound || raw[*i].iter().any(Option::is_some)))
        .map(|(i, name)| (name, raw[i].clone()))
        .collect();
    let region = table_region(group);
    let rows_by_id = ids
        .iter()
        .copied()
        .enumerate()
        .map(|(row, id)| (id, row))
        .collect();
    Ok(MeasurementTable {
        name,
        region,
        ids,
        rows_by_id,
        columns,
    })
}
fn table_region(group: &Path) -> Option<String> {
    let path = if group.join("zarr.json").is_file() {
        group.join("zarr.json")
    } else {
        group.join(".zattrs")
    };
    let bytes = fs::read(path).ok()?;
    let json: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let attrs = json.get("attributes").unwrap_or(&json);
    let path = attrs
        .pointer("/region/path")
        .or_else(|| attrs.get("region"))
        .and_then(|v| v.as_str())?;
    Path::new(path)
        .file_name()
        .map(|v| v.to_string_lossy().into_owned())
}

#[cfg(test)]
fn read_parquet_table(path: &Path, name: String) -> Result<ObjectTable, String> {
    read_parquet_table_with_identity(path, name, None)
}
fn read_parquet_table_with_identity(
    path: &Path,
    name: String,
    identity: Option<&str>,
) -> Result<ObjectTable, String> {
    read_csv_bytes_with_identity(&parquet_csv_bytes(path)?, name, identity)
}
fn parquet_csv_bytes(path: &Path) -> Result<Vec<u8>, String> {
    use parquet::{
        file::reader::{FileReader, SerializedFileReader},
        record::Field,
    };
    let bytes = bytes::Bytes::from(fs::read(path).map_err(|e| e.to_string())?);
    let reader = SerializedFileReader::new(bytes).map_err(|e| e.to_string())?;
    let mut rows = reader.get_row_iter(None).map_err(|e| e.to_string())?;
    let Some(first) = rows.next() else {
        return Err("empty Parquet table".into());
    };
    let first = first.map_err(|e| e.to_string())?;
    let headers = first
        .get_column_iter()
        .map(|(name, _)| name.clone())
        .collect::<Vec<_>>();
    let mut writer = csv::Writer::from_writer(Vec::new());
    writer.write_record(&headers).map_err(|e| e.to_string())?;
    let text = |field: &Field| match field {
        Field::Null => String::new(),
        Field::Str(v) => v.clone(),
        other => other.to_string(),
    };
    writer
        .write_record(first.get_column_iter().map(|(_, v)| text(v)))
        .map_err(|e| e.to_string())?;
    for row in rows {
        let row = row.map_err(|e| e.to_string())?;
        writer
            .write_record(row.get_column_iter().map(|(_, v)| text(v)))
            .map_err(|e| e.to_string())?
    }
    writer.into_inner().map_err(|e| e.to_string())
}

#[cfg(test)]
fn read_csv_bytes(bytes: &[u8], name: String) -> Result<ObjectTable, String> {
    read_csv_bytes_with_identity(bytes, name, None)
}

fn read_csv_bytes_with_identity(
    bytes: &[u8],
    name: String,
    identity: Option<&str>,
) -> Result<ObjectTable, String> {
    let mut reader = csv::Reader::from_reader(bytes);
    let headers = reader
        .headers()
        .map_err(|e| e.to_string())?
        .iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let find = |names: &[&str]| {
        headers
            .iter()
            .position(|h| names.iter().any(|n| h.eq_ignore_ascii_case(n)))
    };
    let xi = find(&["x", "centroid_x", "pos_x", "x_um", "x_micrometer", "col"]);
    let yi = find(&["y", "centroid_y", "pos_y", "y_um", "y_micrometer", "row"]);
    let zi = find(&[
        "z",
        "centroid_z",
        "pos_z",
        "z_um",
        "z_micrometer",
        "slice",
        "plane",
    ]);
    let xmin = find(&["x_min", "x0"]);
    let xmax = find(&["x_max", "x1"]);
    let ymin = find(&["y_min", "y0"]);
    let ymax = find(&["y_max", "y1"]);
    let position_unit = xi
        .and_then(|index| physical_column_unit(&headers[index]))
        .map(str::to_owned);
    let identity_index = identity
        .and_then(|wanted| headers.iter().position(|header| header == wanted))
        .or_else(|| find(&["label_id", "instance_id", "object_id", "detection_id", "id"]));
    if identity.is_some() && identity_index.is_none() {
        return Err(format!(
            "declared identity column {} is missing",
            identity.unwrap()
        ));
    }
    if (xi.is_none() || yi.is_none())
        && (xmin.is_none() || xmax.is_none() || ymin.is_none() || ymax.is_none())
    {
        return Err("table has no x/y positions".into());
    }
    enum Builder {
        Number(Vec<f64>),
        Text(Vec<String>),
    }
    let mut builders = (0..headers.len())
        .map(|_| Builder::Number(Vec::new()))
        .collect::<Vec<_>>();
    let mut positions = Vec::new();
    let mut exact_ids = identity_index.map(|_| Vec::new());
    let mut exact_ids_valid = true;
    for record in reader.records() {
        let r = record.map_err(|e| e.to_string())?;
        let num = |i: usize| r.get(i)?.trim().parse::<f64>().ok();
        let x = xi
            .and_then(num)
            .or_else(|| Some((num(xmin?)? + num(xmax?)?) * 0.5));
        let y = yi
            .and_then(num)
            .or_else(|| Some((num(ymin?)? + num(ymax?)?) * 0.5));
        if let (Some(x), Some(y)) = (x, y) {
            positions.push([zi.and_then(num).unwrap_or(0.), y, x]);
            if let (Some(index), Some(ids)) = (identity_index, exact_ids.as_mut()) {
                match r.get(index).unwrap_or("").trim().parse::<u64>() {
                    Ok(id) => ids.push(id),
                    Err(_) => exact_ids_valid = false,
                }
            }
            for (index, builder) in builders.iter_mut().enumerate() {
                let text = r.get(index).unwrap_or("").trim();
                match builder {
                    Builder::Number(values) => match text.parse::<f64>() {
                        Ok(value) => values.push(value),
                        Err(_) if text.is_empty() => values.push(f64::NAN),
                        Err(_) => {
                            let mut strings = values
                                .iter()
                                .map(|v| {
                                    if v.is_finite() {
                                        v.to_string()
                                    } else {
                                        String::new()
                                    }
                                })
                                .collect::<Vec<_>>();
                            strings.push(text.to_owned());
                            *builder = Builder::Text(strings)
                        }
                    },
                    Builder::Text(values) => values.push(text.to_owned()),
                }
            }
        }
    }
    let skip = [xi, yi, zi, xmin, xmax, ymin, ymax];
    let columns: Vec<(String, ColumnValues)> = headers
        .iter()
        .enumerate()
        .filter(|(i, _)| !skip.contains(&Some(*i)))
        .map(|(i, h)| {
            let values = match std::mem::replace(&mut builders[i], Builder::Number(Vec::new())) {
                Builder::Number(values) => ColumnValues::Number(values),
                Builder::Text(values) => ColumnValues::Text(values),
            };
            (h.clone(), values)
        })
        .collect();
    let ids = exact_ids.filter(|ids| {
        if !exact_ids_valid || ids.len() != positions.len() {
            return false;
        }
        let mut unique = std::collections::HashSet::with_capacity(ids.len());
        ids.iter().all(|id| unique.insert(*id))
    });
    let identity_column = ids
        .as_ref()
        .and_then(|_| identity_index.map(|index| headers[index].clone()));
    let rows_by_id = ids
        .as_ref()
        .map(|ids| {
            ids.iter()
                .copied()
                .enumerate()
                .map(|(row, id)| (id, row))
                .collect()
        })
        .unwrap_or_default();
    let grid = ObjectGrid::build(&positions);
    let source_toggled = source_flag(&columns, "toggled", positions.len(), true);
    let source_deleted = source_flag(&columns, "deleted", positions.len(), false);
    Ok(ObjectTable {
        time_column: None,
        times: None,
        extension: None,
        tracking: None,
        name,
        positions,
        has_z: zi.is_some(),
        columns,
        identity_column,
        identity_domain: None,
        ids,
        rows_by_id,
        source_toggled,
        source_deleted,
        grid,
        position_unit,
    })
}

fn read_atlas(path: &Path, out: &mut HashMap<u64, AtlasEntry>) -> Result<(), String> {
    let text = fs::read_to_string(path).map_err(|e| e.to_string())?;
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let Some(id) = v
            .get("id")
            .or_else(|| v.get("structure_id"))
            .and_then(|n| n.as_u64().or_else(|| n.as_f64().map(|x| x as u64)))
        else {
            continue;
        };
        out.insert(
            id,
            AtlasEntry {
                name: v
                    .get("name")
                    .or_else(|| v.get("safe_name"))
                    .and_then(|v| v.as_str())
                    .map(str::to_owned),
                acronym: v.get("acronym").and_then(|v| v.as_str()).map(str::to_owned),
            },
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        let label = root.path().join("labels/nuclei");
        fs::create_dir_all(label.join("0")).unwrap();
        fs::create_dir_all(root.path().join("tables/cells")).unwrap();
        fs::create_dir_all(root.path().join("tables/nucleus_features")).unwrap();
        fs::write(label.join(".zattrs"),r#"{"multiscales":[{"axes":[{"name":"z"},{"name":"y"},{"name":"x"}],"datasets":[{"path":"0"}]}],"image-label":{"colors":[[16777217,10,20,30,255]]}}"#).unwrap();
        fs::write(label.join("0/.zarray"),r#"{"zarr_format":2,"shape":[1,2,3],"chunks":[1,2,3],"dtype":"<u4","compressor":null,"fill_value":0,"order":"C","filters":null}"#).unwrap();
        let ids = [0u32, 16_777_217, 2, 16_777_217, 2, 2];
        let bytes = ids
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect::<Vec<_>>();
        fs::write(label.join("0/0.0.0"), bytes).unwrap();
        fs::write(
            root.path().join("tables/cells/table.csv"),
            "id,x,y,score,class\n7,1,0,0.25,A\n8,2,1,0.9,B\n9,0,1,0.5,A\n",
        )
        .unwrap();
        fs::write(
            root.path().join("tables/nucleus_features/.zattrs"),
            r#"{"type":"feature_table","region":{"path":"../labels/nuclei"}}"#,
        )
        .unwrap();
        fs::write(
            root.path().join("tables/nucleus_features/table.csv"),
            "label_id,area\n16777217,42\n2,9\n",
        )
        .unwrap();
        fs::write(root.path().join("atlas.jsonl"),"{\"id\":16777217,\"name\":\"Exact region\",\"acronym\":\"EX\"}\n{\"id\":2,\"name\":\"Other\"}\n").unwrap();
        root
    }

    #[test]
    fn categorical_masks_use_nearest_voxel_centres_after_placement() {
        let root = fixture();
        let store = FeatureStore::default();
        let request: SelectedLabel3dRequest = serde_json::from_value(
            serde_json::json!({"name":"nuclei","all":true,"selections":[],"opacity":1.0}),
        )
        .unwrap();
        let set = store
            .scene_markers(root.path(), &[], &[request], [2., 3., 5.], 100)
            .unwrap();
        let mask = &set.masks[0];
        assert_eq!(mask.sample_scene_rgba([2., 0., 0.]), [10, 20, 30, 255]);
        assert_eq!(mask.sample_scene_rgba([1.02, 0., 0.]), [10, 20, 30, 255]);
        assert_eq!(mask.sample_scene_rgba([0.98, 0., 0.]), [0; 4]);
        let pose = newvolim_protocol::RigidPlacement::new([0.5; 4], [7., 8., 9.]).unwrap();
        let placed = set.placed_by(pose).unwrap();
        assert_eq!(
            placed.masks[0].sample_scene_rgba(pose.transform_point([2., 0., 0.])),
            [10, 20, 30, 255]
        );
    }

    /// A `[t, y, x]` label of three frames, each 2 x 2, whose ids encode the frame: frame `t`
    /// holds `100 * (t + 1) + 1` everywhere except a background pixel.
    fn timed_fixture() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        let label = root.path().join("labels/cells");
        fs::create_dir_all(label.join("0")).unwrap();
        fs::write(label.join(".zattrs"),r#"{"multiscales":[{"axes":[{"name":"t","type":"time"},{"name":"y"},{"name":"x"}],"datasets":[{"path":"0"}]}]}"#).unwrap();
        fs::write(label.join("0/.zarray"),r#"{"zarr_format":2,"shape":[3,2,2],"chunks":[1,2,2],"dtype":"<u8","compressor":null,"fill_value":0,"order":"C","filters":null}"#).unwrap();
        for t in 0..3u64 {
            let id = 100 * (t + 1) + 1;
            let ids = [0u64, id, id, id];
            fs::write(
                label.join(format!("0/{t}.0.0")),
                ids.into_iter()
                    .flat_map(u64::to_le_bytes)
                    .collect::<Vec<_>>(),
            )
            .unwrap();
        }
        fs::create_dir_all(root.path().join("tables/detections")).unwrap();
        fs::write(
            root.path().join("tables/detections/table.csv"),
            "detection_id,t_index,x,y,track_id,signal\n101,0,1,1,101,5\n201,1,1,1,101,6\n301,2,1,1,101,7\n302,2,0,1,302,1\n",
        )
        .unwrap();
        root
    }

    #[test]
    fn a_timed_label_follows_the_requested_timepoint() {
        let root = timed_fixture();
        let store = FeatureStore::default();
        let manifest = store.manifest(root.path()).unwrap();
        assert_eq!(manifest.labels[0].timepoints, 3);
        assert_eq!(manifest.labels[0].shape_xyz, [2, 2, 1]);
        let identities = manifest.labels[0].identity_graph.as_ref().unwrap();
        assert_eq!(identities.stored_domain, identities.default_display_domain);
        assert_eq!(
            identities.domains[&identities.stored_domain].scope,
            IdScope::Timepoint,
            "an undeclared legacy time series must not silently treat repeated frame IDs as global"
        );
        for t in 0..3u32 {
            let picked = store
                .inspect_label_at(root.path(), "cells", 1, 0, 0, t)
                .unwrap();
            assert_eq!(picked.id, 100 * (u64::from(t) + 1) + 1);
        }
        // Beyond the extent clamps to the last frame; a timeless request reads frame 0.
        assert_eq!(
            store
                .inspect_label_at(root.path(), "cells", 1, 0, 0, 9)
                .unwrap()
                .id,
            301
        );
        assert_eq!(
            store
                .inspect_label(root.path(), "cells", 1, 0, 0)
                .unwrap()
                .id,
            101
        );
        // Tiles differ between frames.
        let tile = |t| {
            store
                .label_tile_at(
                    root.path(),
                    "cells",
                    0,
                    0,
                    0,
                    512,
                    false,
                    false,
                    None,
                    None,
                    1.0,
                    0,
                    t,
                    None,
                    None,
                    None,
                )
                .unwrap()
        };
        assert_ne!(tile(0), tile(1));
        assert_eq!(tile(2), tile(7));
    }

    #[test]
    fn a_timed_object_table_answers_one_timepoint_at_a_time() {
        let root = timed_fixture();
        let store = FeatureStore::default();
        let manifest = store.manifest(root.path()).unwrap();
        let summary = &manifest.objects[0];
        assert_eq!(summary.time_column.as_deref(), Some("t_index"));
        assert_eq!(summary.timepoints, Some(3));
        let everywhere = [-10.0, 10.0, -10.0, 10.0, -10.0, 10.0];
        let ids = |time| {
            store
                .query_objects_filtered(
                    root.path(),
                    "detections",
                    everywhere,
                    100,
                    false,
                    None,
                    true,
                    time,
                )
                .unwrap()
                .points
                .into_iter()
                .filter_map(|p| p.id)
                .collect::<std::collections::BTreeSet<_>>()
        };
        assert_eq!(ids(None).len(), 4, "no timepoint: every row, as before");
        assert_eq!(ids(Some(0)), [101].into());
        assert_eq!(ids(Some(2)), [301, 302].into());
        assert!(ids(Some(5)).is_empty());
        // The frame clause scopes gating to one timepoint.
        let gate = GateDefinition {
            all: vec![GateClause::Frame {
                frame: FrameGate { t: 2 },
            }],
        };
        let mask = FeatureStore::gate_mask(
            FeatureStore::table(&store.dataset(root.path()).unwrap(), "detections").unwrap(),
            &gate,
        )
        .unwrap();
        assert_eq!(mask.iter().filter(|m| **m).count(), 2);
        // A table without time ignores the timepoint.
        let timeless = fixture();
        let all = store
            .query_objects_filtered(
                timeless.path(),
                "cells",
                everywhere,
                100,
                false,
                None,
                true,
                Some(1),
            )
            .unwrap();
        assert_eq!(all.total, 3);
    }

    #[test]
    fn a_native_table_takes_time_from_its_t_index_coordinate() {
        use ngff_object_table::{
            ColumnRole, ColumnSpec, CoordinateColumn, DType, SpatialIndexSpec, TableSpec,
            TableWriter,
        };
        let root = tempfile::tempdir().unwrap();
        let coordinate = |axis: &str| CoordinateColumn {
            axis: axis.into(),
            column: axis.into(),
        };
        let spec = TableSpec::new(
            3,
            8,
            "../../",
            "detection_id",
            vec![
                ColumnSpec::new("detection_id", DType::U64, ColumnRole::Identity),
                ColumnSpec::new("t", DType::F64, ColumnRole::Coordinate),
                ColumnSpec::new("y", DType::F64, ColumnRole::Coordinate),
                ColumnSpec::new("x", DType::F64, ColumnRole::Coordinate),
            ],
            SpatialIndexSpec {
                coordinates: vec![coordinate("t"), coordinate("y"), coordinate("x")],
                tile_shape: vec![1, 16, 16],
                grid_shape: vec![2, 1, 1],
                tile_order: "row_major".into(),
                within_tile_order: "lexicographic_coordinates_then_identity".into(),
                downsample: Some(vec![false, true, true]),
            },
        );
        let writer = TableWriter::create(root.path().join("tables/cells"), spec).unwrap();
        writer.write_u64("detection_id", 0, &[1, 2, 3]).unwrap();
        writer.write_f64("t", 0, &[0.0, 0.0, 1.0]).unwrap();
        writer.write_f64("y", 0, &[1.0, 2.0, 3.0]).unwrap();
        writer.write_f64("x", 0, &[1.0, 2.0, 3.0]).unwrap();
        writer
            .write_identity_index(0, &[1, 2, 3], &[0, 1, 2])
            .unwrap();
        writer.write_spatial_index(&[0, 2], &[2, 1]).unwrap();
        writer.finish().unwrap();
        let store = FeatureStore::default();
        let summary = &store.manifest(root.path()).unwrap().objects[0];
        assert_eq!(summary.time_column.as_deref(), Some("t"));
        assert_eq!(summary.timepoints, Some(2));
        let frame1 = store
            .query_objects_filtered(
                root.path(),
                "cells",
                [0.0, 9.0, 0.0, 9.0, -1.0, 1.0],
                10,
                false,
                None,
                true,
                Some(1),
            )
            .unwrap();
        assert_eq!(
            frame1.points.iter().map(|p| p.id).collect::<Vec<_>>(),
            vec![Some(3)]
        );
    }

    #[test]
    fn an_overlay_dataset_keeps_features_apart_from_its_source_image() {
        let base = tempfile::tempdir().unwrap();
        let image = base.path().join("plate.zarr/A/1/0");
        fs::create_dir_all(&image).unwrap();
        fs::write(
            image.join(".zattrs"),
            r#"{"multiscales":[{"axes":[{"name":"y"},{"name":"x"}],"datasets":[{"path":"0"}]}]}"#,
        )
        .unwrap();
        let overlay = base.path().join("results/A-1");
        fs::create_dir_all(overlay.join("tables/cells")).unwrap();
        fs::write(overlay.join("tables/cells/table.csv"), "id,x,y\n1,0,0\n").unwrap();
        fs::write(
            overlay.join("zarr.json"),
            r#"{"zarr_format":3,"node_type":"group","attributes":{"overlay":{"version":1,"source":"../../plate.zarr/A/1/0"}}}"#,
        )
        .unwrap();
        assert!(declares_overlay(&overlay));
        assert!(!declares_overlay(&image));
        assert_eq!(
            overlay_source(&overlay),
            Some(image.canonicalize().unwrap())
        );
        let store = FeatureStore::default();
        assert_eq!(store.manifest(&overlay).unwrap().objects[0].name, "cells");
        assert!(store.manifest(&image).unwrap().objects.is_empty());
        // A source that does not exist resolves to nothing.
        fs::write(
            overlay.join("zarr.json"),
            r#"{"zarr_format":3,"node_type":"group","attributes":{"overlay":{"version":1,"source":"../missing"}}}"#,
        )
        .unwrap();
        assert_eq!(overlay_source(&overlay), None);
    }

    /// A tracking result as an older tracker wrote it: CSV detections, tracks and links, and a
    /// `tracking/cells/tracking-summary.json`, no declared roles. Track 1 (t 0-1) divides into
    /// 2 and 3 (t 2); track 9 lives alone at t 0-2. The stage drifts 2 voxels in x per frame.
    pub(super) fn tracking_fixture() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        let label = root.path().join("labels/cells");
        fs::create_dir_all(label.join("0")).unwrap();
        fs::write(label.join(".zattrs"),r#"{"multiscales":[{"axes":[{"name":"t","type":"time"},{"name":"y"},{"name":"x"}],"datasets":[{"path":"0"}]}]}"#).unwrap();
        fs::write(label.join("0/.zarray"),r#"{"zarr_format":2,"shape":[3,1,3],"chunks":[1,1,3],"dtype":"<u8","compressor":null,"fill_value":0,"order":"C","filters":null}"#).unwrap();
        for (t, ids) in [[1u64, 9, 0], [2, 10, 0], [3, 4, 11]]
            .into_iter()
            .enumerate()
        {
            fs::write(
                label.join(format!("0/{t}.0.0")),
                ids.into_iter()
                    .flat_map(u64::to_le_bytes)
                    .collect::<Vec<_>>(),
            )
            .unwrap();
        }
        for name in ["cells", "cells-tracks", "cells-links"] {
            fs::create_dir_all(root.path().join("tables").join(name)).unwrap();
        }
        fs::write(
            root.path().join("tables/cells/table.csv"),
            "detection_id,t_index,x,y,track_id,signal\n1,0,10,10,1,1\n2,1,12,10,1,2\n3,2,10,10,3,5\n4,2,18,10,4,7\n9,0,50,50,9,3\n10,1,52,50,9,3\n11,2,54,50,9,3\n",
        )
        .unwrap();
        fs::write(
            root.path().join("tables/cells-tracks/table.csv"),
            "track_id,t,x,y,start_reason,end_reason\n1,0,10,10,0,3\n3,2,10,10,3,0\n4,2,18,10,3,0\n9,0,50,50,0,0\n",
        )
        .unwrap();
        fs::write(
            root.path().join("tables/cells-links/table.csv"),
            "link_id,t,x,y,from_id,to_id,kind\n1,0,10,10,1,2,0\n2,1,12,10,2,3,1\n3,1,12,10,2,4,1\n4,0,50,50,9,10,0\n5,1,52,50,10,11,0\n",
        )
        .unwrap();
        fs::create_dir_all(root.path().join("tracking/cells")).unwrap();
        fs::write(
            root.path().join("tracking/cells/tracking-summary.json"),
            r#"{"tracking":{"linker":"segment-lap","drift_offsets_physical":[[0,0],[0,2],[0,4]]}}"#,
        )
        .unwrap();
        root
    }

    #[test]
    fn detection_masks_can_be_colored_by_track_or_lineage_without_a_track_raster() {
        let root = tracking_fixture();
        let store = FeatureStore::default();
        let manifest = store.manifest(root.path()).unwrap();
        let metadata = manifest.labels[0].identity_graph.as_ref().unwrap();
        let domain = |role: &str| {
            metadata
                .domains
                .iter()
                .find_map(|(id, domain)| (domain.role == role).then_some(id))
                .unwrap()
        };
        let track_generation = manifest.labels[0]
            .identity_generations
            .get(domain("track"))
            .unwrap()
            .clone();
        let generation_json = serde_json::to_string(&track_generation).unwrap();
        store
            .validate_identity_generation(
                root.path(),
                "cells",
                Some(domain("track")),
                Some(&generation_json),
            )
            .unwrap();
        assert!(store
            .validate_identity_generation(root.path(), "cells", Some(domain("track")), Some("[]"),)
            .is_err());
        let render = |t, color_domain| {
            store
                .label_plane_rgba_at(
                    root.path(),
                    "cells",
                    OrthogonalPlane::Xy,
                    0,
                    0,
                    0,
                    0,
                    512,
                    false,
                    false,
                    None,
                    None,
                    1.0,
                    t,
                    None,
                    None,
                    color_domain,
                )
                .unwrap()
                .pixels()
                .as_chunks::<4>()
                .0
                .to_vec()
        };
        let default_t0 = render(0, None);
        let default_t1 = render(1, None);
        assert_ne!(default_t0[0], default_t1[0], "detection IDs differ");
        let track_t0 = render(0, Some(domain("track")));
        let track_t1 = render(1, Some(domain("track")));
        assert_eq!(track_t0[0], track_t1[0], "track 1 keeps one color");
        let lineage_t2 = render(2, Some(domain("lineage")));
        assert_eq!(
            lineage_t2[0], lineage_t2[1],
            "daughter tracks 3 and 4 share lineage 1 color"
        );
        assert!(metadata
            .relations
            .iter()
            .any(|relation| relation.kind == RelationKind::Column));
        let at_t0 = store
            .inspect_label_at(root.path(), "cells", 0, 0, 0, 0)
            .unwrap();
        let at_t1 = store
            .inspect_label_at(root.path(), "cells", 0, 0, 0, 1)
            .unwrap();
        assert_eq!(at_t0.display_entity.as_ref().unwrap().id.local_id, 1);
        assert_eq!(at_t1.display_entity.as_ref().unwrap().id.local_id, 2);
        assert_eq!(at_t0.related_entities["track"].id.local_id, 1);
        assert_eq!(at_t1.related_entities["track"].id.local_id, 1);
        assert_eq!(at_t0.related_entities["lineage"].id.local_id, 1);
        let selected_track = store
            .scene_markers(
                root.path(),
                &[],
                &[SelectedLabel3dRequest {
                    name: "cells".into(),
                    all: false,
                    selections: vec![newvolim_protocol::SelectedLabel3dSelection {
                        id: 2,
                        entity: Some(EntityKey {
                            domain: domain("track").clone(),
                            id: ScopedId::dataset(1),
                        }),
                        color: Some([0, 229, 255]),
                        identity_generation: Some(track_generation),
                    }],
                    color_domain: None,
                    shaded: true,
                    opacity: 220.0 / 255.0,
                    surface_only: true,
                    exclude_volume_boundary: false,
                    t: 1,
                    segment_map_revision: None,
                }],
                [1.0; 3],
                50_000,
            )
            .unwrap();
        assert_eq!(selected_track.masks.len(), 1);
        assert!(selected_track.masks[0]
            .palette_indices
            .iter()
            .any(|index| *index != 0));
    }

    #[test]
    fn tracking_edits_are_revisioned_persisted_and_rebuild_durable_tracks() {
        let root = tracking_fixture();
        let state = tempfile::tempdir().unwrap();
        let store = FeatureStore::with_state_root(Some(state.path().to_owned()));
        let edit = store
            .mutate_tracking_identity(
                root.path(),
                "cells",
                TrackingEditRequest {
                    expected_revision: 0,
                    transaction_id: Some("split-at-1".into()),
                    operation: ngff_label_map::TrackingEditOperation::Unlink {
                        from: ScopedId::at_time(0, 1),
                        to: ScopedId::at_time(1, 2),
                    },
                },
            )
            .unwrap();
        assert_eq!(edit.revision, 1);
        assert_eq!(edit.edit.transaction_id.as_deref(), Some("split-at-1"));
        let first = store.tracking_resolve(root.path(), "cells", 1).unwrap();
        let second = store.tracking_resolve(root.path(), "cells", 2).unwrap();
        assert_ne!(first.track_id, second.track_id);
        assert!(store
            .mutate_tracking_identity(
                root.path(),
                "cells",
                TrackingEditRequest {
                    expected_revision: 0,
                    transaction_id: None,
                    operation: ngff_label_map::TrackingEditOperation::Link {
                        from: ScopedId::at_time(0, 1),
                        to: ScopedId::at_time(1, 2),
                        kind: 0,
                    },
                },
            )
            .unwrap_err()
            .contains("revision conflict"));
    }

    #[test]
    fn trails_dash_gaps_inside_a_track_and_mark_merges() {
        let root = tracking_fixture();
        // Track 9 misses t 1; tracks 3 and 4 merge into 20 at t 3.
        fs::write(
            root.path().join("tables/cells/table.csv"),
            "detection_id,t_index,x,y,track_id\n1,0,10,10,1\n2,1,12,10,1\n3,2,10,10,3\n4,2,18,10,4\n20,3,14,10,20\n9,0,50,50,9\n11,2,54,50,9\n",
        )
        .unwrap();
        fs::write(
            root.path().join("tables/cells-tracks/table.csv"),
            "track_id,t,x,y\n1,0,10,10\n3,2,10,10\n4,2,18,10\n20,3,14,10\n9,0,50,50\n",
        )
        .unwrap();
        fs::write(
            root.path().join("tables/cells-links/table.csv"),
            "link_id,t,x,y,from_id,to_id,kind\n1,0,10,10,1,2,0\n2,1,12,10,2,3,1\n3,1,12,10,2,4,1\n4,2,10,10,3,20,2\n5,2,18,10,4,20,2\n6,0,50,50,9,11,3\n",
        )
        .unwrap();
        let store = FeatureStore::default();
        let everywhere = [0.0, 100.0, 0.0, 100.0, -1.0, 1.0];
        let gap = store
            .tracking_trails(
                root.path(),
                "cells",
                2,
                5,
                5,
                everywhere,
                false,
                100,
                Some(&[9]),
                false,
            )
            .unwrap();
        let pieces: Vec<(Option<u8>, Vec<f64>)> = gap
            .segments
            .iter()
            .map(|s| (s.kind, s.points.iter().map(|p| p[0]).collect()))
            .collect();
        assert_eq!(
            pieces,
            [
                (None, vec![0.0]),
                (Some(3), vec![0.0, 2.0]),
                (None, vec![2.0])
            ]
        );
        assert!(gap.events.is_empty());
        // In 3D the 4-voxel gap is dashed: three pieces, the outer two drawn.
        let request = ObjectOverlayRequest {
            t: Some(2),
            trails: Some(newvolim_protocol::TrailOverlay {
                back: 5,
                forward: 0,
                drift: false,
                width_pixels: 2.0,
                max_tracks: 100,
                only: Some(vec![9]),
                any_time: false,
            }),
            ..overlay("cells")
        };
        let set = store
            .object_markers(root.path(), &[request], [1.0, 1.0, 1.0], 100)
            .unwrap();
        let xs: Vec<[f32; 2]> = set
            .segments
            .iter()
            .map(|s| [s.from_zyx[2], s.to_zyx[2]])
            .collect();
        assert_eq!(xs.len(), 2);
        assert!((xs[0][0] - 50.0).abs() < 1e-4 && (xs[0][1] - 50.0 - 4.0 / 3.0).abs() < 1e-4);
        assert!((xs[1][0] - 50.0 - 8.0 / 3.0).abs() < 1e-4 && (xs[1][1] - 54.0).abs() < 1e-4);

        // From either side of the merge, it is marked once at track 20's first detection.
        for only in [[3u64], [20]] {
            let merge = store
                .tracking_trails(
                    root.path(),
                    "cells",
                    3,
                    1,
                    0,
                    everywhere,
                    false,
                    100,
                    Some(&only),
                    false,
                )
                .unwrap();
            assert!(merge.events.contains(&crate::tracking::TrailEvent {
                track: 20,
                kind: 2,
                at: [3.0, 0.0, 10.0, 14.0]
            }));
        }
        // A division outside the time window is not marked.
        let late = store
            .tracking_trails(
                root.path(),
                "cells",
                3,
                0,
                0,
                everywhere,
                false,
                100,
                Some(&[3]),
                false,
            )
            .unwrap();
        assert!(late.events.iter().all(|event| event.kind != 1));
    }

    #[test]
    fn a_tracking_result_is_recognised_and_its_lineage_answered() {
        let root = tracking_fixture();
        let store = FeatureStore::default();
        let manifest = store.manifest(root.path()).unwrap();
        // Tracks and links are lineage, not overlays.
        assert_eq!(
            manifest
                .objects
                .iter()
                .map(|o| o.name.as_str())
                .collect::<Vec<_>>(),
            ["cells"]
        );
        assert_eq!(manifest.tracking.len(), 1);
        let summary = &manifest.tracking[0];
        assert_eq!(
            (summary.tracks, summary.branching_tracks, summary.has_drift),
            (4, 1, true)
        );
        assert_eq!(summary.linker.as_deref(), Some("segment-lap"));

        let track = store.tracking_track(root.path(), "cells", 1).unwrap();
        assert_eq!(
            track.detections.iter().map(|d| d.id).collect::<Vec<_>>(),
            [Some(1), Some(2)]
        );
        assert_eq!(track.children.len(), 2);
        assert_eq!(track.end_reason, Some(3));
        let lineage = store
            .tracking_lineage(root.path(), "cells", 3, None, None)
            .unwrap();
        assert_eq!(
            lineage
                .tracks
                .iter()
                .map(|t| t.track_id)
                .collect::<Vec<_>>(),
            [1, 3, 4]
        );
        let overview = store
            .tracking_overview(root.path(), "cells", 1, false, 3, 10)
            .unwrap();
        assert_eq!((overview.len(), overview[0].root), (1, 1));
        let resolved = store.tracking_resolve(root.path(), "cells", 10).unwrap();
        assert_eq!((resolved.track_id, resolved.t), (9, 1));

        // Trails at t=2 over the left half: tracks 3 and 4, each with a connector from 1.
        let left = [0.0, 30.0, 0.0, 30.0, -1.0, 1.0];
        let trails = store
            .tracking_trails(root.path(), "cells", 2, 5, 0, left, false, 100, None, false)
            .unwrap();
        let tracks: BTreeSet<u64> = trails.segments.iter().map(|s| s.track).collect();
        assert_eq!(tracks, [3, 4].into());
        assert_eq!(
            trails.segments.iter().filter(|s| s.kind == Some(1)).count(),
            2
        );
        // The division shows once, at track 1's last detection (t 1, x 12), in amber.
        assert_eq!(
            trails.events,
            [crate::tracking::TrailEvent {
                track: 1,
                kind: 1,
                at: [1.0, 0.0, 10.0, 12.0]
            }]
        );
        // Over the whole window, track 1 (in view only at t 0-1) is drawn too.
        let any_time = store
            .tracking_trails(root.path(), "cells", 2, 5, 0, left, false, 100, None, true)
            .unwrap();
        let tracks: BTreeSet<u64> = any_time.segments.iter().map(|s| s.track).collect();
        assert_eq!(tracks, [1, 3, 4].into());
        // With drift removal, frame 1's point (x=12, drift 2) moves into frame 2's position
        // (drift 4): x = 12 - 2 + 4 = 14.
        let drifted = store
            .tracking_trails(root.path(), "cells", 2, 5, 0, left, true, 100, None, false)
            .unwrap();
        assert!(drifted.drift_applied);
        let connector = drifted.segments.iter().find(|s| s.kind.is_some()).unwrap();
        assert_eq!(connector.points[0], [1.0, 0.0, 10.0, 14.0]);
        // Selected tracks only, wherever they are.
        let only = store
            .tracking_trails(
                root.path(),
                "cells",
                2,
                5,
                0,
                left,
                false,
                100,
                Some(&[9]),
                false,
            )
            .unwrap();
        assert_eq!(only.segments.len(), 1);
        assert_eq!(only.segments[0].points.len(), 3);

        let series = store
            .tracking_series(root.path(), "cells", &[1, 9], "signal")
            .unwrap();
        assert_eq!(
            series[0].points.iter().map(|p| p.value).collect::<Vec<_>>(),
            [Some(1.0), Some(2.0)]
        );
        let band = store
            .tracking_band(root.path(), "cells", "signal", 2, left, None, 10)
            .unwrap();
        assert_eq!(band.tracks, 2);
        assert_eq!(
            band.bins.iter().map(|b| (b.t, b.count)).collect::<Vec<_>>(),
            [(2, 2)]
        );

        // A track-level gate: tracks whose signal rises by at least 1.
        let gate = GateDefinition {
            all: vec![GateClause::Track {
                track: TrackGate {
                    column: "signal".into(),
                    stat: crate::tracking::TrackStat::Delta,
                    min: 1.0,
                    max: 100.0,
                },
            }],
        };
        let data = store.dataset(root.path()).unwrap();
        let mask =
            FeatureStore::gate_mask(FeatureStore::table(&data, "cells").unwrap(), &gate).unwrap();
        assert_eq!(mask, [true, true, false, false, false, false, false]);
        // Without tracking, a track gate is refused.
        let plain = timed_fixture();
        let plain_data = store.dataset(plain.path()).unwrap();
        assert!(FeatureStore::gate_mask(
            FeatureStore::table(&plain_data, "detections").unwrap(),
            &gate
        )
        .is_err());
    }

    #[test]
    fn lineage_classifications_are_validated_revisioned_and_persisted() {
        let root = tracking_fixture();
        let state = tempfile::tempdir().unwrap();
        let store = FeatureStore::with_state_root(Some(state.path().to_owned()));
        let set = |store: &FeatureStore, revision, daughter, outcome| {
            store.mutate_lineage_annotations(
                root.path(),
                "cells",
                LineageAnnotationMutation {
                    expected_revision: revision,
                    change: LineageAnnotationOperation::SetDaughterOutcome {
                        parent_track_id: 1,
                        daughter_track_id: daughter,
                        outcome,
                    },
                },
            )
        };
        let first = set(&store, 0, 3, DaughterOutcome::Present).unwrap();
        assert_eq!(first.divisions[&1].outcome, DivisionOutcome::Unreviewed);
        let second = set(&store, 1, 4, DaughterOutcome::Absent).unwrap();
        assert_eq!(second.divisions[&1].outcome, DivisionOutcome::One);
        assert!(set(&store, 1, 4, DaughterOutcome::Present)
            .unwrap_err()
            .starts_with("revision conflict:"));
        assert!(set(&store, 2, 99, DaughterOutcome::Present)
            .unwrap_err()
            .contains("does not belong"));

        let tagged = store
            .mutate_lineage_annotations(
                root.path(),
                "cells",
                LineageAnnotationMutation {
                    expected_revision: 2,
                    change: LineageAnnotationOperation::SetProperty {
                        target: LineagePropertyTarget::Lineage { lineage_id: 1 },
                        key: "phenotype".into(),
                        value: newvolim_protocol::LineagePropertyValue::Category("mixed".into()),
                    },
                },
            )
            .unwrap();
        assert_eq!(tagged.revision, 3);
        let overview = store
            .tracking_overview(root.path(), "cells", 1, false, 3, 10)
            .unwrap();
        assert_eq!((overview[0].annotated_divisions, overview[0].one), (1, 1));
        assert_eq!(
            overview[0].properties["phenotype"],
            newvolim_protocol::LineagePropertyValue::Category("mixed".into())
        );

        let suggested = store
            .mutate_lineage_annotations(
                root.path(),
                "cells",
                LineageAnnotationMutation {
                    expected_revision: 3,
                    change: LineageAnnotationOperation::SetDaughterSuggestion {
                        parent_track_id: 1,
                        daughter_track_id: 3,
                        suggestion: newvolim_protocol::DaughterOutcomeSuggestion {
                            outcome: DaughterOutcome::Absent,
                            model: "inheritance-detector".into(),
                            model_revision: Some("sha256:1234".into()),
                            confidence: Some(0.8),
                        },
                    },
                },
            )
            .unwrap();
        assert_eq!(
            suggested.divisions[&1].daughters[&3],
            DaughterOutcome::Present,
            "a model suggestion must not overwrite adjudication"
        );
        assert_eq!(
            suggested.divisions[&1].suggestions[&3].outcome,
            DaughterOutcome::Absent
        );

        let reopened = FeatureStore::with_state_root(Some(state.path().to_owned()));
        assert_eq!(
            reopened.lineage_annotations(root.path(), "cells").unwrap(),
            suggested
        );
    }

    #[test]
    fn categorical_marker_colours_are_the_label_palette() {
        // Pinned; `newvolim-ui`'s `hashed_color` asserts the same values.
        assert_eq!(hashed_color(42), [185, 162, 187, 255]);
        assert_eq!(hashed_color(16_777_217), [110, 110, 105, 255]);
        let root = tracking_fixture();
        let store = FeatureStore::default();
        let manifest = store.manifest(root.path()).unwrap();
        let track_column = manifest.objects[0]
            .columns
            .iter()
            .position(|c| c.name == "track_id");
        let request = ObjectOverlayRequest {
            color_by: track_column,
            categorical: true,
            ..overlay("cells")
        };
        let set = store
            .object_markers(root.path(), &[request], [1.0; 3], 100)
            .unwrap();
        let [r, g, b, _] = hashed_color(9);
        assert!(set.points.iter().any(|p| p.rgba == [r, g, b, 255]));
    }

    #[test]
    fn trail_overlays_add_faded_track_coloured_3d_segments() {
        let root = tracking_fixture();
        let store = FeatureStore::default();
        let request = ObjectOverlayRequest {
            t: Some(2),
            trails: Some(newvolim_protocol::TrailOverlay {
                back: 5,
                forward: 0,
                drift: false,
                width_pixels: 2.0,
                max_tracks: 100,
                only: None,
                any_time: false,
            }),
            ..overlay("cells")
        };
        let set = store
            .object_markers(root.path(), &[request.clone()], [0.5, 0.5, 2.0], 100)
            .unwrap();
        // Track 9's two steps, and the division connectors from track 1 into 3 and 4.
        assert_eq!(set.segments.len(), 4);
        let [r, g, b, _] = hashed_color(9);
        let nine: Vec<_> = set
            .segments
            .iter()
            .filter(|s| s.rgba[..3] == [r, g, b])
            .collect();
        assert_eq!(nine.len(), 2);
        // Level-0 voxel (x 52, y 50) at frame 1 scaled into physical ZYX.
        assert!(nine.iter().any(|s| s.to_zyx == [0.0, 25.0, 26.0]));
        // The older step fades more than the one reaching the shown frame.
        let alpha = |to_x: f32| nine.iter().find(|s| s.to_zyx[2] == to_x).unwrap().rgba[3];
        assert!(alpha(26.0) < alpha(27.0));
        // The division is a dot at track 1's last detection (x 12, y 10), after the markers.
        let [r, g, b] = trail_event_color(1);
        let dots: Vec<_> = set
            .points
            .iter()
            .filter(|p| p.rgba[..3] == [r, g, b])
            .collect();
        assert_eq!(dots.len(), 1);
        assert_eq!(dots[0].position_zyx, [0.0, 5.0, 6.0]);
        // No timepoint, no trails.
        let timeless = ObjectOverlayRequest { t: None, ..request };
        let set = store
            .object_markers(root.path(), &[timeless], [0.5, 0.5, 2.0], 100)
            .unwrap();
        assert!(set.segments.is_empty());
    }

    #[test]
    fn a_table_with_track_id_but_no_tracking_declaration_stays_a_plain_overlay() {
        let root = tracking_fixture();
        fs::remove_file(root.path().join("tracking/cells/tracking-summary.json")).unwrap();
        let manifest = FeatureStore::default().manifest(root.path()).unwrap();
        assert!(manifest.tracking.is_empty());
        assert_eq!(manifest.objects.len(), 3);
    }

    #[test]
    fn labels_objects_and_atlas_share_exact_coordinates_and_ids() {
        let root = fixture();
        let store = FeatureStore::default();
        let manifest = store.manifest(root.path()).unwrap();
        assert_eq!(manifest.labels[0].shape_xyz, [3, 2, 1]);
        assert_eq!(manifest.objects[0].count, 3);
        assert_eq!(manifest.objects[0].identity_column.as_deref(), Some("id"));
        assert_eq!(manifest.tables[0].region.as_deref(), Some("nuclei"));
        assert_eq!(manifest.tables[0].columns[0].range, Some([9.0, 42.0]));
        assert!(manifest.labels[0].has_color_table);
        let picked = store.inspect_label(root.path(), "nuclei", 1, 0, 0).unwrap();
        assert_eq!(
            picked.id, 16_777_217,
            "u32 label IDs must not pass through f32"
        );
        assert_eq!(picked.name.as_deref(), Some("Exact region"));
        let queried = store
            .query_objects(root.path(), "cells", [0.5, 2.5, -0.5, 1.5, -1.0, 1.0], 10)
            .unwrap();
        assert_eq!(queried.total, 2);
        let dense = store
            .query_objects(root.path(), "cells", [0.5, 2.5, -0.5, 1.5, -1.0, 1.0], 1)
            .unwrap();
        assert!(dense.decimated && !dense.too_dense);
        assert_eq!(dense.total, 2);
        assert!(dense.points.len() <= 1);
        assert_eq!(queried.points[0].values[1], Some(0.25));
        assert_eq!(queried.points[0].id, Some(7));
        let row = store.inspect_object(root.path(), "cells", 0).unwrap();
        assert_eq!(
            row.pointer("/columns/class").and_then(|v| v.as_str()),
            Some("A")
        );
        let counts = store.region_counts(root.path(), "nuclei", "cells").unwrap();
        assert_eq!(
            counts.iter().find(|v| v.id == 16_777_217).map(|v| v.count),
            Some(2)
        );
        assert_eq!(counts.iter().find(|v| v.id == 2).map(|v| v.count), Some(1));
        let png = store
            .label_tile(
                root.path(),
                "nuclei",
                0,
                0,
                0,
                512,
                true,
                None,
                1.0,
                0,
                None,
                None,
                None,
            )
            .unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    }

    #[test]
    fn review_state_defaults_included_and_persists_exclusion_and_deletion_by_id() {
        let root = fixture();
        let store = FeatureStore::default();
        assert_eq!(
            store.review_summary(root.path(), "cells").unwrap().toggled,
            3
        );
        let changed = store
            .mutate_review(
                root.path(),
                "cells",
                ReviewMutation {
                    expected_revision: 0,
                    ids: vec![7],
                    entities: Vec::new(),
                    operation: ReviewOperation::Exclude,
                },
            )
            .unwrap();
        assert_eq!(
            (changed.revision, changed.toggled, changed.deleted),
            (1, 2, 0)
        );
        let changed = store
            .mutate_review(
                root.path(),
                "cells",
                ReviewMutation {
                    expected_revision: 1,
                    ids: vec![8],
                    entities: Vec::new(),
                    operation: ReviewOperation::Delete,
                },
            )
            .unwrap();
        assert_eq!((changed.toggled, changed.deleted), (1, 1));
        let review_dir = root.path().join("tables/cells/reviews/default");
        assert!(review_dir.join("zarr.json").is_file());
        assert!(review_dir.join("ids/c/0").is_file());
        assert!(review_dir.join("toggled/c/0").is_file());
        assert!(review_dir.join("deleted/c/0").is_file());
        assert!(store
            .mutate_review(
                root.path(),
                "cells",
                ReviewMutation {
                    expected_revision: 0,
                    ids: vec![9],
                    entities: Vec::new(),
                    operation: ReviewOperation::Exclude,
                }
            )
            .unwrap_err()
            .contains("revision conflict"));
        let reopened = FeatureStore::default();
        let summary = reopened.review_summary(root.path(), "cells").unwrap();
        assert_eq!(
            (summary.revision, summary.toggled, summary.deleted),
            (2, 1, 1)
        );
        let visible = reopened
            .query_objects(root.path(), "cells", [-1.0, 3.0, -1.0, 3.0, -1.0, 1.0], 10)
            .unwrap();
        assert_eq!(visible.total, 2);
        assert_eq!(
            visible
                .points
                .iter()
                .find(|point| point.id == Some(7))
                .map(|point| point.toggled),
            Some(false)
        );
        let toggled = reopened
            .query_objects_filtered(
                root.path(),
                "cells",
                [-1.0, 3.0, -1.0, 3.0, -1.0, 1.0],
                10,
                true,
                None,
                true,
                None,
            )
            .unwrap();
        assert_eq!(toggled.total, 1);
        assert_eq!(toggled.points[0].id, Some(9));
    }

    #[test]
    fn toggled_label_tiles_apply_the_same_review_membership_as_markers() {
        let root = fixture();
        fs::create_dir_all(root.path().join("tables/nuclei")).unwrap();
        fs::write(
            root.path().join("tables/nuclei/table.csv"),
            "label_id,x,y\n16777217,1,0\n2,2,1\n",
        )
        .unwrap();
        let store = FeatureStore::default();
        let all = store
            .label_tile(
                root.path(),
                "nuclei",
                0,
                0,
                0,
                512,
                false,
                None,
                1.0,
                0,
                None,
                Some(("nuclei", false, None, None)),
                None,
            )
            .unwrap();
        store
            .mutate_review(
                root.path(),
                "nuclei",
                ReviewMutation {
                    expected_revision: 0,
                    ids: vec![2],
                    entities: Vec::new(),
                    operation: ReviewOperation::Exclude,
                },
            )
            .unwrap();
        let toggled = store
            .label_tile(
                root.path(),
                "nuclei",
                0,
                0,
                0,
                512,
                false,
                None,
                1.0,
                0,
                None,
                Some(("nuclei", true, None, None)),
                None,
            )
            .unwrap();
        assert_ne!(all, toggled);
    }

    #[test]
    fn gates_are_exact_and_can_atomically_replace_the_toggled_population() {
        let root = fixture();
        let store = FeatureStore::default();
        let gate = GateDefinition {
            all: vec![GateClause::Range {
                range: RangeGate {
                    column: "score".into(),
                    min: 0.4,
                    max: 1.0,
                },
            }],
        };
        let plot = store
            .gate_plot(
                root.path(),
                "cells",
                GatePlotRequest {
                    kind: GatePlotKind::Histogram,
                    x: "score".into(),
                    y: None,
                    color: None,
                    x_range: None,
                    bins: 8,
                    gate: gate.clone(),
                },
            )
            .unwrap();
        assert_eq!((plot.total, plot.matching, plot.missing), (3, 2, 0));
        assert_eq!(plot.histogram.iter().map(|bin| bin.count).sum::<usize>(), 3);
        let summary = store
            .mutate_review_from_gate(
                root.path(),
                "cells",
                GateReviewMutation {
                    expected_revision: 0,
                    gate: Some(gate),
                    gate_token: None,
                    operation: GateReviewOperation::Replace,
                },
            )
            .unwrap();
        assert_eq!(summary.toggled, 2);
        let polygon = GateDefinition {
            all: vec![GateClause::Polygon {
                polygon: PolygonGate {
                    x: "id".into(),
                    y: "score".into(),
                    vertices: vec![[7.5, 0.4], [9.5, 0.4], [9.5, 1.0], [7.5, 1.0]],
                },
            }],
        };
        let scatter = store
            .gate_plot(
                root.path(),
                "cells",
                GatePlotRequest {
                    kind: GatePlotKind::Scatter,
                    x: "id".into(),
                    y: Some("score".into()),
                    color: None,
                    x_range: None,
                    bins: 8,
                    gate: polygon,
                },
            )
            .unwrap();
        assert_eq!(scatter.matching, 2);
        assert_eq!(scatter.points.iter().filter(|point| point.gated).count(), 2);
        assert_eq!(scatter.density_size, Some([64, 64]));
        assert_eq!(
            scatter
                .density
                .iter()
                .map(|value| *value as usize)
                .sum::<usize>(),
            3
        );

        let evaluated = store
            .evaluate_gate(
                root.path(),
                "cells",
                GateEvaluateRequest {
                    gate: GateDefinition {
                        all: vec![GateClause::Range {
                            range: RangeGate {
                                column: "score".into(),
                                min: 0.4,
                                max: 1.0,
                            },
                        }],
                    },
                },
            )
            .unwrap();
        assert_eq!(evaluated.matching, 2);
        let exported = store
            .export_objects(
                root.path(),
                "cells",
                ExportRequest {
                    population: ExportPopulation::Toggled,
                    gate: None,
                },
            )
            .unwrap();
        let exported = String::from_utf8(exported).unwrap();
        assert!(
            exported.contains("_rozt_population,_rozt_review_revision,_rozt_result,_rozt_gate,id")
        );
        assert_eq!(exported.lines().count(), 3);
        let undone = store
            .mutate_review(
                root.path(),
                "cells",
                ReviewMutation {
                    expected_revision: 1,
                    ids: Vec::new(),
                    entities: Vec::new(),
                    operation: ReviewOperation::Undo,
                },
            )
            .unwrap();
        assert_eq!((undone.toggled, undone.can_undo), (3, false));
        let evaluated = store
            .evaluate_gate(
                root.path(),
                "cells",
                GateEvaluateRequest {
                    gate: GateDefinition {
                        all: vec![GateClause::Range {
                            range: RangeGate {
                                column: "score".into(),
                                min: 0.4,
                                max: 1.0,
                            },
                        }],
                    },
                },
            )
            .unwrap();
        let applied = store
            .mutate_review_from_gate(
                root.path(),
                "cells",
                GateReviewMutation {
                    expected_revision: 2,
                    gate: None,
                    gate_token: Some(evaluated.gate_token.clone()),
                    operation: GateReviewOperation::Replace,
                },
            )
            .unwrap();
        assert_eq!((applied.revision, applied.toggled), (3, 2));
        assert!(store
            .mutate_review_from_gate(
                root.path(),
                "cells",
                GateReviewMutation {
                    expected_revision: 2,
                    gate: None,
                    gate_token: Some(evaluated.gate_token),
                    operation: GateReviewOperation::Replace,
                },
            )
            .unwrap_err()
            .contains("revision conflict"));
    }

    #[test]
    fn scatter_plot_can_return_a_numeric_color_variable() {
        let root = fixture();
        let plot = FeatureStore::default()
            .gate_plot(
                root.path(),
                "cells",
                GatePlotRequest {
                    kind: GatePlotKind::Scatter,
                    x: "id".into(),
                    y: Some("score".into()),
                    color: Some("score".into()),
                    x_range: None,
                    bins: 8,
                    gate: GateDefinition::default(),
                },
            )
            .unwrap();
        assert_eq!(plot.color_range, Some([0.25, 0.9]));
        let mut colors = plot
            .points
            .iter()
            .filter_map(|point| point.color_value)
            .collect::<Vec<_>>();
        colors.sort_by(f64::total_cmp);
        assert_eq!(colors, vec![0.25, 0.5, 0.9]);
    }

    #[test]
    fn segmentation_trash_moves_both_groups_and_restore_rediscovers_them() {
        let root = fixture();
        fs::rename(
            root.path().join("tables/cells"),
            root.path().join("tables/nuclei"),
        )
        .unwrap();
        let store = FeatureStore::default();
        let before = store.manifest(root.path()).unwrap();
        assert!(before.segmentations.iter().any(|item| {
            item.name == "nuclei" && item.label.is_some() && item.objects.is_some()
        }));

        let trashed = store.trash_segmentation(root.path(), "nuclei").unwrap();
        assert!(trashed.labels && trashed.objects);
        assert!(!root.path().join("labels/nuclei").exists());
        assert!(!root.path().join("tables/nuclei").exists());
        let after = store.manifest(root.path()).unwrap();
        assert!(!after.segmentations.iter().any(|item| item.name == "nuclei"));
        assert_eq!(
            store.trash_entries(root.path()).unwrap(),
            vec![trashed.clone()]
        );

        let restored = store
            .restore_segmentation(root.path(), &trashed.id)
            .unwrap();
        assert_eq!(restored, trashed);
        assert!(root.path().join("labels/nuclei").exists());
        assert!(root.path().join("tables/nuclei").exists());
        assert!(store.trash_entries(root.path()).unwrap().is_empty());
        let manifest = store.manifest(root.path()).unwrap();
        assert!(manifest.segmentations.iter().any(|item| {
            item.name == "nuclei" && item.label.is_some() && item.objects.is_some()
        }));
    }

    #[test]
    fn explicit_segmentation_metadata_pairs_differently_named_groups_and_trashes_together() {
        let root = fixture();
        fs::write(
            root.path().join("tables/cells/.zattrs"),
            r#"{"segmentation_result":{"version":1,"id":"paired","labels":"../../labels/nuclei","objects":"../../tables/cells","identity":"id","label_value":"id"}}"#,
        )
        .unwrap();
        let store = FeatureStore::default();
        let manifest = store.manifest(root.path()).unwrap();
        let paired = manifest
            .segmentations
            .iter()
            .find(|result| result.name == "paired")
            .unwrap();
        assert_eq!(paired.label.as_deref(), Some("nuclei"));
        assert_eq!(paired.objects.as_deref(), Some("cells"));

        let trashed = store.trash_segmentation(root.path(), "paired").unwrap();
        assert_eq!(trashed.label_name.as_deref(), Some("nuclei"));
        assert_eq!(trashed.object_name.as_deref(), Some("cells"));
        assert!(!root.path().join("labels/nuclei").exists());
        assert!(!root.path().join("tables/cells").exists());
        store
            .restore_segmentation(root.path(), &trashed.id)
            .unwrap();
        assert!(root.path().join("labels/nuclei").exists());
        assert!(root.path().join("tables/cells").exists());
    }

    #[test]
    fn numeric_csv_uses_a_validated_columnar_cache() {
        let root = tempfile::tempdir().unwrap();
        let csv = root.path().join("table.csv");
        fs::write(
            &csv,
            "label_id,centroid_y,centroid_x,area\n1,10,20,4.5\n2,11,21,8.5\n",
        )
        .unwrap();
        let first = read_csv_table(&csv, "cells".into()).unwrap();
        let cache = csv.with_extension("rozt-object-cache");
        assert!(cache.is_file());
        let cached = read_object_cache(&cache, &csv, "cells".into()).unwrap();
        assert_eq!(cached.positions, first.positions);
        assert_eq!(cached.grid.offsets, first.grid.offsets);
        assert_eq!(cached.grid.rows, first.grid.rows);
        assert_eq!(cached.summary().columns[1].range, Some([4.5, 8.5]));

        fs::write(&csv, "label_id,centroid_y,centroid_x,area\n1,10,20,4.5\n").unwrap();
        assert!(read_object_cache(&cache, &csv, "cells".into()).is_err());
        assert_eq!(
            read_csv_table(&csv, "cells".into())
                .unwrap()
                .positions
                .len(),
            1
        );
    }

    #[test]
    fn csv_and_binary_cache_preserve_uint64_object_ids_exactly() {
        let root = tempfile::tempdir().unwrap();
        let csv = root.path().join("table.csv");
        fs::write(
            &csv,
            "label_id,x,y,area\n18446744073709551614,20,10,4.5\n9007199254740993,21,11,8.5\n",
        )
        .unwrap();
        let first = read_csv_table(&csv, "large".into()).unwrap();
        assert_eq!(
            first.ids.as_deref(),
            Some(&[18_446_744_073_709_551_614, 9_007_199_254_740_993][..])
        );
        let cached = read_csv_table(&csv, "large".into()).unwrap();
        assert_eq!(cached.ids, first.ids);
        assert_eq!(cached.rows_by_id[&9_007_199_254_740_993], 1);
    }

    #[test]
    fn source_toggle_and_delete_columns_are_defaults_overridden_by_review_state() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("tables/cells")).unwrap();
        fs::write(
            root.path().join("tables/cells/table.csv"),
            "id,x,y,toggled,deleted\n1,0,0,0,0\n2,1,1,1,1\n3,2,2,1,0\n",
        )
        .unwrap();
        let store = FeatureStore::default();
        let summary = store.review_summary(root.path(), "cells").unwrap();
        assert_eq!((summary.total, summary.toggled, summary.deleted), (3, 1, 1));
        let visible = store
            .query_objects_filtered(
                root.path(),
                "cells",
                [-1.0, 3.0, -1.0, 3.0, -1.0, 1.0],
                10,
                true,
                None,
                true,
                None,
            )
            .unwrap();
        assert_eq!(
            visible
                .points
                .iter()
                .map(|point| point.id)
                .collect::<Vec<_>>(),
            vec![Some(3)]
        );
        let included = store
            .mutate_review(
                root.path(),
                "cells",
                ReviewMutation {
                    expected_revision: 0,
                    ids: vec![1],
                    entities: Vec::new(),
                    operation: ReviewOperation::Include,
                },
            )
            .unwrap();
        assert_eq!(included.toggled, 2);
        let restored = store
            .mutate_review(
                root.path(),
                "cells",
                ReviewMutation {
                    expected_revision: 1,
                    ids: vec![2],
                    entities: Vec::new(),
                    operation: ReviewOperation::Restore,
                },
            )
            .unwrap();
        assert_eq!((restored.toggled, restored.deleted), (3, 0));
        let reopened = FeatureStore::default()
            .review_summary(root.path(), "cells")
            .unwrap();
        assert_eq!((reopened.toggled, reopened.deleted), (3, 0));
    }

    #[test]
    fn decimation_is_quantized_nested_deterministic_and_unbiased() {
        assert_eq!(decimation_threshold(10, 10), None);
        assert_eq!(decimation_threshold(10, 0), Some(0));
        // Small changes in the total keep the threshold; larger budgets select supersets.
        assert_eq!(
            decimation_threshold(700_000, 250_000),
            decimation_threshold(701_000, 250_000)
        );
        let a = decimation_threshold(1_000_000, 100_000).unwrap();
        let b = decimation_threshold(1_000_000, 250_000).unwrap();
        assert!(a < b);
        let n = 500_000_u64;
        for budget in [1_000_usize, 100_000, 250_000] {
            let threshold = decimation_threshold(n as usize, budget).unwrap();
            let kept = (0..n)
                .filter(|id| splitmix64(*id) < threshold)
                .collect::<Vec<_>>();
            assert!(
                (kept.len() as f64) >= 0.8 * budget as f64
                    && (kept.len() as f64) <= 1.02 * budget as f64,
                "budget {budget} kept {}",
                kept.len()
            );
            // Identity order is unrelated to space: a position derived from the ID (a raster
            // over 1000 columns, rows following) keeps its mean and spread.
            let mean_x = kept.iter().map(|id| (id % 1000) as f64).sum::<f64>() / kept.len() as f64;
            let mean_y = kept.iter().map(|id| (id / 1000) as f64).sum::<f64>() / kept.len() as f64;
            assert!(
                (mean_x - 499.5).abs() < 20.0,
                "budget {budget}: mean x {mean_x}"
            );
            assert!(
                (mean_y - 249.5).abs() < 10.0,
                "budget {budget}: mean y {mean_y}"
            );
        }
    }

    fn marker_fixture(rows: usize) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("tables/cells")).unwrap();
        let mut csv = String::from("label_id,x,y,z,size,score\n");
        for row in 0..rows {
            let id = row as u64 * 3 + 11;
            csv.push_str(&format!(
                "{id},{},{},{}.25,{},{}\n",
                row % 40,
                (row / 40) % 25,
                row / 1000,
                1 + row % 8,
                row % 2
            ));
        }
        fs::write(root.path().join("tables/cells/table.csv"), csv).unwrap();
        root
    }

    fn overlay(name: &str) -> ObjectOverlayRequest {
        ObjectOverlayRequest {
            name: name.into(),
            color: [10, 20, 30],
            opacity: 1.0,
            bounds: [-1.0, 1e9, -1.0, 1e9, -1.0, 1e9],
            toggled_only: false,
            selected_id: None,
            gate: None,
            color_by: None,
            color_range: None,
            size_by: None,
            radius_pixels: Some(2.5),
            t: None,
            categorical: false,
            trails: None,
        }
    }

    #[test]
    fn object_markers_cover_the_table_and_decimate_deterministically_to_the_budget() {
        let root = marker_fixture(3_000);
        let store = FeatureStore::default();
        let spacing = [0.5, 0.5, 2.0];
        let all = store
            .object_markers(root.path(), &[overlay("cells")], spacing, 10_000)
            .unwrap();
        assert_eq!(all.layers[0].total, 3_000);
        assert_eq!(all.points.len(), 3_000);
        // Full float Z, scaled by spacing into Palace-local ZYX.
        let first = all.points[0];
        assert_eq!(first.position_zyx, [0.25 * 2.0, 0.0, 0.0]);
        assert_eq!((first.radius_world, first.radius_pixels), (0.0, 2.5));
        assert_eq!(first.rgba, [10, 20, 30, 255]);

        let sampled = store
            .object_markers(root.path(), &[overlay("cells")], spacing, 300)
            .unwrap();
        assert_eq!(sampled.layers[0].total, 3_000);
        assert!(
            (240..=300).contains(&sampled.points.len()),
            "{}",
            sampled.points.len()
        );
        assert_eq!(sampled.layers[0].shown as usize, sampled.points.len());
        let again = store
            .object_markers(root.path(), &[overlay("cells")], spacing, 300)
            .unwrap();
        assert_eq!(sampled, again);
        // Unbiased in Z: the table's planes 0..=2 each hold a third of the rows.
        let low = sampled
            .points
            .iter()
            .filter(|point| point.position_zyx[0] < 2.0)
            .count() as f64;
        assert!((low / sampled.points.len() as f64 - 1.0 / 3.0).abs() < 0.1);

        // A gate narrows the population before decimation; size_by turns voxel counts into
        // physical sphere radii.
        let mut gated = overlay("cells");
        gated.gate = Some(r#"{"all":[{"range":{"column":"score","min":0.5,"max":1.5}}]}"#.into());
        gated.size_by = Some(1); // columns: label_id, size, score (coordinates excluded)
        let gated = store
            .object_markers(root.path(), &[gated], spacing, 10_000)
            .unwrap();
        assert_eq!(gated.layers[0].total, 1_500);
        // Odd rows pass the gate; their sizes are 2, 4, 6 and 8 voxels.
        let voxel = 0.5 * 0.5 * 2.0;
        let radius =
            |count: f64| (3.0 * count * voxel / (4.0 * std::f64::consts::PI)).cbrt() as f32;
        for point in &gated.points {
            assert!(
                [2.0, 4.0, 6.0, 8.0]
                    .iter()
                    .any(|count| (point.radius_world - radius(*count)).abs() < 1e-6),
                "{}",
                point.radius_world
            );
            assert!(point.radius_pixels <= 1.0);
        }
    }

    #[test]
    fn object_markers_can_isolate_one_typed_identity_before_decimation() {
        let root = marker_fixture(3_000);
        let store = FeatureStore::default();
        let mut request = overlay("cells");
        // marker_fixture assigns row 123 the stable identity 123 * 3 + 11.
        request.selected_id = Some(380);
        let selected = store
            .object_markers(root.path(), &[request], [1.0; 3], 1)
            .unwrap();
        assert_eq!(selected.layers[0].total, 1);
        assert_eq!(selected.points.len(), 1);
        assert_eq!(selected.points[0].position_zyx, [0.25, 3.0, 3.0]);
    }

    #[test]
    fn selected_label_surface_uses_the_segment_map_and_physical_coordinates() {
        let root = segment_map_fixture(true);
        let store = FeatureStore::default();
        let manifest = store.manifest(root.path()).unwrap();
        let identities = manifest.labels[0].identity_graph.as_ref().unwrap();
        let path = IdentityGraph::new(identities.clone())
            .unwrap()
            .path(
                &identities.stored_domain,
                &identities.default_display_domain,
            )
            .unwrap();
        assert_eq!(path.relations.len(), 1);
        assert_eq!(
            identities.relations[path.relations[0]].kind,
            RelationKind::Partition
        );
        let selected = store
            .scene_markers(
                root.path(),
                &[],
                &[SelectedLabel3dRequest {
                    name: "frag".into(),
                    all: false,
                    selections: vec![
                        newvolim_protocol::SelectedLabel3dSelection {
                            id: 10,
                            entity: None,
                            color: None,
                            identity_generation: None,
                        },
                        newvolim_protocol::SelectedLabel3dSelection {
                            id: 20,
                            entity: None,
                            color: Some([1, 2, 3]),
                            identity_generation: None,
                        },
                    ],
                    color_domain: None,
                    shaded: false,
                    opacity: 220.0 / 255.0,
                    surface_only: true,
                    exclude_volume_boundary: false,
                    t: 0,
                    segment_map_revision: Some(0),
                }],
                [2.0, 3.0, 5.0],
                50_000,
            )
            .unwrap();
        // Segments 10 and 20 share one categorical volume, rather than scanning and ray casting
        // the label volume once per selected identity. Segment 10 is fragments 1+2 (18 voxels)
        // and segment 20 is fragment 3 (3 voxels).
        assert!(selected.points.is_empty());
        assert_eq!(selected.masks.len(), 1);
        let mask = &selected.masks[0];
        assert_eq!(
            &mask.rgba[..3],
            &hashed_domain_color(&identities.default_display_domain, 10)[..3],
            "the default 3D mask colour matches the label identity colour"
        );
        assert_eq!(mask.dimensions_xyz, [6, 4, 1]);
        assert_eq!(mask.voxel_size_xyz, [2.0, 3.0, 5.0]);
        assert_eq!(
            mask.palette_indices
                .iter()
                .filter(|index| **index != 0)
                .count(),
            21
        );
        assert_eq!(mask.palette.len(), 2);
        assert_eq!(mask.palette[1], [1, 2, 3, 220]);
        assert_eq!(mask.rgba[3], 220);
        assert!(mask.surface_only);
        assert!(!mask.shaded);

        let all = store
            .scene_markers(
                root.path(),
                &[],
                &[SelectedLabel3dRequest {
                    name: "frag".into(),
                    all: true,
                    selections: Vec::new(),
                    color_domain: None,
                    shaded: true,
                    opacity: 0.65,
                    surface_only: false,
                    exclude_volume_boundary: false,
                    t: 0,
                    segment_map_revision: Some(0),
                }],
                [2.0, 3.0, 5.0],
                50_000,
            )
            .unwrap();
        assert_eq!(all.masks.len(), 1);
        assert!(!all.masks[0].palette.is_empty());
        assert!(all.masks[0].palette_indices.iter().any(|index| *index != 0));
        assert_eq!(all.masks[0].palette[0][3], 166);

        let shaded = store
            .scene_markers(
                root.path(),
                &[],
                &[SelectedLabel3dRequest {
                    name: "frag".into(),
                    all: false,
                    selections: vec![
                        newvolim_protocol::SelectedLabel3dSelection {
                            id: 10,
                            entity: None,
                            color: Some([0, 229, 255]),
                            identity_generation: None,
                        },
                        newvolim_protocol::SelectedLabel3dSelection {
                            id: 20,
                            entity: None,
                            color: Some([1, 2, 3]),
                            identity_generation: None,
                        },
                    ],
                    color_domain: None,
                    shaded: true,
                    opacity: 220.0 / 255.0,
                    surface_only: true,
                    exclude_volume_boundary: false,
                    t: 0,
                    segment_map_revision: Some(0),
                }],
                [2.0, 3.0, 5.0],
                50_000,
            )
            .unwrap();
        assert_eq!(shaded.masks[0].palette_indices, mask.palette_indices);
        assert!(shaded.masks[0].shaded);
    }

    #[test]
    fn physical_coordinate_tables_are_converted_to_level_zero_voxels() {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("zarr.json"),
            r#"{"zarr_format":3,"node_type":"group","attributes":{"ome":{"version":"0.5","multiscales":[{"axes":[{"name":"z","type":"space","unit":"micrometer"},{"name":"y","type":"space","unit":"micrometer"},{"name":"x","type":"space","unit":"micrometer"}],"datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":[2.0,0.5,0.25]},{"type":"translation","translation":[10.0,0.0,1.0]}]}]}]}}}"#,
        )
        .unwrap();
        for (name, header, row) in [
            ("vox", "label_id,x,y,z", "1,8,6,3"),
            ("um", "label_id,x_um,y_um,z_um", "1,3,3,16"),
            (
                "unrecognized",
                "label_id,centroid_x_micrometer,y,z",
                "1,3,6,3",
            ),
        ] {
            fs::create_dir_all(root.path().join("tables").join(name)).unwrap();
            fs::write(
                root.path().join("tables").join(name).join("table.csv"),
                format!("{header}\n{row}\n"),
            )
            .unwrap();
        }
        let store = FeatureStore::default();
        let point = |name: &str| {
            let result = store
                .query_objects(root.path(), name, [-1e9, 1e9, -1e9, 1e9, -1e9, 1e9], 10)
                .unwrap();
            let p = &result.points[0];
            [p.x, p.y, p.z]
        };
        // Voxel tables are untouched.
        assert_eq!(point("vox"), [8.0, 6.0, 3.0]);
        // (3 µm − 1) / 0.25 = 8, (3 − 0) / 0.5 = 6, (16 − 10) / 2 = 3.
        assert_eq!(point("um"), [8.0, 6.0, 3.0]);
        assert_eq!(
            physical_column_unit("centroid_x_micrometer"),
            Some("micrometer")
        );
        assert_eq!(physical_column_unit("x"), None);
        assert_eq!(length_unit_meters("µm"), Some(1e-6));
        assert_eq!(length_unit_meters("nanometer"), Some(1e-9));
        assert_eq!(length_unit_meters("count"), None);
        // A table whose x column is not a recognized coordinate name is not an object table.
        assert!(store
            .manifest(root.path())
            .unwrap()
            .objects
            .iter()
            .all(|table| table.name != "unrecognized"));
    }
}
