//! Immutable runner/model artifact and compute-environment validation.

use super::execution_support::path_sha256;
use newvolim_protocol::{JobArtifactKind, JobManifest};
use sha2::{Digest, Sha256};
use std::{env, fs, io::Read, path::Path};

pub(super) fn validate_artifact(manifest: &JobManifest) -> Result<(), String> {
    let artifact = manifest
        .artifact
        .as_ref()
        .ok_or("job manifest has no executable artifact identity")?;
    if artifact.kind != JobArtifactKind::Executable {
        return Err("external runner manifest does not name an executable artifact".into());
    }
    let executable = env::current_exe().map_err(|error| format!("locate job runner: {error}"))?;
    let actual = executable_sha256(&executable)?;
    if actual != artifact.sha256 {
        return Err(format!(
            "job runner digest differs from manifest artifact {}",
            artifact.identity
        ));
    }
    Ok(())
}

pub(super) fn validate_implementation_artifact(
    manifest: &JobManifest,
    executable: &Path,
    model: &Path,
    weights: Option<&Path>,
) -> Result<(), String> {
    let artifact = manifest
        .implementation_artifact
        .as_ref()
        .ok_or("model job manifest has no implementation artifact identity")?;
    if artifact.kind != JobArtifactKind::Executable
        || artifact.identity != executable.display().to_string()
        || artifact.sha256 != executable_sha256(executable)?
    {
        return Err(
            "configured model executable differs from the immutable manifest artifact".into(),
        );
    }
    let model_artifact = manifest
        .model_artifact
        .as_ref()
        .ok_or("model job manifest has no model artifact identity")?;
    if model_artifact.kind != JobArtifactKind::Model
        || model_artifact.identity != model.display().to_string()
        || model_artifact.sha256 != path_sha256(model)?
    {
        return Err("configured model differs from the immutable manifest artifact".into());
    }
    match (&manifest.weights_artifact, weights) {
        (None, None) => {}
        (Some(artifact), Some(path))
            if artifact.kind == JobArtifactKind::Model
                && artifact.identity == path.display().to_string()
                && artifact.sha256 == path_sha256(path)? => {}
        _ => {
            return Err(
                "configured model weights differ from the immutable manifest artifact".into(),
            );
        }
    }
    Ok(())
}

pub(super) fn validate_executable_implementation(
    manifest: &JobManifest,
    executable: &Path,
) -> Result<(), String> {
    let artifact = manifest
        .implementation_artifact
        .as_ref()
        .ok_or("job manifest has no implementation artifact identity")?;
    if artifact.kind != JobArtifactKind::Executable
        || artifact.identity != executable.display().to_string()
        || artifact.sha256 != executable_sha256(executable)?
    {
        return Err("configured executable differs from the immutable manifest artifact".into());
    }
    Ok(())
}

pub(super) fn executable_sha256(executable: &Path) -> Result<String, String> {
    let mut file = fs::File::open(executable)
        .map_err(|error| format!("open executable {}: {error}", executable.display()))?;
    let mut digest = Sha256::new();
    let mut buffer = [0_u8; 1024 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("hash job runner: {error}"))?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

pub(super) fn validate_compute_environment(manifest: &JobManifest) -> Result<(), String> {
    let resources = &manifest.resources;
    let expected = [
        (
            "ROZT_MAX_MEMORY_PER_NODE_BYTES",
            resources.maximum_memory_per_node,
        ),
        ("ROZT_CPUS_PER_NODE", u64::from(resources.cpus_per_node)),
        ("ROZT_GPUS_PER_NODE", u64::from(resources.gpus_per_node)),
        ("ROZT_WALL_TIME_SECONDS", resources.wall_time_seconds),
        ("ROZT_SCRATCH_BYTES", resources.scratch_bytes),
    ];
    for (name, manifest_value) in expected {
        let environment_value = env::var(name)
            .map_err(|_| format!("{name} is not set"))?
            .parse::<u64>()
            .map_err(|error| format!("invalid {name}: {error}"))?;
        if environment_value != manifest_value {
            return Err(format!(
                "manifest value {manifest_value} differs from {name}={environment_value}"
            ));
        }
    }
    if env::var("ROZT_COMPUTE_PROFILE_ID").ok().as_deref() != Some(resources.profile_id.as_str()) {
        return Err("manifest and environment compute profile IDs differ".into());
    }
    if env::var("ROZT_GPU_KIND").ok().as_deref() != resources.gpu_kind.as_deref() {
        return Err("manifest and environment GPU kinds differ".into());
    }
    Ok(())
}
