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
const MAX_UPLOAD_SESSIONS_PER_OWNER: usize = 32;
const MAX_UPLOAD_SESSIONS_GLOBAL: usize = 256;
const MAX_RESERVED_UPLOAD_BYTES_PER_OWNER: u64 = 2 * MAX_UPLOAD_BYTES;
const MAX_RESERVED_UPLOAD_BYTES_GLOBAL: u64 = 16 * MAX_UPLOAD_BYTES;
const INCOMPLETE_UPLOAD_EXPIRY_MS: u64 = 24 * 60 * 60 * 1000;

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
    #[serde(default)]
    created_at_ms: u64,
    #[serde(default)]
    updated_at_ms: u64,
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
        let store = Self {
            root: Arc::new(root),
            lock: Arc::new(Mutex::new(())),
        };
        store.reap_retired_unlocked()?;
        Ok(store)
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
                    index: index as u32,
                    name: file.name,
                    size: file.size,
                    received: 0,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        if total > MAX_UPLOAD_BYTES {
            return Err("upload exceeds the 1 TiB session limit".into());
        }
        let _guard = self.lock.lock().map_err(|_| "upload lock failed")?;
        self.reap_expired_unlocked()?;
        self.admit_capacity_unlocked(owner, total)?;
        let id = Uuid::new_v4().to_string();
        let directory = self.root.join(&id);
        fs::create_dir_all(directory.join("data"))
            .map_err(|error| format!("create upload session: {error}"))?;
        private_directory(&directory)?;
        private_directory(&directory.join("data"))?;
        let now = now_ms();
        let manifest = UploadManifest {
            id,
            owner: owner.into(),
            files,
            complete: false,
            created_at_ms: now,
            updated_at_ms: now,
        };
        let _durable_guard = self.lock_session(&manifest.id)?;
        self.write_manifest_unlocked(&manifest)?;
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
        let data_root = self.root.join(id).join("data");
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| format!("create upload path: {error}"))?;
            sync_directory_chain(&data_root, parent)?;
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
            .and_then(|_| output.sync_all())
            .map_err(|error| format!("write upload chunk: {error}"))?;
        File::open(path.parent().expect("upload file has parent"))
            .and_then(|directory| directory.sync_all())
            .map_err(|error| format!("sync upload data directory: {error}"))?;
        file.received = end;
        manifest.updated_at_ms = now_ms();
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
        sync_completed_data_tree(&self.root.join(id).join("data"), &manifest.files)?;
        manifest.complete = true;
        manifest.updated_at_ms = now_ms();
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
        if leases.read_dir().is_ok_and(|mut entries| {
            entries.any(|entry| entry.is_ok_and(|entry| entry.path().is_file()))
        }) {
            return Err("upload is in use by a queued or running conversion job".into());
        }
        let retired_root = self.root.join(".deleted");
        fs::create_dir_all(&retired_root)
            .map_err(|error| format!("create retired upload directory: {error}"))?;
        let retired = retired_root.join(format!("{id}.{}", Uuid::new_v4()));
        fs::rename(self.root.join(id), &retired)
            .map_err(|error| format!("durably retire upload: {error}"))?;
        File::open(self.root.as_ref())
            .and_then(|directory| directory.sync_all())
            .map_err(|error| format!("sync retired upload: {error}"))?;
        if let Err(error) = fs::remove_dir_all(&retired) {
            eprintln!("retired upload {} awaits purge: {error}", retired.display());
        }
        // The rename is the durable deletion commit point. A later best-effort purge must not
        // report the already-deleted upload as a failed request or encourage a duplicate retry.
        if let Err(error) = self.reap_retired_unlocked() {
            eprintln!("retired uploads await a later purge: {error}");
        }
        Ok(())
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

    fn manifests_unlocked(&self) -> Result<Vec<UploadManifest>, String> {
        let mut manifests = Vec::new();
        for entry in fs::read_dir(self.root.as_ref())
            .map_err(|error| format!("read upload root: {error}"))?
        {
            let entry = entry.map_err(|error| format!("read upload entry: {error}"))?;
            if !entry
                .file_type()
                .map_err(|error| error.to_string())?
                .is_dir()
            {
                continue;
            }
            let entry_name = entry.file_name();
            if entry_name == "quarantine" || entry_name == ".deleted" {
                continue;
            }
            let path = entry.path().join("manifest.json");
            match fs::read(&path) {
                Ok(bytes) => match serde_json::from_slice::<UploadManifest>(&bytes) {
                    Ok(mut manifest)
                        if safe_id(&manifest.id)
                            && entry.file_name().to_str() == Some(manifest.id.as_str()) =>
                    {
                        if manifest.created_at_ms == 0 || manifest.updated_at_ms == 0 {
                            let migrated = fs::metadata(&path)
                                .and_then(|metadata| metadata.modified())
                                .ok()
                                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                                .map(|duration| duration.as_millis().min(u64::MAX as u128) as u64)
                                .unwrap_or_else(now_ms);
                            manifest.created_at_ms = manifest.created_at_ms.max(migrated);
                            manifest.updated_at_ms = manifest.updated_at_ms.max(migrated);
                            self.write_manifest_unlocked(&manifest)?;
                        }
                        manifests.push(manifest);
                    }
                    Ok(_) => {
                        self.quarantine_upload_unlocked(
                            &entry.path(),
                            "manifest identity mismatch",
                        )?;
                    }
                    Err(error) => {
                        self.quarantine_upload_unlocked(&entry.path(), &error.to_string())?;
                    }
                },
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    self.quarantine_upload_unlocked(
                        &entry.path(),
                        "upload session has no durable manifest",
                    )?;
                }
                Err(error) => {
                    self.quarantine_upload_unlocked(&entry.path(), &error.to_string())?;
                }
            }
        }
        Ok(manifests)
    }

    fn quarantine_upload_unlocked(&self, directory: &Path, reason: &str) -> Result<(), String> {
        let quarantine = self.root.join("quarantine");
        fs::create_dir_all(&quarantine)
            .map_err(|error| format!("create upload quarantine: {error}"))?;
        let name = directory
            .file_name()
            .unwrap_or_else(|| std::ffi::OsStr::new("upload"));
        let target = quarantine.join(format!("{}.corrupt.{}", name.to_string_lossy(), now_ms()));
        fs::rename(directory, &target).map_err(|error| {
            format!("quarantine corrupt upload {}: {error}", directory.display())
        })?;
        File::open(self.root.as_ref())
            .and_then(|directory| directory.sync_all())
            .map_err(|error| format!("sync upload root after quarantine: {error}"))?;
        File::open(&quarantine)
            .and_then(|directory| directory.sync_all())
            .map_err(|error| format!("sync upload quarantine: {error}"))?;
        eprintln!("quarantined corrupt upload {}: {reason}", target.display());
        Ok(())
    }

    fn reap_expired_unlocked(&self) -> Result<(), String> {
        let now = now_ms();
        for manifest in self.manifests_unlocked()? {
            let updated = manifest.updated_at_ms.max(manifest.created_at_ms);
            if manifest.complete || now.saturating_sub(updated) < INCOMPLETE_UPLOAD_EXPIRY_MS {
                continue;
            }
            let directory = self.root.join(&manifest.id);
            let leased = directory
                .join("leases")
                .read_dir()
                .is_ok_and(|mut entries| {
                    entries.any(|entry| entry.is_ok_and(|entry| entry.path().is_file()))
                });
            if !leased {
                fs::remove_dir_all(&directory)
                    .map_err(|error| format!("reap expired upload {}: {error}", manifest.id))?;
                File::open(self.root.as_ref())
                    .and_then(|directory| directory.sync_all())
                    .map_err(|error| format!("sync upload root after reaping: {error}"))?;
            }
        }
        Ok(())
    }

    fn reap_retired_unlocked(&self) -> Result<(), String> {
        let retired = self.root.join(".deleted");
        let Ok(entries) = fs::read_dir(&retired) else {
            return Ok(());
        };
        for entry in entries {
            let entry = entry.map_err(|error| format!("read retired upload: {error}"))?;
            if entry
                .file_type()
                .map_err(|error| format!("inspect retired upload: {error}"))?
                .is_dir()
            {
                fs::remove_dir_all(entry.path())
                    .map_err(|error| format!("purge retired upload: {error}"))?;
            }
        }
        File::open(&retired)
            .and_then(|directory| directory.sync_all())
            .map_err(|error| format!("sync retired upload directory: {error}"))
    }

    /// Reconcile durable lease files with the recovered job state. Malformed lease records are
    /// quarantined and stale records are removed, so one damaged marker cannot retain a complete
    /// upload forever.
    pub fn reconcile_leases(&self, active_jobs: &HashSet<String>) -> Result<(), String> {
        let _guard = self.lock.lock().map_err(|_| "upload lock failed")?;
        for manifest in self.manifests_unlocked()? {
            let leases = self.root.join(&manifest.id).join("leases");
            let Ok(entries) = fs::read_dir(&leases) else {
                continue;
            };
            let quarantine = leases.join("quarantine");
            for entry in entries {
                let entry = entry.map_err(|error| format!("read upload lease: {error}"))?;
                if !entry
                    .file_type()
                    .map_err(|error| format!("inspect upload lease: {error}"))?
                    .is_file()
                {
                    continue;
                }
                let path = entry.path();
                let job_id = fs::read(&path)
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                    .and_then(|value| {
                        value
                            .get("jobId")
                            .and_then(|id| id.as_str())
                            .map(str::to_owned)
                    });
                match job_id {
                    Some(job_id) if safe_id(&job_id) && active_jobs.contains(&job_id) => {}
                    Some(job_id) if safe_id(&job_id) => {
                        fs::remove_file(&path)
                            .map_err(|error| format!("remove stale upload lease: {error}"))?;
                    }
                    _ => {
                        fs::create_dir_all(&quarantine)
                            .map_err(|error| format!("create lease quarantine: {error}"))?;
                        fs::rename(
                            &path,
                            quarantine.join(format!(
                                "{}.corrupt.{}",
                                entry.file_name().to_string_lossy(),
                                now_ms()
                            )),
                        )
                        .map_err(|error| format!("quarantine upload lease: {error}"))?;
                    }
                }
            }
            if leases.is_dir() {
                File::open(&leases)
                    .and_then(|directory| directory.sync_all())
                    .map_err(|error| format!("sync upload leases: {error}"))?;
            }
        }
        Ok(())
    }

    fn admit_capacity_unlocked(&self, owner: &str, requested: u64) -> Result<(), String> {
        let manifests = self.manifests_unlocked()?;
        let owner_sessions = manifests
            .iter()
            .filter(|manifest| manifest.owner == owner)
            .count();
        if owner_sessions >= MAX_UPLOAD_SESSIONS_PER_OWNER {
            return Err("upload-session limit reached for this user".into());
        }
        if manifests.len() >= MAX_UPLOAD_SESSIONS_GLOBAL {
            return Err("server upload-session capacity is full".into());
        }
        let reserved =
            |manifest: &UploadManifest| manifest.files.iter().map(|file| file.size).sum::<u64>();
        let owner_bytes = manifests
            .iter()
            .filter(|manifest| manifest.owner == owner)
            .map(reserved)
            .sum::<u64>();
        let global_bytes = manifests.iter().map(reserved).sum::<u64>();
        if owner_bytes.saturating_add(requested) > MAX_RESERVED_UPLOAD_BYTES_PER_OWNER {
            return Err("reserved upload-byte limit reached for this user".into());
        }
        if global_bytes.saturating_add(requested) > MAX_RESERVED_UPLOAD_BYTES_GLOBAL {
            return Err("server reserved upload-byte capacity is full".into());
        }
        Ok(())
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

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

fn sync_directory_chain(root: &Path, leaf: &Path) -> Result<(), String> {
    if !leaf.starts_with(root) {
        return Err("upload data parent escapes its root".into());
    }
    let mut current = root.to_owned();
    File::open(&current)
        .and_then(|directory| directory.sync_all())
        .map_err(|error| format!("sync upload directory {}: {error}", current.display()))?;
    let relative = leaf
        .strip_prefix(root)
        .map_err(|_| "upload data parent escapes its root".to_owned())?;
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return Err("upload path contains a non-normal component".into());
        };
        current.push(name);
        File::open(&current)
            .and_then(|directory| directory.sync_all())
            .map_err(|error| format!("sync upload directory {}: {error}", current.display()))?;
    }
    Ok(())
}

fn sync_completed_data_tree(root: &Path, files: &[UploadFileStatus]) -> Result<(), String> {
    for expected in files {
        let path = root.join(&expected.name);
        let metadata = fs::symlink_metadata(&path)
            .map_err(|error| format!("verify completed upload {}: {error}", path.display()))?;
        if !metadata.file_type().is_file() || metadata.len() != expected.size {
            return Err(format!(
                "completed upload file {} has changed",
                expected.name
            ));
        }
        File::open(&path)
            .and_then(|file| file.sync_all())
            .map_err(|error| format!("sync completed upload {}: {error}", path.display()))?;
        sync_directory_chain(root, path.parent().expect("upload file has parent"))?;
    }
    Ok(())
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
        chunk_size: UPLOAD_CHUNK_SIZE as u32,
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

    #[test]
    fn creating_a_session_reaps_expired_incomplete_uploads() {
        let root = tempfile::tempdir().unwrap();
        let store = UploadStore::open(root.path().join("uploads")).unwrap();
        let request = || UploadCreateRequest {
            files: vec![newvolim_protocol::UploadFileSpec {
                name: "image.tif".into(),
                size: 3,
            }],
        };
        let expired = store.create("guest", request()).unwrap();
        let manifest_path = store.root.join(&expired.id).join("manifest.json");
        let mut manifest: UploadManifest =
            serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        manifest.created_at_ms = 1;
        manifest.updated_at_ms = 1;
        store.write_manifest_unlocked(&manifest).unwrap();

        store.create("guest", request()).unwrap();
        assert!(!store.root.join(expired.id).exists());
    }

    #[test]
    fn corrupt_session_is_quarantined_without_blocking_admission() {
        let root = tempfile::tempdir().unwrap();
        let store = UploadStore::open(root.path().join("uploads")).unwrap();
        let corrupt = store.root.join("broken-session");
        fs::create_dir_all(&corrupt).unwrap();
        fs::write(corrupt.join("manifest.json"), b"not-json").unwrap();
        let created = store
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
        assert!(store.root.join(created.id).is_dir());
        assert!(!corrupt.exists());
        assert!(fs::read_dir(store.root.join("quarantine"))
            .unwrap()
            .next()
            .is_some());
    }

    #[test]
    fn completion_revalidates_the_durable_data_file() {
        let root = tempfile::tempdir().unwrap();
        let store = UploadStore::open(root.path().join("uploads")).unwrap();
        let upload = store
            .create(
                "guest",
                UploadCreateRequest {
                    files: vec![newvolim_protocol::UploadFileSpec {
                        name: "nested/image.tif".into(),
                        size: 3,
                    }],
                },
            )
            .unwrap();
        store.append(&upload.id, "guest", 0, 0, b"abc").unwrap();
        fs::write(
            store.root.join(&upload.id).join("data/nested/image.tif"),
            b"changed",
        )
        .unwrap();
        assert!(store.complete(&upload.id, "guest").is_err());
    }

    #[test]
    fn lease_reconciliation_retains_only_active_well_formed_jobs() {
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
        let leases = store.root.join(&upload.id).join("leases");
        fs::create_dir_all(&leases).unwrap();
        fs::write(leases.join("active.json"), br#"{"jobId":"active-job"}"#).unwrap();
        fs::write(leases.join("stale.json"), br#"{"jobId":"stale-job"}"#).unwrap();
        fs::write(leases.join("corrupt.json"), b"not-json").unwrap();

        store
            .reconcile_leases(&HashSet::from(["active-job".to_owned()]))
            .unwrap();
        assert!(leases.join("active.json").is_file());
        assert!(!leases.join("stale.json").exists());
        assert!(!leases.join("corrupt.json").exists());
        assert!(fs::read_dir(leases.join("quarantine"))
            .unwrap()
            .next()
            .is_some());
    }
}
