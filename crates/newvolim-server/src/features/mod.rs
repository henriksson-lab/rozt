//! Dataset-local label images, object tables, and atlas metadata.
//!
//! The image renderer treats intensities as floats. Labels deliberately use a separate path so
//! an id above 2^24 is never rounded on its way to picking, outlining, or an atlas lookup.

use std::hash::Hash;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use fs2::FileExt;
use newvolim_io::{read_array_info, ArrayInfo, LocalArrayReader};
use newvolim_protocol::{
    DaughterOutcome, DivisionAnnotation, DivisionOutcome, LineageAnnotationMutation,
    LineageAnnotationOperation, LineageAnnotationSnapshot, LineagePropertyTarget,
    ObjectOverlayRequest, OrthogonalPlane, ReviewMutation, ReviewOperation, SelectedLabel3dRequest,
    TrackingEditRequest, TrackingEditResponse,
};
pub use newvolim_protocol::{
    ExportPopulation, ExportRequest, FeatureManifest, GateClause, GateDefinition,
    GateEvaluateRequest, GateEvaluateResponse, GatePlotRequest, GatePlotResponse,
    GateReviewMutation, GateReviewOperation, HistogramBin, LabelInspection, LabelSummary,
    MeasurementSummary, ObjectColumn, ObjectPoint, ObjectQueryResult, ObjectSummary, RegionCount,
    ReviewSummary, ScatterPoint, SegmentationSummary, TrashEntry, TypedPopulation,
};
#[cfg(test)]
use newvolim_protocol::{FrameGate, GatePlotKind, PolygonGate, RangeGate, TrackGate};
use newvolim_residency::points::{
    MarkerLayerStats, MarkerPoint, MarkerSegment, MarkerSet, MaskVolume,
};
use ngff_label_map::{
    DomainId, EntityKey, Error as IdentityError, IdScope, IdentityGraph, IdentityResolver,
    LoadedSegmentMap, RelationDescriptor, RelationKind, RelationPath, ScopedId, ScopedRelation,
    TrackingIdentityState,
};
use ngff_object_table::{DType as NativeDType, TableReader as NativeTableReader};
use serde::{Deserialize, Serialize};

mod dense_label_edits;
mod measured_features;
pub use measured_features::FeatureSeries;
pub use newvolim_protocol::FeatureMetadata;
mod overlay_loader;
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

#[cfg(test)]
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

#[cfg(test)]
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
    policy: newvolim_cache::BoundedCachePolicy<K>,
}

impl<K: Clone + Eq + Hash, V> BoundedLru<K, V> {
    fn new(capacity: usize) -> Self {
        assert!(capacity > 0);
        Self {
            entries: HashMap::new(),
            policy: newvolim_cache::BoundedCachePolicy::new(capacity),
        }
    }

    fn get_cloned(&mut self, key: &K) -> Option<V>
    where
        V: Clone,
    {
        let value = self.entries.get(key).cloned()?;
        self.policy.touch(key);
        Some(value)
    }

    fn insert(&mut self, key: K, value: V) {
        let evicted = self.policy.preload(key.clone(), 1);
        self.entries.insert(key, value);
        for key in evicted {
            self.entries.remove(&key);
        }
    }

    fn remove(&mut self, key: &K) {
        self.entries.remove(key);
        self.policy.remove(key);
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.policy.clear();
    }

    fn retain(&mut self, mut keep: impl FnMut(&K) -> bool) {
        let removed = self.policy.retain(|key| keep(key));
        for key in removed {
            self.entries.remove(&key);
        }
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
            content_revision: String::new(),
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

mod discovery;
use discovery::{hashed_color, read_label_plane_region};
mod object_io;
#[cfg(test)]
use object_io::read_csv_table_with_identity;
#[cfg(test)]
use object_io::read_object_cache;
use object_io::table_region;
pub use object_io::trail_event_color;

#[cfg(test)]
fn read_csv_table(path: &Path, name: String) -> Result<ObjectTable, String> {
    read_csv_table_with_identity(path, name, None)
}

const OBJECT_CACHE_MAGIC: &[u8; 8] = b"ROZTOBJ3";

#[cfg(test)]
mod tests;
