//! Persisted monotonic identities for mutable datasets.
//!
//! NGFF metadata digests describe layout, not pixel content.  This store supplies the missing
//! publication generation: every ROZT-controlled mutation bumps the dataset, and that generation
//! becomes part of all downstream source/cache identities.

use std::{
    collections::BTreeMap,
    fs::{File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
};

use fs2::FileExt;
use newvolim_protocol::DatasetVersion;
use serde::{Deserialize, Serialize};

const SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct PersistedVersions {
    schema_version: u32,
    next_version: u64,
    versions: BTreeMap<String, DatasetVersion>,
}

impl Default for PersistedVersions {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            next_version: 1,
            versions: BTreeMap::new(),
        }
    }
}

#[derive(Debug)]
struct Inner {
    file: Option<PathBuf>,
    persisted: PersistedVersions,
}

impl Inner {
    fn lock_disk(&self) -> Result<Option<File>, String> {
        let Some(file) = self.file.as_deref() else {
            return Ok(None);
        };
        let parent = file
            .parent()
            .ok_or_else(|| format!("{} has no parent directory", file.display()))?;
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("create {}: {error}", parent.display()))?;
        let lock_path = parent.join("dataset-versions.lock");
        let lock = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|error| format!("open {}: {error}", lock_path.display()))?;
        lock.lock_exclusive()
            .map_err(|error| format!("lock {}: {error}", lock_path.display()))?;
        Ok(Some(lock))
    }

    fn refresh_from_disk(&mut self) -> Result<(), String> {
        if let Some(file) = self.file.as_deref().filter(|path| path.is_file()) {
            self.persisted = decode(file)?;
        }
        Ok(())
    }

    fn save(&self) -> Result<(), String> {
        let Some(file) = self.file.as_deref() else {
            return Ok(());
        };
        let parent = file
            .parent()
            .ok_or_else(|| format!("{} has no parent directory", file.display()))?;
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("create {}: {error}", parent.display()))?;
        static TEMPORARY_ID: AtomicU64 = AtomicU64::new(0);
        let temporary = parent.join(format!(
            ".dataset-versions.{}.{}.tmp",
            std::process::id(),
            TEMPORARY_ID.fetch_add(1, Ordering::Relaxed)
        ));
        let bytes =
            serde_json::to_vec_pretty(&self.persisted).map_err(|error| error.to_string())?;
        let mut output = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)
            .map_err(|error| format!("create {}: {error}", temporary.display()))?;
        output
            .write_all(&bytes)
            .map_err(|error| format!("write {}: {error}", temporary.display()))?;
        output
            .sync_all()
            .map_err(|error| format!("sync {}: {error}", temporary.display()))?;
        drop(output);
        std::fs::rename(&temporary, file)
            .map_err(|error| format!("publish {}: {error}", file.display()))?;
        File::open(parent)
            .and_then(|directory| directory.sync_all())
            .map_err(|error| format!("sync {}: {error}", parent.display()))
    }
}

#[derive(Clone, Debug, Default)]
pub struct DatasetVersionStore {
    inner: Arc<Mutex<Inner>>,
}

impl Default for Inner {
    fn default() -> Self {
        Self {
            file: None,
            persisted: PersistedVersions::default(),
        }
    }
}

impl DatasetVersionStore {
    pub fn open(state_root: Option<&Path>) -> Result<Self, String> {
        let file = state_root.map(|root| root.join("dataset-versions.json"));
        let persisted = match file.as_deref() {
            Some(path) if path.is_file() => decode(path)?,
            _ => PersistedVersions::default(),
        };
        Ok(Self {
            inner: Arc::new(Mutex::new(Inner { file, persisted })),
        })
    }

    pub fn version(&self, dataset: &str) -> Result<DatasetVersion, String> {
        self.versions_for([dataset])?
            .get(dataset)
            .copied()
            .ok_or_else(|| "dataset version was not allocated".to_owned())
    }

    /// Resolve several current versions with at most one durable rewrite.
    pub fn versions_for<'a>(
        &self,
        datasets: impl IntoIterator<Item = &'a str>,
    ) -> Result<BTreeMap<String, DatasetVersion>, String> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "dataset version store lock was poisoned".to_owned())?;
        let _disk_lock = inner.lock_disk()?;
        inner.refresh_from_disk()?;
        let previous = inner.persisted.clone();
        let mut changed = false;
        let mut resolved = BTreeMap::new();
        for dataset in datasets {
            let version = if let Some(version) = inner.persisted.versions.get(dataset).copied() {
                version
            } else {
                let version = DatasetVersion(inner.persisted.next_version.max(1));
                inner.persisted.next_version = version.0.saturating_add(1);
                inner.persisted.versions.insert(dataset.to_owned(), version);
                changed = true;
                version
            };
            resolved.insert(dataset.to_owned(), version);
        }
        if changed {
            if let Err(error) = inner.save() {
                inner.persisted = previous;
                return Err(error);
            }
        }
        Ok(resolved)
    }

    pub fn bump(&self, dataset: &str) -> Result<DatasetVersion, String> {
        self.mutate(dataset, true)
    }

    fn mutate(&self, dataset: &str, force_new: bool) -> Result<DatasetVersion, String> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "dataset version store lock was poisoned".to_owned())?;
        let _disk_lock = inner.lock_disk()?;
        inner.refresh_from_disk()?;
        if !force_new {
            if let Some(version) = inner.persisted.versions.get(dataset).copied() {
                return Ok(version);
            }
        }
        let previous = inner.persisted.clone();
        let version = DatasetVersion(inner.persisted.next_version.max(1));
        inner.persisted.next_version = version.0.saturating_add(1);
        inner.persisted.versions.insert(dataset.to_owned(), version);
        if let Err(error) = inner.save() {
            inner.persisted = previous;
            return Err(error);
        }
        Ok(version)
    }
}

fn decode(path: &Path) -> Result<PersistedVersions, String> {
    let bytes = std::fs::read(path).map_err(|error| format!("read {}: {error}", path.display()))?;
    let value: PersistedVersions = serde_json::from_slice(&bytes)
        .map_err(|error| format!("decode {}: {error}", path.display()))?;
    if value.schema_version != SCHEMA_VERSION {
        return Err(format!(
            "unsupported dataset-version schema {} in {}",
            value.schema_version,
            path.display()
        ));
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_survive_restart_and_bumps_are_monotonic() {
        let directory = tempfile::tempdir().unwrap();
        let first = DatasetVersionStore::open(Some(directory.path())).unwrap();
        let a1 = first.version("a").unwrap();
        assert_eq!(first.version("a").unwrap(), a1);
        let a2 = first.bump("a").unwrap();
        let b1 = first.version("b").unwrap();
        assert!(a2.0 > a1.0);
        assert!(b1.0 > a2.0);
        drop(first);

        let reopened = DatasetVersionStore::open(Some(directory.path())).unwrap();
        assert_eq!(reopened.version("a").unwrap(), a2);
        assert_eq!(reopened.version("b").unwrap(), b1);
    }

    #[test]
    fn independent_store_handles_refresh_under_the_disk_lock() {
        let directory = tempfile::tempdir().unwrap();
        let first = DatasetVersionStore::open(Some(directory.path())).unwrap();
        let second = DatasetVersionStore::open(Some(directory.path())).unwrap();
        let a1 = first.version("a").unwrap();
        let b1 = second.version("b").unwrap();
        let a2 = first.bump("a").unwrap();
        assert!(b1.0 > a1.0);
        assert!(a2.0 > b1.0);
        assert_eq!(second.version("a").unwrap(), a2);
    }
}
