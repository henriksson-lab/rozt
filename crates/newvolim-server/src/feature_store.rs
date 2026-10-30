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
pub use measured_features::{FeatureMetadata, FeatureSeries};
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

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FeatureManifest {
    pub labels: Vec<LabelSummary>,
    pub objects: Vec<ObjectSummary>,
    pub tables: Vec<MeasurementSummary>,
    pub segmentations: Vec<SegmentationSummary>,
    /// Tracking results over the object tables, by detections table.
    pub tracking: Vec<crate::tracking::TrackingSummary>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SegmentationSummary {
    pub name: String,
    pub label: Option<String>,
    pub objects: Option<String>,
    pub reviewable: bool,
    pub identity_column: Option<String>,
    pub label_identity: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrashEntry {
    pub id: String,
    pub name: String,
    pub labels: bool,
    pub objects: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object_name: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LabelSummary {
    pub name: String,
    pub shape_xyz: [u32; 3],
    pub levels: Vec<[u32; 3]>,
    pub has_color_table: bool,
    /// Extent of the label's `t` axis; 1 when it has none.
    pub timepoints: u32,
    /// The label declares a fragment -> segment map (`attributes.segment_map`); tiles and
    /// inspection then show segment ids.
    pub has_segment_map: bool,
    /// The label declares a supervoxel region graph (`attributes.region_graph`), so segments
    /// can be split along their weakest membrane.
    pub has_region_graph: bool,
    /// Typed identity domains and transforms used by rendering, selection and review.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identity_graph: Option<IdentityGraphMetadata>,
    /// Exact relation revisions for each reachable render domain. Clients put the selected
    /// token in tile requests, so immutable browser URLs cannot return an older identity view.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub identity_generations: BTreeMap<DomainId, Generation>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectSummary {
    pub name: String,
    pub count: usize,
    pub has_z: bool,
    pub columns: Vec<ObjectColumn>,
    pub identity_column: Option<String>,
    /// Typed identity owned by each row, when declared by the table writer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identity_domain: Option<DomainId>,
    /// Column whose value is each row's timepoint, when the table is timed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_column: Option<String>,
    /// One past the largest timepoint, when the table is timed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timepoints: Option<u32>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectColumn {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub feature: Option<FeatureMetadata>,
    pub name: String,
    pub numeric: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range: Option<[f64; 2]>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MeasurementSummary {
    pub name: String,
    pub count: usize,
    pub region: Option<String>,
    pub columns: Vec<ObjectColumn>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectPoint {
    pub row: usize,
    pub id: Option<u64>,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub values: Vec<Option<f64>>,
    pub toggled: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectQueryResult {
    pub points: Vec<ObjectPoint>,
    pub total: usize,
    /// Retained for older pages; the query now always returns a (possibly decimated) subset.
    pub too_dense: bool,
    /// `points` is a deterministic, unbiased subset of the `total` matching objects.
    pub decimated: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LabelInspection {
    /// The id as drawn: the segment id when the label has a segment map, else the stored id.
    pub id: u64,
    /// The stored (fragment) id, present when a segment map translated it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fragment: Option<u64>,
    /// Revision of the segment map that translated it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub segment_map_revision: Option<u64>,
    /// Stored raster identity and displayed identity are explicit so equal numbers in different
    /// domains cannot be confused.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stored_entity: Option<EntityKey>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_entity: Option<EntityKey>,
    /// Reachable identities keyed by semantic role, such as `track` and `lineage`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub related_entities: BTreeMap<String, EntityKey>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acronym: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RegionCount {
    pub id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acronym: Option<String>,
    pub count: usize,
}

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

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewSummary {
    pub revision: u64,
    pub total: usize,
    pub toggled: usize,
    pub deleted: usize,
    pub reviewable: bool,
    pub recently_deleted: Vec<u64>,
    pub can_undo: bool,
    pub total_known: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub domain: Option<DomainId>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct GateDefinition {
    #[serde(default)]
    pub all: Vec<GateClause>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(untagged)]
pub enum GateClause {
    Range {
        range: RangeGate,
    },
    Polygon {
        polygon: PolygonGate,
    },
    /// Rows of one timepoint: the "current frame" scope of gating, review and export.
    Frame {
        frame: FrameGate,
    },
    /// Rows whose whole track passes: a statistic of `column` over each track's detections.
    Track {
        track: TrackGate,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct TrackGate {
    #[serde(default)]
    pub column: String,
    pub stat: crate::tracking::TrackStat,
    pub min: f64,
    pub max: f64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct FrameGate {
    pub t: u32,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct RangeGate {
    pub column: String,
    pub min: f64,
    pub max: f64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PolygonGate {
    pub x: String,
    pub y: String,
    pub vertices: Vec<[f64; 2]>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GateReviewOperation {
    Replace,
    Include,
    Exclude,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GateReviewMutation {
    pub expected_revision: u64,
    #[serde(default)]
    pub gate: Option<GateDefinition>,
    #[serde(default)]
    pub gate_token: Option<String>,
    pub operation: GateReviewOperation,
}

#[derive(Clone, Debug, Deserialize)]
pub struct GateEvaluateRequest {
    pub gate: GateDefinition,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GateEvaluateResponse {
    pub matching: usize,
    pub changed_if_replaced: usize,
    pub gate_token: String,
    pub review_revision: u64,
    pub expires_in_seconds: u64,
    pub population: TypedPopulation,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TypedPopulation {
    pub domain: DomainId,
    pub generation: ngff_label_map::Generation,
    pub count: usize,
    /// The server-side set is addressed by the same short-lived token as the gate evaluation.
    pub token: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportRequest {
    pub population: ExportPopulation,
    #[serde(default)]
    pub gate: Option<GateDefinition>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExportPopulation {
    All,
    Toggled,
    Gated,
    Deleted,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatePlotRequest {
    pub kind: GatePlotKind,
    pub x: String,
    pub y: Option<String>,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub x_range: Option<[f64; 2]>,
    #[serde(default = "default_gate_bins")]
    pub bins: usize,
    #[serde(default)]
    pub gate: GateDefinition,
}

fn default_gate_bins() -> usize {
    64
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GatePlotKind {
    Histogram,
    Scatter,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistogramBin {
    pub min: f64,
    pub max: f64,
    pub count: usize,
    pub gated: usize,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScatterPoint {
    pub id: u64,
    pub x: f64,
    pub y: f64,
    pub centroid: [f64; 3],
    pub toggled: bool,
    pub gated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color_value: Option<f64>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GatePlotResponse {
    pub total: usize,
    pub matching: usize,
    pub missing: usize,
    pub mean: Option<f64>,
    pub x_range: [f64; 2],
    pub y_range: Option<[f64; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color_range: Option<[f64; 2]>,
    pub histogram: Vec<HistogramBin>,
    pub points: Vec<ScatterPoint>,
    pub density_size: Option<[usize; 2]>,
    pub density: Vec<u32>,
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

#[derive(Clone)]
pub struct FeatureStore {
    /// Complete parsed object/measurement tables can be hundreds of MiB per dataset. Retain a
    /// modest active working set rather than every dataset visited since server start.
    datasets: Arc<Mutex<BoundedLru<PathBuf, DatasetFeatureSlot>>>,
    reviews: Arc<Mutex<HashMap<(PathBuf, String), ReviewDisk>>>,
    lineage_annotations: Arc<Mutex<HashMap<(PathBuf, String), LineageAnnotationSnapshot>>>,
    gates: Arc<Mutex<HashMap<String, EvaluatedGate>>>,
    /// Parsed array metadata and codec pipelines for interactive label tiles. The old free
    /// helper reopened the same Zarr array for every 512-pixel tile.
    label_arrays: Arc<Mutex<BoundedLru<(PathBuf, String), Arc<CachedLabelArray>>>>,
    state_root: Option<Arc<PathBuf>>,
    /// The last 3D marker set per dataset, keyed by everything it was built from: a camera
    /// move re-renders with the same overlays, so only the first frame pays for the build.
    markers: Arc<Mutex<BoundedLru<PathBuf, (String, Arc<MarkerSet>)>>>,
    /// Loaded segment maps, refreshed from disk on use.
    segment_maps: segment_map::SegmentMapCache,
    /// Region graphs of label layers, loaded once (they can be gigabytes) and kept.
    region_graphs: segment_map::RegionGraphCache,
    /// Sparse level-zero corrections for ordinary dense label images.
    dense_label_edits: dense_label_edits::DenseLabelEdits,
}

impl Default for FeatureStore {
    fn default() -> Self {
        Self {
            datasets: Arc::new(Mutex::new(BoundedLru::new(8))),
            reviews: Arc::default(),
            lineage_annotations: Arc::default(),
            gates: Arc::default(),
            label_arrays: Arc::new(Mutex::new(BoundedLru::new(128))),
            state_root: None,
            markers: Arc::new(Mutex::new(BoundedLru::new(8))),
            segment_maps: Default::default(),
            region_graphs: Default::default(),
            dense_label_edits: Default::default(),
        }
    }
}

impl FeatureStore {
    pub fn invalidate_discovery(&self) -> Result<(), String> {
        self.datasets
            .lock()
            .map_err(|_| "feature cache lock was poisoned")?
            .clear();
        self.markers
            .lock()
            .map_err(|_| "marker cache lock was poisoned")?
            .clear();
        self.gates
            .lock()
            .map_err(|_| "gate cache lock was poisoned")?
            .clear();
        self.label_arrays
            .lock()
            .map_err(|_| "label array cache lock was poisoned")?
            .clear();
        self.segment_maps.clear()?;
        Ok(())
    }

    /// Invalidate only datasets whose catalog identity or feature root changed. An ordinary
    /// no-change rescan must not evict gigabyte-scale tables, marker sets, or label readers for
    /// unrelated open images.
    pub fn invalidate_roots(&self, roots: &HashSet<PathBuf>) -> Result<(), String> {
        if roots.is_empty() {
            return Ok(());
        }
        self.datasets
            .lock()
            .map_err(|_| "feature cache lock was poisoned")?
            .retain(|root| !roots.contains(root));
        self.markers
            .lock()
            .map_err(|_| "marker cache lock was poisoned")?
            .retain(|root| !roots.contains(root));
        self.gates
            .lock()
            .map_err(|_| "gate cache lock was poisoned")?
            .retain(|_, gate| !roots.contains(&gate.dataset));
        self.label_arrays
            .lock()
            .map_err(|_| "label array cache lock was poisoned")?
            .retain(|(root, _)| !roots.contains(root));
        self.segment_maps.remove_roots(roots)?;
        self.region_graphs.remove_roots(roots)?;
        Ok(())
    }

    /// The 3D markers of every requested object overlay.
    ///
    /// Every object matching an overlay's bounds, review mode and gate counts towards its total.
    /// When the overlays together match more than `budget` objects, one keep fraction shared by
    /// all overlays selects the objects whose identity hash falls below it (see
    /// [`decimation_threshold`]): an unbiased, deterministic subset that is stable from frame to
    /// frame and nested as filters narrow. Positions are full-precision level-zero voxels scaled
    /// by `spacing_xyz` into the camera's local physical ZYX frame.
    pub fn object_markers(
        &self,
        root: &Path,
        requests: &[ObjectOverlayRequest],
        spacing_xyz: [f64; 3],
        budget: usize,
    ) -> Result<Arc<MarkerSet>, String> {
        self.scene_markers(root, requests, &[], spacing_xyz, budget)
    }

    /// The requested object markers and voxel volumes of selected label masks.
    ///
    /// Selected labels are packed as bit volumes from the finest bounded pyramid level. Camera
    /// moves then ray cast the cached occupancy without rereading or expanding it into markers.
    pub fn scene_markers(
        &self,
        root: &Path,
        requests: &[ObjectOverlayRequest],
        selected_labels: &[SelectedLabel3dRequest],
        spacing_xyz: [f64; 3],
        budget: usize,
    ) -> Result<Arc<MarkerSet>, String> {
        if selected_labels.len() > 4 {
            return Err("at most four bounded categorical label previews per source".into());
        }
        let data = self.dataset(root)?;
        // Everything the set depends on: the discovered tables (a rediscovery replaces the
        // Arc), each table's review revision, the requests, spacing and budget.
        let mut key = format!(
            "{:p}|{budget}|{:?}|{}",
            Arc::as_ptr(&data),
            spacing_xyz.map(f64::to_bits),
            serde_json::to_string(&(requests, selected_labels))
                .map_err(|error| error.to_string())?
        );
        for request in requests {
            let table = Self::table(&data, &request.name)?;
            key.push_str(&format!("|{}", self.review(root, table)?.revision));
        }
        if let Some((cached_key, set)) = self
            .markers
            .lock()
            .map_err(|_| "marker cache lock was poisoned")?
            .get_cloned(&root.to_owned())
        {
            if cached_key == key {
                return Ok(set);
            }
        }
        let mut set = MarkerSet::default();
        for request in selected_labels {
            self.push_selected_label_volume(root, &data, request, spacing_xyz, &mut set)?;
        }
        let mut objects = self.build_object_markers(root, &data, requests, spacing_xyz, budget)?;
        set.layers.append(&mut objects.layers);
        set.points.append(&mut objects.points);
        set.segments.append(&mut objects.segments);
        set.masks.append(&mut objects.masks);
        let set = Arc::new(set);
        self.markers
            .lock()
            .map_err(|_| "marker cache lock was poisoned")?
            .insert(root.to_owned(), (key, set.clone()));
        Ok(set)
    }

    fn push_selected_label_volume(
        &self,
        root: &Path,
        data: &DatasetFeatures,
        request: &SelectedLabel3dRequest,
        spacing_xyz: [f64; 3],
        set: &mut MarkerSet,
    ) -> Result<(), String> {
        const MAX_SCAN_VOXELS: u64 = 16 * 1024 * 1024;
        if !request.all && request.selections.is_empty() {
            return Ok(());
        }
        Self::validate_feature_name(&request.name)?;
        let label = data
            .labels
            .iter()
            .find(|label| label.name == request.name)
            .ok_or_else(|| format!("unknown label layer {}", request.name))?;
        let resolver = LabelIdentityResolver {
            store: self,
            root,
            data,
            label,
        };
        let metadata = resolver.graph().metadata();
        let display_domain = &metadata.default_display_domain;
        let color_domain = request.color_domain.as_ref().unwrap_or(display_domain);
        resolver
            .graph()
            .path(display_domain, color_domain)
            .map_err(|error| error.to_string())?;
        let alpha = (request.opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
        let mut stored_to_palette = HashMap::<u64, u32>::new();
        let mut display_to_palette = HashMap::<u64, u32>::new();
        let mut palette = Vec::<[u8; 4]>::with_capacity(request.selections.len());
        for selection in &request.selections {
            if selection.id == 0 && selection.entity.is_none() {
                continue;
            }
            let target = selection.entity.clone().unwrap_or_else(|| EntityKey {
                domain: metadata.default_display_domain.clone(),
                id: match metadata.domains[&metadata.default_display_domain].scope {
                    IdScope::Dataset => ScopedId::dataset(selection.id),
                    IdScope::Timepoint => ScopedId::at_time(request.t, selection.id),
                },
            });
            let surface_color = if let Some(color) = selection.color {
                color
            } else {
                let display = if &target.domain == display_domain {
                    Some(target.clone())
                } else {
                    resolver
                        .resolve(target.clone(), display_domain)
                        .map_err(|error| error.to_string())?
                };
                display
                    .and_then(|display| {
                        let display_id = display.id.local_id;
                        if color_domain == display_domain {
                            return Some(label.colors.get(&display_id).copied().unwrap_or_else(
                                || hashed_domain_color(display_domain, display_id),
                            ));
                        }
                        resolver
                            .resolve(display, color_domain)
                            .ok()
                            .flatten()
                            .map(|colored| hashed_domain_color(color_domain, colored.id.local_id))
                    })
                    .unwrap_or_else(|| hashed_domain_color(display_domain, selection.id))[..3]
                    .try_into()
                    .expect("an RGBA label colour has three RGB components")
            };
            let members = resolver
                .members(target, &metadata.stored_domain)
                .map_err(|error| error.to_string())?;
            if let Some(expected) = &selection.identity_generation {
                if expected != &members.generation {
                    return Err(format!(
                        "selected label identity generation changed: supplied {}, current {}",
                        serde_json::to_string(expected).unwrap_or_default(),
                        serde_json::to_string(&members.generation).unwrap_or_default()
                    ));
                }
            }
            let palette_index =
                u32::try_from(palette.len() + 1).map_err(|_| "label palette exceeds u32")?;
            palette.push([surface_color[0], surface_color[1], surface_color[2], alpha]);
            for member in members.members {
                if member.id.timepoint.is_none_or(|time| time == request.t) {
                    // Overlapping typed identities use the first selected identity's colour.
                    stored_to_palette
                        .entry(member.id.local_id)
                        .or_insert(palette_index);
                }
            }
        }
        if !request.all && stored_to_palette.is_empty() {
            return Ok(());
        }
        let level = label
            .levels
            .iter()
            .position(|shape| {
                shape
                    .iter()
                    .try_fold(1_u64, |total, extent| total.checked_mul(u64::from(*extent)))
                    .is_some_and(|total| total <= MAX_SCAN_VOXELS)
            })
            .ok_or("selected label preview exceeds the sixteen-million-voxel budget even at the coarsest level; build a label pyramid")?;
        let shape = label.levels[level];
        let plane_len = (shape[0] as usize)
            .checked_mul(shape[1] as usize)
            .ok_or("selected label plane is too large")?;
        let volume_len = plane_len
            .checked_mul(shape[2] as usize)
            .ok_or("selected label volume is too large")?;
        let mut palette_indices = vec![0_u32; volume_len];
        let mut occupied_min_xyz = shape;
        let mut occupied_max_xyz = [0_u32; 3];
        for z in 0..shape[2] {
            let (mut ids, width, height) =
                self.read_label_region(label, level, 0, 0, shape[0], shape[1], z, request.t)?;
            if width != shape[0] || height != shape[1] || ids.len() != plane_len {
                return Err("selected label plane has an unexpected shape".into());
            }
            if label.segment_map.is_none() && label.region_graph.is_none() {
                self.dense_label_edits.apply_plane(
                    self,
                    root,
                    label,
                    OrthogonalPlane::Xy,
                    level,
                    [0, 0],
                    [shape[0], shape[1]],
                    z,
                    request.t,
                    &mut ids,
                )?;
            }
            // Resolve the complete plane against one refreshed segment-map snapshot. The old
            // per-new-ID path re-statted the map for every distinct supervoxel and could spend
            // minutes preparing an otherwise bounded 3-D preview.
            let display_ids = if request.all && &metadata.stored_domain != display_domain {
                let mut display = ids.clone();
                resolver.resolve_tile_ids(&mut display, display_domain, request.t)?;
                Some(display)
            } else {
                None
            };
            let start = z as usize * plane_len;
            for (offset, id) in ids.into_iter().enumerate() {
                let palette_index = if request.all && id != 0 {
                    if let Some(index) = stored_to_palette.get(&id) {
                        *index
                    } else {
                        let display_id = display_ids.as_ref().map_or(id, |display| display[offset]);
                        let index = if display_id != 0 {
                            if let Some(index) = display_to_palette.get(&display_id) {
                                *index
                            } else {
                                let color = if color_domain == display_domain {
                                    label.colors.get(&display_id).copied().unwrap_or_else(|| {
                                        hashed_domain_color(display_domain, display_id)
                                    })
                                } else {
                                    let display = EntityKey {
                                        domain: display_domain.clone(),
                                        id: match metadata.domains[display_domain].scope {
                                            IdScope::Dataset => ScopedId::dataset(display_id),
                                            IdScope::Timepoint => {
                                                ScopedId::at_time(request.t, display_id)
                                            }
                                        },
                                    };
                                    resolver
                                        .resolve(display.clone(), color_domain)
                                        .map_err(|error| error.to_string())?
                                        .map(|colored| {
                                            hashed_domain_color(color_domain, colored.id.local_id)
                                        })
                                        .unwrap_or_else(|| {
                                            hashed_domain_color(display_domain, display_id)
                                        })
                                };
                                let index = u32::try_from(palette.len() + 1)
                                    .map_err(|_| "label palette exceeds u32")?;
                                palette.push([color[0], color[1], color[2], alpha]);
                                display_to_palette.insert(display_id, index);
                                index
                            }
                        } else {
                            0
                        };
                        index
                    }
                } else {
                    stored_to_palette.get(&id).copied().unwrap_or(0)
                };
                if palette_index != 0 {
                    palette_indices[start + offset] = palette_index;
                    let xyz = [offset as u32 % shape[0], offset as u32 / shape[0], z];
                    for axis in 0..3 {
                        occupied_min_xyz[axis] = occupied_min_xyz[axis].min(xyz[axis]);
                        occupied_max_xyz[axis] = occupied_max_xyz[axis].max(xyz[axis] + 1);
                    }
                }
            }
        }
        let scale_xyz = [
            label.levels[0][0] as f64 / shape[0].max(1) as f64,
            label.levels[0][1] as f64 / shape[1].max(1) as f64,
            label.levels[0][2] as f64 / shape[2].max(1) as f64,
        ];
        set.masks.push(MaskVolume {
            cache_id: NEXT_MASK_CACHE_ID.fetch_add(1, Ordering::Relaxed).max(1),
            placement: newvolim_protocol::RigidPlacement::new(
                [0., 0., 0., 1.],
                std::array::from_fn(|d| -0.5 * scale_xyz[d] * spacing_xyz[d]),
            )?,
            dimensions_xyz: shape,
            occupied_min_xyz,
            occupied_max_xyz,
            voxel_size_xyz: std::array::from_fn(|axis| {
                (scale_xyz[axis] * spacing_xyz[axis]) as f32
            }),
            occupancy: Vec::new().into(),
            palette_indices: palette_indices.into(),
            rgba: palette.first().copied().unwrap_or([255, 255, 255, 220]),
            palette: palette.into(),
            shaded: request.shaded,
            surface_only: request.surface_only,
            exclude_volume_boundary: request.exclude_volume_boundary,
        });
        Ok(())
    }

    fn build_object_markers(
        &self,
        root: &Path,
        data: &DatasetFeatures,
        requests: &[ObjectOverlayRequest],
        spacing_xyz: [f64; 3],
        budget: usize,
    ) -> Result<MarkerSet, String> {
        let mut selections = Vec::with_capacity(requests.len());
        for request in requests {
            let table = Self::table(data, &request.name)?;
            let gate = request
                .gate
                .as_deref()
                .map(serde_json::from_str::<GateDefinition>)
                .transpose()
                .map_err(|error| format!("invalid object overlay gate: {error}"))?;
            let mut rows = self.matching_rows(
                root,
                table,
                request.bounds,
                request.toggled_only,
                gate.as_ref(),
                request.t,
            )?;
            if let Some(selected_id) = request.selected_id {
                match table.rows_by_id.get(&selected_id).copied() {
                    Some(selected_row) => rows.retain(|row| *row == selected_row),
                    None => rows.clear(),
                }
            }
            selections.push((table, rows));
        }
        let total: usize = selections.iter().map(|(_, rows)| rows.len()).sum();
        let threshold = decimation_threshold(total, budget);
        let voxel_volume = spacing_xyz[0] * spacing_xyz[1] * spacing_xyz[2];
        let mut set = MarkerSet::default();
        for ((table, rows), request) in selections.into_iter().zip(requests) {
            let opacity = request.opacity.clamp(0.0, 1.0);
            let color_values = request
                .color_by
                .and_then(|column| table.columns.get(column))
                .and_then(|(_, values)| values.as_numbers());
            let categorical_domain = request.color_by.and_then(|column| {
                let column_name = &table.columns.get(column)?.0;
                let tracking = table.tracking.as_ref()?;
                let role = if column_name == &tracking.track_column {
                    "track"
                } else if column_name == "lineage_id" {
                    "lineage"
                } else {
                    return None;
                };
                let label_name = tracking.label.as_deref()?;
                data.labels
                    .iter()
                    .find(|label| label.name == label_name)?
                    .identity_graph
                    .as_ref()?
                    .metadata()
                    .domains
                    .iter()
                    .find_map(|(domain, description)| {
                        (description.role == role).then_some(domain.clone())
                    })
            });
            let size_values = request
                .size_by
                .and_then(|column| table.columns.get(column))
                .and_then(|(_, values)| values.as_numbers());
            let radius_pixels = request
                .radius_pixels
                .filter(|radius| radius.is_finite() && *radius >= 0.0)
                .unwrap_or(3.0);
            let before = set.points.len();
            for &row in &rows {
                if threshold.is_some_and(|threshold| decimation_key(table, row) >= threshold) {
                    continue;
                }
                if set.points.len() >= budget {
                    break;
                }
                let categorical = request
                    .categorical
                    .then_some(color_values)
                    .flatten()
                    .map(|values| values[row])
                    .filter(|value| value.is_finite() && *value >= 0.0)
                    .map(|value| {
                        let [r, g, b, _] = categorical_domain.as_ref().map_or_else(
                            || hashed_color(value as u64),
                            |domain| hashed_domain_color(domain, value as u64),
                        );
                        [r, g, b]
                    });
                let color = categorical
                    .or_else(|| {
                        color_values
                            .and_then(|values| request.color_range.zip(Some(values[row])))
                            .filter(|(_, value)| value.is_finite())
                            .map(|([lo, hi], value)| {
                                object_measurement_color(if hi > lo {
                                    (value - lo) / (hi - lo)
                                } else {
                                    0.5
                                })
                            })
                    })
                    .unwrap_or(request.color);
                let radius_world = size_values
                    .map(|values| values[row])
                    .filter(|count| count.is_finite() && *count > 0.0)
                    .map(|count| (3.0 * count * voxel_volume / (4.0 * std::f64::consts::PI)).cbrt())
                    .unwrap_or(0.0);
                let [z, y, x] = table.positions[row];
                set.points.push(MarkerPoint {
                    position_zyx: [
                        (z * spacing_xyz[2]) as f32,
                        (y * spacing_xyz[1]) as f32,
                        (x * spacing_xyz[0]) as f32,
                    ],
                    radius_world: radius_world as f32,
                    radius_pixels: if size_values.is_some() {
                        radius_pixels.min(1.0)
                    } else {
                        radius_pixels
                    },
                    rgba: [
                        color[0],
                        color[1],
                        color[2],
                        (opacity * 255.0).round() as u8,
                    ],
                });
            }
            set.layers.push(MarkerLayerStats {
                total: rows.len() as u64,
                shown: (set.points.len() - before) as u64,
            });
        }
        for request in requests {
            if let (Some(trails), Some(t)) = (&request.trails, request.t) {
                self.push_trail_segments(root, request, trails, t, spacing_xyz, &mut set)?;
            }
        }
        Ok(set)
    }

    /// The trails of one tracking overlay as 3D segments, coloured like its categorical track
    /// markers and fading with distance in time from `t`, as the 2D overlay draws them.
    fn push_trail_segments(
        &self,
        root: &Path,
        request: &ObjectOverlayRequest,
        trails: &newvolim_protocol::TrailOverlay,
        t: u32,
        spacing_xyz: [f64; 3],
        set: &mut MarkerSet,
    ) -> Result<(), String> {
        let response = self.tracking_trails(
            root,
            &request.name,
            t,
            trails.back,
            trails.forward,
            request.bounds,
            trails.drift,
            trails.max_tracks as usize,
            trails.only.as_deref(),
            trails.any_time,
        )?;
        let window = f64::from(trails.back.max(trails.forward) + 1);
        let place = |p: &[f64; 4]| {
            [
                (p[1] * spacing_xyz[2]) as f32,
                (p[2] * spacing_xyz[1]) as f32,
                (p[3] * spacing_xyz[0]) as f32,
            ]
        };
        let fade = |times: &[f64]| {
            let distance = times
                .iter()
                .map(|time| (time - f64::from(t)).abs())
                .fold(0.0, f64::max);
            (1.0 - distance / window).clamp(0.15, 1.0)
        };
        let width_pixels = trails.width_pixels.clamp(0.5, 16.0);
        for segment in &response.segments {
            let [r, g, b, _] = hashed_color(segment.track);
            for pair in segment.points.windows(2) {
                let rgba = [
                    r,
                    g,
                    b,
                    (fade(&[pair[0][0], pair[1][0]])
                        * f64::from(request.opacity.clamp(0.0, 1.0))
                        * 255.0)
                        .round() as u8,
                ];
                // Gaps are dashed, as in 2D: an odd number of pieces, every other one drawn,
                // about two voxels each.
                let pieces = if segment.kind == Some(3) {
                    let length = ((pair[1][1] - pair[0][1]).powi(2)
                        + (pair[1][2] - pair[0][2]).powi(2)
                        + (pair[1][3] - pair[0][3]).powi(2))
                    .sqrt();
                    ((length / 2.0).round() as usize).clamp(3, 21) | 1
                } else {
                    1
                };
                let (from, to) = (place(&pair[0]), place(&pair[1]));
                let lerp = |f: f32| std::array::from_fn(|i| from[i] + (to[i] - from[i]) * f);
                for piece in (0..pieces).step_by(2) {
                    set.segments.push(MarkerSegment {
                        from_zyx: lerp(piece as f32 / pieces as f32),
                        to_zyx: lerp((piece + 1) as f32 / pieces as f32),
                        width_pixels,
                        rgba,
                    });
                }
            }
        }
        // Divisions and merges as fixed-size dots after the overlay's markers (they are not
        // counted in its marker stats).
        for event in &response.events {
            let [r, g, b] = trail_event_color(event.kind);
            set.points.push(MarkerPoint {
                position_zyx: place(&event.at),
                radius_world: 0.0,
                radius_pixels: (width_pixels * 2.5).max(4.0),
                rgba: [
                    r,
                    g,
                    b,
                    (fade(&[event.at[0]]) * f64::from(request.opacity.clamp(0.0, 1.0)) * 255.0)
                        .round() as u8,
                ],
            });
        }
        Ok(())
    }

    /// Rows of one table inside `bounds` that pass review mode and gate, in grid order. With
    /// `time` set, a timed table contributes only that timepoint's rows; a timeless table is
    /// unaffected.
    fn matching_rows(
        &self,
        root: &Path,
        table: &ObjectTable,
        bounds: [f64; 6],
        toggled_only: bool,
        gate: Option<&GateDefinition>,
        time: Option<u32>,
    ) -> Result<Vec<usize>, String> {
        let frame = time.zip(table.times.as_deref());
        let review = self.review(root, table)?;
        let gate = gate.map(|gate| Self::gate_mask(table, gate)).transpose()?;
        let mut rows = Vec::new();
        for row in table
            .grid
            .candidates(bounds[2], bounds[3], bounds[0], bounds[1])
            .map(|v| v as usize)
        {
            let p = &table.positions[row];
            if frame.is_some_and(|(t, times)| times[row] != t) {
                continue;
            }
            let (toggled, deleted) = logical_review_flags(table, &review, row);
            if deleted || (toggled_only && !toggled) || gate.as_ref().is_some_and(|mask| !mask[row])
            {
                continue;
            }
            if p[2] >= bounds[0]
                && p[2] <= bounds[1]
                && p[1] >= bounds[2]
                && p[1] <= bounds[3]
                && (!table.has_z || (p[0] >= bounds[4] && p[0] <= bounds[5]))
            {
                rows.push(row);
            }
        }
        Ok(rows)
    }

    fn label_review_name(name: &str) -> String {
        format!("label--{name}")
    }

    fn load_sparse_review(&self, root: &Path, name: &str) -> Result<ReviewDisk, String> {
        let directory = self.review_dir(root, name);
        if directory.join("zarr.json").is_file() {
            Self::read_review_zarr(&directory)
        } else {
            Ok(ReviewDisk::default())
        }
    }

    pub fn label_review_summary(&self, root: &Path, name: &str) -> Result<ReviewSummary, String> {
        Self::validate_feature_name(name)?;
        let data = self.dataset(root)?;
        if !data.labels.iter().any(|label| label.name == name) {
            return Err("unknown label layer".into());
        }
        let review = self.load_sparse_review(root, &Self::label_review_name(name))?;
        let deleted = review
            .states
            .values()
            .chain(review.scoped_states.values())
            .filter(|state| state.deleted == Some(true))
            .count();
        let recently_deleted = review
            .deleted_order
            .iter()
            .copied()
            .filter(|id| {
                review
                    .states
                    .get(id)
                    .is_some_and(|state| state.deleted == Some(true))
            })
            .take(20)
            .collect();
        Ok(ReviewSummary {
            revision: review.revision,
            total: 0,
            toggled: 0,
            deleted,
            reviewable: true,
            recently_deleted,
            can_undo: false,
            total_known: false,
            domain: review.domain.clone().or_else(|| {
                data.labels
                    .iter()
                    .find(|label| label.name == name)
                    .and_then(|label| label.identity_graph.as_ref())
                    .map(|graph| graph.metadata().default_display_domain.clone())
            }),
        })
    }

    pub fn label_review_item(
        &self,
        root: &Path,
        name: &str,
        id: u64,
    ) -> Result<serde_json::Value, String> {
        let review = self.load_sparse_review(root, &Self::label_review_name(name))?;
        let state = review.states.get(&id).copied().unwrap_or_default();
        Ok(
            serde_json::json!({"id": id, "toggled": state.toggled.unwrap_or(true), "deleted": state.deleted.unwrap_or(false), "revision": review.revision}),
        )
    }

    pub fn mutate_label_review(
        &self,
        root: &Path,
        name: &str,
        mutation: ReviewMutation,
    ) -> Result<ReviewSummary, String> {
        Self::validate_feature_name(name)?;
        if mutation.ids.iter().any(|id| *id == 0) {
            return Err("label ID zero is background".into());
        }
        let key = Self::label_review_name(name);
        let _lock = self.lock_review(root, &key)?;
        let current = self.load_sparse_review(root, &key)?;
        if current.revision != mutation.expected_revision {
            return Err(format!(
                "review revision conflict: expected {}, current {}",
                mutation.expected_revision, current.revision
            ));
        }
        let mut next = current;
        if matches!(mutation.operation, ReviewOperation::Undo) {
            return Err("there is no gate application to undo".into());
        }
        let label = self
            .dataset(root)?
            .labels
            .iter()
            .find(|label| label.name == name)
            .cloned()
            .ok_or("unknown label layer")?;
        let domain = label
            .identity_graph
            .as_ref()
            .expect("discovered labels have an identity graph")
            .metadata()
            .default_display_domain
            .clone();
        let scope = label.identity_graph.as_ref().unwrap().metadata().domains[&domain].scope;
        let ids: Vec<ScopedId> = if mutation.entities.is_empty() {
            if scope == IdScope::Timepoint && !mutation.ids.is_empty() {
                return Err(
                    "timepoint-scoped label reviews require typed entities with a timepoint".into(),
                );
            }
            mutation.ids.into_iter().map(ScopedId::dataset).collect()
        } else {
            mutation
                .entities
                .into_iter()
                .map(|entity| {
                    if entity.domain != domain {
                        return Err(format!(
                            "review entity domain {} does not match {}",
                            entity.domain, domain
                        ));
                    }
                    Ok(entity.id)
                })
                .collect::<Result<Vec<_>, String>>()?
        };
        next.domain = Some(domain);
        for id in ids {
            if id.local_id == 0 {
                return Err("label ID zero is background".into());
            }
            let state = if id.timepoint.is_some() {
                next.scoped_states.entry(id).or_default()
            } else {
                next.states.entry(id.local_id).or_default()
            };
            match mutation.operation {
                ReviewOperation::Include => state.toggled = Some(true),
                ReviewOperation::Exclude => state.toggled = Some(false),
                ReviewOperation::Delete => state.deleted = Some(true),
                ReviewOperation::Restore => state.deleted = Some(false),
                ReviewOperation::Undo => unreachable!(),
            }
            if matches!(mutation.operation, ReviewOperation::Delete) {
                next.deleted_order
                    .retain(|existing| *existing != id.local_id);
                next.deleted_order.insert(0, id.local_id);
            }
            if matches!(mutation.operation, ReviewOperation::Restore) {
                next.deleted_order
                    .retain(|existing| *existing != id.local_id);
            }
        }
        next.revision = next.revision.wrapping_add(1);
        self.write_review_zarr(root, &key, &next)?;
        self.label_review_summary(root, name)
    }
    pub fn with_state_root(state_root: Option<PathBuf>) -> Self {
        Self {
            state_root: state_root.map(Arc::new),
            ..Self::default()
        }
    }

    fn dataset(&self, root: &Path) -> Result<Arc<DatasetFeatures>, String> {
        let key = root.to_owned();
        let slot = {
            let mut datasets = self
                .datasets
                .lock()
                .map_err(|_| "feature cache lock was poisoned")?;
            if let Some(slot) = datasets.get_cloned(&key) {
                slot
            } else {
                let slot = Arc::new(Mutex::new(None));
                datasets.insert(key, slot.clone());
                slot
            }
        };
        // Discovery parses complete measurement tables. Serialize only callers for this exact
        // dataset; unrelated datasets continue on their own slots. The Arc snapshot remains
        // valid if its LRU entry is evicted while an in-flight request uses it.
        let mut state = slot
            .lock()
            .map_err(|_| "dataset feature slot was poisoned")?;
        if let Some(found) = state.as_ref() {
            return Ok(found.clone());
        }
        let mut loaded = discover(root)?;
        self.apply_tracking_identity_overlays(root, &mut loaded)?;
        let loaded = Arc::new(loaded);
        *state = Some(loaded.clone());
        Ok(loaded)
    }

    fn tracking_identity_path(&self, root: &Path, name: &str) -> PathBuf {
        self.state_dataset_dir(root)
            .map(|state| {
                state
                    .join("tracking")
                    .join(name)
                    .join("identity-state.json")
            })
            .unwrap_or_else(|| root.join("tracking").join(name).join("identity-state.json"))
    }

    fn source_tracking_identity_path(root: &Path, name: &str) -> PathBuf {
        root.join("tracking").join(name).join("identity-state.json")
    }

    fn apply_tracking_identity_overlays(
        &self,
        root: &Path,
        data: &mut DatasetFeatures,
    ) -> Result<(), String> {
        for set in &mut data.tracking {
            let sidecar = self.tracking_identity_path(root, &set.detections);
            let source = Self::source_tracking_identity_path(root, &set.detections);
            let path = if sidecar.is_file() { &sidecar } else { &source };
            if !path.is_file() {
                continue;
            }
            let state: TrackingIdentityState = serde_json::from_slice(
                &fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?,
            )
            .map_err(|error| format!("{}: {error}", path.display()))?;
            let table = data
                .objects
                .iter()
                .find(|table| table.name == set.detections)
                .ok_or("tracking detections table disappeared")?;
            let ids = table
                .ids
                .as_ref()
                .ok_or("tracking detections table has no IDs")?;
            Arc::make_mut(set).apply_identity_state(ids, &state)?;
        }
        for table in &mut data.objects {
            if let Some(set) = data
                .tracking
                .iter()
                .find(|set| set.detections == table.name)
            {
                table.tracking = Some(set.clone());
            }
        }
        Ok(())
    }

    fn synthesize_tracking_identity(
        set: &crate::tracking::TrackingSet,
        ids: &[u64],
    ) -> Result<TrackingIdentityState, String> {
        let track_of_detection = ids
            .iter()
            .enumerate()
            .map(|(row, id)| {
                Ok((
                    ScopedId::at_time(set.time_of_row[row], *id),
                    *set.track_of_row.get(row).ok_or("tracking row is missing")?,
                ))
            })
            .collect::<Result<BTreeMap<_, _>, String>>()?;
        let mut links = BTreeMap::new();
        for node in set.tracks.values() {
            for pair in node.rows.windows(2) {
                links.insert(
                    (
                        ScopedId::at_time(set.time_of_row[pair[0]], ids[pair[0]]),
                        ScopedId::at_time(set.time_of_row[pair[1]], ids[pair[1]]),
                    ),
                    crate::tracking::KIND_CONTINUE,
                );
            }
            let Some(&last) = node.rows.last() else {
                continue;
            };
            for edge in &node.children {
                let Some(&first) = set
                    .tracks
                    .get(&edge.track)
                    .and_then(|child| child.rows.first())
                else {
                    continue;
                };
                links.insert(
                    (
                        ScopedId::at_time(set.time_of_row[last], ids[last]),
                        ScopedId::at_time(set.time_of_row[first], ids[first]),
                    ),
                    edge.kind,
                );
            }
        }
        TrackingIdentityState::new(track_of_detection, set.lineage_of_track.clone(), links)
            .map_err(|error| error.to_string())
    }

    pub fn mutate_tracking_identity(
        &self,
        root: &Path,
        name: &str,
        request: TrackingEditRequest,
    ) -> Result<TrackingEditResponse, String> {
        Self::validate_feature_name(name)?;
        let data = self.dataset(root)?;
        let set = data
            .tracking
            .iter()
            .find(|set| set.detections == name)
            .ok_or("unknown tracking result")?;
        let table = Self::table(&data, name)?;
        let ids = table.ids.as_ref().ok_or("tracking table has no IDs")?;
        let target = self.tracking_identity_path(root, name);
        let directory = target.parent().expect("identity state has parent");
        fs::create_dir_all(directory).map_err(|error| error.to_string())?;
        let lock = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(directory.join(".identity.lock"))
            .map_err(|error| error.to_string())?;
        FileExt::lock_exclusive(&lock).map_err(|error| error.to_string())?;
        let source = Self::source_tracking_identity_path(root, name);
        let mut state = if target.is_file() {
            serde_json::from_slice(&fs::read(&target).map_err(|error| error.to_string())?)
                .map_err(|error| error.to_string())?
        } else if source.is_file() {
            serde_json::from_slice(&fs::read(source).map_err(|error| error.to_string())?)
                .map_err(|error| error.to_string())?
        } else {
            Self::synthesize_tracking_identity(set, ids)?
        };
        let transaction_id = request.transaction_id;
        let mut edit = state
            .apply(request.expected_revision, request.operation)
            .map_err(|error| error.to_string())?;
        edit.transaction_id = transaction_id;
        let temporary = directory.join(".identity-state.tmp");
        fs::write(
            &temporary,
            serde_json::to_vec_pretty(&state).map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        fs::rename(temporary, &target).map_err(|error| error.to_string())?;
        let mut log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(directory.join("identity-edits.jsonl"))
            .map_err(|error| error.to_string())?;
        serde_json::to_writer(&mut log, &edit).map_err(|error| error.to_string())?;
        log.write_all(b"\n").map_err(|error| error.to_string())?;
        log.sync_all().map_err(|error| error.to_string())?;
        drop(data);
        self.invalidate(root)?;
        Ok(TrackingEditResponse {
            revision: state.revision,
            edit,
        })
    }

    pub fn manifest(&self, root: &Path) -> Result<FeatureManifest, String> {
        let data = self.dataset(root)?;
        let segmentations = segmentation_summaries(root, &data);
        let labels = data
            .labels
            .iter()
            .map(|label| {
                let resolver = LabelIdentityResolver {
                    store: self,
                    root,
                    data: &data,
                    label,
                };
                let metadata = resolver.graph().metadata();
                let mut identity_generations = BTreeMap::new();
                for domain in metadata.domains.keys() {
                    let Ok(path) = resolver.graph().path(&metadata.stored_domain, domain) else {
                        continue;
                    };
                    let generation = resolver
                        .graph()
                        .generation(&path, |relation| resolver.relation_revision(relation))
                        .map_err(|error| error.to_string())?;
                    identity_generations.insert(domain.clone(), generation);
                }
                Ok(LabelSummary {
                    name: label.name.clone(),
                    shape_xyz: label.levels[0],
                    levels: label.levels.clone(),
                    has_color_table: !label.colors.is_empty(),
                    timepoints: label.timepoints,
                    has_segment_map: label.segment_map.is_some(),
                    has_region_graph: label.region_graph.is_some(),
                    identity_graph: Some(metadata.clone()),
                    identity_generations,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(FeatureManifest {
            labels,
            objects: data
                .objects
                .iter()
                .map(|table| {
                    let mut summary = table.summary();
                    for column in &mut summary.columns {
                        column.feature = data
                            .feature_metadata
                            .get(&(table.name.clone(), column.name.clone()))
                            .cloned();
                    }
                    summary
                })
                .collect(),
            tables: data.tables.iter().map(MeasurementTable::summary).collect(),
            segmentations,
            tracking: data.tracking.iter().map(|set| set.summary()).collect(),
        })
    }

    /// Refuse a tile URL whose identity generation no longer names the current relation state.
    /// The token is exact JSON rather than a hash, so diagnostics identify the changed relation.
    pub fn validate_identity_generation(
        &self,
        root: &Path,
        name: &str,
        color_domain: Option<&DomainId>,
        supplied: Option<&str>,
    ) -> Result<(), String> {
        let Some(supplied) = supplied else {
            return Ok(());
        };
        let supplied: Generation = serde_json::from_str(supplied)
            .map_err(|error| format!("invalid identity generation: {error}"))?;
        let data = self.dataset(root)?;
        let label = data
            .labels
            .iter()
            .find(|label| label.name == name)
            .ok_or_else(|| format!("unknown label layer {name}"))?;
        let resolver = LabelIdentityResolver {
            store: self,
            root,
            data: &data,
            label,
        };
        let metadata = resolver.graph().metadata();
        let target = color_domain.unwrap_or(&metadata.default_display_domain);
        let path = resolver
            .graph()
            .path(&metadata.stored_domain, target)
            .map_err(|error| error.to_string())?;
        let current = resolver
            .graph()
            .generation(&path, |relation| resolver.relation_revision(relation))
            .map_err(|error| error.to_string())?;
        if supplied != current {
            return Err(format!(
                "stale identity generation: supplied {}, current {}",
                serde_json::to_string(&supplied).unwrap_or_default(),
                serde_json::to_string(&current).unwrap_or_default()
            ));
        }
        Ok(())
    }

    /// This dataset's directory in the server state root, when one is configured. Edits go
    /// there instead of into the dataset (which may be read-only).
    fn state_dataset_dir(&self, root: &Path) -> Option<PathBuf> {
        let state_root = self.state_root.as_ref()?;
        let canonical = root.canonicalize().unwrap_or_else(|_| root.to_owned());
        let mut hash = 0xcbf29ce484222325_u64;
        for byte in canonical.to_string_lossy().as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        Some(state_root.join(format!("{hash:016x}")))
    }

    fn review_dir(&self, root: &Path, name: &str) -> PathBuf {
        if let Some(dataset) = self.state_dataset_dir(root) {
            dataset.join(name).join("default")
        } else {
            root.join("tables").join(name).join("reviews/default")
        }
    }

    fn review_path(&self, root: &Path, name: &str) -> PathBuf {
        self.review_dir(root, name).join("review.json")
    }

    fn lock_review(&self, root: &Path, name: &str) -> Result<File, String> {
        let directory = self.review_dir(root, name);
        let parent = directory.parent().ok_or("review path has no parent")?;
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        let lock = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(parent.join("default.lock"))
            .map_err(|error| error.to_string())?;
        FileExt::lock_exclusive(&lock).map_err(|error| error.to_string())?;
        Ok(lock)
    }

    fn load_review_disk(&self, root: &Path, table: &ObjectTable) -> Result<ReviewDisk, String> {
        let directory = self.review_dir(root, &table.name);
        let legacy = self.review_path(root, &table.name);
        if !directory.exists() {
            if let Some(parent) = directory.parent() {
                if let Ok(children) = fs::read_dir(parent) {
                    if let Some(backup) =
                        children.flatten().map(|entry| entry.path()).find(|path| {
                            path.file_name()
                                .and_then(|name| name.to_str())
                                .is_some_and(|name| {
                                    name.starts_with(".default.") && name.ends_with(".bak")
                                })
                        })
                    {
                        fs::rename(backup, &directory).map_err(|error| error.to_string())?;
                    }
                }
            }
        }
        let mut review = if directory.join("zarr.json").is_file() {
            Self::read_review_zarr(&directory)?
        } else if legacy.is_file() {
            serde_json::from_slice(&fs::read(&legacy).map_err(|e| e.to_string())?)
                .map_err(|e| format!("read {}: {e}", legacy.display()))?
        } else if self.state_root.is_some()
            && root
                .join("tables")
                .join(&table.name)
                .join("reviews/default/zarr.json")
                .is_file()
        {
            // Preserve review state created before sidecars became the server default. The next
            // successful mutation writes it to the configured state directory.
            Self::read_review_zarr(
                &root
                    .join("tables")
                    .join(&table.name)
                    .join("reviews/default"),
            )?
        } else {
            ReviewDisk::default()
        };
        rebuild_review_bitsets(table, &mut review);
        Ok(review)
    }

    fn read_review_zarr(path: &Path) -> Result<ReviewDisk, String> {
        let metadata: serde_json::Value = serde_json::from_slice(
            &fs::read(path.join("zarr.json")).map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        let revision = metadata
            .pointer("/attributes/revision")
            .and_then(|value| value.as_u64())
            .unwrap_or(0);
        let domain = metadata
            .pointer("/attributes/domain")
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|error| format!("invalid review identity domain: {error}"))?;
        let deleted_order = metadata
            .pointer("/attributes/recently_deleted")
            .and_then(|value| serde_json::from_value(value.clone()).ok())
            .unwrap_or_default();
        let undo_states = metadata
            .pointer("/attributes/undo_states")
            .and_then(|value| serde_json::from_value(value.clone()).ok());
        let ids = fs::read(path.join("ids/c/0")).map_err(|error| error.to_string())?;
        let toggled = fs::read(path.join("toggled/c/0")).map_err(|error| error.to_string())?;
        let deleted = fs::read(path.join("deleted/c/0")).map_err(|error| error.to_string())?;
        let timepoints = fs::read(path.join("timepoints/c/0")).ok();
        if ids.len() % 8 != 0 || toggled.len() != ids.len() / 8 || deleted.len() != ids.len() / 8 {
            return Err("review Zarr arrays have inconsistent lengths".into());
        }
        let mut states = HashMap::with_capacity(toggled.len());
        let mut scoped_states = HashMap::new();
        for (row, bytes) in ids.chunks_exact(8).enumerate() {
            let id = u64::from_le_bytes(bytes.try_into().expect("eight-byte ID"));
            let flags = ReviewFlags {
                toggled: Some(toggled[row] != 0),
                deleted: Some(deleted[row] != 0),
            };
            let timepoint = timepoints.as_ref().and_then(|bytes| {
                bytes
                    .get(row * 4..row * 4 + 4)
                    .map(|bytes| u32::from_le_bytes(bytes.try_into().expect("four-byte time")))
                    .filter(|time| *time != u32::MAX)
            });
            if let Some(timepoint) = timepoint {
                scoped_states.insert(ScopedId::at_time(timepoint, id), flags);
            } else {
                states.insert(id, flags);
            }
        }
        Ok(ReviewDisk {
            revision,
            domain,
            states,
            scoped_states,
            deleted_order,
            undo_states,
            toggled_dense: Vec::new(),
            deleted_dense: Vec::new(),
        })
    }

    fn write_review_zarr(
        &self,
        root: &Path,
        name: &str,
        review: &ReviewDisk,
    ) -> Result<(), String> {
        let target = self.review_dir(root, name);
        let parent = target.parent().ok_or("review path has no parent")?;
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        let temporary = parent.join(format!(".default.{}.tmp", std::process::id()));
        if temporary.exists() {
            fs::remove_dir_all(&temporary).map_err(|error| error.to_string())?;
        }
        fs::create_dir_all(&temporary).map_err(|error| error.to_string())?;
        fs::write(
            temporary.join("zarr.json"),
            serde_json::to_vec_pretty(&serde_json::json!({
                "zarr_format": 3,
                "node_type": "group",
                "attributes": {"revision": review.revision, "review": "default", "version": 2, "domain": review.domain, "recently_deleted": review.deleted_order, "undo_states": review.undo_states}
            }))
            .map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        let mut rows = review
            .states
            .iter()
            .map(|(id, flags)| (ScopedId::dataset(*id), flags))
            .chain(review.scoped_states.iter().map(|(id, flags)| (*id, flags)))
            .collect::<Vec<_>>();
        rows.sort_by_key(|(id, _)| *id);
        let ids = rows
            .iter()
            .flat_map(|(id, _)| id.local_id.to_le_bytes())
            .collect::<Vec<_>>();
        let timepoints = rows
            .iter()
            .flat_map(|(id, _)| id.timepoint.unwrap_or(u32::MAX).to_le_bytes())
            .collect::<Vec<_>>();
        let toggled = rows
            .iter()
            .map(|(_, flags)| u8::from(flags.toggled.unwrap_or(true)))
            .collect::<Vec<_>>();
        let deleted = rows
            .iter()
            .map(|(_, flags)| u8::from(flags.deleted.unwrap_or(false)))
            .collect::<Vec<_>>();
        let write_array = |name: &str, data_type: &str, bytes: &[u8]| -> Result<(), String> {
            let directory = temporary.join(name);
            fs::create_dir_all(directory.join("c")).map_err(|error| error.to_string())?;
            fs::write(
                directory.join("zarr.json"),
                serde_json::to_vec_pretty(&serde_json::json!({
                    "zarr_format": 3,
                    "node_type": "array",
                    "shape": [rows.len()],
                    "data_type": data_type,
                    "chunk_grid": {"name":"regular","configuration":{"chunk_shape":[rows.len().max(1)]}},
                    "chunk_key_encoding": {"name":"default","configuration":{"separator":"/"}},
                    "fill_value": 0,
                    "codecs": [{"name":"bytes","configuration":{"endian":"little"}}],
                    "attributes": {}
                }))
                .map_err(|error| error.to_string())?,
            )
            .map_err(|error| error.to_string())?;
            fs::write(directory.join("c/0"), bytes).map_err(|error| error.to_string())
        };
        write_array("ids", "uint64", &ids)?;
        write_array("timepoints", "uint32", &timepoints)?;
        write_array("toggled", "bool", &toggled)?;
        write_array("deleted", "bool", &deleted)?;
        Self::sync_tree(&temporary)?;
        let backup = parent.join(format!(".default.{}.bak", std::process::id()));
        if backup.exists() {
            fs::remove_dir_all(&backup).map_err(|error| error.to_string())?;
        }
        if target.exists() {
            fs::rename(&target, &backup).map_err(|error| error.to_string())?;
        }
        if let Err(error) = fs::rename(&temporary, &target) {
            if backup.exists() {
                let _ = fs::rename(&backup, &target);
            }
            return Err(error.to_string());
        }
        if backup.exists() {
            fs::remove_dir_all(backup).map_err(|error| error.to_string())?;
        }
        File::open(parent)
            .and_then(|directory| directory.sync_all())
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    fn sync_tree(path: &Path) -> Result<(), String> {
        for entry in fs::read_dir(path).map_err(|error| error.to_string())? {
            let entry = entry.map_err(|error| error.to_string())?;
            if entry.path().is_dir() {
                Self::sync_tree(&entry.path())?;
            } else {
                File::open(entry.path())
                    .and_then(|file| file.sync_all())
                    .map_err(|error| error.to_string())?;
            }
        }
        File::open(path)
            .and_then(|directory| directory.sync_all())
            .map_err(|error| error.to_string())
    }

    fn review(&self, root: &Path, table: &ObjectTable) -> Result<ReviewDisk, String> {
        let key = (root.to_owned(), table.name.clone());
        if let Some(review) = self
            .reviews
            .lock()
            .map_err(|_| "review lock was poisoned")?
            .get(&key)
            .cloned()
        {
            return Ok(review);
        }
        let review = self.load_review_disk(root, table)?;
        self.reviews
            .lock()
            .map_err(|_| "review lock was poisoned")?
            .insert(key, review.clone());
        Ok(review)
    }

    fn table<'a>(data: &'a DatasetFeatures, name: &str) -> Result<&'a ObjectTable, String> {
        data.objects
            .iter()
            .find(|table| table.name == name)
            .ok_or_else(|| "unknown object table".into())
    }

    fn validate_feature_name(name: &str) -> Result<(), String> {
        if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\']) {
            Err("invalid segmentation name".into())
        } else {
            Ok(())
        }
    }

    fn invalidate(&self, root: &Path) -> Result<(), String> {
        self.datasets
            .lock()
            .map_err(|_| "feature cache lock was poisoned")?
            .remove(&root.to_owned());
        self.markers
            .lock()
            .map_err(|_| "marker cache lock was poisoned")?
            .remove(&root.to_owned());
        self.reviews
            .lock()
            .map_err(|_| "review lock was poisoned")?
            .retain(|(dataset, _), _| dataset != root);
        Ok(())
    }

    pub fn trash_segmentation(&self, root: &Path, name: &str) -> Result<TrashEntry, String> {
        Self::recover_trash(root)?;
        Self::validate_feature_name(name)?;
        let data = self.dataset(root)?;
        let result = segmentation_summaries(root, &data)
            .into_iter()
            .find(|result| result.name == name)
            .ok_or("segmentation result does not exist")?;
        let label_name = result.label;
        let object_name = result.objects;
        let label = label_name
            .as_ref()
            .map(|name| root.join("labels").join(name));
        let objects = object_name
            .as_ref()
            .map(|name| root.join("tables").join(name));
        if label.as_ref().is_none_or(|path| !path.exists())
            && objects.as_ref().is_none_or(|path| !path.exists())
        {
            return Err("segmentation result does not exist".into());
        }
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_millis();
        let id = format!("{stamp}-{name}");
        let temporary = root.join(".rozt-trash").join(format!(".{id}.tmp"));
        let final_path = root.join(".rozt-trash").join(&id);
        fs::create_dir_all(&temporary).map_err(|e| e.to_string())?;
        let entry = TrashEntry {
            id: id.clone(),
            name: name.into(),
            labels: label.as_ref().is_some_and(|path| path.exists()),
            objects: objects.as_ref().is_some_and(|path| path.exists()),
            label_name: label_name.clone(),
            object_name: object_name.clone(),
        };
        fs::write(
            temporary.join("entry.json"),
            serde_json::to_vec_pretty(&entry).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        let mut moved_label = false;
        if let Some(label) = label.as_ref().filter(|path| path.exists()) {
            fs::create_dir_all(temporary.join("labels")).map_err(|e| e.to_string())?;
            fs::rename(
                label,
                temporary
                    .join("labels")
                    .join(label_name.as_deref().expect("label name exists")),
            )
            .map_err(|e| e.to_string())?;
            moved_label = true;
        }
        let mut moved_objects = false;
        if let Some(objects) = objects.as_ref().filter(|path| path.exists()) {
            fs::create_dir_all(temporary.join("tables")).map_err(|e| e.to_string())?;
            if let Err(error) = fs::rename(
                objects,
                temporary
                    .join("tables")
                    .join(object_name.as_deref().expect("object name exists")),
            ) {
                if moved_label {
                    let _ = fs::rename(
                        temporary
                            .join("labels")
                            .join(label_name.as_deref().expect("label name exists")),
                        label.as_ref().expect("label path exists"),
                    );
                }
                let _ = fs::remove_dir_all(&temporary);
                return Err(error.to_string());
            }
            moved_objects = true;
        }
        let rollback = || {
            if moved_objects {
                if let (Some(source), Some(target)) = (
                    entry
                        .object_name
                        .as_ref()
                        .map(|name| temporary.join("tables").join(name)),
                    objects.as_ref(),
                ) {
                    let _ = fs::rename(source, target);
                }
            }
            if moved_label {
                if let (Some(source), Some(target)) = (
                    entry
                        .label_name
                        .as_ref()
                        .map(|name| temporary.join("labels").join(name)),
                    label.as_ref(),
                ) {
                    let _ = fs::rename(source, target);
                }
            }
            let _ = fs::remove_dir_all(&temporary);
        };
        if let Err(error) = fs::rename(&temporary, &final_path) {
            rollback();
            return Err(error.to_string());
        }
        self.invalidate(root)?;
        Ok(entry)
    }

    pub fn trash_entries(&self, root: &Path) -> Result<Vec<TrashEntry>, String> {
        Self::recover_trash(root)?;
        let directory = root.join(".rozt-trash");
        let mut entries = Vec::new();
        let Ok(children) = fs::read_dir(directory) else {
            return Ok(entries);
        };
        for child in children.flatten() {
            let path = child.path().join("entry.json");
            if let Ok(bytes) = fs::read(path) {
                if let Ok(entry) = serde_json::from_slice(&bytes) {
                    entries.push(entry);
                }
            }
        }
        entries.sort_by(|a: &TrashEntry, b| b.id.cmp(&a.id));
        Ok(entries)
    }

    pub fn restore_segmentation(&self, root: &Path, id: &str) -> Result<TrashEntry, String> {
        Self::recover_trash(root)?;
        Self::validate_feature_name(id)?;
        let source = root.join(".rozt-trash").join(id);
        let entry: TrashEntry = serde_json::from_slice(
            &fs::read(source.join("entry.json")).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        Self::validate_feature_name(&entry.name)?;
        let label_name = entry.label_name.as_deref().unwrap_or(&entry.name);
        let object_name = entry.object_name.as_deref().unwrap_or(&entry.name);
        Self::validate_feature_name(label_name)?;
        Self::validate_feature_name(object_name)?;
        let label_source = source.join("labels").join(label_name);
        let table_source = source.join("tables").join(object_name);
        let label_target = root.join("labels").join(label_name);
        let table_target = root.join("tables").join(object_name);
        if entry.labels && label_target.exists() {
            return Err("label destination already exists".into());
        }
        if entry.objects && table_target.exists() {
            return Err("object destination already exists".into());
        }
        if entry.labels {
            fs::create_dir_all(label_target.parent().unwrap()).map_err(|e| e.to_string())?;
            fs::rename(&label_source, &label_target).map_err(|e| e.to_string())?;
        }
        if entry.objects {
            fs::create_dir_all(table_target.parent().unwrap()).map_err(|e| e.to_string())?;
            if let Err(error) = fs::rename(&table_source, &table_target) {
                if entry.labels {
                    let _ = fs::rename(&label_target, &label_source);
                }
                return Err(error.to_string());
            }
        }
        fs::remove_dir_all(source).map_err(|e| e.to_string())?;
        self.invalidate(root)?;
        Ok(entry)
    }

    fn recover_trash(root: &Path) -> Result<(), String> {
        let directory = root.join(".rozt-trash");
        let Ok(children) = fs::read_dir(&directory) else {
            return Ok(());
        };
        for child in children.flatten() {
            let temporary = child.path();
            let Some(file_name) = temporary.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if !file_name.starts_with('.') || !file_name.ends_with(".tmp") {
                continue;
            }
            let Ok(bytes) = fs::read(temporary.join("entry.json")) else {
                continue;
            };
            let entry: TrashEntry =
                serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
            if entry.labels {
                let name = entry.label_name.as_deref().unwrap_or(&entry.name);
                let source = root.join("labels").join(name);
                let target = temporary.join("labels").join(name);
                if source.exists() && !target.exists() {
                    fs::create_dir_all(target.parent().expect("label trash parent"))
                        .map_err(|e| e.to_string())?;
                    fs::rename(source, target).map_err(|e| e.to_string())?;
                }
            }
            if entry.objects {
                let name = entry.object_name.as_deref().unwrap_or(&entry.name);
                let source = root.join("tables").join(name);
                let target = temporary.join("tables").join(name);
                if source.exists() && !target.exists() {
                    fs::create_dir_all(target.parent().expect("table trash parent"))
                        .map_err(|e| e.to_string())?;
                    fs::rename(source, target).map_err(|e| e.to_string())?;
                }
            }
            let final_path = directory.join(&entry.id);
            if !final_path.exists() {
                fs::rename(&temporary, final_path).map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }

    pub fn review_summary(&self, root: &Path, name: &str) -> Result<ReviewSummary, String> {
        let data = self.dataset(root)?;
        let table = Self::table(&data, name)?;
        let review = self.load_review_disk(root, table)?;
        self.reviews
            .lock()
            .map_err(|_| "review lock was poisoned")?
            .insert((root.to_owned(), name.to_owned()), review.clone());
        let deleted = table
            .ids
            .as_ref()
            .map(|ids| {
                ids.iter()
                    .enumerate()
                    .filter(|(row, _)| logical_review_flags(table, &review, *row).1)
                    .count()
            })
            .unwrap_or(0);
        let toggled = table
            .ids
            .as_ref()
            .map(|ids| {
                ids.iter()
                    .enumerate()
                    .filter(|(row, _)| {
                        let (toggled, deleted) = logical_review_flags(table, &review, *row);
                        !deleted && toggled
                    })
                    .count()
            })
            .unwrap_or(table.positions.len());
        let mut recently_deleted = review
            .deleted_order
            .iter()
            .copied()
            .filter(|id| {
                table
                    .rows_by_id
                    .get(id)
                    .is_some_and(|row| logical_review_flags(table, &review, *row).1)
            })
            .take(20)
            .collect::<Vec<_>>();
        if recently_deleted.len() < 20 {
            let fallback = table
                .ids
                .as_ref()
                .into_iter()
                .flatten()
                .enumerate()
                .filter(|(row, id)| {
                    logical_review_flags(table, &review, *row).1 && !recently_deleted.contains(id)
                })
                .map(|(_, id)| *id)
                .take(20 - recently_deleted.len())
                .collect::<Vec<_>>();
            recently_deleted.extend(fallback);
        }
        Ok(ReviewSummary {
            revision: review.revision,
            total: table.positions.len(),
            toggled,
            deleted,
            reviewable: table.ids.is_some(),
            recently_deleted,
            can_undo: review.undo_states.is_some(),
            total_known: true,
            domain: review
                .domain
                .clone()
                .or_else(|| table.ids.as_ref().map(|_| table.identity_domain())),
        })
    }

    pub fn mutate_review(
        &self,
        root: &Path,
        name: &str,
        mutation: ReviewMutation,
    ) -> Result<ReviewSummary, String> {
        let data = self.dataset(root)?;
        let table = Self::table(&data, name)?;
        let _disk_lock = self.lock_review(root, name)?;
        let rows = table
            .ids
            .as_ref()
            .ok_or("object table has no stable identity column")?;
        let domain = table.identity_domain();
        let ids = if mutation.entities.is_empty() {
            mutation.ids
        } else {
            mutation
                .entities
                .into_iter()
                .map(|entity| {
                    if entity.domain != domain {
                        return Err(format!(
                            "review entity domain {} does not match {}",
                            entity.domain, domain
                        ));
                    }
                    Ok(entity.id.local_id)
                })
                .collect::<Result<Vec<_>, String>>()?
        };
        if ids.len() > rows.len() {
            return Err("review mutation contains too many IDs".into());
        }
        if ids.iter().any(|id| !table.rows_by_id.contains_key(id)) {
            return Err("review mutation contains an unknown object ID".into());
        }
        let key = (root.to_owned(), name.to_owned());
        let latest = self.load_review_disk(root, table)?;
        self.reviews
            .lock()
            .map_err(|_| "review lock was poisoned")?
            .insert(key.clone(), latest);
        let mut reviews = self
            .reviews
            .lock()
            .map_err(|_| "review lock was poisoned")?;
        if !reviews.contains_key(&key) {
            drop(reviews);
            let _ = self.review(root, table)?;
            reviews = self
                .reviews
                .lock()
                .map_err(|_| "review lock was poisoned")?;
        }
        let review = reviews.get_mut(&key).expect("review was loaded");
        if review.revision != mutation.expected_revision {
            return Err(format!(
                "review revision conflict: expected {}, current {}",
                mutation.expected_revision, review.revision
            ));
        }
        let mut next = review.clone();
        next.domain = Some(domain);
        if matches!(mutation.operation, ReviewOperation::Undo) {
            next.states = next
                .undo_states
                .take()
                .ok_or("there is no gate application to undo")?;
        } else {
            next.undo_states = None;
            for id in ids {
                let state = next.states.entry(id).or_default();
                match mutation.operation {
                    ReviewOperation::Include => state.toggled = Some(true),
                    ReviewOperation::Exclude => state.toggled = Some(false),
                    ReviewOperation::Delete => state.deleted = Some(true),
                    ReviewOperation::Restore => state.deleted = Some(false),
                    ReviewOperation::Undo => unreachable!(),
                }
                match mutation.operation {
                    ReviewOperation::Delete => {
                        next.deleted_order.retain(|existing| *existing != id);
                        next.deleted_order.insert(0, id);
                    }
                    ReviewOperation::Restore => {
                        next.deleted_order.retain(|existing| *existing != id)
                    }
                    _ => {}
                }
            }
        }
        normalize_review_overlay(table, &mut next);
        rebuild_review_bitsets(table, &mut next);
        next.revision = next.revision.wrapping_add(1);
        self.write_review_zarr(root, name, &next)?;
        *review = next;
        drop(reviews);
        self.review_summary(root, name)
    }

    fn numeric_column<'a>(table: &'a ObjectTable, name: &str) -> Result<&'a [f64], String> {
        table
            .columns
            .iter()
            .find_map(|(column, values)| (column == name).then_some(values))
            .ok_or_else(|| format!("unknown gate column {name}"))?
            .as_numbers()
            .ok_or_else(|| format!("gate column {name} is not numeric"))
    }

    fn gate_mask(table: &ObjectTable, gate: &GateDefinition) -> Result<Vec<bool>, String> {
        let mut mask = vec![true; table.positions.len()];
        for clause in &gate.all {
            match clause {
                GateClause::Range { range } => {
                    let values = Self::numeric_column(table, &range.column)?;
                    let lo = range.min.min(range.max);
                    let hi = range.min.max(range.max);
                    for (included, value) in mask.iter_mut().zip(values) {
                        *included &= value.is_finite() && *value >= lo && *value <= hi;
                    }
                }
                GateClause::Polygon { polygon } => {
                    if polygon.vertices.len() < 3 {
                        return Err("polygon gate needs at least three vertices".into());
                    }
                    let xs = Self::numeric_column(table, &polygon.x)?;
                    let ys = Self::numeric_column(table, &polygon.y)?;
                    let [min_x, max_x, min_y, max_y] = polygon.vertices.iter().fold(
                        [
                            f64::INFINITY,
                            f64::NEG_INFINITY,
                            f64::INFINITY,
                            f64::NEG_INFINITY,
                        ],
                        |[min_x, max_x, min_y, max_y], [x, y]| {
                            [min_x.min(*x), max_x.max(*x), min_y.min(*y), max_y.max(*y)]
                        },
                    );
                    for ((included, x), y) in mask.iter_mut().zip(xs).zip(ys) {
                        *included &= x.is_finite()
                            && y.is_finite()
                            && *x >= min_x
                            && *x <= max_x
                            && *y >= min_y
                            && *y <= max_y
                            && point_in_polygon([*x, *y], &polygon.vertices);
                    }
                }
                GateClause::Track { track } => {
                    let set = table
                        .tracking
                        .as_ref()
                        .ok_or("a track gate needs a detections table with tracking")?;
                    let values = if track.stat == crate::tracking::TrackStat::Length {
                        vec![0.0; table.positions.len()]
                    } else {
                        Self::numeric_column(table, &track.column)?.to_vec()
                    };
                    let per_row = set.track_statistic(&values, track.stat);
                    let lo = track.min.min(track.max);
                    let hi = track.min.max(track.max);
                    for (included, value) in mask.iter_mut().zip(per_row) {
                        *included &= value.is_finite() && value >= lo && value <= hi;
                    }
                }
                GateClause::Frame { frame } => {
                    let times = table
                        .times
                        .as_ref()
                        .ok_or("a frame gate needs a table with a time column")?;
                    for (included, t) in mask.iter_mut().zip(times) {
                        *included &= *t == frame.t;
                    }
                }
            }
        }
        Ok(mask)
    }

    pub fn gate_plot(
        &self,
        root: &Path,
        name: &str,
        request: GatePlotRequest,
    ) -> Result<GatePlotResponse, String> {
        let data = self.dataset(root)?;
        let table = Self::table(&data, name)?;
        let ids = table
            .ids
            .as_ref()
            .ok_or("object table has no stable identity column")?;
        let review = self.review(root, table)?;
        let gate = Self::gate_mask(table, &request.gate)?;
        let xs = Self::numeric_column(table, &request.x)?;
        let ys = request
            .y
            .as_deref()
            .map(|name| Self::numeric_column(table, name))
            .transpose()?;
        let colors = request
            .color
            .as_deref()
            .map(|name| Self::numeric_column(table, name))
            .transpose()?;
        let finite_range = |values: &[f64]| {
            values
                .iter()
                .copied()
                .filter(|v| v.is_finite())
                .fold([f64::INFINITY, f64::NEG_INFINITY], |[lo, hi], v| {
                    [lo.min(v), hi.max(v)]
                })
        };
        let mut x_range = request
            .x_range
            .filter(|[lo, hi]| lo.is_finite() && hi.is_finite() && lo < hi)
            .unwrap_or_else(|| finite_range(xs));
        if !x_range[0].is_finite() {
            x_range = [0.0, 1.0];
        }
        if x_range[0] == x_range[1] {
            x_range[1] = x_range[0] + 1.0;
        }
        let mut y_range = ys.map(finite_range);
        if let Some(range) = &mut y_range {
            if !range[0].is_finite() {
                *range = [0.0, 1.0];
            }
            if range[0] == range[1] {
                range[1] = range[0] + 1.0;
            }
        }
        let mut color_range = colors.map(finite_range);
        if let Some(range) = &mut color_range {
            if !range[0].is_finite() {
                *range = [0.0, 1.0];
            }
            if range[0] == range[1] {
                range[1] = range[0] + 1.0;
            }
        }
        let bins = request.bins.clamp(4, 512);
        let mut histogram = (0..bins)
            .map(|index| HistogramBin {
                min: x_range[0] + (x_range[1] - x_range[0]) * index as f64 / bins as f64,
                max: x_range[0] + (x_range[1] - x_range[0]) * (index + 1) as f64 / bins as f64,
                count: 0,
                gated: 0,
            })
            .collect::<Vec<_>>();
        let mut total = 0;
        let mut matching = 0;
        let mut missing = 0;
        let mut finite_count = 0usize;
        let mut sum = 0.0;
        let eligible = (0..table.positions.len())
            .filter(|row| !logical_review_flags(table, &review, *row).1)
            .collect::<Vec<_>>();
        let stride = eligible.len().div_ceil(50_000).max(1);
        let mut points = Vec::new();
        let density_size = matches!(request.kind, GatePlotKind::Scatter).then_some([64, 64]);
        let mut density = vec![0u32; density_size.map_or(0, |[w, h]| w * h)];
        for (ordinal, row) in eligible.into_iter().enumerate() {
            total += 1;
            if gate[row] {
                matching += 1;
            }
            let x = xs[row];
            let y = ys.and_then(|values| values.get(row)).copied();
            if !x.is_finite()
                || (matches!(request.kind, GatePlotKind::Scatter) && !y.is_some_and(f64::is_finite))
            {
                missing += 1;
                continue;
            }
            finite_count += 1;
            sum += x;
            let bin = (((x - x_range[0]) / (x_range[1] - x_range[0]) * bins as f64).floor()
                as isize)
                .clamp(0, bins as isize - 1) as usize;
            histogram[bin].count += 1;
            if gate[row] {
                histogram[bin].gated += 1;
            }
            if let (Some([width, height]), Some(y), Some([y_min, y_max])) =
                (density_size, y, y_range)
            {
                let dx = (((x - x_range[0]) / (x_range[1] - x_range[0]) * width as f64).floor()
                    as isize)
                    .clamp(0, width as isize - 1) as usize;
                let dy = (((y - y_min) / (y_max - y_min) * height as f64).floor() as isize)
                    .clamp(0, height as isize - 1) as usize;
                density[dy * width + dx] = density[dy * width + dx].saturating_add(1);
            }
            if matches!(request.kind, GatePlotKind::Scatter) && ordinal % stride == 0 {
                let y = y.expect("finite scatter y was checked");
                points.push(ScatterPoint {
                    id: ids[row],
                    x,
                    y,
                    centroid: [
                        table.positions[row][2],
                        table.positions[row][1],
                        table.positions[row][0],
                    ],
                    toggled: logical_review_flags(table, &review, row).0,
                    gated: gate[row],
                    color_value: colors
                        .and_then(|values| values.get(row))
                        .copied()
                        .filter(|value| value.is_finite()),
                });
            }
        }
        Ok(GatePlotResponse {
            total,
            matching,
            missing,
            mean: (finite_count > 0).then(|| sum / finite_count as f64),
            x_range,
            y_range,
            color_range,
            histogram,
            points,
            density_size,
            density,
        })
    }

    pub fn evaluate_gate(
        &self,
        root: &Path,
        name: &str,
        request: GateEvaluateRequest,
    ) -> Result<GateEvaluateResponse, String> {
        let data = self.dataset(root)?;
        let table = Self::table(&data, name)?;
        let ids = table
            .ids
            .as_ref()
            .ok_or("object table has no stable identity column")?;
        let review = self.review(root, table)?;
        let mask = Self::gate_mask(table, &request.gate)?;
        let matching = ids
            .iter()
            .enumerate()
            .filter(|(row, _)| mask[*row] && !logical_review_flags(table, &review, *row).1)
            .count();
        let changed_if_replaced = ids
            .iter()
            .enumerate()
            .filter(|(row, _)| {
                let (toggled, deleted) = logical_review_flags(table, &review, *row);
                !deleted && toggled != mask[*row]
            })
            .count();
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| error.to_string())?
            .as_nanos();
        let token = format!("{:x}-{:x}", std::process::id(), nonce);
        let expires_in_seconds = 120;
        let evaluated = EvaluatedGate {
            dataset: root.to_owned(),
            result: name.to_owned(),
            review_revision: review.revision,
            gate: request.gate,
            expires: Instant::now() + Duration::from_secs(expires_in_seconds),
        };
        let mut gates = self
            .gates
            .lock()
            .map_err(|_| "gate token lock was poisoned")?;
        gates.retain(|_, gate| gate.expires > Instant::now());
        gates.insert(token.clone(), evaluated);
        Ok(GateEvaluateResponse {
            matching,
            changed_if_replaced,
            gate_token: token.clone(),
            review_revision: review.revision,
            expires_in_seconds,
            population: TypedPopulation {
                domain: table.identity_domain(),
                generation: table.population_generation(review.revision),
                count: matching,
                token,
            },
        })
    }

    pub fn mutate_review_from_gate(
        &self,
        root: &Path,
        name: &str,
        mutation: GateReviewMutation,
    ) -> Result<ReviewSummary, String> {
        let data = self.dataset(root)?;
        let table = Self::table(&data, name)?;
        let _disk_lock = self.lock_review(root, name)?;
        let ids = table
            .ids
            .as_ref()
            .ok_or("object table has no stable identity column")?;
        let gate = if let Some(token) = mutation.gate_token.as_deref() {
            let evaluated = self
                .gates
                .lock()
                .map_err(|_| "gate token lock was poisoned")?
                .get(token)
                .cloned()
                .ok_or("gate token is unknown or expired")?;
            if evaluated.expires <= Instant::now() {
                return Err("gate token is unknown or expired".into());
            }
            if evaluated.dataset != root || evaluated.result != name {
                return Err("gate token belongs to another segmentation result".into());
            }
            if evaluated.review_revision != mutation.expected_revision {
                return Err("gate token is stale; evaluate the gate again".into());
            }
            evaluated.gate
        } else {
            mutation.gate.ok_or("gate or gateToken is required")?
        };
        let mask = Self::gate_mask(table, &gate)?;
        let key = (root.to_owned(), name.to_owned());
        let latest = self.load_review_disk(root, table)?;
        self.reviews
            .lock()
            .map_err(|_| "review lock was poisoned")?
            .insert(key.clone(), latest);
        let mut reviews = self
            .reviews
            .lock()
            .map_err(|_| "review lock was poisoned")?;
        let review = reviews.get_mut(&key).expect("review was loaded");
        if review.revision != mutation.expected_revision {
            return Err(format!(
                "review revision conflict: expected {}, current {}",
                mutation.expected_revision, review.revision
            ));
        }
        let mut next = review.clone();
        next.undo_states = Some(next.states.clone());
        for (row, id) in ids.iter().copied().enumerate() {
            if logical_review_flags(table, &next, row).1 {
                continue;
            }
            let toggled = match mutation.operation {
                GateReviewOperation::Replace => mask[row],
                GateReviewOperation::Include if mask[row] => true,
                GateReviewOperation::Exclude if mask[row] => false,
                _ => continue,
            };
            next.states.entry(id).or_default().toggled = Some(toggled);
        }
        normalize_review_overlay(table, &mut next);
        rebuild_review_bitsets(table, &mut next);
        next.revision = next.revision.wrapping_add(1);
        self.write_review_zarr(root, name, &next)?;
        *review = next;
        drop(reviews);
        self.review_summary(root, name)
    }

    pub fn export_objects(
        &self,
        root: &Path,
        name: &str,
        request: ExportRequest,
    ) -> Result<Vec<u8>, String> {
        let data = self.dataset(root)?;
        let table = Self::table(&data, name)?;
        let ids = table
            .ids
            .as_ref()
            .ok_or("object table has no stable identity column")?;
        let review = self.review(root, table)?;
        let gate = request
            .gate
            .as_ref()
            .map(|definition| Self::gate_mask(table, definition))
            .transpose()?;
        if matches!(request.population, ExportPopulation::Gated) && gate.is_none() {
            return Err("gated export requires a gate".into());
        }
        let population = match request.population {
            ExportPopulation::All => "all",
            ExportPopulation::Toggled => "toggled",
            ExportPopulation::Gated => "gated",
            ExportPopulation::Deleted => "deleted",
        };
        let gate_provenance = request
            .gate
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|error| error.to_string())?
            .unwrap_or_default();
        let mut writer = csv::Writer::from_writer(Vec::new());
        let mut header = vec![
            "_rozt_population".to_owned(),
            "_rozt_review_revision".to_owned(),
            "_rozt_result".to_owned(),
            "_rozt_gate".to_owned(),
            table
                .identity_column
                .clone()
                .unwrap_or_else(|| "object_id".into()),
            "centroid_x".to_owned(),
            "centroid_y".to_owned(),
            "centroid_z".to_owned(),
            "toggled".to_owned(),
            "deleted".to_owned(),
        ];
        header.extend(table.columns.iter().filter_map(|(column, _)| {
            (!column.eq_ignore_ascii_case(table.identity_column.as_deref().unwrap_or(""))
                && !column.eq_ignore_ascii_case("toggled")
                && !column.eq_ignore_ascii_case("deleted"))
            .then_some(column.clone())
        }));
        writer
            .write_record(&header)
            .map_err(|error| error.to_string())?;
        for row in 0..table.positions.len() {
            let (toggled, deleted) = logical_review_flags(table, &review, row);
            let include = match request.population {
                ExportPopulation::All => !deleted,
                ExportPopulation::Toggled => !deleted && toggled,
                ExportPopulation::Gated => !deleted && gate.as_ref().is_some_and(|mask| mask[row]),
                ExportPopulation::Deleted => deleted,
            };
            if !include {
                continue;
            }
            let position = table.positions[row];
            let mut record = vec![
                population.to_owned(),
                review.revision.to_string(),
                name.to_owned(),
                gate_provenance.clone(),
                ids[row].to_string(),
                position[2].to_string(),
                position[1].to_string(),
                position[0].to_string(),
                toggled.to_string(),
                deleted.to_string(),
            ];
            for (column, values) in &table.columns {
                if column.eq_ignore_ascii_case(table.identity_column.as_deref().unwrap_or(""))
                    || column.eq_ignore_ascii_case("toggled")
                    || column.eq_ignore_ascii_case("deleted")
                {
                    continue;
                }
                record.push(match values {
                    ColumnValues::Number(values) if values[row].is_finite() => {
                        values[row].to_string()
                    }
                    ColumnValues::Number(_) => String::new(),
                    ColumnValues::Text(values) => values[row].clone(),
                });
            }
            writer
                .write_record(&record)
                .map_err(|error| error.to_string())?;
        }
        writer.into_inner().map_err(|error| error.to_string())
    }

    #[cfg(test)]
    pub fn label_tile(
        &self,
        root: &Path,
        name: &str,
        level: usize,
        tile_x: u32,
        tile_y: u32,
        edge: u32,
        outline: bool,
        selected: Option<u64>,
        opacity: f32,
        z: u32,
        measurement: Option<(&str, usize, [f64; 2])>,
        review_filter: Option<(&str, bool, Option<&GateDefinition>, Option<&GateDefinition>)>,
        color_domain: Option<&DomainId>,
    ) -> Result<Vec<u8>, String> {
        self.label_tile_at(
            root,
            name,
            level,
            tile_x,
            tile_y,
            edge,
            outline,
            false,
            selected,
            None,
            opacity,
            z,
            0,
            measurement,
            review_filter,
            color_domain,
        )
    }

    /// [`Self::label_tile`] at timepoint `t` of a label with a time axis (clamped to its extent;
    /// ignored by a label without one).
    #[allow(clippy::too_many_arguments)]
    pub fn label_tile_at(
        &self,
        root: &Path,
        name: &str,
        level: usize,
        tile_x: u32,
        tile_y: u32,
        edge: u32,
        outline: bool,
        fragments: bool,
        selected: Option<u64>,
        selected_entity: Option<&EntityKey>,
        opacity: f32,
        z: u32,
        t: u32,
        measurement: Option<(&str, usize, [f64; 2])>,
        review_filter: Option<(&str, bool, Option<&GateDefinition>, Option<&GateDefinition>)>,
        color_domain: Option<&DomainId>,
    ) -> Result<Vec<u8>, String> {
        self.label_plane_tile_at(
            root,
            name,
            OrthogonalPlane::Xy,
            level,
            z,
            tile_x,
            tile_y,
            edge,
            outline,
            fragments,
            selected,
            selected_entity,
            opacity,
            t,
            measurement,
            review_filter,
            color_domain,
        )
    }

    /// Render one source-aligned tile in any orthogonal label plane. `cut` is a level-zero
    /// coordinate and is scaled to the requested pyramid level here.
    #[allow(clippy::too_many_arguments)]
    pub fn label_plane_tile_at(
        &self,
        root: &Path,
        name: &str,
        plane: OrthogonalPlane,
        level: usize,
        cut: u32,
        tile_u: u32,
        tile_v: u32,
        edge: u32,
        outline: bool,
        fragments: bool,
        selected: Option<u64>,
        selected_entity: Option<&EntityKey>,
        opacity: f32,
        t: u32,
        measurement: Option<(&str, usize, [f64; 2])>,
        review_filter: Option<(&str, bool, Option<&GateDefinition>, Option<&GateDefinition>)>,
        color_domain: Option<&DomainId>,
    ) -> Result<Vec<u8>, String> {
        let frame = self.label_plane_rgba_at(
            root,
            name,
            plane,
            level,
            cut,
            tile_u,
            tile_v,
            edge,
            outline,
            fragments,
            selected,
            selected_entity,
            opacity,
            t,
            measurement,
            review_filter,
            color_domain,
        )?;
        Ok(palace_png::encode_rgba(&frame))
    }

    /// Raw identity tile for the WebGL renderer. A one-pixel halo is retained around the
    /// requested interior so outlines are correct at tile boundaries. IDs are resolved into the
    /// requested colour domain (the label's default display domain when omitted), but no colour,
    /// opacity, outline or selection recipe is applied here.
    #[allow(clippy::too_many_arguments)]
    pub fn label_plane_id_tile_at(
        &self,
        root: &Path,
        name: &str,
        plane: OrthogonalPlane,
        level: usize,
        cut: u32,
        tile_u: u32,
        tile_v: u32,
        edge: u32,
        t: u32,
        color_domain: Option<&DomainId>,
    ) -> Result<newvolim_protocol::BinaryLabelTile, String> {
        let data = self.dataset(root)?;
        let label = data
            .labels
            .iter()
            .find(|item| item.name == name)
            .ok_or("unknown label layer")?;
        let level = level.min(label.paths.len().saturating_sub(1));
        let shape = label.levels[level];
        let (h_axis, v_axis, cut_axis) = plane.axes();
        let x0 = tile_u.saturating_mul(edge);
        let y0 = tile_v.saturating_mul(edge);
        if x0 >= shape[h_axis] || y0 >= shape[v_axis] {
            return Err("label tile lies outside the array".into());
        }
        let width = edge.min(shape[h_axis] - x0);
        let height = edge.min(shape[v_axis] - y0);
        let halo_x0 = x0.saturating_sub(1);
        let halo_y0 = y0.saturating_sub(1);
        let halo_x1 = (x0 + width + 1).min(shape[h_axis]);
        let halo_y1 = (y0 + height + 1).min(shape[v_axis]);
        let scaled_cut = ((cut as u64 * shape[cut_axis] as u64)
            / label.levels[0][cut_axis].max(1) as u64) as u32;
        let (mut ids, texture_width, texture_height) = self.read_label_plane_region(
            label,
            level,
            plane,
            halo_x0,
            halo_y0,
            halo_x1 - halo_x0,
            halo_y1 - halo_y0,
            scaled_cut,
            t,
        )?;
        if label.segment_map.is_none() && label.region_graph.is_none() {
            self.dense_label_edits.apply_plane(
                self,
                root,
                label,
                plane,
                level,
                [halo_x0, halo_y0],
                [texture_width, texture_height],
                scaled_cut,
                t,
                &mut ids,
            )?;
        }
        let resolver = LabelIdentityResolver {
            store: self,
            root,
            data: &data,
            label,
        };
        let metadata = resolver.graph().metadata();
        let target = color_domain.unwrap_or(&metadata.default_display_domain);
        let stored = &metadata.stored_domain;
        if stored != target {
            resolver.resolve_tile_ids(&mut ids, target, t)?;
        }
        Ok(newvolim_protocol::BinaryLabelTile {
            texture_width,
            texture_height,
            interior_x: x0 - halo_x0,
            interior_y: y0 - halo_y0,
            interior_width: width,
            interior_height: height,
            ids,
        })
    }

    /// [`Self::label_plane_tile_at`] before PNG encoding.
    ///
    /// When the label has a segment map, the tile's ids (including the one-pixel halo) are
    /// translated fragment -> segment first, once per distinct id, so selection, review state,
    /// outlines and colours all see segments: an outline is drawn between segments, never
    /// between two fragments of one segment.
    #[allow(clippy::too_many_arguments)]
    fn label_plane_rgba_at(
        &self,
        root: &Path,
        name: &str,
        plane: OrthogonalPlane,
        level: usize,
        cut: u32,
        tile_u: u32,
        tile_v: u32,
        edge: u32,
        outline: bool,
        fragments: bool,
        selected: Option<u64>,
        selected_entity: Option<&EntityKey>,
        opacity: f32,
        t: u32,
        measurement: Option<(&str, usize, [f64; 2])>,
        review_filter: Option<(&str, bool, Option<&GateDefinition>, Option<&GateDefinition>)>,
        color_domain: Option<&DomainId>,
    ) -> Result<palace_png::RgbaFrame, String> {
        let data = self.dataset(root)?;
        let label = data
            .labels
            .iter()
            .find(|item| item.name == name)
            .ok_or("unknown label layer")?;
        let identity_resolver = LabelIdentityResolver {
            store: self,
            root,
            data: &data,
            label,
        };
        let identity_metadata = identity_resolver.graph().metadata();
        let display_domain = &identity_metadata.default_display_domain;
        let color_domain = color_domain.unwrap_or(display_domain);
        identity_resolver
            .graph()
            .path(display_domain, color_domain)
            .map_err(|error| error.to_string())?;
        let display_scope = identity_metadata.domains[display_domain].scope;
        let has_selection = selected_entity.is_some() || selected.is_some();
        let selected_ids: BTreeSet<u64> = if let Some(entity) = selected_entity {
            if &entity.domain == display_domain {
                [entity.id.local_id].into_iter().collect()
            } else {
                identity_resolver
                    .members(entity.clone(), display_domain)
                    .map_err(|error| error.to_string())?
                    .members
                    .into_iter()
                    .filter(|member| member.id.timepoint.is_none_or(|time| time == t))
                    .map(|member| member.id.local_id)
                    .collect()
            }
        } else {
            selected.into_iter().collect()
        };
        let level = level.min(label.paths.len().saturating_sub(1));
        let shape = label.levels[level];
        let (h_axis, v_axis, cut_axis) = plane.axes();
        let x0 = tile_u.saturating_mul(edge);
        let y0 = tile_v.saturating_mul(edge);
        if x0 >= shape[h_axis] || y0 >= shape[v_axis] {
            return Err("label tile lies outside the array".into());
        }
        let width = edge.min(shape[h_axis] - x0);
        let height = edge.min(shape[v_axis] - y0);
        let halo_x0 = x0.saturating_sub(1);
        let halo_y0 = y0.saturating_sub(1);
        let halo_x1 = (x0 + width + 1).min(shape[h_axis]);
        let halo_y1 = (y0 + height + 1).min(shape[v_axis]);
        let scaled_cut = ((cut as u64 * label.levels[level][cut_axis] as u64)
            / label.levels[0][cut_axis].max(1) as u64) as u32;
        let (mut ids, halo_w, _halo_h) = self.read_label_plane_region(
            label,
            level,
            plane,
            halo_x0,
            halo_y0,
            halo_x1 - halo_x0,
            halo_y1 - halo_y0,
            scaled_cut,
            t,
        )?;
        if label.segment_map.is_none() && label.region_graph.is_none() {
            self.dense_label_edits.apply_plane(
                self,
                root,
                label,
                plane,
                level,
                [halo_x0, halo_y0],
                [halo_x1 - halo_x0, halo_y1 - halo_y0],
                scaled_cut,
                t,
                &mut ids,
            )?;
        }
        // With `fragments`, the stored ids are kept so the boundaries between fragments of one
        // segment can be drawn as well (proofreading's "show fragments").
        let fragment_ids = fragments.then(|| ids.clone());
        let stored_domain = &identity_metadata.stored_domain;
        let stored_scope = identity_metadata.domains[stored_domain].scope;
        let display_path = identity_resolver
            .graph()
            .path(stored_domain, display_domain)
            .map_err(|error| error.to_string())?;
        let is_legacy_partition = display_path.relations.len() == 1
            && identity_metadata.relations[display_path.relations[0]].kind
                == RelationKind::Partition
            && label.scoped_relations.is_empty();
        if is_legacy_partition {
            self.with_segment_map(root, label, |map| {
                ngff_label_map::remap_ids_in_place(&mut ids, &[map.map()])
            })?;
        } else if stored_domain != display_domain {
            let mut displayed = HashMap::<u64, u64>::new();
            for id in &mut ids {
                if *id == 0 {
                    continue;
                }
                let mapped = if let Some(mapped) = displayed.get(id) {
                    *mapped
                } else {
                    let source = EntityKey {
                        domain: stored_domain.clone(),
                        id: match stored_scope {
                            IdScope::Dataset => ScopedId::dataset(*id),
                            IdScope::Timepoint => ScopedId::at_time(t, *id),
                        },
                    };
                    let mapped = identity_resolver
                        .resolve(source, display_domain)
                        .map_err(|error| error.to_string())?
                        .map_or(0, |entity| entity.id.local_id);
                    displayed.insert(*id, mapped);
                    mapped
                };
                *id = mapped;
            }
        }
        let alpha = (opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
        let mut rgba = vec![0u8; width as usize * height as usize * 4];
        let paint = measurement.and_then(|(name, column, range)| {
            data.tables
                .iter()
                .find(|v| v.name == name)
                .and_then(|table| {
                    table
                        .columns
                        .get(column)
                        .map(|(_, values)| (table, values, range))
                })
        });
        let review_filter = review_filter
            .map(
                |(name, toggled_only, gate, highlight_gate)| -> Result<_, String> {
                    if let Some(label_name) = name.strip_prefix("@label:") {
                        let review =
                            self.load_sparse_review(root, &Self::label_review_name(label_name))?;
                        return Ok(LabelReviewFilter::Labels(review, toggled_only));
                    }
                    let table = Self::table(&data, name)?;
                    let review = self.review(root, table)?;
                    let gate = gate.map(|gate| Self::gate_mask(table, gate)).transpose()?;
                    let highlight_gate = highlight_gate
                        .map(|gate| Self::gate_mask(table, gate))
                        .transpose()?;
                    Ok(LabelReviewFilter::Objects(
                        table,
                        review,
                        toggled_only,
                        gate,
                        highlight_gate,
                    ))
                },
            )
            .transpose()?;
        let display_colors = color_domain == display_domain;
        let mut projected_colors: HashMap<u64, Option<u64>> = HashMap::new();
        for y in 0..height {
            for x in 0..width {
                let hx = (x0 + x - halo_x0) as usize;
                let hy = (y0 + y - halo_y0) as usize;
                let id = ids[hy * halo_w as usize + hx];
                if id == 0 || (has_selection && !selected_ids.contains(&id)) {
                    continue;
                }
                let mut gate_highlight = false;
                if let Some(filter) = &review_filter {
                    match filter {
                        LabelReviewFilter::Objects(
                            table,
                            review,
                            toggled_only,
                            gate,
                            highlight_gate,
                        ) => {
                            let Some(&row) = table.rows_by_id.get(&id) else {
                                continue;
                            };
                            let (toggled, deleted) = logical_review_flags(table, review, row);
                            if deleted
                                || (*toggled_only && !toggled)
                                || gate.as_ref().is_some_and(|mask| !mask[row])
                            {
                                continue;
                            }
                            gate_highlight = highlight_gate.as_ref().is_some_and(|mask| mask[row]);
                        }
                        LabelReviewFilter::Labels(review, toggled_only) => {
                            let state = review.flags(id, Some(t));
                            if state.deleted == Some(true)
                                || (*toggled_only && state.toggled == Some(false))
                            {
                                continue;
                            }
                        }
                    }
                }
                let at = |xx: isize, yy: isize| -> u64 {
                    if xx < 0 || yy < 0 || xx >= halo_w as isize {
                        0
                    } else {
                        ids.get(yy as usize * halo_w as usize + xx as usize)
                            .copied()
                            .unwrap_or(0)
                    }
                };
                let boundary = at(hx as isize - 1, hy as isize) != id
                    || at(hx as isize + 1, hy as isize) != id
                    || at(hx as isize, hy as isize - 1) != id
                    || at(hx as isize, hy as isize + 1) != id;
                let fragment_id = fragment_ids
                    .as_ref()
                    .map(|stored| stored[hy * halo_w as usize + hx]);
                let fragment_edge = !boundary
                    && fragment_ids.as_ref().is_some_and(|stored| {
                        let own = fragment_id.unwrap_or(id);
                        let at = |xx: isize, yy: isize| -> u64 {
                            if xx < 0 || yy < 0 || xx >= halo_w as isize {
                                own
                            } else {
                                stored
                                    .get(yy as usize * halo_w as usize + xx as usize)
                                    .copied()
                                    .unwrap_or(own)
                            }
                        };
                        // Both sides draw the internal seam, making it two pixels thick at this
                        // pyramid level. The black/white pattern below remains visible on any
                        // segment colour.
                        [(-1, 0), (1, 0), (0, -1), (0, 1)].iter().any(|&(dx, dy)| {
                            let other = at(hx as isize + dx, hy as isize + dy);
                            other != own
                        })
                    });
                if outline && !boundary && !fragment_edge {
                    continue;
                }
                let color = if gate_highlight && boundary {
                    [255, 207, 74, 255]
                } else if let Some((table, values, [lo, hi])) = paint {
                    let Some(&row) = table.rows_by_id.get(&id) else {
                        continue;
                    };
                    let Some(value) = values[row] else { continue };
                    if value < lo || value > hi {
                        continue;
                    }
                    measurement_color((value - lo) / (hi - lo).max(f64::EPSILON))
                } else {
                    let projected = if let Some(projected) = projected_colors.get(&id) {
                        *projected
                    } else {
                        let source = EntityKey {
                            domain: display_domain.clone(),
                            id: match display_scope {
                                IdScope::Dataset => ScopedId::dataset(id),
                                IdScope::Timepoint => ScopedId::at_time(t, id),
                            },
                        };
                        let projected = identity_resolver
                            .resolve(source, color_domain)
                            .map_err(|error| error.to_string())?
                            .map(|entity| entity.id.local_id);
                        projected_colors.insert(id, projected);
                        projected
                    };
                    let Some(projected) = projected else { continue };
                    if display_colors {
                        label
                            .colors
                            .get(&id)
                            .copied()
                            .unwrap_or_else(|| hashed_domain_color(color_domain, projected))
                    } else {
                        hashed_domain_color(color_domain, projected)
                    }
                };
                // Fragment mode preserves the segment hue while making its constituent fragments
                // unambiguous. Interior fills get a stable light/dark tint; internal seams use an
                // alternating neutral pattern so they contrast with every possible label colour.
                let color = if fragment_edge {
                    if (x + y) % 4 < 2 {
                        [255, 255, 255, color[3]]
                    } else {
                        [12, 12, 12, color[3]]
                    }
                } else if let Some(fragment) = fragment_id {
                    let variant = fragment.wrapping_mul(0x9e37_79b9_7f4a_7c15) % 3;
                    let tint = |channel: u8| match variant {
                        0 => (u16::from(channel) * 3 / 4) as u8,
                        2 => ((u16::from(channel) * 3 + 255) / 4) as u8,
                        _ => channel,
                    };
                    [tint(color[0]), tint(color[1]), tint(color[2]), color[3]]
                } else {
                    color
                };
                let out = (y as usize * width as usize + x as usize) * 4;
                rgba[out..out + 3].copy_from_slice(&color[..3]);
                rgba[out + 3] = ((alpha as u16 * color[3] as u16) / 255) as u8;
            }
        }
        palace_png::RgbaFrame::new(width, height, rgba).map_err(|e| e.to_string())
    }

    /// Render a label group that is still owned by a background job and therefore deliberately
    /// absent from ordinary feature discovery. The caller must resolve and ownership-check the
    /// path; accepting a client-supplied filesystem path here would bypass dataset isolation.
    pub fn staged_label_tile(
        &self,
        staging: &Path,
        level: usize,
        tile_x: u32,
        tile_y: u32,
        edge: u32,
        outline: bool,
        opacity: f32,
        z: u32,
    ) -> Result<Vec<u8>, String> {
        self.staged_label_plane_tile(
            staging,
            OrthogonalPlane::Xy,
            level,
            z,
            tile_x,
            tile_y,
            edge,
            outline,
            opacity,
        )
    }

    /// Render one source-aligned tile from a staged job result in any orthogonal plane.
    #[allow(clippy::too_many_arguments)]
    pub fn staged_label_plane_tile(
        &self,
        staging: &Path,
        plane: OrthogonalPlane,
        level: usize,
        cut: u32,
        tile_u: u32,
        tile_v: u32,
        edge: u32,
        outline: bool,
        opacity: f32,
    ) -> Result<Vec<u8>, String> {
        let label = open_staged_label(staging)?;
        render_staged_label_plane_tile(
            &label, plane, level, cut, tile_u, tile_v, edge, outline, opacity,
        )
    }

    pub fn staged_label_levels(&self, staging: &Path) -> Result<Vec<[u32; 3]>, String> {
        Ok(open_staged_label(staging)?.levels)
    }

    #[cfg(test)]
    pub fn inspect_label(
        &self,
        root: &Path,
        name: &str,
        x: u32,
        y: u32,
        z: u32,
    ) -> Result<LabelInspection, String> {
        self.inspect_label_at(root, name, x, y, z, 0)
    }

    /// [`Self::inspect_label`] at timepoint `t`.
    pub fn inspect_label_at(
        &self,
        root: &Path,
        name: &str,
        x: u32,
        y: u32,
        z: u32,
        t: u32,
    ) -> Result<LabelInspection, String> {
        let data = self.dataset(root)?;
        let label = data
            .labels
            .iter()
            .find(|item| item.name == name)
            .ok_or("unknown label layer")?;
        let (values, _, _) = self.read_label_region(label, 0, x, y, 1, 1, z, t)?;
        let fragment = if label.segment_map.is_none() && label.region_graph.is_none() {
            self.dense_label_edits
                .value(self, root, label, t, [x, y, z], values[0])?
        } else {
            values[0]
        };
        let resolver = LabelIdentityResolver {
            store: self,
            root,
            data: &data,
            label,
        };
        let metadata = resolver.graph().metadata();
        let scoped = |scope: IdScope, local_id| match scope {
            IdScope::Dataset => ScopedId::dataset(local_id),
            IdScope::Timepoint => ScopedId::at_time(t, local_id),
        };
        let stored_entity = (fragment != 0).then(|| EntityKey {
            domain: metadata.stored_domain.clone(),
            id: scoped(metadata.domains[&metadata.stored_domain].scope, fragment),
        });
        let display_entity = stored_entity
            .clone()
            .map(|stored| {
                resolver
                    .resolve(stored, &metadata.default_display_domain)
                    .map_err(|error| error.to_string())
            })
            .transpose()?
            .flatten();
        let id = display_entity
            .as_ref()
            .map_or(0, |entity| entity.id.local_id);
        let atlas = label.properties.get(&id).or_else(|| data.atlas.get(&id));
        let segment_map_revision = self.with_segment_map(root, label, |map| map.revision())?;
        let mut related_entities = BTreeMap::new();
        if let Some(display) = display_entity.clone() {
            for (domain, description) in &metadata.domains {
                if domain == &metadata.default_display_domain
                    || resolver
                        .graph()
                        .path(&metadata.default_display_domain, domain)
                        .is_err()
                {
                    continue;
                }
                if let Some(entity) = resolver
                    .resolve(display.clone(), domain)
                    .map_err(|error| error.to_string())?
                {
                    related_entities.insert(description.role.clone(), entity);
                }
            }
        }
        Ok(LabelInspection {
            id,
            fragment: (metadata.stored_domain != metadata.default_display_domain)
                .then_some(fragment),
            segment_map_revision,
            stored_entity,
            display_entity,
            related_entities,
            name: atlas.and_then(|v| v.name.clone()),
            acronym: atlas.and_then(|v| v.acronym.clone()),
        })
    }

    #[cfg(test)]
    pub fn query_objects(
        &self,
        root: &Path,
        name: &str,
        bounds: [f64; 6],
        max: usize,
    ) -> Result<ObjectQueryResult, String> {
        self.query_objects_filtered(root, name, bounds, max, false, None, true, None)
    }

    /// Objects of one table inside `bounds`; `time` restricts a timed table to that timepoint.
    #[allow(clippy::too_many_arguments)]
    pub fn query_objects_filtered(
        &self,
        root: &Path,
        name: &str,
        bounds: [f64; 6],
        max: usize,
        toggled_only: bool,
        gate: Option<&GateDefinition>,
        include_values: bool,
        time: Option<u32>,
    ) -> Result<ObjectQueryResult, String> {
        let data = self.dataset(root)?;
        let table = data
            .objects
            .iter()
            .find(|item| item.name == name)
            .ok_or("unknown object table")?;
        let review = self.review(root, table)?;
        let mut matches = self.matching_rows(root, table, bounds, toggled_only, gate, time)?;
        let total = matches.len();
        // Above `max`, show the same deterministic, unbiased subset the 3D view uses instead of
        // nothing: an identity hash below a quantized keep fraction (see `decimation_threshold`).
        let decimated = total > max;
        if let Some(threshold) = decimation_threshold(total, max) {
            matches.retain(|&row| decimation_key(table, row) < threshold);
            matches.truncate(max);
        }
        let points = matches
            .into_iter()
            .map(|row| ObjectPoint {
                row,
                id: table.ids.as_ref().and_then(|ids| ids.get(row)).copied(),
                x: table.positions[row][2],
                y: table.positions[row][1],
                z: table.positions[row][0],
                values: if include_values {
                    table
                        .columns
                        .iter()
                        .map(|(_, values)| match values {
                            ColumnValues::Number(v) => v[row].is_finite().then_some(v[row]),
                            ColumnValues::Text(_) => None,
                        })
                        .collect()
                } else {
                    Vec::new()
                },
                toggled: logical_review_flags(table, &review, row).0,
            })
            .collect();
        Ok(ObjectQueryResult {
            points,
            total,
            too_dense: false,
            decimated,
        })
    }

    /// The detections table `name` and its tracking set.
    fn tracked(
        &self,
        root: &Path,
        name: &str,
    ) -> Result<
        (
            Arc<DatasetFeatures>,
            usize,
            Arc<crate::tracking::TrackingSet>,
        ),
        String,
    > {
        let data = self.dataset(root)?;
        let index = data
            .objects
            .iter()
            .position(|table| table.name == name)
            .ok_or("unknown object table")?;
        let set = data.objects[index]
            .tracking
            .clone()
            .ok_or("object table has no tracking result")?;
        Ok((data, index, set))
    }

    fn detection_point(
        table: &ObjectTable,
        set: &crate::tracking::TrackingSet,
        row: usize,
    ) -> crate::tracking::DetectionPoint {
        let [z, y, x] = table.positions[row];
        crate::tracking::DetectionPoint {
            row,
            id: table.ids.as_ref().and_then(|ids| ids.get(row)).copied(),
            t: set.time_of_row[row],
            x,
            y,
            z,
        }
    }

    /// One track: its detections in time order and its neighbours.
    pub fn tracking_track(
        &self,
        root: &Path,
        name: &str,
        track: u64,
    ) -> Result<crate::tracking::TrackDetail, String> {
        let (data, index, set) = self.tracked(root, name)?;
        let table = &data.objects[index];
        let node = set.tracks.get(&track).ok_or("unknown track")?;
        Ok(crate::tracking::TrackDetail {
            track_id: track,
            t_start: node.t_start,
            t_end: node.t_end,
            start_reason: node.start_reason,
            end_reason: node.end_reason,
            parents: node.parents.clone(),
            children: node.children.clone(),
            detections: node
                .rows
                .iter()
                .map(|&row| Self::detection_point(table, &set, row))
                .collect(),
            name: set.names.get(&track).cloned(),
        })
    }

    pub fn tracking_lineage(
        &self,
        root: &Path,
        name: &str,
        track: u64,
        up: Option<u32>,
        down: Option<u32>,
    ) -> Result<crate::tracking::LineageResponse, String> {
        let (_, _, set) = self.tracked(root, name)?;
        if !set.tracks.contains_key(&track) {
            return Err("unknown track".into());
        }
        Ok(set.lineage(track, up, down, 2_000))
    }

    fn lineage_annotation_path(&self, root: &Path, name: &str) -> PathBuf {
        let mut hash = 0xcbf29ce484222325_u64;
        for byte in name.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        self.state_dataset_dir(root)
            .unwrap_or_else(|| root.join(".rozt-state"))
            .join("lineage-annotations")
            .join(format!("{hash:016x}.json"))
    }

    fn read_lineage_annotations(
        &self,
        root: &Path,
        name: &str,
    ) -> Result<LineageAnnotationSnapshot, String> {
        let key = (root.to_owned(), name.to_owned());
        let mut cache = self
            .lineage_annotations
            .lock()
            .map_err(|_| "lineage annotation cache lock was poisoned")?;
        if let Some(snapshot) = cache.get(&key) {
            return Ok(snapshot.clone());
        }
        let path = self.lineage_annotation_path(root, name);
        let snapshot = if path.is_file() {
            serde_json::from_slice(&fs::read(&path).map_err(|error| error.to_string())?)
                .map_err(|error| format!("read {}: {error}", path.display()))?
        } else {
            LineageAnnotationSnapshot::default()
        };
        cache.insert(key, snapshot.clone());
        Ok(snapshot)
    }

    fn write_lineage_annotations(
        &self,
        root: &Path,
        name: &str,
        snapshot: &LineageAnnotationSnapshot,
    ) -> Result<(), String> {
        let path = self.lineage_annotation_path(root, name);
        let parent = path
            .parent()
            .ok_or("lineage annotation path has no parent")?;
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        let temporary = path.with_extension("json.tmp");
        let bytes = serde_json::to_vec_pretty(snapshot).map_err(|error| error.to_string())?;
        fs::write(&temporary, bytes).map_err(|error| error.to_string())?;
        fs::rename(&temporary, &path).map_err(|error| error.to_string())
    }

    pub fn lineage_annotations(
        &self,
        root: &Path,
        name: &str,
    ) -> Result<LineageAnnotationSnapshot, String> {
        // Validate the table name before looking up a sidecar. This also prevents creating
        // annotation state for an arbitrary route component.
        let _ = self.tracked(root, name)?;
        self.read_lineage_annotations(root, name)
    }

    fn division_outcome(
        daughters: &[u64],
        calls: &BTreeMap<u64, DaughterOutcome>,
    ) -> DivisionOutcome {
        if daughters
            .iter()
            .any(|daughter| !calls.contains_key(daughter))
        {
            return DivisionOutcome::Unreviewed;
        }
        if daughters.iter().any(|daughter| {
            matches!(
                calls[daughter],
                DaughterOutcome::Uncertain | DaughterOutcome::NotAssessable
            )
        }) {
            return DivisionOutcome::Uncertain;
        }
        let present = daughters
            .iter()
            .filter(|daughter| calls[daughter] == DaughterOutcome::Present)
            .count();
        if present == daughters.len() {
            DivisionOutcome::Both
        } else if present == 0 {
            DivisionOutcome::Neither
        } else {
            DivisionOutcome::One
        }
    }

    pub fn mutate_lineage_annotations(
        &self,
        root: &Path,
        name: &str,
        mutation: LineageAnnotationMutation,
    ) -> Result<LineageAnnotationSnapshot, String> {
        let (_, _, tracking) = self.tracked(root, name)?;
        let key = (root.to_owned(), name.to_owned());
        let mut cache = self
            .lineage_annotations
            .lock()
            .map_err(|_| "lineage annotation cache lock was poisoned")?;
        if !cache.contains_key(&key) {
            let path = self.lineage_annotation_path(root, name);
            let snapshot = if path.is_file() {
                serde_json::from_slice(&fs::read(&path).map_err(|error| error.to_string())?)
                    .map_err(|error| format!("read {}: {error}", path.display()))?
            } else {
                LineageAnnotationSnapshot::default()
            };
            cache.insert(key.clone(), snapshot);
        }
        let current = cache.get(&key).expect("inserted annotation snapshot");
        if current.revision != mutation.expected_revision {
            return Err(format!(
                "revision conflict: expected {}, current {}",
                mutation.expected_revision, current.revision
            ));
        }
        let mut next = current.clone();
        let validate_key = |key: &str| -> Result<String, String> {
            let key = key.trim();
            if key.is_empty() || key.len() > 128 {
                Err("property key must contain 1–128 bytes".into())
            } else {
                Ok(key.to_owned())
            }
        };
        match mutation.change {
            LineageAnnotationOperation::SetProperty { target, key, value } => {
                let key = validate_key(&key)?;
                match target {
                    LineagePropertyTarget::Track { track_id } => {
                        if !tracking.tracks.contains_key(&track_id) {
                            return Err("unknown track".into());
                        }
                        next.tracks.entry(track_id).or_default().insert(key, value);
                    }
                    LineagePropertyTarget::Lineage { lineage_id } => {
                        if !tracking
                            .lineage_of_track
                            .values()
                            .any(|id| *id == lineage_id)
                        {
                            return Err("unknown lineage".into());
                        }
                        next.lineages
                            .entry(lineage_id)
                            .or_default()
                            .insert(key, value);
                    }
                }
            }
            LineageAnnotationOperation::RemoveProperty { target, key } => {
                let key = validate_key(&key)?;
                let properties = match target {
                    LineagePropertyTarget::Track { track_id } => next.tracks.get_mut(&track_id),
                    LineagePropertyTarget::Lineage { lineage_id } => {
                        next.lineages.get_mut(&lineage_id)
                    }
                };
                if let Some(properties) = properties {
                    properties.remove(&key);
                }
                next.tracks.retain(|_, properties| !properties.is_empty());
                next.lineages.retain(|_, properties| !properties.is_empty());
            }
            LineageAnnotationOperation::SetDaughterOutcome {
                parent_track_id,
                daughter_track_id,
                outcome,
            } => {
                let parent = tracking
                    .tracks
                    .get(&parent_track_id)
                    .ok_or("unknown parent track")?;
                let daughters: Vec<u64> = parent.children.iter().map(|edge| edge.track).collect();
                if daughters.len() < 2 {
                    return Err("selected track is not a division event".into());
                }
                if !daughters.contains(&daughter_track_id) {
                    return Err("selected daughter does not belong to this division".into());
                }
                let division =
                    next.divisions
                        .entry(parent_track_id)
                        .or_insert_with(|| DivisionAnnotation {
                            parent_track_id,
                            daughters: BTreeMap::new(),
                            suggestions: BTreeMap::new(),
                            outcome: DivisionOutcome::Unreviewed,
                            suggested_outcome: None,
                        });
                division.daughters.insert(daughter_track_id, outcome);
                division
                    .daughters
                    .retain(|daughter, _| daughters.contains(daughter));
                division.outcome = Self::division_outcome(&daughters, &division.daughters);
            }
            LineageAnnotationOperation::ClearDaughterOutcome {
                parent_track_id,
                daughter_track_id,
            } => {
                let parent = tracking
                    .tracks
                    .get(&parent_track_id)
                    .ok_or("unknown parent track")?;
                let daughters: Vec<u64> = parent.children.iter().map(|edge| edge.track).collect();
                if !daughters.contains(&daughter_track_id) {
                    return Err("selected daughter does not belong to this division".into());
                }
                if let Some(division) = next.divisions.get_mut(&parent_track_id) {
                    division.daughters.remove(&daughter_track_id);
                    division.outcome = Self::division_outcome(&daughters, &division.daughters);
                    if division.daughters.is_empty() {
                        next.divisions.remove(&parent_track_id);
                    }
                }
            }
            LineageAnnotationOperation::SetDaughterSuggestion {
                parent_track_id,
                daughter_track_id,
                suggestion,
            } => {
                let parent = tracking
                    .tracks
                    .get(&parent_track_id)
                    .ok_or("unknown parent track")?;
                let daughters: Vec<u64> = parent.children.iter().map(|edge| edge.track).collect();
                if daughters.len() < 2 || !daughters.contains(&daughter_track_id) {
                    return Err("suggested daughter does not belong to this division".into());
                }
                if suggestion.model.trim().is_empty() || suggestion.model.len() > 256 {
                    return Err("suggestion model must contain 1–256 bytes".into());
                }
                if suggestion
                    .confidence
                    .is_some_and(|confidence| !(0.0..=1.0).contains(&confidence))
                {
                    return Err("suggestion confidence must be between zero and one".into());
                }
                let division =
                    next.divisions
                        .entry(parent_track_id)
                        .or_insert_with(|| DivisionAnnotation {
                            parent_track_id,
                            daughters: BTreeMap::new(),
                            suggestions: BTreeMap::new(),
                            outcome: DivisionOutcome::Unreviewed,
                            suggested_outcome: None,
                        });
                division.suggestions.insert(daughter_track_id, suggestion);
                let suggested_calls = division
                    .suggestions
                    .iter()
                    .map(|(daughter, suggestion)| (*daughter, suggestion.outcome))
                    .collect();
                division.suggested_outcome =
                    Some(Self::division_outcome(&daughters, &suggested_calls));
            }
            LineageAnnotationOperation::ClearDaughterSuggestion {
                parent_track_id,
                daughter_track_id,
            } => {
                let parent = tracking
                    .tracks
                    .get(&parent_track_id)
                    .ok_or("unknown parent track")?;
                let daughters: Vec<u64> = parent.children.iter().map(|edge| edge.track).collect();
                if let Some(division) = next.divisions.get_mut(&parent_track_id) {
                    division.suggestions.remove(&daughter_track_id);
                    let suggested_calls: BTreeMap<_, _> = division
                        .suggestions
                        .iter()
                        .map(|(daughter, suggestion)| (*daughter, suggestion.outcome))
                        .collect();
                    division.suggested_outcome = (!division.suggestions.is_empty())
                        .then(|| Self::division_outcome(&daughters, &suggested_calls));
                    if division.suggestions.is_empty() && division.daughters.is_empty() {
                        next.divisions.remove(&parent_track_id);
                    }
                }
            }
            LineageAnnotationOperation::ClearDivision { parent_track_id } => {
                if !tracking.tracks.contains_key(&parent_track_id) {
                    return Err("unknown parent track".into());
                }
                next.divisions.remove(&parent_track_id);
            }
        }
        next.revision = next.revision.wrapping_add(1);
        self.write_lineage_annotations(root, name, &next)?;
        cache.insert(key, next.clone());
        Ok(next)
    }

    pub fn tracking_overview(
        &self,
        root: &Path,
        name: &str,
        min_branch_events: usize,
        bubbles_only: bool,
        bubble_frames: u32,
        limit: usize,
    ) -> Result<Vec<crate::tracking::LineageComponent>, String> {
        let (_, _, set) = self.tracked(root, name)?;
        let annotations = self.read_lineage_annotations(root, name)?;
        let mut overview = set.overview(min_branch_events, bubbles_only, bubble_frames, limit);
        for component in &mut overview {
            let lineage_id = set.lineage_of(component.root).unwrap_or(component.root);
            component.properties = annotations
                .lineages
                .get(&lineage_id)
                .cloned()
                .unwrap_or_default();
            for (parent, annotation) in &annotations.divisions {
                if set.lineage_of(*parent) != Some(lineage_id) {
                    continue;
                }
                if annotation.outcome != DivisionOutcome::Unreviewed {
                    component.annotated_divisions += 1;
                }
                match annotation.outcome {
                    DivisionOutcome::Both => component.both += 1,
                    DivisionOutcome::One => component.one += 1,
                    DivisionOutcome::Neither => component.neither += 1,
                    DivisionOutcome::Uncertain => component.uncertain += 1,
                    DivisionOutcome::Unreviewed => {}
                }
            }
        }
        Ok(overview)
    }

    /// The track and timepoint of a detection id (an object row or a label pixel value).
    pub fn tracking_resolve(
        &self,
        root: &Path,
        name: &str,
        id: u64,
    ) -> Result<crate::tracking::Resolved, String> {
        let (data, index, set) = self.tracked(root, name)?;
        let row = *data.objects[index]
            .rows_by_id
            .get(&id)
            .ok_or("detection id is not in the table")?;
        Ok(crate::tracking::Resolved {
            id,
            row,
            track_id: set.track_of(row).ok_or("row has no track")?,
            t: set.time_of_row[row],
        })
    }

    /// Track trails around timepoint `t`: every track with a detection inside `bounds` at `t`,
    /// as a polyline through its detections from `t - back` to `t + forward`, plus connectors
    /// to parents and children whose ends fall inside that window. With `drift`, every point is
    /// moved into timepoint `t`'s stage position, so trails show cell motion and not stage
    /// motion. At most `max_tracks` tracks, chosen deterministically by id hash.
    #[allow(clippy::too_many_arguments)]
    pub fn tracking_trails(
        &self,
        root: &Path,
        name: &str,
        t: u32,
        back: u32,
        forward: u32,
        bounds: [f64; 6],
        drift: bool,
        max_tracks: usize,
        only: Option<&[u64]>,
        any_time: bool,
    ) -> Result<crate::tracking::TrailsResponse, String> {
        let (data, index, set) = self.tracked(root, name)?;
        let table = &data.objects[index];
        let lo = t.saturating_sub(back);
        let hi = t.saturating_add(forward);
        let mut tracks: BTreeSet<u64> = match only {
            Some(only) => only
                .iter()
                .copied()
                .filter(|id| set.tracks.contains_key(id))
                .collect(),
            // Every track with a detection in view anywhere in the window.
            None if any_time => self
                .matching_rows(root, table, bounds, false, None, None)?
                .into_iter()
                .filter(|&row| (lo..=hi).contains(&set.time_of_row[row]))
                .filter_map(|row| set.track_of(row))
                .collect(),
            None => self
                .matching_rows(root, table, bounds, false, None, Some(t))?
                .into_iter()
                .filter_map(|row| set.track_of(row))
                .collect(),
        };
        let total = tracks.len();
        if tracks.len() > max_tracks {
            let threshold = decimation_threshold(tracks.len(), max_tracks);
            tracks.retain(|id| threshold.is_none_or(|limit| splitmix64(*id) < limit));
            while tracks.len() > max_tracks {
                tracks.pop_last();
            }
        }
        let drift = drift.then_some(set.drift_voxels.as_ref()).flatten();
        let place = |row: usize| -> [f64; 4] {
            let [z, mut y, mut x] = table.positions[row];
            let tp = set.time_of_row[row];
            if let Some(offsets) = drift {
                let at = |time: u32| offsets.get(time as usize).copied().unwrap_or([0.0, 0.0]);
                let [dy0, dx0] = at(tp);
                let [dy1, dx1] = at(t);
                y += dy1 - dy0;
                x += dx1 - dx0;
            }
            [f64::from(tp), z, y, x]
        };
        let in_window = |row: usize| (lo..=hi).contains(&set.time_of_row[row]);
        let mut segments = Vec::new();
        // (kind, row): a division at the dividing track's last row, a merge at the merged
        // track's first row. Either side of the event being drawn is enough to show it.
        let mut events = BTreeSet::new();
        for track in &tracks {
            let node = &set.tracks[track];
            let rows: Vec<usize> = node
                .rows
                .iter()
                .copied()
                .filter(|&r| in_window(r))
                .collect();
            // The track's own path, broken where frames are missing: gap closures are drawn as
            // separate connectors, like gap links between tracks.
            let mut piece: Vec<[f64; 4]> = Vec::new();
            for (index, &row) in rows.iter().enumerate() {
                if index > 0 {
                    let previous = rows[index - 1];
                    if set.time_of_row[row] > set.time_of_row[previous] + 1 {
                        segments.push(crate::tracking::TrailSegment {
                            track: *track,
                            kind: None,
                            points: std::mem::take(&mut piece),
                        });
                        segments.push(crate::tracking::TrailSegment {
                            track: *track,
                            kind: Some(3),
                            points: vec![place(previous), place(row)],
                        });
                    }
                }
                piece.push(place(row));
            }
            if !piece.is_empty() {
                segments.push(crate::tracking::TrailSegment {
                    track: *track,
                    kind: None,
                    points: piece,
                });
            }
            let first = node.rows[0];
            let last = *node.rows.last().expect("non-empty");
            for edge in &node.parents {
                let parent_last = *set.tracks[&edge.track].rows.last().expect("non-empty");
                if in_window(first) && in_window(parent_last) {
                    segments.push(crate::tracking::TrailSegment {
                        track: *track,
                        kind: Some(edge.kind),
                        points: vec![place(parent_last), place(first)],
                    });
                }
                if edge.kind == 1 {
                    events.insert((1u8, parent_last, edge.track));
                }
            }
            if node.parents.iter().any(|edge| edge.kind == 2) {
                events.insert((2, first, *track));
            }
            if node.children.iter().any(|edge| edge.kind == 1) {
                events.insert((1, last, *track));
            }
            for edge in node.children.iter().filter(|edge| edge.kind == 2) {
                events.insert((2, set.tracks[&edge.track].rows[0], edge.track));
            }
        }
        let events = events
            .into_iter()
            .filter(|&(_, row, _)| in_window(row))
            .map(|(kind, row, track)| crate::tracking::TrailEvent {
                track,
                kind,
                at: place(row),
            })
            .collect();
        Ok(crate::tracking::TrailsResponse {
            t,
            total_tracks: total,
            drift_applied: drift.is_some(),
            segments,
            events,
        })
    }

    /// A numeric column over time for each of `tracks`.
    pub fn tracking_series(
        &self,
        root: &Path,
        name: &str,
        tracks: &[u64],
        column: &str,
    ) -> Result<Vec<crate::tracking::TrackSeries>, String> {
        let (data, index, set) = self.tracked(root, name)?;
        let table = &data.objects[index];
        let values = Self::numeric_column(table, column)?;
        let elapsed = set
            .elapsed_column
            .as_deref()
            .and_then(|c| Self::numeric_column(table, c).ok());
        tracks
            .iter()
            .map(|track| {
                let node = set
                    .tracks
                    .get(track)
                    .ok_or_else(|| format!("unknown track {track}"))?;
                Ok(crate::tracking::TrackSeries {
                    track_id: *track,
                    points: node
                        .rows
                        .iter()
                        .map(|&row| crate::tracking::SeriesPoint {
                            t: set.time_of_row[row],
                            elapsed: elapsed.map(|e| e[row]).filter(|v| v.is_finite()),
                            value: values[row].is_finite().then_some(values[row]),
                            id: table.ids.as_ref().map(|ids| ids[row]),
                        })
                        .collect(),
                })
            })
            .collect()
    }

    /// The population band of a column over time: the tracks with a detection inside `bounds`
    /// at `t` (and passing `gate`), summarised per timepoint as quantiles, plus up to
    /// `max_lines` of their series for thin lines.
    #[allow(clippy::too_many_arguments)]
    pub fn tracking_band(
        &self,
        root: &Path,
        name: &str,
        column: &str,
        t: u32,
        bounds: [f64; 6],
        gate: Option<&GateDefinition>,
        max_lines: usize,
    ) -> Result<crate::tracking::BandResponse, String> {
        let (data, index, set) = self.tracked(root, name)?;
        let table = &data.objects[index];
        let values = Self::numeric_column(table, column)?;
        let tracks: BTreeSet<u64> = self
            .matching_rows(root, table, bounds, false, gate, Some(t))?
            .into_iter()
            .filter_map(|row| set.track_of(row))
            .collect();
        let mut by_time: BTreeMap<u32, Vec<f64>> = BTreeMap::new();
        for track in &tracks {
            for &row in &set.tracks[track].rows {
                if values[row].is_finite() {
                    by_time
                        .entry(set.time_of_row[row])
                        .or_default()
                        .push(values[row]);
                }
            }
        }
        let bins = by_time
            .into_iter()
            .map(|(t, mut v)| {
                v.sort_by(f64::total_cmp);
                let q = |p: f64| v[((p * (v.len() - 1) as f64).round() as usize).min(v.len() - 1)];
                crate::tracking::BandBin {
                    t,
                    count: v.len(),
                    p10: q(0.1),
                    p50: q(0.5),
                    p90: q(0.9),
                }
            })
            .collect();
        let mut sample: Vec<u64> = tracks.iter().copied().collect();
        sample.sort_by_key(|id| (splitmix64(*id), *id));
        sample.truncate(max_lines);
        sample.sort_unstable();
        Ok(crate::tracking::BandResponse {
            tracks: tracks.len(),
            bins,
            lines: self.tracking_series(root, name, &sample, column)?,
        })
    }

    pub fn inspect_object(
        &self,
        root: &Path,
        name: &str,
        row: usize,
    ) -> Result<serde_json::Value, String> {
        let data = self.dataset(root)?;
        let table = data
            .objects
            .iter()
            .find(|item| item.name == name)
            .ok_or("unknown object table")?;
        let p = *table
            .positions
            .get(row)
            .ok_or("object row is outside the table")?;
        let review = self.review(root, table)?;
        let id = table.ids.as_ref().and_then(|ids| ids.get(row)).copied();
        let (toggled, deleted) = logical_review_flags(table, &review, row);
        let mut columns = serde_json::Map::new();
        for (name, values) in &table.columns {
            let value = match values {
                ColumnValues::Number(v) => {
                    if v[row].is_finite() {
                        serde_json::json!(v[row])
                    } else {
                        serde_json::Value::Null
                    }
                }
                ColumnValues::Text(v) => serde_json::json!(v[row]),
            };
            columns.insert(name.clone(), value);
        }
        Ok(
            serde_json::json!({"row":row,"id":id,"x":p[2],"y":p[1],"z":p[0],"toggled":toggled,"deleted":deleted,"columns":columns}),
        )
    }

    pub fn inspect_object_id(
        &self,
        root: &Path,
        name: &str,
        id: u64,
    ) -> Result<serde_json::Value, String> {
        let data = self.dataset(root)?;
        let table = Self::table(&data, name)?;
        let row = table
            .rows_by_id
            .get(&id)
            .copied()
            .ok_or("object ID is not present in the table")?;
        self.inspect_object(root, name, row)
    }

    pub fn region_counts(
        &self,
        root: &Path,
        label_name: &str,
        object_name: &str,
    ) -> Result<Vec<RegionCount>, String> {
        let data = self.dataset(root)?;
        let label = data
            .labels
            .iter()
            .find(|v| v.name == label_name)
            .ok_or("unknown label layer")?;
        let table = data
            .objects
            .iter()
            .find(|v| v.name == object_name)
            .ok_or("unknown object table")?;
        let shape = label.levels[0];
        let mut counts = HashMap::<u64, usize>::new();
        let mut tiles = HashMap::<(u32, u32, u32), (Vec<u64>, u32)>::new();
        const EDGE: u32 = 256;
        for p in &table.positions {
            let x = p[2].round() as i64;
            let y = p[1].round() as i64;
            let z = p[0].round() as i64;
            if x < 0
                || y < 0
                || z < 0
                || x >= shape[0] as i64
                || y >= shape[1] as i64
                || z >= shape[2] as i64
            {
                continue;
            }
            let (x, y, z) = (x as u32, y as u32, z as u32);
            let key = (z, y / EDGE, x / EDGE);
            if !tiles.contains_key(&key) {
                let x0 = key.2 * EDGE;
                let y0 = key.1 * EDGE;
                let w = EDGE.min(shape[0] - x0);
                let h = EDGE.min(shape[1] - y0);
                let (ids, _, _) = self.read_label_region(label, 0, x0, y0, w, h, z, 0)?;
                tiles.insert(key, (ids, w));
            }
            let (ids, w) = &tiles[&key];
            let id = ids[((y % EDGE) * *w + (x % EDGE)) as usize];
            *counts.entry(id).or_default() += 1;
        }
        let mut result = counts
            .into_iter()
            .map(|(id, count)| {
                let atlas = label.properties.get(&id).or_else(|| data.atlas.get(&id));
                RegionCount {
                    id,
                    name: atlas.and_then(|v| v.name.clone()),
                    acronym: atlas.and_then(|v| v.acronym.clone()),
                    count,
                }
            })
            .collect::<Vec<_>>();
        result.sort_by(|a, b| b.count.cmp(&a.count).then(a.id.cmp(&b.id)));
        Ok(result)
    }

    fn label_array(
        &self,
        label: &LabelLayer,
        level: usize,
    ) -> Result<Arc<CachedLabelArray>, String> {
        let path = label.paths[level].clone();
        let key = (label.root.clone(), path.clone());
        if let Some(array) = self
            .label_arrays
            .lock()
            .map_err(|_| "label array cache lock was poisoned")?
            .get_cloned(&key)
        {
            return Ok(array);
        }
        let opened = Arc::new(CachedLabelArray {
            info: read_array_info(&label.root, &path).map_err(|error| error.to_string())?,
            reader: LocalArrayReader::open(&label.root, &path)?,
        });
        let mut arrays = self
            .label_arrays
            .lock()
            .map_err(|_| "label array cache lock was poisoned")?;
        if let Some(existing) = arrays.get_cloned(&key) {
            return Ok(existing);
        }
        arrays.insert(key, opened.clone());
        Ok(opened)
    }

    #[allow(clippy::too_many_arguments)]
    fn read_label_plane_region(
        &self,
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
        let array = self.label_array(label, level)?;
        let mut start = vec![0; array.info.shape.len()];
        let mut shape = vec![1; array.info.shape.len()];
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
        let bytes = array.reader.read_region(&start, &shape)?;
        let values = decode_ids(&bytes, &array.info.dtype)?;
        Ok((values, width, height))
    }

    #[allow(clippy::too_many_arguments)]
    fn read_label_region(
        &self,
        label: &LabelLayer,
        level: usize,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        z: u32,
        t: u32,
    ) -> Result<(Vec<u64>, u32, u32), String> {
        self.read_label_plane_region(label, level, OrthogonalPlane::Xy, x, y, width, height, z, t)
    }
}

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
