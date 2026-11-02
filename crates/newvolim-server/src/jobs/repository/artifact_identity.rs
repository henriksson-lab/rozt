//! Stable identities for compiled code, model artifacts and typed payload schemas.

use std::{
    fs,
    path::{Path, PathBuf},
};

use newvolim_protocol::{JobArtifact, JobArtifactKind};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub(crate) fn payload_schema<T: schemars::JsonSchema>() -> Value {
    serde_json::to_value(schemars::schema_for!(T)).unwrap_or_else(|error| {
        json!({
            "type":"object",
            "schemaGenerationError":error.to_string()
        })
    })
}

pub(crate) fn model_artifact(path: &Path) -> Result<JobArtifact, String> {
    fn entries(root: &Path, at: &Path, output: &mut Vec<PathBuf>) -> Result<(), String> {
        for entry in fs::read_dir(at).map_err(|error| format!("read {}: {error}", at.display()))? {
            let entry = entry.map_err(|error| error.to_string())?;
            let path = entry.path();
            if entry
                .file_type()
                .map_err(|error| error.to_string())?
                .is_dir()
            {
                entries(root, &path, output)?;
            } else if path.is_file() {
                output.push(path.strip_prefix(root).unwrap_or(&path).to_path_buf());
            }
        }
        Ok(())
    }
    let mut digest = Sha256::new();
    if path.is_file() {
        digest.update(fs::read(path).map_err(|error| format!("read {}: {error}", path.display()))?);
    } else if path.is_dir() {
        let mut files = Vec::new();
        entries(path, path, &mut files)?;
        files.sort();
        for relative in files {
            digest.update(relative.to_string_lossy().as_bytes());
            digest.update([0]);
            digest
                .update(fs::read(path.join(&relative)).map_err(|error| {
                    format!("read {}: {error}", path.join(&relative).display())
                })?);
        }
    } else {
        return Err(format!("model artifact is missing: {}", path.display()));
    }
    Ok(JobArtifact {
        kind: JobArtifactKind::Model,
        identity: path.display().to_string(),
        sha256: format!("{:x}", digest.finalize()),
    })
}

pub(crate) fn compiled_in_server_artifact() -> JobArtifact {
    let build_id = option_env!("ROZT_BUILD_ID").unwrap_or(env!("CARGO_PKG_VERSION"));
    let identity = format!("newvolim-server@{build_id}");
    let mut digest = Sha256::new();
    digest.update(identity.as_bytes());
    JobArtifact {
        kind: JobArtifactKind::CompiledIn,
        identity,
        sha256: format!("{:x}", digest.finalize()),
    }
}
