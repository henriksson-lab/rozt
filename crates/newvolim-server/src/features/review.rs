use fs2::FileExt;
use newvolim_protocol::{
    ExportPopulation, ExportRequest, GateClause, GateDefinition, GateEvaluateRequest,
    GateEvaluateResponse, GatePlotKind, GatePlotRequest, GatePlotResponse, GateReviewMutation,
    GateReviewOperation, HistogramBin, ReviewMutation, ReviewOperation, ReviewSummary,
    ScatterPoint, TypedPopulation,
};
use ngff_label_map::{IdScope, ScopedId};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
    sync::Arc,
};

use super::store::{catalog::FeatureCatalog, review_gate_store::ReviewGateStore};
use super::{
    label_map_adapter::{domain_to_wire, entity_to_engine, generation_to_wire},
    model::{category_id, ColumnValues, DatasetFeatures, ObjectTable, ReviewDisk, ReviewFlags},
    operations::{
        logical_review_flags, normalize_review_overlay, point_in_polygon, rebuild_review_bitsets,
    },
};
use crate::scalar_predicates::{CompiledScalarPredicates, RangeOrder, ScalarRange};
use crate::versioned_document::next_durable_revision;

struct CategoryExclusion<'a> {
    values: &'a ColumnValues,
    excluded: HashSet<u64>,
    included: HashSet<String>,
}

impl CategoryExclusion<'_> {
    fn excludes(&self, row: usize) -> bool {
        (!self.included.is_empty()
            && !self.values.category(row).is_some_and(|value| self.included.contains(value.as_ref())))
            || self.values.as_numbers().and_then(|values| values.get(row)).copied()
                .and_then(category_id).is_some_and(|id| self.excluded.contains(&id))
    }
}

/// Owns review, gate, and population-export behavior for discovered feature tables.
///
/// Both fields are Arc-backed authorities. Cloning this service preserves the single catalog,
/// review revision cache, and evaluated-gate token identity used by scene composition.
#[derive(Clone)]
pub(crate) struct ReviewFeatures {
    pub(super) catalog: FeatureCatalog,
    review_gates: ReviewGateStore,
}

impl ReviewFeatures {
    pub(super) fn new(catalog: FeatureCatalog, review_gates: ReviewGateStore) -> Self {
        Self {
            catalog,
            review_gates,
        }
    }

    pub(super) fn clear_gate_tokens(&self) -> Result<(), String> {
        self.review_gates.clear_gate_tokens()
    }

    pub(super) fn retain_gate_tokens_for_roots(
        &self,
        roots: &std::collections::HashSet<PathBuf>,
    ) -> Result<(), String> {
        self.review_gates.retain_gate_tokens_for_roots(roots)
    }

    pub(super) fn invalidate_dataset(&self, root: &Path) -> Result<(), String> {
        self.review_gates.invalidate_dataset(root)
    }

    pub(super) fn dataset(&self, root: &Path) -> Result<Arc<DatasetFeatures>, String> {
        self.catalog.dataset(root)
    }

    fn state_dataset_dir(&self, root: &Path) -> Option<PathBuf> {
        self.catalog.state_dataset_dir(root)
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

    fn validate_feature_name(name: &str) -> Result<(), String> {
        if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\']) {
            Err("invalid segmentation name".into())
        } else {
            Ok(())
        }
    }
    /// Rows of one table inside `bounds` that pass review mode and gate, in grid order. With
    /// `time` set, a timed table contributes only that timepoint's rows; a timeless table is
    /// unaffected.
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
        let categories = gate
            .map(|gate| Self::category_exclusions(table, gate))
            .transpose()?
            .unwrap_or_default();
        let gate = gate
            .filter(|gate| {
                gate.all
                    .iter()
                    .any(|clause| !matches!(clause, GateClause::Categories { .. }))
            })
            .map(|gate| Self::gate_mask_without_categories(table, gate))
            .transpose()?;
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
            if deleted
                || (toggled_only && !toggled)
                || gate.as_ref().is_some_and(|mask| !mask[row])
                || categories.iter().any(|category| category.excludes(row))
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

    pub(super) fn label_review_name(name: &str) -> String {
        format!("label--{name}")
    }

    pub(super) fn load_sparse_review(&self, root: &Path, name: &str) -> Result<ReviewDisk, String> {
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
            deleted: deleted as u64,
            reviewable: true,
            recently_deleted,
            can_undo: false,
            total_known: false,
            domain: review.domain.as_ref().map(domain_to_wire).or_else(|| {
                data.labels
                    .iter()
                    .find(|label| label.name == name)
                    .and_then(|label| label.identity_graph.as_ref())
                    .map(|graph| domain_to_wire(&graph.metadata().default_display_domain))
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
    ) -> Result<ReviewSummary, super::FeatureMutationError> {
        Self::validate_feature_name(name).map_err(super::FeatureMutationError::invalid)?;
        if mutation.ids.iter().any(|id| *id == 0) {
            return Err(super::FeatureMutationError::invalid(
                "label ID zero is background",
            ));
        }
        let key = Self::label_review_name(name);
        let _lock = self
            .lock_review(root, &key)
            .map_err(super::FeatureMutationError::invalid)?;
        let current = self
            .load_sparse_review(root, &key)
            .map_err(super::FeatureMutationError::invalid)?;
        if current.revision != mutation.expected_revision {
            return Err(super::FeatureMutationError::conflict(format!(
                "review revision conflict: expected {}, current {}",
                mutation.expected_revision, current.revision
            )));
        }
        let mut next = current;
        if matches!(mutation.operation, ReviewOperation::Undo) {
            return Err(super::FeatureMutationError::invalid(
                "there is no gate application to undo",
            ));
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
                    let entity = entity_to_engine(entity);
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
        next.revision = next_durable_revision(next.revision)
            .map_err(|error| super::FeatureMutationError::invalid(error.to_string()))?;
        self.write_review_zarr(root, &key, &next)?;
        Ok(self.label_review_summary(root, name)?)
    }

    pub(super) fn review_dir(&self, root: &Path, name: &str) -> PathBuf {
        if let Some(dataset) = self.state_dataset_dir(root) {
            dataset.join(name).join("default")
        } else {
            root.join("tables").join(name).join("reviews/default")
        }
    }

    pub(super) fn review_path(&self, root: &Path, name: &str) -> PathBuf {
        self.review_dir(root, name).join("review.json")
    }

    pub(super) fn lock_review(&self, root: &Path, name: &str) -> Result<File, String> {
        let directory = self.review_dir(root, name);
        let parent = directory.parent().ok_or("review path has no parent")?;
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        let lock = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(parent.join("default.lock"))
            .map_err(|error| error.to_string())?;
        FileExt::lock_exclusive(&lock).map_err(|error| error.to_string())?;
        Ok(lock)
    }

    pub(super) fn load_review_disk(
        &self,
        root: &Path,
        table: &ObjectTable,
    ) -> Result<ReviewDisk, String> {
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
        } else if self.catalog.has_state_root()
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

    pub(super) fn read_review_zarr(path: &Path) -> Result<ReviewDisk, String> {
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
            .filter(|value| !value.is_null())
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

    pub(super) fn write_review_zarr(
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

    pub(super) fn sync_tree(path: &Path) -> Result<(), String> {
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

    pub(super) fn review(&self, root: &Path, table: &ObjectTable) -> Result<ReviewDisk, String> {
        self.review_gates
            .review_or_load(root, &table.name, || self.load_review_disk(root, table))
    }

    pub fn review_summary(&self, root: &Path, name: &str) -> Result<ReviewSummary, String> {
        let data = self.dataset(root)?;
        let table = Self::table(&data, name)?;
        let review = self.load_review_disk(root, table)?;
        self.review_gates
            .replace_review((root.to_owned(), name.to_owned()), review.clone())?;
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
            total: table.positions.len() as u64,
            toggled: toggled as u64,
            deleted: deleted as u64,
            reviewable: table.ids.is_some(),
            recently_deleted,
            can_undo: review.undo_states.is_some(),
            total_known: true,
            domain: review.domain.as_ref().map(domain_to_wire).or_else(|| {
                table
                    .ids
                    .as_ref()
                    .map(|_| domain_to_wire(&table.identity_domain()))
            }),
        })
    }

    pub fn mutate_review(
        &self,
        root: &Path,
        name: &str,
        mutation: ReviewMutation,
    ) -> Result<ReviewSummary, super::FeatureMutationError> {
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
                    let entity = entity_to_engine(entity);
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
        let expected_revision = mutation.expected_revision;
        let operation = mutation.operation;
        self.review_gates.update_review(
            key,
            latest,
            expected_revision,
            |next| {
                next.domain = Some(domain);
                if matches!(operation, ReviewOperation::Undo) {
                    next.states = next
                        .undo_states
                        .take()
                        .ok_or("there is no gate application to undo")?;
                } else {
                    next.undo_states = None;
                    for id in ids {
                        let state = next.states.entry(id).or_default();
                        match operation {
                            ReviewOperation::Include => state.toggled = Some(true),
                            ReviewOperation::Exclude => state.toggled = Some(false),
                            ReviewOperation::Delete => state.deleted = Some(true),
                            ReviewOperation::Restore => state.deleted = Some(false),
                            ReviewOperation::Undo => unreachable!(),
                        }
                        match operation {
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
                normalize_review_overlay(table, next);
                rebuild_review_bitsets(table, next);
                next.revision =
                    next_durable_revision(next.revision).map_err(|error| error.to_string())?;
                Ok(())
            },
            |next| self.write_review_zarr(root, name, next),
        )?;
        Ok(self.review_summary(root, name)?)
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

    fn gateable_numeric_column<'a>(
        table: &'a ObjectTable,
        name: &str,
    ) -> Result<&'a [f64], String> {
        if table.identity_column.as_deref() == Some(name) {
            return Err(format!("identity column {name} is not gateable"));
        }
        Self::numeric_column(table, name)
    }

    fn category_exclusions<'a>(
        table: &'a ObjectTable,
        gate: &GateDefinition,
    ) -> Result<Vec<CategoryExclusion<'a>>, String> {
        let mut compiled = Vec::new();
        for clause in &gate.all {
            if let GateClause::Categories { categories } = clause {
                let values = table.columns.iter().find(|(name, _)| *name == categories.column)
                    .map(|(_, values)| values).ok_or_else(|| format!("unknown gate column {}", categories.column))?;
                if !categories.excluded.is_empty() {
                    Self::gateable_numeric_column(table, &categories.column)?;
                }
                if !categories.excluded.is_empty() || !categories.included.is_empty() {
                    compiled.push(CategoryExclusion {
                        values,
                        excluded: categories.excluded.iter().copied().collect(),
                        included: categories.included.iter().cloned().collect(),
                    });
                }
            }
        }
        Ok(compiled)
    }

    pub(super) fn gate_mask(
        table: &ObjectTable,
        gate: &GateDefinition,
    ) -> Result<Vec<bool>, String> {
        let categories = Self::category_exclusions(table, gate)?;
        let mut mask = Self::gate_mask_without_categories(table, gate)?;
        if !categories.is_empty() {
            for (row, included) in mask.iter_mut().enumerate() {
                *included = *included && !categories.iter().any(|category| category.excludes(row));
            }
        }
        Ok(mask)
    }

    fn gate_mask_without_categories(
        table: &ObjectTable,
        gate: &GateDefinition,
    ) -> Result<Vec<bool>, String> {
        let mut mask = vec![true; table.positions.len()];
        let ranges = CompiledScalarPredicates::compile(
            gate.all.iter().filter_map(|clause| match clause {
                GateClause::Range { range } => Some(ScalarRange {
                    column: &range.column,
                    minimum: range.min,
                    maximum: range.max,
                }),
                _ => None,
            }),
            RangeOrder::Normalize,
            |name| {
                let values = Self::gateable_numeric_column(table, name)?;
                let (index, _) = table
                    .columns
                    .iter()
                    .enumerate()
                    .find(|(_, (column, _))| column == name)
                    .ok_or_else(|| format!("unknown gate column {name}"))?;
                if values.len() != table.positions.len() {
                    return Err(format!(
                        "gate column {name} has {} rows but the object table has {}",
                        values.len(),
                        table.positions.len()
                    ));
                }
                Ok(index)
            },
        )?;
        ranges.intersect_mask(&mut mask, |index, row| {
            Ok(table.columns[*index]
                .1
                .as_numbers()
                .map(|values| values[row]))
        })?;
        for clause in &gate.all {
            match clause {
                GateClause::Range { .. } | GateClause::Categories { .. } => {}
                GateClause::Polygon { polygon } => {
                    if polygon.vertices.len() < 3 {
                        return Err("polygon gate needs at least three vertices".into());
                    }
                    let xs = Self::gateable_numeric_column(table, &polygon.x)?;
                    let ys = Self::gateable_numeric_column(table, &polygon.y)?;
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
                    let values = if track.stat == newvolim_protocol::TrackStat::Length {
                        vec![0.0; table.positions.len()]
                    } else {
                        Self::gateable_numeric_column(table, &track.column)?.to_vec()
                    };
                    let set = table
                        .tracking
                        .as_ref()
                        .ok_or("a track gate needs a detections table with tracking")?;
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
        let mut total = 0u64;
        let mut matching = 0u64;
        let mut missing = 0u64;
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
            density_size: density_size.map(|[width, height]| [width as u32, height as u32]),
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
        let (token, expires_in_seconds) =
            self.review_gates
                .issue_gate(root, name, review.revision, request.gate)?;
        Ok(GateEvaluateResponse {
            matching: matching as u64,
            changed_if_replaced: changed_if_replaced as u64,
            gate_token: token.clone(),
            review_revision: review.revision,
            expires_in_seconds,
            population: TypedPopulation {
                domain: domain_to_wire(&table.identity_domain()),
                generation: generation_to_wire(table.population_generation(review.revision)),
                count: matching as u64,
                token,
            },
        })
    }

    pub fn mutate_review_from_gate(
        &self,
        root: &Path,
        name: &str,
        mutation: GateReviewMutation,
    ) -> Result<ReviewSummary, super::FeatureMutationError> {
        let data = self.dataset(root)?;
        let table = Self::table(&data, name)?;
        let _disk_lock = self.lock_review(root, name)?;
        let ids = table
            .ids
            .as_ref()
            .ok_or("object table has no stable identity column")?;
        let expected_revision = mutation.expected_revision;
        let operation = mutation.operation;
        let gate = if let Some(token) = mutation.gate_token.as_deref() {
            self.review_gates
                .resolve_gate(token, root, name, expected_revision)?
        } else {
            mutation.gate.ok_or("gate or gateToken is required")?
        };
        let mask = Self::gate_mask(table, &gate)?;
        let key = (root.to_owned(), name.to_owned());
        let latest = self.load_review_disk(root, table)?;
        self.review_gates.update_review(
            key,
            latest,
            expected_revision,
            |next| {
                next.undo_states = Some(next.states.clone());
                for (row, id) in ids.iter().copied().enumerate() {
                    if logical_review_flags(table, next, row).1 {
                        continue;
                    }
                    let toggled = match operation {
                        GateReviewOperation::Replace => mask[row],
                        GateReviewOperation::Include if mask[row] => true,
                        GateReviewOperation::Exclude if mask[row] => false,
                        _ => continue,
                    };
                    next.states.entry(id).or_default().toggled = Some(toggled);
                }
                normalize_review_overlay(table, next);
                rebuild_review_bitsets(table, next);
                next.revision =
                    next_durable_revision(next.revision).map_err(|error| error.to_string())?;
                Ok(())
            },
            |next| self.write_review_zarr(root, name, next),
        )?;
        Ok(self.review_summary(root, name)?)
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
}
