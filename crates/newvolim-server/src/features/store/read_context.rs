use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use newvolim_protocol::{GateClause, GateDefinition};
use ngff_label_map::ScopedId;

use crate::features::{
    model::{DatasetFeatures, ObjectTable, ReviewDisk, ReviewFlags},
    operations::{logical_review_flags, point_in_polygon, rebuild_review_bitsets},
};

use super::{
    catalog::FeatureCatalog,
    labels::{identity_segment_maps::IdentitySegmentMaps, state::LabelFeatureStore},
    query_store::ObjectQueryStore,
    tracking::state::TrackingFeatureStore,
};

/// Read-side feature capabilities shared by label and tracking services.
///
/// Every field is an actual cache/authority owner. Cloning this context preserves the Arc-backed
/// cache identities without giving either service access to unrelated composition-root operations.
#[derive(Clone)]
pub(super) struct FeatureReadContext {
    pub(super) catalog: FeatureCatalog,
    pub(super) labels: LabelFeatureStore,
    pub(super) identity_maps: IdentitySegmentMaps,
    pub(super) queries: ObjectQueryStore,
    pub(super) tracking: TrackingFeatureStore,
}

impl FeatureReadContext {
    pub(super) fn dataset(&self, root: &Path) -> Result<Arc<DatasetFeatures>, String> {
        self.catalog.dataset(root)
    }

    pub(super) fn state_dataset_dir(&self, root: &Path) -> Option<PathBuf> {
        self.catalog.state_dataset_dir(root)
    }

    #[cfg(test)]
    pub(super) fn label_review_name(name: &str) -> String {
        format!("label--{name}")
    }

    fn review_dir(&self, root: &Path, name: &str) -> PathBuf {
        if let Some(dataset) = self.state_dataset_dir(root) {
            dataset.join(name).join("default")
        } else {
            root.join("tables").join(name).join("reviews/default")
        }
    }

    #[cfg(test)]
    pub(super) fn load_sparse_review(&self, root: &Path, name: &str) -> Result<ReviewDisk, String> {
        let directory = self.review_dir(root, name);
        if directory.join("zarr.json").is_file() {
            Self::read_review_zarr(&directory)
        } else {
            Ok(ReviewDisk::default())
        }
    }

    fn load_review_disk(&self, root: &Path, table: &ObjectTable) -> Result<ReviewDisk, String> {
        let directory = self.review_dir(root, &table.name);
        let legacy = directory.join("review.json");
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
            serde_json::from_slice(&fs::read(&legacy).map_err(|error| error.to_string())?)
                .map_err(|error| format!("read {}: {error}", legacy.display()))?
        } else if self.catalog.state_root.is_some()
            && root
                .join("tables")
                .join(&table.name)
                .join("reviews/default/zarr.json")
                .is_file()
        {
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

    pub(super) fn review(&self, root: &Path, table: &ObjectTable) -> Result<ReviewDisk, String> {
        self.queries
            .review_gates
            .review_or_load(root, &table.name, || self.load_review_disk(root, table))
    }

    pub(super) fn read_review_zarr(path: &Path) -> Result<ReviewDisk, String> {
        let metadata: serde_json::Value = serde_json::from_slice(
            &fs::read(path.join("zarr.json")).map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        let revision = metadata
            .pointer("/attributes/revision")
            .and_then(|v| v.as_u64())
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

    pub(super) fn table<'a>(
        data: &'a DatasetFeatures,
        name: &str,
    ) -> Result<&'a ObjectTable, String> {
        data.objects
            .iter()
            .find(|table| table.name == name)
            .ok_or_else(|| "unknown object table".into())
    }

    pub(super) fn numeric_column<'a>(
        table: &'a ObjectTable,
        name: &str,
    ) -> Result<&'a [f64], String> {
        table
            .columns
            .iter()
            .find_map(|(column, values)| (column == name).then_some(values))
            .ok_or_else(|| format!("unknown gate column {name}"))?
            .as_numbers()
            .ok_or_else(|| format!("gate column {name} is not numeric"))
    }

    pub(super) fn gate_mask(
        table: &ObjectTable,
        gate: &GateDefinition,
    ) -> Result<Vec<bool>, String> {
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
                    let values = if track.stat == newvolim_protocol::TrackStat::Length {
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
                    for (included, time) in mask.iter_mut().zip(times) {
                        *included &= *time == frame.t;
                    }
                }
            }
        }
        Ok(mask)
    }

    pub(super) fn matching_rows(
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
            let point = &table.positions[row];
            if frame.is_some_and(|(time, times)| times[row] != time) {
                continue;
            }
            let (toggled, deleted) = logical_review_flags(table, &review, row);
            if deleted || (toggled_only && !toggled) || gate.as_ref().is_some_and(|mask| !mask[row])
            {
                continue;
            }
            if point[2] >= bounds[0]
                && point[2] <= bounds[1]
                && point[1] >= bounds[2]
                && point[1] <= bounds[3]
                && (!table.has_z || (point[0] >= bounds[4] && point[0] <= bounds[5]))
            {
                rows.push(row);
            }
        }
        Ok(rows)
    }
}
