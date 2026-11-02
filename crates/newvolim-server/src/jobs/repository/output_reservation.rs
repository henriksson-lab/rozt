//! In-memory and durable reservation authority for separate dataset outputs.

use std::{
    collections::HashMap,
    fs::{self, OpenOptions},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::jobs::repository::persistence::{now_ms, read_json, sync_directory};

pub(crate) const ORPHAN_GRACE_MS: u64 = 24 * 60 * 60 * 1_000;

pub(crate) fn canonical_reservation_record(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let bytes = name.as_bytes();
    bytes.len() == 69 && bytes.ends_with(b".json") && bytes[..64].iter().all(u8::is_ascii_hexdigit)
}

pub(crate) fn quarantine_output_reservation(root: &Path, path: &Path) -> Result<(), String> {
    let quarantine = root.join("quarantine");
    fs::create_dir_all(&quarantine)
        .map_err(|error| format!("create output reservation quarantine: {error}"))?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("record.json");
    let target = quarantine.join(format!("{name}.corrupt.{}", now_ms()));
    fs::rename(path, &target)
        .map_err(|error| format!("quarantine output reservation {}: {error}", path.display()))?;
    sync_directory(root)?;
    sync_directory(&quarantine)?;
    Ok(())
}

pub(crate) struct OutputReservationGuard {
    pub(crate) reservations: Arc<Mutex<HashMap<PathBuf, String>>>,
    pub(crate) path: Option<PathBuf>,
    pub(crate) reservation_file: Option<PathBuf>,
    pub(crate) job_id: String,
    pub(crate) committed: bool,
}

impl OutputReservationGuard {
    pub(crate) fn commit(mut self) {
        self.committed = true;
    }
}

impl Drop for OutputReservationGuard {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        if let (Some(path), Ok(mut reservations)) = (&self.path, self.reservations.lock()) {
            if reservations.get(path) == Some(&self.job_id) {
                reservations.remove(path);
            }
        }
        if let Some(file) = &self.reservation_file {
            let _ = fs::remove_file(file);
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct DurableOutputReservation {
    pub(crate) job_id: String,
    pub(crate) destination: PathBuf,
    #[serde(default)]
    pub(crate) created_at_ms: u64,
}

pub(crate) fn durable_reservation_path(root: &Path, destination: &Path) -> PathBuf {
    let mut digest = Sha256::new();
    digest.update(destination.as_os_str().as_encoded_bytes());
    root.join(format!("{:x}.json", digest.finalize()))
}

pub(crate) fn create_durable_reservation(
    root: &Path,
    destination: &Path,
    job_id: &str,
) -> Result<(PathBuf, bool), String> {
    fs::create_dir_all(root)
        .map_err(|error| format!("create output reservation directory: {error}"))?;
    let path = durable_reservation_path(root, destination);
    let document = DurableOutputReservation {
        job_id: job_id.to_owned(),
        destination: destination.to_owned(),
        created_at_ms: now_ms(),
    };
    match OpenOptions::new().create_new(true).write(true).open(&path) {
        Ok(mut file) => {
            if let Err(error) = serde_json::to_writer(&mut file, &document)
                .map_err(|error| error.to_string())
                .and_then(|()| file.sync_all().map_err(|error| error.to_string()))
            {
                drop(file);
                let _ = fs::remove_file(&path);
                return Err(error);
            }
            Ok((path, false))
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let current: DurableOutputReservation = read_json(&path)?;
            if current.job_id == job_id && current.destination == destination {
                Ok((path, true))
            } else {
                Err(format!(
                    "output {} is already reserved by job {}",
                    destination.display(),
                    current.job_id
                ))
            }
        }
        Err(error) => Err(format!("reserve output {}: {error}", destination.display())),
    }
}
