//! Durable ownership leases for uploaded conversion inputs.

use std::{
    fs,
    path::{Path, PathBuf},
};

use fs2::FileExt;
use serde_json::Value;

use crate::jobs::repository::persistence::{
    now_ms, remove_file_durable, sync_directory, write_json_atomic,
};

pub(crate) struct UploadLeaseGuard {
    path: PathBuf,
    committed: bool,
}

impl UploadLeaseGuard {
    pub(crate) fn commit(mut self) {
        self.committed = true;
    }
}

impl Drop for UploadLeaseGuard {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub(crate) fn acquire_upload_lease(
    input_root: &Path,
    job_id: &str,
) -> Result<UploadLeaseGuard, String> {
    if input_root.file_name().and_then(|name| name.to_str()) != Some("data") {
        return Err("conversion upload root is not an upload session data directory".into());
    }
    let session = input_root
        .parent()
        .ok_or("conversion upload root has no session directory")?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(session.join("manifest.lock"))
        .map_err(|error| format!("open upload session lock: {error}"))?;
    lock.lock_exclusive()
        .map_err(|error| format!("lock upload session for job admission: {error}"))?;
    let manifest_path = session.join("manifest.json");
    let manifest = fs::symlink_metadata(session)
        .ok()
        .filter(|metadata| metadata.file_type().is_dir())
        .and_then(|_| fs::read(&manifest_path).ok())
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    if manifest
        .as_ref()
        .and_then(|manifest| manifest.get("complete"))
        .and_then(Value::as_bool)
        != Some(true)
        || manifest
            .as_ref()
            .and_then(|manifest| manifest.get("id"))
            .and_then(Value::as_str)
            != session.file_name().and_then(|name| name.to_str())
        || !input_root.is_dir()
    {
        return Err("upload session was deleted or changed before job admission".into());
    }
    let leases = session.join("leases");
    fs::create_dir_all(&leases).map_err(|error| format!("create upload leases: {error}"))?;
    let path = leases.join(format!("{job_id}.json"));
    let lease = serde_json::json!({"jobId": job_id, "createdAtMs": now_ms()});
    write_json_atomic(&path, &lease)?;
    sync_directory(&leases)?;
    Ok(UploadLeaseGuard {
        path,
        committed: false,
    })
}

/// Release a durable upload lease and report failure to callers that own a retry journal.
///
/// Ordinary terminal cleanup uses [`release_upload_lease`] and logs best-effort failures. Batch
/// admission rollback must retain its journal and child input record until this succeeds, or a
/// stale lease can outlive the only durable record that identifies its upload session.
pub(crate) fn try_release_upload_lease(input_root: &Path, job_id: &str) -> Result<(), String> {
    let Some(session) = input_root.parent() else {
        return Ok(());
    };
    let path = session.join("leases").join(format!("{job_id}.json"));
    if path.is_file() {
        remove_file_durable(&path)
            .map_err(|error| format!("release durable upload lease {}: {error}", path.display()))?;
    }
    Ok(())
}

pub(crate) fn release_upload_lease(input_root: &Path, job_id: &str) {
    if let Err(error) = try_release_upload_lease(input_root, job_id) {
        eprintln!("{error}; startup reconciliation will retry");
    }
}
