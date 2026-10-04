//! Dataset-local label images, object tables, and atlas metadata.
//!
//! The image renderer treats intensities as floats. Labels deliberately use a separate path so
//! an id above 2^24 is never rounded on its way to picking, outlining, or an atlas lookup.

use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use fs2::FileExt;
use newvolim_io::{read_array_info, read_array_region, read_dataset_metadata};
use newvolim_protocol::ObjectOverlayRequest;
use newvolim_residency::points::{MarkerLayerStats, MarkerPoint, MarkerSet};
use ngff_object_table::{DType as NativeDType, TableReader as NativeTableReader};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FeatureManifest {
    pub labels: Vec<LabelSummary>,
    pub objects: Vec<ObjectSummary>,
    pub tables: Vec<MeasurementSummary>,
    pub segmentations: Vec<SegmentationSummary>,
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
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectSummary {
    pub name: String,
    pub count: usize,
    pub has_z: bool,
    pub columns: Vec<ObjectColumn>,
    pub identity_column: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectColumn {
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
    pub id: u64,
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
    colors: HashMap<u64, [u8; 4]>,
    properties: HashMap<u64, AtlasEntry>,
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
    ids: Option<Vec<u64>>,
    rows_by_id: HashMap<u64, usize>,
    source_toggled: Vec<bool>,
    source_deleted: Vec<bool>,
    grid: ObjectGrid,
    /// The length unit of `positions` as read, when the source declared physical coordinates
    /// (`x_um`-style column names, or a native coordinate column with a length unit). Discovery
    /// converts such positions to level-zero voxels and clears this.
    position_unit: Option<String>,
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
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReviewDisk {
    revision: u64,
    states: HashMap<u64, ReviewFlags>,
    #[serde(default)]
    deleted_order: Vec<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    undo_states: Option<HashMap<u64, ReviewFlags>>,
    #[serde(skip)]
    toggled_dense: Vec<bool>,
    #[serde(skip)]
    deleted_dense: Vec<bool>,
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
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReviewOperation {
    Include,
    Exclude,
    Delete,
    Restore,
    Undo,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewMutation {
    pub expected_revision: u64,
    pub ids: Vec<u64>,
    pub operation: ReviewOperation,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct GateDefinition {
    #[serde(default)]
    pub all: Vec<GateClause>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(untagged)]
pub enum GateClause {
    Range { range: RangeGate },
    Polygon { polygon: PolygonGate },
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
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GatePlotResponse {
    pub total: usize,
    pub matching: usize,
    pub missing: usize,
    pub x_range: [f64; 2],
    pub y_range: Option<[f64; 2]>,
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

#[derive(Clone, Default)]
pub struct FeatureStore {
    datasets: Arc<Mutex<HashMap<PathBuf, Arc<DatasetFeatures>>>>,
    reviews: Arc<Mutex<HashMap<(PathBuf, String), ReviewDisk>>>,
    gates: Arc<Mutex<HashMap<String, EvaluatedGate>>>,
    state_root: Option<Arc<PathBuf>>,
    /// The last 3D marker set per dataset, keyed by everything it was built from: a camera
    /// move re-renders with the same overlays, so only the first frame pays for the build.
    markers: Arc<Mutex<HashMap<PathBuf, (String, Arc<MarkerSet>)>>>,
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
        let data = self.dataset(root)?;
        // Everything the set depends on: the discovered tables (a rediscovery replaces the
        // Arc), each table's review revision, the requests, spacing and budget.
        let mut key = format!(
            "{:p}|{budget}|{:?}|{}",
            Arc::as_ptr(&data),
            spacing_xyz.map(f64::to_bits),
            serde_json::to_string(requests).map_err(|error| error.to_string())?
        );
        for request in requests {
            let table = Self::table(&data, &request.name)?;
            key.push_str(&format!("|{}", self.review(root, table)?.revision));
        }
        if let Some((cached_key, set)) = self
            .markers
            .lock()
            .map_err(|_| "marker cache lock was poisoned")?
            .get(root)
        {
            if *cached_key == key {
                return Ok(set.clone());
            }
        }
        let set =
            Arc::new(self.build_object_markers(root, &data, requests, spacing_xyz, budget)?);
        self.markers
            .lock()
            .map_err(|_| "marker cache lock was poisoned")?
            .insert(root.to_owned(), (key, set.clone()));
        Ok(set)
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
            let rows = self.matching_rows(
                root,
                table,
                request.bounds,
                request.toggled_only,
                gate.as_ref(),
            )?;
            selections.push((table, rows));
        }
        let total: usize = selections.iter().map(|(_, rows)| rows.len()).sum();
        let threshold = decimation_threshold(total, budget);
        let voxel_volume = spacing_xyz[0] * spacing_xyz[1] * spacing_xyz[2];
        let mut set = MarkerSet::default();
        for ((table, rows), request) in selections.into_iter().zip(requests) {
            let color_values = request
                .color_by
                .and_then(|column| table.columns.get(column))
                .and_then(|(_, values)| values.as_numbers());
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
                let color = color_values
                    .and_then(|values| request.color_range.zip(Some(values[row])))
                    .filter(|(_, value)| value.is_finite())
                    .map(|([lo, hi], value)| {
                        object_measurement_color(if hi > lo {
                            (value - lo) / (hi - lo)
                        } else {
                            0.5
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
                    rgba: [color[0], color[1], color[2], 255],
                });
            }
            set.layers.push(MarkerLayerStats {
                total: rows.len() as u64,
                shown: (set.points.len() - before) as u64,
            });
        }
        Ok(set)
    }

    /// Rows of one table inside `bounds` that pass review mode and gate, in grid order.
    fn matching_rows(
        &self,
        root: &Path,
        table: &ObjectTable,
        bounds: [f64; 6],
        toggled_only: bool,
        gate: Option<&GateDefinition>,
    ) -> Result<Vec<usize>, String> {
        let review = self.review(root, table)?;
        let gate = gate.map(|gate| Self::gate_mask(table, gate)).transpose()?;
        let mut rows = Vec::new();
        for row in table
            .grid
            .candidates(bounds[2], bounds[3], bounds[0], bounds[1])
            .map(|v| v as usize)
        {
            let p = &table.positions[row];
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
        for id in mutation.ids {
            let state = next.states.entry(id).or_default();
            match mutation.operation {
                ReviewOperation::Include => state.toggled = Some(true),
                ReviewOperation::Exclude => state.toggled = Some(false),
                ReviewOperation::Delete => state.deleted = Some(true),
                ReviewOperation::Restore => state.deleted = Some(false),
                ReviewOperation::Undo => unreachable!(),
            }
            if matches!(mutation.operation, ReviewOperation::Delete) {
                next.deleted_order.retain(|existing| *existing != id);
                next.deleted_order.insert(0, id);
            }
            if matches!(mutation.operation, ReviewOperation::Restore) {
                next.deleted_order.retain(|existing| *existing != id);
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
        if let Some(found) = self
            .datasets
            .lock()
            .map_err(|_| "feature cache lock was poisoned")?
            .get(root)
            .cloned()
        {
            return Ok(found);
        }
        let loaded = Arc::new(discover(root)?);
        self.datasets
            .lock()
            .map_err(|_| "feature cache lock was poisoned")?
            .insert(root.to_owned(), loaded.clone());
        Ok(loaded)
    }

    pub fn manifest(&self, root: &Path) -> Result<FeatureManifest, String> {
        let data = self.dataset(root)?;
        let segmentations = segmentation_summaries(root, &data);
        Ok(FeatureManifest {
            labels: data
                .labels
                .iter()
                .map(|label| LabelSummary {
                    name: label.name.clone(),
                    shape_xyz: label.levels[0],
                    levels: label.levels.clone(),
                    has_color_table: !label.colors.is_empty(),
                })
                .collect(),
            objects: data.objects.iter().map(ObjectTable::summary).collect(),
            tables: data.tables.iter().map(MeasurementTable::summary).collect(),
            segmentations,
        })
    }

    fn review_dir(&self, root: &Path, name: &str) -> PathBuf {
        if let Some(state_root) = &self.state_root {
            let canonical = root.canonicalize().unwrap_or_else(|_| root.to_owned());
            let mut hash = 0xcbf29ce484222325_u64;
            for byte in canonical.to_string_lossy().as_bytes() {
                hash ^= u64::from(*byte);
                hash = hash.wrapping_mul(0x100000001b3);
            }
            state_root
                .join(format!("{hash:016x}"))
                .join(name)
                .join("default")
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
        if ids.len() % 8 != 0 || toggled.len() != ids.len() / 8 || deleted.len() != ids.len() / 8 {
            return Err("review Zarr arrays have inconsistent lengths".into());
        }
        let mut states = HashMap::with_capacity(toggled.len());
        for (row, bytes) in ids.chunks_exact(8).enumerate() {
            let id = u64::from_le_bytes(bytes.try_into().expect("eight-byte ID"));
            let flags = ReviewFlags {
                toggled: Some(toggled[row] != 0),
                deleted: Some(deleted[row] != 0),
            };
            states.insert(id, flags);
        }
        Ok(ReviewDisk {
            revision,
            states,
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
                "attributes": {"revision": review.revision, "review": "default", "version": 1, "recently_deleted": review.deleted_order, "undo_states": review.undo_states}
            }))
            .map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        let mut rows = review.states.iter().collect::<Vec<_>>();
        rows.sort_by_key(|(id, _)| **id);
        let ids = rows
            .iter()
            .flat_map(|(id, _)| id.to_le_bytes())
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
            .remove(root);
        self.markers
            .lock()
            .map_err(|_| "marker cache lock was poisoned")?
            .remove(root);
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
        if mutation.ids.len() > rows.len() {
            return Err("review mutation contains too many IDs".into());
        }
        if mutation
            .ids
            .iter()
            .any(|id| !table.rows_by_id.contains_key(id))
        {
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
        if matches!(mutation.operation, ReviewOperation::Undo) {
            next.states = next
                .undo_states
                .take()
                .ok_or("there is no gate application to undo")?;
        } else {
            next.undo_states = None;
            for id in mutation.ids {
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
        let finite_range = |values: &[f64]| {
            values
                .iter()
                .copied()
                .filter(|v| v.is_finite())
                .fold([f64::INFINITY, f64::NEG_INFINITY], |[lo, hi], v| {
                    [lo.min(v), hi.max(v)]
                })
        };
        let mut x_range = finite_range(xs);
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
                });
            }
        }
        Ok(GatePlotResponse {
            total,
            matching,
            missing,
            x_range,
            y_range,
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
            gate_token: token,
            review_revision: review.revision,
            expires_in_seconds,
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
    ) -> Result<Vec<u8>, String> {
        let data = self.dataset(root)?;
        let label = data
            .labels
            .iter()
            .find(|item| item.name == name)
            .ok_or("unknown label layer")?;
        let level = level.min(label.paths.len().saturating_sub(1));
        let shape = label.levels[level];
        let x0 = tile_x.saturating_mul(edge);
        let y0 = tile_y.saturating_mul(edge);
        if x0 >= shape[0] || y0 >= shape[1] {
            return Err("label tile lies outside the array".into());
        }
        let width = edge.min(shape[0] - x0);
        let height = edge.min(shape[1] - y0);
        let halo_x0 = x0.saturating_sub(1);
        let halo_y0 = y0.saturating_sub(1);
        let halo_x1 = (x0 + width + 1).min(shape[0]);
        let halo_y1 = (y0 + height + 1).min(shape[1]);
        let scaled_z =
            ((z as u64 * label.levels[level][2] as u64) / label.levels[0][2].max(1) as u64) as u32;
        let (ids, halo_w, _halo_h) = read_label_region(
            label,
            level,
            halo_x0,
            halo_y0,
            halo_x1 - halo_x0,
            halo_y1 - halo_y0,
            scaled_z,
        )?;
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
        for y in 0..height {
            for x in 0..width {
                let hx = (x0 + x - halo_x0) as usize;
                let hy = (y0 + y - halo_y0) as usize;
                let id = ids[hy * halo_w as usize + hx];
                if id == 0 || selected.is_some_and(|wanted| wanted != id) {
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
                            let state = review.states.get(&id).copied().unwrap_or_default();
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
                if outline && !boundary {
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
                    label
                        .colors
                        .get(&id)
                        .copied()
                        .unwrap_or_else(|| hashed_color(id))
                };
                let out = (y as usize * width as usize + x as usize) * 4;
                rgba[out..out + 3].copy_from_slice(&color[..3]);
                rgba[out + 3] = ((alpha as u16 * color[3] as u16) / 255) as u8;
            }
        }
        let frame = palace_png::RgbaFrame::new(width, height, rgba).map_err(|e| e.to_string())?;
        Ok(palace_png::encode_rgba(&frame))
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
        let label = open_staged_label(staging)?;
        render_staged_label_tile(&label, level, tile_x, tile_y, edge, outline, opacity, z)
    }

    pub fn staged_label_levels(&self, staging: &Path) -> Result<Vec<[u32; 3]>, String> {
        Ok(open_staged_label(staging)?.levels)
    }

    pub fn inspect_label(
        &self,
        root: &Path,
        name: &str,
        x: u32,
        y: u32,
        z: u32,
    ) -> Result<LabelInspection, String> {
        let data = self.dataset(root)?;
        let label = data
            .labels
            .iter()
            .find(|item| item.name == name)
            .ok_or("unknown label layer")?;
        let (values, _, _) = read_label_region(label, 0, x, y, 1, 1, z)?;
        let id = values[0];
        let atlas = label.properties.get(&id).or_else(|| data.atlas.get(&id));
        Ok(LabelInspection {
            id,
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
        self.query_objects_filtered(root, name, bounds, max, false, None)
    }

    pub fn query_objects_filtered(
        &self,
        root: &Path,
        name: &str,
        bounds: [f64; 6],
        max: usize,
        toggled_only: bool,
        gate: Option<&GateDefinition>,
    ) -> Result<ObjectQueryResult, String> {
        let data = self.dataset(root)?;
        let table = data
            .objects
            .iter()
            .find(|item| item.name == name)
            .ok_or("unknown object table")?;
        let review = self.review(root, table)?;
        let mut matches = self.matching_rows(root, table, bounds, toggled_only, gate)?;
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
                values: table
                    .columns
                    .iter()
                    .map(|(_, values)| match values {
                        ColumnValues::Number(v) => v[row].is_finite().then_some(v[row]),
                        ColumnValues::Text(_) => None,
                    })
                    .collect(),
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
                let (ids, _, _) = read_label_region(label, 0, x0, y0, w, h, z)?;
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
}

fn render_staged_label_tile(
    label: &LabelLayer,
    level: usize,
    tile_x: u32,
    tile_y: u32,
    edge: u32,
    outline: bool,
    opacity: f32,
    z: u32,
) -> Result<Vec<u8>, String> {
    let level = level.min(label.paths.len().saturating_sub(1));
    let shape = label.levels[level];
    let x0 = tile_x.saturating_mul(edge);
    let y0 = tile_y.saturating_mul(edge);
    if x0 >= shape[0] || y0 >= shape[1] {
        return Err("label tile lies outside the staged array".into());
    }
    let width = edge.min(shape[0] - x0);
    let height = edge.min(shape[1] - y0);
    let halo_x0 = x0.saturating_sub(1);
    let halo_y0 = y0.saturating_sub(1);
    let halo_x1 = (x0 + width + 1).min(shape[0]);
    let halo_y1 = (y0 + height + 1).min(shape[1]);
    let scaled_z = ((z as u64 * shape[2] as u64) / label.levels[0][2].max(1) as u64) as u32;
    let (ids, halo_width, _) = read_label_region(
        label,
        level,
        halo_x0,
        halo_y0,
        halo_x1 - halo_x0,
        halo_y1 - halo_y0,
        scaled_z,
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
    fn summary(&self) -> ObjectSummary {
        ObjectSummary {
            name: self.name.clone(),
            count: self.positions.len(),
            has_z: self.has_z,
            identity_column: self.identity_column.clone(),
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
                            name: name.clone(),
                            numeric: true,
                            range: (lo <= hi).then_some([lo, hi]),
                        }
                    }
                    ColumnValues::Text(_) => ObjectColumn {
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
    out.labels.sort_by(|a, b| a.name.cmp(&b.name));
    out.objects.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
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
fn level0_physical_transform(root: &Path) -> Result<([f64; 3], [f64; 3], [f64; 3]), String> {
    let metadata = read_dataset_metadata(root).map_err(|e| e.to_string())?;
    let multiscale = metadata
        .multiscales
        .first()
        .ok_or("dataset has no multiscales")?;
    let dataset = multiscale.datasets.first().ok_or("dataset has no levels")?;
    let rank = multiscale.axes.len();
    let mut scale = vec![1.0; rank];
    let mut translation = vec![0.0; rank];
    for transform in dataset
        .coordinate_transformations
        .iter()
        .chain(&multiscale.coordinate_transformations)
    {
        match transform {
            newvolim_io::CoordinateTransformation::Scale { scale: s } if s.len() == rank => {
                for axis in 0..rank {
                    scale[axis] *= s[axis];
                    translation[axis] *= s[axis];
                }
            }
            newvolim_io::CoordinateTransformation::Translation { translation: t }
                if t.len() == rank =>
            {
                for axis in 0..rank {
                    translation[axis] += t[axis];
                }
            }
            _ => return Err("only scale/translation transforms convert physical tables".into()),
        }
    }
    let mut out_scale = [1.0; 3];
    let mut out_translation = [0.0; 3];
    let mut unit_meters = [1e-6; 3];
    for (axis, name) in ["x", "y", "z"].into_iter().enumerate() {
        if let Some(index) = multiscale
            .axes
            .iter()
            .position(|item| item.name.eq_ignore_ascii_case(name))
        {
            out_scale[axis] = scale[index];
            out_translation[axis] = translation[index];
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
fn positions_to_voxels(root: &Path, mut table: ObjectTable) -> Option<ObjectTable> {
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
    let colors = read_label_colors(root);
    let properties = read_label_properties(root);
    Ok(LabelLayer {
        name,
        root: root.to_owned(),
        paths,
        levels,
        axes,
        colors,
        properties,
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
        colors: HashMap::new(),
        properties: HashMap::new(),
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
) -> Result<(Vec<u64>, u32, u32), String> {
    let info = read_array_info(&label.root, &label.paths[level]).map_err(|e| e.to_string())?;
    let mut start = vec![0; info.shape.len()];
    let mut shape = vec![1; info.shape.len()];
    for (i, axis) in label.axes.iter().enumerate() {
        match axis.as_str() {
            "x" => {
                start[i] = x as u64;
                shape[i] = width as u64
            }
            "y" => {
                start[i] = y as u64;
                shape[i] = height as u64
            }
            "z" => start[i] = z.min(label.levels[level][2].saturating_sub(1)) as u64,
            _ => {}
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
    let mut x = id.wrapping_mul(0x9E3779B97F4A7C15);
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
            return Err("native object identity must use an integer type".into())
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
    Ok(ObjectTable {
        name,
        positions,
        has_z: z_name.is_some(),
        columns,
        identity_column: Some(identity_column),
        ids: Some(ids),
        rows_by_id,
        source_toggled,
        source_deleted,
        grid,
        position_unit,
    })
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
        name,
        positions,
        has_z,
        columns,
        identity_column,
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
            ["label", "label_id", "instance_id", "id"]
                .iter()
                .any(|n| h.eq_ignore_ascii_case(n))
        })
        .ok_or("measurement table has no label ID column")?;
    let mut ids = Vec::new();
    let mut raw = vec![Vec::<Option<f64>>::new(); headers.len()];
    for record in reader.records() {
        let record = record.map_err(|e| e.to_string())?;
        let Some(id) = record.get(key).and_then(|v| v.trim().parse::<u64>().ok()) else {
            continue;
        };
        ids.push(id);
        for (i, column) in raw.iter_mut().enumerate() {
            column.push(record.get(i).and_then(|v| v.trim().parse().ok()))
        }
    }
    let columns = headers
        .into_iter()
        .enumerate()
        .filter(|(i, _)| *i != key && raw[*i].iter().any(Option::is_some))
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
        .or_else(|| find(&["label_id", "instance_id", "object_id", "id"]));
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
        name,
        positions,
        has_z: zi.is_some(),
        columns,
        identity_column,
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
            )
            .unwrap();
        store
            .mutate_review(
                root.path(),
                "nuclei",
                ReviewMutation {
                    expected_revision: 0,
                    ids: vec![2],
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
            bounds: [-1.0, 1e9, -1.0, 1e9, -1.0, 1e9],
            toggled_only: false,
            gate: None,
            color_by: None,
            color_range: None,
            size_by: None,
            radius_pixels: Some(2.5),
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
