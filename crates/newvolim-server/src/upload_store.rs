use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
};

use fs2::FileExt;
use newvolim_protocol::{UploadCreateRequest, UploadFileStatus, UploadSessionSummary};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const UPLOAD_CHUNK_SIZE: usize = 8 * 1024 * 1024;
const MAX_UPLOAD_BYTES: u64 = 1024 * 1024 * 1024 * 1024;

#[derive(Clone)]
pub struct UploadStore {
    root: Arc<PathBuf>,
    lock: Arc<Mutex<()>>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UploadManifest {
    id: String,
    owner: String,
    files: Vec<UploadFileStatus>,
    complete: bool,
}

impl UploadStore {
    pub fn open(mut root: PathBuf) -> Result<Self, String> {
        if fs::symlink_metadata(&root).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
            return Err(format!(
                "upload root must not be a symlink: {}",
                root.display()
            ));
        }
        fs::create_dir_all(&root)
            .map_err(|error| format!("create upload root {}: {error}", root.display()))?;
        private_directory(&root)?;
        root = fs::canonicalize(&root)
            .map_err(|error| format!("canonicalize upload root {}: {error}", root.display()))?;
        Ok(Self {
            root: Arc::new(root),
            lock: Arc::new(Mutex::new(())),
        })
    }

    pub fn create(
        &self,
        owner: &str,
        request: UploadCreateRequest,
    ) -> Result<UploadSessionSummary, String> {
        if request.files.is_empty() || request.files.len() > 10_000 {
            return Err("an upload must contain between 1 and 10000 files".into());
        }
        let mut names = HashSet::new();
        let mut total = 0_u64;
        let files = request
            .files
            .into_iter()
            .enumerate()
            .map(|(index, file)| {
                validate_relative_name(&file.name)?;
                if file.size == 0 {
                    return Err(format!("upload file {:?} is empty", file.name));
                }
                if !names.insert(file.name.clone()) {
                    return Err(format!("duplicate upload filename {:?}", file.name));
                }
                total = total.checked_add(file.size).ok_or("upload size overflow")?;
                Ok(UploadFileStatus {
                    index,
                    name: file.name,
                    size: file.size,
                    received: 0,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        if total > MAX_UPLOAD_BYTES {
            return Err("upload exceeds the 1 TiB session limit".into());
        }
        let id = Uuid::new_v4().to_string();
        let directory = self.root.join(&id);
        fs::create_dir_all(directory.join("data"))
            .map_err(|error| format!("create upload session: {error}"))?;
        private_directory(&directory)?;
        private_directory(&directory.join("data"))?;
        let manifest = UploadManifest {
            id,
            owner: owner.into(),
            files,
            complete: false,
        };
        self.write_manifest(&manifest)?;
        Ok(summary(&manifest))
    }

    pub fn status(&self, id: &str, owner: &str) -> Result<UploadSessionSummary, String> {
        let manifest = self.read_owned(id, owner)?;
        Ok(summary(&manifest))
    }

    pub fn append(
        &self,
        id: &str,
        owner: &str,
        index: usize,
        offset: u64,
        bytes: &[u8],
    ) -> Result<UploadSessionSummary, String> {
        if bytes.is_empty() || bytes.len() > UPLOAD_CHUNK_SIZE {
            return Err(format!(
                "upload chunks must contain 1 to {UPLOAD_CHUNK_SIZE} bytes"
            ));
        }
        let _guard = self.lock.lock().map_err(|_| "upload lock failed")?;
        let _durable_guard = self.lock_session(id)?;
        let mut manifest = self.read_owned_unlocked(id, owner)?;
        if manifest.complete {
            return Err("upload is already complete".into());
        }
        let file = manifest
            .files
            .get_mut(index)
            .ok_or("upload file index does not exist")?;
        if offset != file.received {
            return Err(format!(
                "upload offset mismatch: expected {}, received {offset}",
                file.received
            ));
        }
        let end = offset
            .checked_add(bytes.len() as u64)
            .ok_or("upload offset overflow")?;
        if end > file.size {
            return Err("upload chunk exceeds the declared file size".into());
        }
        let path = self.root.join(id).join("data").join(&file.name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| format!("create upload path: {error}"))?;
        }
        let mut options = OpenOptions::new();
        options.create(true).write(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut output = options
            .open(&path)
            .map_err(|error| format!("open upload file: {error}"))?;
        output
            .seek(SeekFrom::Start(offset))
            .and_then(|_| output.write_all(bytes))
            .and_then(|_| output.sync_data())
            .map_err(|error| format!("write upload chunk: {error}"))?;
        file.received = end;
        self.write_manifest_unlocked(&manifest)?;
        Ok(summary(&manifest))
    }

    pub fn complete(&self, id: &str, owner: &str) -> Result<UploadSessionSummary, String> {
        let _guard = self.lock.lock().map_err(|_| "upload lock failed")?;
        let _durable_guard = self.lock_session(id)?;
        let mut manifest = self.read_owned_unlocked(id, owner)?;
        if manifest.files.iter().any(|file| file.received != file.size) {
            return Err("upload is incomplete".into());
        }
        manifest.complete = true;
        self.write_manifest_unlocked(&manifest)?;
        Ok(summary(&manifest))
    }

    pub fn completed_root(&self, id: &str, owner: &str) -> Result<PathBuf, String> {
        let manifest = self.read_owned(id, owner)?;
        if !manifest.complete {
            return Err("upload must be completed before conversion".into());
        }
        Ok(self.root.join(id).join("data"))
    }

    pub fn remove(&self, id: &str, owner: &str) -> Result<(), String> {
        let _guard = self.lock.lock().map_err(|_| "upload lock failed")?;
        let _durable_guard = self.lock_session(id)?;
        self.read_owned_unlocked(id, owner)?;
        let leases = self.root.join(id).join("leases");
        if leases
            .read_dir()
            .is_ok_and(|mut entries| entries.any(|entry| entry.is_ok()))
        {
            return Err("upload is in use by a queued or running conversion job".into());
        }
        fs::remove_dir_all(self.root.join(id)).map_err(|error| format!("remove upload: {error}"))
    }

    fn read_owned(&self, id: &str, owner: &str) -> Result<UploadManifest, String> {
        let _guard = self.lock.lock().map_err(|_| "upload lock failed")?;
        let _durable_guard = self.lock_session(id)?;
        self.read_owned_unlocked(id, owner)
    }

    fn read_owned_unlocked(&self, id: &str, owner: &str) -> Result<UploadManifest, String> {
        if !safe_id(id) {
            return Err("invalid upload ID".into());
        }
        let manifest: UploadManifest = serde_json::from_slice(
            &fs::read(self.root.join(id).join("manifest.json"))
                .map_err(|_| "upload does not exist".to_owned())?,
        )
        .map_err(|error| format!("invalid upload manifest: {error}"))?;
        if manifest.owner != owner {
            return Err("upload belongs to another user".into());
        }
        Ok(manifest)
    }

    fn write_manifest(&self, manifest: &UploadManifest) -> Result<(), String> {
        let _guard = self.lock.lock().map_err(|_| "upload lock failed")?;
        let _durable_guard = self.lock_session(&manifest.id)?;
        self.write_manifest_unlocked(manifest)
    }

    fn lock_session(&self, id: &str) -> Result<File, String> {
        if !safe_id(id) {
            return Err("invalid upload ID".into());
        }
        let path = self.root.join(id).join("manifest.lock");
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .map_err(|error| format!("open upload lock: {error}"))?;
        file.lock_exclusive()
            .map_err(|error| format!("lock upload session: {error}"))?;
        Ok(file)
    }

    fn write_manifest_unlocked(&self, manifest: &UploadManifest) -> Result<(), String> {
        let path = self.root.join(&manifest.id).join("manifest.json");
        static TEMPORARY_ID: AtomicU64 = AtomicU64::new(0);
        let temporary = path.with_extension(format!(
            "json.{}.{}.tmp",
            std::process::id(),
            TEMPORARY_ID.fetch_add(1, Ordering::Relaxed)
        ));
        let bytes = serde_json::to_vec_pretty(manifest).map_err(|error| error.to_string())?;
        let mut output = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)
            .map_err(|error| format!("create upload manifest temporary: {error}"))?;
        if let Err(error) = output.write_all(&bytes).and_then(|()| output.sync_all()) {
            drop(output);
            let _ = fs::remove_file(&temporary);
            return Err(format!("write upload manifest: {error}"));
        }
        drop(output);
        fs::rename(&temporary, &path)
            .map_err(|error| format!("replace upload manifest: {error}"))?;
        File::open(path.parent().expect("manifest has parent"))
            .and_then(|directory| directory.sync_all())
            .map_err(|error| format!("sync upload manifest directory: {error}"))?;
        private_file(&path)
    }
}

fn private_directory(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .map_err(|error| format!("secure directory {}: {error}", path.display()))?;
    }
    Ok(())
}

fn private_file(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .map_err(|error| format!("secure file {}: {error}", path.display()))?;
    }
    Ok(())
}

fn summary(manifest: &UploadManifest) -> UploadSessionSummary {
    UploadSessionSummary {
        id: manifest.id.clone(),
        files: manifest.files.clone(),
        complete: manifest.complete,
        chunk_size: UPLOAD_CHUNK_SIZE,
    }
}

fn validate_relative_name(name: &str) -> Result<(), String> {
    let path = Path::new(name);
    if name.is_empty()
        || path.is_absolute()
        || path
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(format!("invalid upload filename {name:?}"));
    }
    Ok(())
}

fn safe_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durable_job_lease_prevents_upload_deletion() {
        let root = tempfile::tempdir().unwrap();
        let store = UploadStore::open(root.path().join("uploads")).unwrap();
        let upload = store
            .create(
                "guest",
                UploadCreateRequest {
                    files: vec![newvolim_protocol::UploadFileSpec {
                        name: "image.tif".into(),
                        size: 3,
                    }],
                },
            )
            .unwrap();
        store.append(&upload.id, "guest", 0, 0, b"abc").unwrap();
        store.complete(&upload.id, "guest").unwrap();
        let leases = store.root.join(&upload.id).join("leases");
        fs::create_dir_all(&leases).unwrap();
        fs::write(leases.join("job-1.json"), b"{}").unwrap();
        assert!(store.remove(&upload.id, "guest").is_err());
        fs::remove_file(leases.join("job-1.json")).unwrap();
        store.remove(&upload.id, "guest").unwrap();
    }
}
