//! Persistent, rebuildable catalog acceleration.
//!
//! Filesystem discovery remains authoritative. This index stores the result of a signed subtree
//! or metadata read so an incremental scan can avoid re-opening unchanged network files. A full
//! audit ignores subtree entries and refreshes them. SQLite transactions make every published
//! revision atomic; a corrupt or absent index merely causes a rebuild.

use std::{
    fs::Metadata,
    path::Path,
    sync::{Arc, Mutex},
    time::UNIX_EPOCH,
};

use rusqlite::{params, Connection, OptionalExtension};
use serde::{de::DeserializeOwned, Deserialize, Serialize};

const SCHEMA_VERSION: i64 = 1;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PathSignature {
    pub kind: u8,
    pub bytes: u64,
    pub modified_ns: u128,
    pub device: u64,
    pub inode: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub managed_generation: Option<String>,
}

impl PathSignature {
    pub fn read(path: &Path) -> Result<Self, String> {
        let metadata = std::fs::symlink_metadata(path)
            .map_err(|error| format!("stat {}: {error}", path.display()))?;
        let mut signature = Self::from_metadata(&metadata);
        if metadata.is_dir() {
            signature.managed_generation =
                std::fs::read_to_string(path.join(".rozt-generation")).ok();
        }
        Ok(signature)
    }

    fn from_metadata(metadata: &Metadata) -> Self {
        let kind = if metadata.is_dir() {
            1
        } else if metadata.is_file() {
            2
        } else if metadata.file_type().is_symlink() {
            3
        } else {
            4
        };
        let modified_ns = metadata
            .modified()
            .ok()
            .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |value| value.as_nanos());
        #[cfg(unix)]
        let (device, inode) = {
            use std::os::unix::fs::MetadataExt;
            (metadata.dev(), metadata.ino())
        };
        #[cfg(not(unix))]
        let (device, inode) = (0, 0);
        Self {
            kind,
            bytes: metadata.len(),
            modified_ns,
            device,
            inode,
            managed_generation: None,
        }
    }
}

#[derive(Clone, Default)]
pub struct CatalogIndex {
    connection: Option<Arc<Mutex<Connection>>>,
}

impl CatalogIndex {
    pub fn open(state_root: Option<&Path>) -> Result<Self, String> {
        let Some(root) = state_root else {
            return Ok(Self { connection: None });
        };
        std::fs::create_dir_all(root)
            .map_err(|error| format!("create catalog state {}: {error}", root.display()))?;
        let path = root.join("catalog.sqlite3");
        let connection = Connection::open(&path)
            .map_err(|error| format!("open catalog index {}: {error}", path.display()))?;
        connection
            .execute_batch(
                "PRAGMA journal_mode=WAL;
                 PRAGMA synchronous=NORMAL;
                 CREATE TABLE IF NOT EXISTS catalog_schema (
                     id INTEGER PRIMARY KEY CHECK (id = 1),
                     version INTEGER NOT NULL
                 );
                 INSERT OR IGNORE INTO catalog_schema (id, version) VALUES (1, 1);
                 CREATE TABLE IF NOT EXISTS catalog_subtrees (
                     source_id TEXT NOT NULL,
                     path TEXT NOT NULL,
                     signature_json TEXT NOT NULL,
                     payload_json TEXT NOT NULL,
                     PRIMARY KEY(source_id, path)
                 );
                 CREATE TABLE IF NOT EXISTS catalog_metadata (
                     path TEXT PRIMARY KEY,
                     signature_json TEXT NOT NULL,
                     payload_json TEXT NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS catalog_snapshot (
                     id INTEGER PRIMARY KEY CHECK (id = 1),
                     revision INTEGER NOT NULL,
                     updated_at_ms INTEGER NOT NULL,
                     payload_json TEXT NOT NULL
                 );",
            )
            .map_err(|error| format!("initialize catalog index: {error}"))?;
        let version: i64 = connection
            .query_row("SELECT version FROM catalog_schema WHERE id=1", [], |row| {
                row.get(0)
            })
            .map_err(|error| error.to_string())?;
        if version != SCHEMA_VERSION {
            return Err(format!(
                "unsupported catalog index schema {version}, expected {SCHEMA_VERSION}"
            ));
        }
        Ok(Self {
            connection: Some(Arc::new(Mutex::new(connection))),
        })
    }

    pub fn load_subtree<T: DeserializeOwned>(
        &self,
        source_id: &str,
        path: &Path,
        signature: &PathSignature,
    ) -> Result<Option<T>, String> {
        let Some(connection) = &self.connection else {
            return Ok(None);
        };
        let connection = connection
            .lock()
            .map_err(|_| "catalog index lock was poisoned".to_owned())?;
        let row: Option<(String, String)> = connection
            .query_row(
                "SELECT signature_json, payload_json FROM catalog_subtrees
                 WHERE source_id=?1 AND path=?2",
                params![source_id, path_key(path)],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|error| error.to_string())?;
        decode_if_signature(row, signature)
    }

    pub fn save_subtree<T: Serialize>(
        &self,
        source_id: &str,
        path: &Path,
        signature: &PathSignature,
        value: &T,
    ) -> Result<(), String> {
        let Some(connection) = &self.connection else {
            return Ok(());
        };
        let signature = serde_json::to_string(signature).map_err(|error| error.to_string())?;
        let payload = serde_json::to_string(value).map_err(|error| error.to_string())?;
        connection
            .lock()
            .map_err(|_| "catalog index lock was poisoned".to_owned())?
            .execute(
                "INSERT INTO catalog_subtrees(source_id,path,signature_json,payload_json)
                 VALUES(?1,?2,?3,?4)
                 ON CONFLICT(source_id,path) DO UPDATE SET
                    signature_json=excluded.signature_json,
                    payload_json=excluded.payload_json",
                params![source_id, path_key(path), signature, payload],
            )
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    pub fn remove_subtree(&self, source_id: &str, path: &Path) -> Result<(), String> {
        let Some(connection) = &self.connection else {
            return Ok(());
        };
        connection
            .lock()
            .map_err(|_| "catalog index lock was poisoned".to_owned())?
            .execute(
                "DELETE FROM catalog_subtrees WHERE source_id=?1 AND path=?2",
                params![source_id, path_key(path)],
            )
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    pub fn load_metadata<T: DeserializeOwned>(
        &self,
        path: &Path,
        signature: &PathSignature,
    ) -> Result<Option<T>, String> {
        let Some(connection) = &self.connection else {
            return Ok(None);
        };
        let connection = connection
            .lock()
            .map_err(|_| "catalog index lock was poisoned".to_owned())?;
        let row: Option<(String, String)> = connection
            .query_row(
                "SELECT signature_json, payload_json FROM catalog_metadata WHERE path=?1",
                params![path_key(path)],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|error| error.to_string())?;
        decode_if_signature(row, signature)
    }

    pub fn save_metadata<T: Serialize>(
        &self,
        path: &Path,
        signature: &PathSignature,
        value: &T,
    ) -> Result<(), String> {
        let Some(connection) = &self.connection else {
            return Ok(());
        };
        let signature = serde_json::to_string(signature).map_err(|error| error.to_string())?;
        let payload = serde_json::to_string(value).map_err(|error| error.to_string())?;
        connection
            .lock()
            .map_err(|_| "catalog index lock was poisoned".to_owned())?
            .execute(
                "INSERT INTO catalog_metadata(path,signature_json,payload_json)
                 VALUES(?1,?2,?3)
                 ON CONFLICT(path) DO UPDATE SET
                    signature_json=excluded.signature_json,
                    payload_json=excluded.payload_json",
                params![path_key(path), signature, payload],
            )
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    pub fn load_snapshot<T: DeserializeOwned>(&self) -> Result<Option<(u64, T)>, String> {
        let Some(connection) = &self.connection else {
            return Ok(None);
        };
        let connection = connection
            .lock()
            .map_err(|_| "catalog index lock was poisoned".to_owned())?;
        let row: Option<(i64, String)> = connection
            .query_row(
                "SELECT revision,payload_json FROM catalog_snapshot WHERE id=1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|error| error.to_string())?;
        row.map(|(revision, payload)| {
            let revision = u64::try_from(revision).map_err(|_| "negative catalog revision")?;
            let value = serde_json::from_str(&payload).map_err(|error| error.to_string())?;
            Ok((revision, value))
        })
        .transpose()
    }

    pub fn save_snapshot<T: Serialize>(
        &self,
        revision: u64,
        updated_at_ms: u64,
        value: &T,
    ) -> Result<(), String> {
        let Some(connection) = &self.connection else {
            return Ok(());
        };
        let revision = i64::try_from(revision).map_err(|_| "catalog revision exceeds i64")?;
        let updated_at_ms = i64::try_from(updated_at_ms).map_err(|_| "catalog time exceeds i64")?;
        let payload = serde_json::to_string(value).map_err(|error| error.to_string())?;
        connection
            .lock()
            .map_err(|_| "catalog index lock was poisoned".to_owned())?
            .execute(
                "INSERT INTO catalog_snapshot(id,revision,updated_at_ms,payload_json)
                 VALUES(1,?1,?2,?3)
                 ON CONFLICT(id) DO UPDATE SET revision=excluded.revision,
                    updated_at_ms=excluded.updated_at_ms,payload_json=excluded.payload_json",
                params![revision, updated_at_ms, payload],
            )
            .map_err(|error| error.to_string())?;
        Ok(())
    }
}

fn decode_if_signature<T: DeserializeOwned>(
    row: Option<(String, String)>,
    expected: &PathSignature,
) -> Result<Option<T>, String> {
    let Some((signature, payload)) = row else {
        return Ok(None);
    };
    let signature: PathSignature =
        serde_json::from_str(&signature).map_err(|error| error.to_string())?;
    if &signature != expected {
        return Ok(None);
    }
    serde_json::from_str(&payload)
        .map(Some)
        .map_err(|error| error.to_string())
}

fn path_key(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// The marker whose contents own ROZT image-level metadata. `root` itself is already a resolved
/// multiscale group for discovered datasets; transitional containers include the possible OME
/// marker so replacing their first series also invalidates this cache entry.
pub fn metadata_signature(root: &Path) -> Result<PathSignature, String> {
    for candidate in [
        root.join("zarr.json"),
        root.join(".zattrs"),
        root.join("OME").join("zarr.json"),
        root.join("OME").join(".zattrs"),
    ] {
        if candidate.is_file() {
            return PathSignature::read(&candidate);
        }
    }
    PathSignature::read(root)
}

#[cfg(test)]
mod tests {
    use crate::catalog::index::*;

    #[test]
    fn signed_metadata_and_subtrees_are_reused_and_invalidated() {
        let state = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let dataset = source.path().join("image.zarr");
        std::fs::create_dir_all(&dataset).unwrap();
        let marker = dataset.join("zarr.json");
        std::fs::write(&marker, br#"{"node_type":"group"}"#).unwrap();
        let index = CatalogIndex::open(Some(state.path())).unwrap();
        let signature = metadata_signature(&dataset).unwrap();
        index
            .save_metadata(&dataset, &signature, &vec!["first"])
            .unwrap();
        assert_eq!(
            index
                .load_metadata::<Vec<String>>(&dataset, &signature)
                .unwrap(),
            Some(vec!["first".into()])
        );
        std::fs::write(&marker, br#"{"node_type":"group","attributes":{}}"#).unwrap();
        let changed = metadata_signature(&dataset).unwrap();
        assert_ne!(signature, changed);
        assert!(index
            .load_metadata::<Vec<String>>(&dataset, &changed)
            .unwrap()
            .is_none());

        let subtree = source.path().join("experiment");
        std::fs::create_dir_all(&subtree).unwrap();
        let signature = PathSignature::read(&subtree).unwrap();
        index
            .save_subtree("source", &subtree, &signature, &vec![1_u32, 2])
            .unwrap();
        assert_eq!(
            index
                .load_subtree::<Vec<u32>>("source", &subtree, &signature)
                .unwrap(),
            Some(vec![1, 2])
        );
        std::fs::write(subtree.join("new"), b"new").unwrap();
        let changed = PathSignature::read(&subtree).unwrap();
        assert_ne!(signature, changed);
        assert!(index
            .load_subtree::<Vec<u32>>("source", &subtree, &changed)
            .unwrap()
            .is_none());
    }

    #[test]
    fn snapshot_survives_reopen_atomically() {
        let state = tempfile::tempdir().unwrap();
        let index = CatalogIndex::open(Some(state.path())).unwrap();
        index
            .save_snapshot(7, 123, &vec!["dataset-a", "dataset-b"])
            .unwrap();
        drop(index);
        let reopened = CatalogIndex::open(Some(state.path())).unwrap();
        assert_eq!(
            reopened.load_snapshot::<Vec<String>>().unwrap(),
            Some((7, vec!["dataset-a".into(), "dataset-b".into()]))
        );
    }
}
