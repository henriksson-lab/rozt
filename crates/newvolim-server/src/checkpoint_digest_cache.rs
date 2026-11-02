use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io::Read,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct CachedCheckpointDigest {
    pub(crate) bytes: u64,
    pub(crate) modified_ns: u128,
    pub(crate) revision_id: String,
}

#[derive(Default, Deserialize, Serialize)]
pub(super) struct CheckpointDigestCache {
    #[serde(skip)]
    pub(super) file: Option<PathBuf>,
    pub(super) entries: HashMap<String, CachedCheckpointDigest>,
}

impl CheckpointDigestCache {
    pub(super) fn open(state_root: Option<&Path>) -> Self {
        let file = state_root.map(|root| root.join("model-digests.json"));
        let mut cache = file
            .as_ref()
            .and_then(|file| std::fs::read(file).ok())
            .and_then(|bytes| serde_json::from_slice::<Self>(&bytes).ok())
            .unwrap_or_default();
        cache.file = file;
        cache
    }

    pub(super) fn revision_id(&mut self, path: &Path, kind: &str) -> Result<String, String> {
        let canonical = std::fs::canonicalize(path)
            .map_err(|error| format!("resolve {kind} checkpoint {}: {error}", path.display()))?;
        let metadata = canonical
            .metadata()
            .map_err(|error| format!("stat {kind} checkpoint {}: {error}", path.display()))?;
        let modified_ns = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |duration| duration.as_nanos());
        let key = canonical.to_string_lossy().into_owned();
        if let Some(cached) = self
            .entries
            .get(&key)
            .filter(|cached| cached.bytes == metadata.len() && cached.modified_ns == modified_ns)
        {
            return Ok(cached.revision_id.clone());
        }

        let mut file = std::fs::File::open(&canonical)
            .map_err(|error| format!("open {kind} checkpoint {}: {error}", path.display()))?;
        let mut digest = Sha256::new();
        let mut buffer = vec![0_u8; 1024 * 1024];
        loop {
            let read = file
                .read(&mut buffer)
                .map_err(|error| format!("hash {kind} checkpoint {}: {error}", path.display()))?;
            if read == 0 {
                break;
            }
            digest.update(&buffer[..read]);
        }
        let revision_id = format!("sha256:{:x}", digest.finalize());
        self.entries.insert(
            key,
            CachedCheckpointDigest {
                bytes: metadata.len(),
                modified_ns,
                revision_id: revision_id.clone(),
            },
        );
        if let Some(cache_file) = &self.file {
            if let Some(parent) = cache_file.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let temporary = cache_file.with_extension("json.tmp");
            let saved = serde_json::to_vec_pretty(self)
                .map_err(|error| error.to_string())
                .and_then(|bytes| {
                    std::fs::write(&temporary, bytes).map_err(|error| error.to_string())
                })
                .and_then(|()| {
                    std::fs::rename(&temporary, cache_file).map_err(|error| error.to_string())
                });
            if let Err(error) = saved {
                eprintln!("checkpoint digest cache {}: {error}", cache_file.display());
            }
        }
        Ok(revision_id)
    }
}
