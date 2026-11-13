//! Revisioned sparse level-zero overrides for dense integer label images.

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use newvolim_protocol::OrthogonalPlane;
use serde::{Deserialize, Serialize};

use super::model::LabelLayer;
use crate::versioned_document::next_durable_revision;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
struct Voxel {
    t: u32,
    x: u32,
    y: u32,
    z: u32,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
struct Value {
    id: u64,
    edit: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Change {
    voxel: Voxel,
    before: Option<Value>,
    after: Option<Value>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Transaction {
    changes: Vec<Change>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Disk {
    revision: u64,
    cursor: usize,
    overrides: Vec<(Voxel, Value)>,
    history: Vec<Transaction>,
}

struct Loaded {
    disk: Disk,
    values: HashMap<Voxel, Value>,
}

#[derive(Clone, Default)]
pub(super) struct DenseLabelEdits {
    loaded: Arc<Mutex<HashMap<PathBuf, Loaded>>>,
}

impl DenseLabelEdits {
    fn path(state_dataset_dir: Option<PathBuf>, label: &LabelLayer) -> Result<PathBuf, String> {
        state_dataset_dir
            .map(|dir| {
                dir.join(format!("label--{}", label.name))
                    .join("dense-label-edits.json")
            })
            .ok_or_else(|| {
                "dense label editing requires a configured server state directory".into()
            })
    }

    fn with_loaded<R, E>(
        &self,
        path: PathBuf,
        f: impl FnOnce(&mut Loaded) -> Result<R, E>,
    ) -> Result<R, E>
    where
        E: From<String>,
    {
        let mut cache = self
            .loaded
            .lock()
            .map_err(|_| E::from("dense label edit lock was poisoned".into()))?;
        if !cache.contains_key(&path) {
            let disk = if path.is_file() {
                serde_json::from_slice(
                    &fs::read(&path).map_err(|error| E::from(error.to_string()))?,
                )
                .map_err(|error| E::from(format!("read {}: {error}", path.display())))?
            } else {
                Disk::default()
            };
            let values = disk.overrides.iter().copied().collect();
            cache.insert(path.clone(), Loaded { disk, values });
        }
        f(cache.get_mut(&path).expect("inserted above"))
    }

    fn persist(path: &Path, loaded: &mut Loaded) -> Result<(), String> {
        loaded.disk.overrides = loaded
            .values
            .iter()
            .map(|(key, value)| (*key, *value))
            .collect();
        loaded
            .disk
            .overrides
            .sort_by_key(|(key, _)| (key.t, key.z, key.y, key.x));
        let parent = path.parent().ok_or("dense label edit path has no parent")?;
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        let temporary = path.with_extension(format!("json.{}.tmp", std::process::id()));
        fs::write(
            &temporary,
            serde_json::to_vec(&loaded.disk).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        fs::rename(&temporary, path).map_err(|e| e.to_string())
    }

    pub(super) fn revision(
        &self,
        state_dataset_dir: Option<PathBuf>,
        label: &LabelLayer,
    ) -> Result<u64, String> {
        if state_dataset_dir.is_none() {
            return Ok(0);
        }
        let path = Self::path(state_dataset_dir, label)?;
        self.with_loaded(path, |loaded| Ok(loaded.disk.revision))
    }

    pub(super) fn status(
        &self,
        state_dataset_dir: Option<PathBuf>,
        label: &LabelLayer,
    ) -> Result<(u64, bool, bool), String> {
        if state_dataset_dir.is_none() {
            return Ok((0, false, false));
        }
        let path = Self::path(state_dataset_dir, label)?;
        self.with_loaded(path, |loaded| {
            Ok((
                loaded.disk.revision,
                loaded.disk.cursor > 0,
                loaded.disk.cursor < loaded.disk.history.len(),
            ))
        })
    }

    pub(super) fn history(
        &self,
        state_dataset_dir: Option<PathBuf>,
        label: &LabelLayer,
        expected: u64,
        redo: bool,
    ) -> Result<(u64, usize), crate::features::FeatureMutationError> {
        let path = Self::path(state_dataset_dir, label)
            .map_err(crate::features::FeatureMutationError::invalid)?;
        self.with_loaded(path.clone(), |loaded| {
            if loaded.disk.revision != expected {
                return Err(crate::features::FeatureMutationError::revision_conflict(
                    expected,
                    loaded.disk.revision,
                ));
            }
            let transaction = if redo {
                loaded
                    .disk
                    .history
                    .get(loaded.disk.cursor)
                    .cloned()
                    .ok_or("there is no dense label edit to redo")?
            } else {
                loaded
                    .disk
                    .cursor
                    .checked_sub(1)
                    .and_then(|index| loaded.disk.history.get(index))
                    .cloned()
                    .ok_or("there is no dense label edit to undo")?
            };
            let revision = next_durable_revision(expected).map_err(|error| error.to_string())?;
            for change in &transaction.changes {
                let wanted = if redo { change.after } else { change.before };
                match wanted {
                    Some(mut value) => {
                        value.edit = revision;
                        loaded.values.insert(change.voxel, value);
                    }
                    None => {
                        loaded.values.remove(&change.voxel);
                    }
                }
            }
            if redo {
                loaded.disk.cursor += 1;
            } else {
                loaded.disk.cursor -= 1;
            }
            loaded.disk.revision = revision;
            Self::persist(&path, loaded)?;
            Ok((revision, transaction.changes.len()))
        })
    }

    pub(super) fn value(
        &self,
        state_dataset_dir: Option<PathBuf>,
        label: &LabelLayer,
        t: u32,
        xyz: [u32; 3],
        base: u64,
    ) -> Result<u64, String> {
        if state_dataset_dir.is_none() {
            return Ok(base);
        }
        let path = Self::path(state_dataset_dir, label)?;
        self.with_loaded(path, |loaded| {
            Ok(loaded
                .values
                .get(&Voxel {
                    t,
                    x: xyz[0],
                    y: xyz[1],
                    z: xyz[2],
                })
                .map_or(base, |v| v.id))
        })
    }

    /// Commit exact level-zero values. `base` is the immutable source value at each voxel; equal
    /// values remove an override. One call is one undo step.
    /// Allocate only in a namespace disjoint from immutable source IDs; retain IDs from
    /// undo history so a newly authored object never silently reuses a retired identity.
    pub(super) fn fresh_id(
        &self,
        state_dataset_dir: Option<PathBuf>,
        label: &LabelLayer,
        expected: u64,
        minimum: u64,
    ) -> Result<u64, crate::features::FeatureMutationError> {
        let path = Self::path(state_dataset_dir, label)
            .map_err(crate::features::FeatureMutationError::invalid)?;
        self.with_loaded(path, |loaded| {
            if loaded.disk.revision != expected {
                return Err(crate::features::FeatureMutationError::revision_conflict(
                    expected,
                    loaded.disk.revision,
                ));
            }
            let mut maximum = minimum.saturating_sub(1);
            for (_, v) in &loaded.disk.overrides {
                maximum = maximum.max(v.id);
            }
            for tx in &loaded.disk.history {
                for change in &tx.changes {
                    maximum = maximum
                        .max(change.before.map_or(0, |v| v.id))
                        .max(change.after.map_or(0, |v| v.id));
                }
            }
            maximum.checked_add(1).ok_or_else(|| {
                crate::features::FeatureMutationError::invalid("label identity space exhausted")
            })
        })
    }

    pub(super) fn commit(
        &self,
        state_dataset_dir: Option<PathBuf>,
        label: &LabelLayer,
        expected: u64,
        edits: &[(u32, [u32; 3], u64, u64)],
    ) -> Result<(u64, usize), crate::features::FeatureMutationError> {
        if state_dataset_dir.is_none() {
            return Err(crate::features::FeatureMutationError::invalid(
                "dense label editing requires a configured server state directory",
            ));
        }
        let path = Self::path(state_dataset_dir, label)
            .map_err(crate::features::FeatureMutationError::invalid)?;
        self.with_loaded(path.clone(), |loaded| {
            if loaded.disk.revision != expected {
                return Err(crate::features::FeatureMutationError::revision_conflict(
                    expected,
                    loaded.disk.revision,
                ));
            }
            let edit_revision = next_durable_revision(expected).map_err(|error| {
                crate::features::FeatureMutationError::invalid(error.to_string())
            })?;
            let mut changes = Vec::new();
            for &(t, xyz, base, id) in edits {
                let voxel = Voxel {
                    t,
                    x: xyz[0],
                    y: xyz[1],
                    z: xyz[2],
                };
                let before = loaded.values.get(&voxel).copied();
                let after = (id != base).then_some(Value {
                    id,
                    edit: edit_revision,
                });
                if before.map(|v| v.id) == after.map(|v| v.id) {
                    continue;
                }
                match after {
                    Some(value) => {
                        loaded.values.insert(voxel, value);
                    }
                    None => {
                        loaded.values.remove(&voxel);
                    }
                }
                changes.push(Change {
                    voxel,
                    before,
                    after,
                });
            }
            if changes.is_empty() {
                return Ok((expected, 0));
            }
            loaded.disk.history.truncate(loaded.disk.cursor);
            loaded.disk.history.push(Transaction { changes });
            loaded.disk.cursor = loaded.disk.history.len();
            loaded.disk.revision = edit_revision;
            let changed = loaded.disk.history.last().map_or(0, |tx| tx.changes.len());
            Self::persist(&path, loaded).map_err(crate::features::FeatureMutationError::invalid)?;
            Ok((edit_revision, changed))
        })
    }

    pub(super) fn apply_plane(
        &self,
        state_dataset_dir: Option<PathBuf>,
        label: &LabelLayer,
        plane: OrthogonalPlane,
        level: usize,
        origin: [u32; 2],
        size: [u32; 2],
        cut_level: u32,
        t: u32,
        ids: &mut [u64],
    ) -> Result<(), String> {
        if state_dataset_dir.is_none() {
            return Ok(());
        }
        let path = Self::path(state_dataset_dir, label)?;
        if !path.is_file()
            && !self
                .loaded
                .lock()
                .map_err(|_| "dense label edit lock was poisoned")?
                .contains_key(&path)
        {
            return Ok(());
        }
        let level_shape = label.levels[level];
        let base_shape = label.levels[0];
        let (h, v, c) = plane.axes();
        self.with_loaded(path, |loaded| {
            let mut projected = HashMap::<usize, Value>::new();
            for (voxel, value) in loaded.values.iter().filter(|(voxel, _)| voxel.t == t) {
                let xyz = [voxel.x, voxel.y, voxel.z];
                let lc = (u64::from(xyz[c]) * u64::from(level_shape[c])
                    / u64::from(base_shape[c].max(1))) as u32;
                if lc != cut_level {
                    continue;
                }
                let u = (u64::from(xyz[h]) * u64::from(level_shape[h])
                    / u64::from(base_shape[h].max(1))) as u32;
                let vcoord = (u64::from(xyz[v]) * u64::from(level_shape[v])
                    / u64::from(base_shape[v].max(1))) as u32;
                if u < origin[0]
                    || vcoord < origin[1]
                    || u >= origin[0] + size[0]
                    || vcoord >= origin[1] + size[1]
                {
                    continue;
                }
                let index =
                    (vcoord - origin[1]) as usize * size[0] as usize + (u - origin[0]) as usize;
                if projected
                    .get(&index)
                    .is_none_or(|old| old.edit <= value.edit)
                {
                    projected.insert(index, *value);
                }
            }
            for (index, value) in projected {
                if let Some(slot) = ids.get_mut(index) {
                    *slot = value.id;
                }
            }
            Ok(())
        })
    }
}
