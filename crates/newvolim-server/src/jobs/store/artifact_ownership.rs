use super::model::{JobOutputRoot, OwnedArtifact, OwnedArtifactInventory, ResolvedSeparateOutput};
use super::persistence::{read_json, write_json_atomic};
use super::store_policy::OUTPUT_OWNER_FILE;
use crate::jobs::review::{SamJobReview, SAM_REVIEW_SCHEMA_VERSION};
use newvolim_protocol::{
    BuiltinJobDefinition, JobManifest, JobOutputConflictPolicy, JobOutputTarget,
    SamWholeImageJobPayload,
};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Component, Path, PathBuf},
};

fn make_owner_writable(path: &Path) -> Result<(), String> {
    let mut permissions = fs::metadata(path)
        .map_err(|error| format!("inspect copied metadata {}: {error}", path.display()))?
        .permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        permissions.set_mode(permissions.mode() | 0o200);
    }
    #[cfg(not(unix))]
    permissions.set_readonly(false);
    fs::set_permissions(path, permissions)
        .map_err(|error| format!("make copied metadata writable {}: {error}", path.display()))
}

pub(super) fn common_owned_artifacts(
    manifest: &JobManifest,
) -> Result<OwnedArtifactInventory, String> {
    let mut artifacts = vec![
        OwnedArtifact::JobFile {
            relative_path: "result.json".into(),
        },
        OwnedArtifact::JobFile {
            relative_path: "launch/terminal.json".into(),
        },
        OwnedArtifact::JobFile {
            relative_path: "launch/terminal.tmp".into(),
        },
        OwnedArtifact::JobFile {
            relative_path: "launch/slurm.sh".into(),
        },
        OwnedArtifact::JobFile {
            relative_path: "launch/model-runtime.json".into(),
        },
        OwnedArtifact::JobFile {
            relative_path: "launch/model-runtime.tmp".into(),
        },
        OwnedArtifact::JobFile {
            relative_path: "result.tmp".into(),
        },
        OwnedArtifact::JobFile {
            relative_path: "review/artifacts.json".into(),
        },
        OwnedArtifact::JobFile {
            relative_path: "review/artifacts.tmp".into(),
        },
    ];
    if let JobOutputTarget::SeparateDataset {
        configured_root_id, ..
    } = &manifest.output
    {
        artifacts.push(OwnedArtifact::SeparateDatasetAttempt {
            configured_root_id: configured_root_id.clone(),
        });
    }
    Ok(OwnedArtifactInventory {
        schema_version: 2,
        job_id: manifest.id.clone(),
        artifacts,
    })
}

pub(super) fn add_job_scratch_artifacts(inventory: &mut OwnedArtifactInventory) -> bool {
    const PATHS: &[&str] = &[
        "result.json",
        "result.tmp",
        "launch/terminal.json",
        "launch/terminal.tmp",
        "launch/slurm.sh",
        "launch/model-runtime.json",
        "launch/model-runtime.tmp",
        "review/artifacts.json",
        "review/artifacts.tmp",
    ];
    let mut changed = inventory.schema_version < 2;
    inventory.schema_version = 2;
    for path in PATHS {
        let present = inventory.artifacts.iter().any(|artifact| {
            matches!(artifact, OwnedArtifact::JobFile { relative_path } if relative_path == path)
        });
        if !present {
            inventory.artifacts.push(OwnedArtifact::JobFile {
                relative_path: (*path).into(),
            });
            changed = true;
        }
    }
    changed
}

pub(super) fn marker_owned_by_job(path: &Path, job_id: &str) -> Result<bool, String> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(format!("read ownership marker {}: {error}", path.display())),
    };
    let marker: Value = serde_json::from_slice(&bytes)
        .map_err(|error| format!("parse ownership marker {}: {error}", path.display()))?;
    Ok(marker.get("jobId").and_then(Value::as_str) == Some(job_id))
}

pub(super) fn rebase_sam_review(
    review: &SamJobReview,
    old_root: &Path,
    new_root: &Path,
) -> Result<SamJobReview, String> {
    let rebase = |path: &Path| -> Result<PathBuf, String> {
        path.strip_prefix(old_root)
            .map(|relative| new_root.join(relative))
            .map_err(|_| {
                "SAM review path is outside its separate-output staging dataset".to_owned()
            })
    };
    Ok(SamJobReview {
        schema_version: review.schema_version,
        job_id: review.job_id.clone(),
        result_name: review.result_name.clone(),
        label_staging: rebase(&review.label_staging)?,
        label_destination: rebase(&review.label_destination)?,
        label_lock: rebase(&review.label_lock)?,
        table_staging: rebase(&review.table_staging)?,
        table_destination: rebase(&review.table_destination)?,
        object_count: review.object_count,
    })
}

pub(super) fn publish_sam_review(
    review: &SamJobReview,
    root: &Path,
    job_id: &str,
) -> Result<(), String> {
    if review.schema_version != SAM_REVIEW_SCHEMA_VERSION || review.job_id != job_id {
        return Err("SAM review record has an unsupported schema or another job owner".into());
    }
    let name = review.result_name.trim();
    if name.is_empty() || name.starts_with('.') || name.contains('/') || name.contains('\\') {
        return Err("SAM review result name is unsafe".into());
    }
    let labels_root = root.join("labels");
    let tables_root = root.join("tables");
    let expected_label_destination = labels_root.join(name);
    let expected_table_destination = tables_root.join(name);
    let expected_lock = labels_root.join(format!(".{name}.rozt.lock"));
    let staging_name = review
        .label_staging
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    let table_staging_name = review
        .table_staging
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    if review.label_staging.parent() != Some(labels_root.as_path())
        || review.table_staging.parent() != Some(tables_root.as_path())
        || review.label_destination != expected_label_destination
        || review.table_destination != expected_table_destination
        || review.label_lock != expected_lock
        || !staging_name.starts_with(&format!(".{name}.rozt-"))
        || !staging_name.ends_with(".partial")
        || table_staging_name != format!(".{name}.rozt-{job_id}.partial")
    {
        return Err("SAM review paths do not match the resolved dataset and result name".into());
    }
    let owned = |directory: &Path| marker_owned_by_job(&directory.join(OUTPUT_OWNER_FILE), job_id);
    let staged = review.label_staging.is_dir() && review.table_staging.is_dir();
    let published = review.label_destination.is_dir() && review.table_destination.is_dir();
    if !published && !marker_owned_by_job(&review.label_lock, job_id)? {
        return Err("SAM review target lock is absent or belongs to another job".into());
    }
    if published {
        if !owned(&review.label_destination)? || !owned(&review.table_destination)? {
            return Err("published SAM review artifacts belong to another job".into());
        }
    } else if staged {
        if !owned(&review.label_staging)? || !owned(&review.table_staging)? {
            return Err("staged SAM review artifacts belong to another job".into());
        }
        if review.label_destination.exists() || review.table_destination.exists() {
            return Err("SAM review destination appeared while the result awaited approval".into());
        }
        fs::rename(&review.label_staging, &review.label_destination)
            .map_err(|error| format!("publish reviewed label: {error}"))?;
        if let Err(error) = fs::rename(&review.table_staging, &review.table_destination) {
            let _ = fs::rename(&review.label_destination, &review.label_staging);
            return Err(format!("publish reviewed object table: {error}"));
        }
    } else {
        return Err("SAM review artifacts are incomplete".into());
    }
    if let Err(error) = blockflow::label_pyramid::refresh_label_registry(&labels_root) {
        if !published {
            let _ = fs::rename(&review.table_destination, &review.table_staging);
            let _ = fs::rename(&review.label_destination, &review.label_staging);
        }
        return Err(format!("refresh reviewed label registry: {error}"));
    }
    if review.label_lock.is_file() {
        fs::remove_file(&review.label_lock)
            .map_err(|error| format!("remove reviewed label target lock: {error}"))?;
    }
    Ok(())
}

pub(super) fn stable_output_dataset_name(relative_name: &str) -> String {
    let source = relative_name
        .strip_suffix(".ome.zarr")
        .or_else(|| relative_name.strip_suffix(".zarr"))
        .unwrap_or(relative_name);
    let mut name = String::with_capacity(source.len());
    for character in source.chars() {
        if character.is_ascii_alphanumeric() || matches!(character, '_' | '-') {
            name.push(character);
        } else if !name.ends_with('-') {
            name.push('-');
        }
    }
    let name = name.trim_matches('-');
    let name = if name.is_empty() { "dataset" } else { name };
    if name.len() <= 64 {
        return name.to_owned();
    }
    let hash = source.bytes().fold(0xcbf29ce484222325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    });
    format!("{}-{hash:08x}", &name[..47], hash = hash as u32)
}

pub(super) fn cleanup_model_training_attempt(
    registry_root: &Path,
    model_id: &str,
    job_id: &str,
) -> Result<(), String> {
    let component = Path::new(model_id);
    if component.components().count() != 1
        || !matches!(component.components().next(), Some(Component::Normal(_)))
    {
        return Err("trained-model cleanup has an unsafe model ID".into());
    }
    let staging_root = registry_root.join(".staging");
    if staging_root.is_dir() {
        let staging = crate::filesystem_capability::RetainedDirectory::open(&staging_root)?;
        if capability_child_owned_by_job(&staging, std::ffi::OsStr::new(job_id), job_id)? {
            remove_owned_capability_child(&staging, std::ffi::OsStr::new(job_id), job_id)?;
        }
    }
    let model_root = registry_root.join("models").join(model_id);
    if model_root.is_dir() {
        let models =
            crate::filesystem_capability::RetainedDirectory::open(&registry_root.join("models"))?;
        let model = crate::filesystem_capability::RetainedDirectory::open(&model_root)?;
        for entry in fs::read_dir(&model_root).map_err(|error| error.to_string())? {
            let entry = entry.map_err(|error| error.to_string())?;
            if !entry
                .file_type()
                .map_err(|error| error.to_string())?
                .is_dir()
            {
                continue;
            }
            remove_owned_capability_child(&model, &entry.file_name(), job_id)?;
        }
        if fs::read_dir(&model_root)
            .map_err(|error| error.to_string())?
            .next()
            .is_none()
        {
            models.remove_empty_child_if_same(std::ffi::OsStr::new(model_id), &model)?;
        }
    }
    Ok(())
}

pub(super) fn prepare_bead_overlay(
    staging: &Path,
    source: &Path,
    job_id: &str,
    input_dataset: &str,
    definition_version: u32,
) -> Result<(), String> {
    verify_attempt_owner(staging, job_id)?;
    write_json_atomic(
        &staging.join("zarr.json"),
        &json!({
            "zarr_format": 3,
            "node_type": "group",
            "attributes": {
                "overlay": {"version": 1, "source": source},
                "rozt": {
                    "derivedOutput": {
                        "version": 1,
                        "baseDatasetId": input_dataset,
                        "definitionId": BuiltinJobDefinition::BeadLayerDistance.id(),
                        "definitionVersion": definition_version,
                        "jobId": job_id,
                        "generationId": job_id,
                        "state": "complete"
                    }
                }
            }
        }),
    )
}

pub(super) fn clone_dataset_for_output(
    source: &Path,
    destination: &Path,
    job_id: &str,
    cancelled: impl Fn() -> bool,
) -> Result<(), String> {
    if destination.exists() {
        return Err(format!(
            "separate output staging already exists: {}",
            destination.display()
        ));
    }
    fs::create_dir(destination)
        .map_err(|error| format!("create {}: {error}", destination.display()))?;
    write_json_atomic(
        &destination.join(OUTPUT_OWNER_FILE),
        &json!({"schema":"rozt.job-output-owner/v1","jobId":job_id}),
    )?;
    let mut pending = vec![(source.to_owned(), destination.to_owned())];
    while let Some((from, to)) = pending.pop() {
        if cancelled() {
            return Err("cancelled".into());
        }
        let mut entries = fs::read_dir(&from)
            .map_err(|error| format!("read source dataset {}: {error}", from.display()))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| format!("read source dataset entry: {error}"))?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            if cancelled() {
                return Err("cancelled".into());
            }
            let file_type = entry
                .file_type()
                .map_err(|error| format!("inspect {}: {error}", entry.path().display()))?;
            if from == source && entry.file_name() == OUTPUT_OWNER_FILE {
                continue;
            }
            if file_type.is_symlink() {
                return Err(format!(
                    "source dataset contains unsupported symlink {}",
                    entry.path().display()
                ));
            }
            let target = to.join(entry.file_name());
            if file_type.is_dir() {
                fs::create_dir(&target)
                    .map_err(|error| format!("create {}: {error}", target.display()))?;
                pending.push((entry.path(), target));
            } else if file_type.is_file() {
                let metadata_file = matches!(
                    entry.file_name().to_str(),
                    Some("zarr.json" | ".zattrs" | ".zgroup" | ".zarray" | ".zmetadata")
                );
                if metadata_file || fs::hard_link(entry.path(), &target).is_err() {
                    fs::copy(entry.path(), &target)
                        .map_err(|error| format!("copy {}: {error}", entry.path().display()))?;
                    make_owner_writable(&target)?;
                }
            }
        }
    }
    Ok(())
}

pub(super) fn verify_attempt_owner(root: &Path, job_id: &str) -> Result<(), String> {
    let owner: Value = read_json(&root.join(OUTPUT_OWNER_FILE))?;
    if owner.get("jobId").and_then(Value::as_str) != Some(job_id) {
        return Err(format!(
            "separate output {} is not owned by job {job_id}",
            root.display()
        ));
    }
    Ok(())
}

/// Resolve a browser-chosen descendant beneath a server-configured output capability. By default
/// every existing component must be a real directory. Operators may explicitly allow links for
/// trusted filesystem layouts with `--allow-job-output-symlinks`.
pub(super) fn validate_output_paths<'a>(
    root: &JobOutputRoot,
    parent: &Path,
    leaves: impl IntoIterator<Item = &'a PathBuf>,
    create_parent: bool,
) -> Result<Option<crate::filesystem_capability::RetainedDirectory>, String> {
    let relative = parent.strip_prefix(&root.path).map_err(|_| {
        format!(
            "job output parent {} escapes configured root {}",
            parent.display(),
            root.path.display()
        )
    })?;
    if root.allow_symlinks {
        if create_parent {
            fs::create_dir_all(parent)
                .map_err(|error| format!("create separate output parent: {error}"))?;
        }
        return Ok(None);
    }
    let capability = crate::filesystem_capability::RetainedDirectory::open(&root.path)?
        .descendant(relative, create_parent)?;
    for leaf in leaves {
        let name = leaf
            .file_name()
            .ok_or_else(|| format!("job output has no child name: {}", leaf.display()))?;
        if capability.child_is_symlink(name)? {
            return Err(format!(
                "job output path is a symbolic link: {}",
                leaf.display()
            ));
        }
    }
    Ok(Some(capability))
}

pub(super) fn capability_child_path(
    capability: Option<&crate::filesystem_capability::RetainedDirectory>,
    path: &Path,
) -> Result<PathBuf, String> {
    match capability {
        Some(capability) => capability.anchored_child_path(
            path.file_name()
                .ok_or_else(|| format!("output has no child name: {}", path.display()))?,
        ),
        None => Ok(path.to_owned()),
    }
}

fn rename_output_child(
    capability: Option<&crate::filesystem_capability::RetainedDirectory>,
    source: &Path,
    target: &Path,
) -> Result<(), String> {
    if let Some(capability) = capability {
        capability.rename_child_to(
            source
                .file_name()
                .ok_or_else(|| format!("output has no child name: {}", source.display()))?,
            capability,
            target
                .file_name()
                .ok_or_else(|| format!("output has no child name: {}", target.display()))?,
        )
    } else {
        fs::rename(source, target).map_err(|error| error.to_string())
    }
}

pub(super) fn remove_owned_tree(root: &Path, job_id: &str) -> Result<(), String> {
    if !root.exists() {
        return Ok(());
    }
    verify_attempt_owner(root, job_id)?;
    fs::remove_dir_all(root).map_err(|error| format!("remove {}: {error}", root.display()))
}

fn capability_child_owned_by_job(
    parent: &crate::filesystem_capability::RetainedDirectory,
    name: &std::ffi::OsStr,
    job_id: &str,
) -> Result<bool, String> {
    if !parent.child_exists(name)? {
        return Ok(false);
    }
    let child = parent.descendant(Path::new(name), false)?;
    let marker_name = std::ffi::OsStr::new(OUTPUT_OWNER_FILE);
    if !child.child_exists(marker_name)? {
        return Ok(false);
    }
    let bytes = child.read_child(marker_name)?;
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|error| format!("parse cleanup ownership marker: {error}"))?;
    Ok(value.get("jobId").and_then(Value::as_str) == Some(job_id))
}

/// Claim and recursively delete a direct child using one retained parent/child authority. The
/// ownership marker is read through the child descriptor, then the child is quarantined and
/// inode-checked before any recursive unlink occurs.
fn remove_owned_capability_child(
    parent: &crate::filesystem_capability::RetainedDirectory,
    name: &std::ffi::OsStr,
    job_id: &str,
) -> Result<bool, String> {
    if !capability_child_owned_by_job(parent, name, job_id)? {
        return Ok(false);
    }
    let (quarantine, child) = parent.quarantine_child_directory(name)?;
    child.remove_contents()?;
    parent.remove_empty_child_if_same(&quarantine, &child)?;
    Ok(true)
}

fn remove_capability_child(
    parent: &crate::filesystem_capability::RetainedDirectory,
    name: &std::ffi::OsStr,
) -> Result<bool, String> {
    if !parent.child_exists(name)? {
        return Ok(false);
    }
    let (quarantine, child) = parent.quarantine_child_directory(name)?;
    child.remove_contents()?;
    parent.remove_empty_child_if_same(&quarantine, &child)?;
    Ok(true)
}

pub(super) fn cleanup_separate_output(
    root: &JobOutputRoot,
    output: &ResolvedSeparateOutput,
    job_id: &str,
) -> Result<(), String> {
    let parent = output
        .destination_root
        .parent()
        .ok_or("separate output has no parent")?;
    let capability = validate_output_paths(
        root,
        parent,
        [
            &output.destination_root,
            &output.staging_root,
            &output.backup_root,
        ],
        false,
    )?;
    let staging = capability_child_path(capability.as_ref(), &output.staging_root)?;
    let destination = capability_child_path(capability.as_ref(), &output.destination_root)?;
    let backup = capability_child_path(capability.as_ref(), &output.backup_root)?;
    if let Some(capability) = capability.as_ref() {
        remove_owned_capability_child(
            capability,
            output
                .staging_root
                .file_name()
                .ok_or("separate output staging has no name")?,
            job_id,
        )?;
        remove_owned_capability_child(
            capability,
            output
                .destination_root
                .file_name()
                .ok_or("separate output destination has no name")?,
            job_id,
        )?;
    } else {
        // Explicitly permitted symlink deployments cannot provide descriptor confinement.
        remove_owned_tree(&staging, job_id)?;
        remove_owned_tree(&destination, job_id)?;
    }
    if backup.exists() {
        if destination.exists() {
            return Err(
                "cannot restore separate-output backup over an existing destination".into(),
            );
        }
        rename_output_child(
            capability.as_ref(),
            &output.backup_root,
            &output.destination_root,
        )
        .map_err(|error| {
            format!(
                "restore replaced output {}: {error}",
                output.destination_root.display()
            )
        })?;
    }
    Ok(())
}

pub(super) fn publish_separate_output(
    root: &JobOutputRoot,
    output: &ResolvedSeparateOutput,
    job_id: &str,
) -> Result<(), String> {
    let parent = output
        .destination_root
        .parent()
        .ok_or("separate output has no parent")?;
    let capability = validate_output_paths(
        root,
        parent,
        [
            &output.destination_root,
            &output.staging_root,
            &output.backup_root,
        ],
        false,
    )?;
    let destination = capability_child_path(capability.as_ref(), &output.destination_root)?;
    let staging = capability_child_path(capability.as_ref(), &output.staging_root)?;
    let backup = capability_child_path(capability.as_ref(), &output.backup_root)?;
    if destination.exists() {
        if verify_attempt_owner(&destination, job_id).is_ok() {
            return Ok(());
        }
        if output.conflict_policy == JobOutputConflictPolicy::Fail {
            return Err(format!(
                "separate output already exists: {}",
                output.destination_root.display()
            ));
        }
        if backup.exists() {
            return Err(format!(
                "replacement backup already exists: {}",
                output.backup_root.display()
            ));
        }
        rename_output_child(
            capability.as_ref(),
            &output.destination_root,
            &output.backup_root,
        )
        .map_err(|error| {
            format!(
                "stage existing output {} for replacement: {error}",
                output.destination_root.display()
            )
        })?;
    }
    if !staging.exists() {
        if backup.exists() {
            let _ = rename_output_child(
                capability.as_ref(),
                &output.backup_root,
                &output.destination_root,
            );
        }
        return Err("separate output staging disappeared before publication".into());
    }
    verify_attempt_owner(&staging, job_id)?;
    if let Err(error) = rename_output_child(
        capability.as_ref(),
        &output.staging_root,
        &output.destination_root,
    ) {
        if backup.exists() {
            let _ = rename_output_child(
                capability.as_ref(),
                &output.backup_root,
                &output.destination_root,
            );
        }
        return Err(format!(
            "publish separate output {}: {error}",
            output.destination_root.display()
        ));
    }
    Ok(())
}

pub(super) fn cleanup_sam_label_attempt(
    manifest: &JobManifest,
    input_root: &Path,
    result_name: &str,
    job_id: &str,
) -> Result<Vec<String>, String> {
    let payload: SamWholeImageJobPayload = serde_json::from_value(manifest.payload.clone())
        .map_err(|error| format!("stored SAM payload is invalid during cleanup: {error}"))?;
    if payload.result_name.trim() != result_name {
        return Err("SAM cleanup ownership does not match the immutable payload".into());
    }
    let pyramid = blockflow::ome_zarr::OmeVolumePyramid::open(
        input_root,
        payload.channel as usize,
        payload.timepoint as usize,
    )
    .map_err(|error| format!("open SAM source during cleanup: {error}"))?;
    blockflow::label_publish::cleanup_job_label_attempt(&pyramid, result_name, job_id)
        .map_err(|error| format!("clean cancelled SAM output: {error}"))
}

pub(super) fn cleanup_sam_object_table_attempt(
    input_root: &Path,
    result_name: &str,
    job_id: &str,
) -> Result<Vec<String>, String> {
    let tables_root = input_root.join("tables");
    if !tables_root.is_dir() {
        return Ok(Vec::new());
    }
    let tables = crate::filesystem_capability::RetainedDirectory::open(&tables_root)?;
    let mut removed = Vec::new();
    let staging_prefix = format!(".{result_name}.rozt-{job_id}");
    for entry in fs::read_dir(&tables_root)
        .map_err(|error| format!("read {}: {error}", tables_root.display()))?
    {
        let entry = entry.map_err(|error| error.to_string())?;
        let file_name = entry.file_name();
        let name = file_name.to_string_lossy().into_owned();
        if name.starts_with(&staging_prefix)
            && name.ends_with(".partial")
            && remove_owned_capability_child(&tables, &file_name, job_id)?
        {
            removed.push(name);
        }
    }
    let destination = tables_root.join(result_name);
    if remove_owned_capability_child(&tables, std::ffi::OsStr::new(result_name), job_id)? {
        removed.push(result_name.into());
    }
    let backup = tables_root.join(format!(".{result_name}.rozt-{job_id}.backup"));
    let backup_name = backup
        .file_name()
        .ok_or("object-table backup has no name")?;
    if tables.child_exists(backup_name)? {
        if tables.child_exists(std::ffi::OsStr::new(result_name))? {
            return Err(format!(
                "cannot restore pre-existing object table because {} is occupied",
                destination.display()
            ));
        }
        tables
            .rename_child_to(backup_name, &tables, std::ffi::OsStr::new(result_name))
            .map_err(|error| {
                format!(
                    "restore pre-existing object table {}: {error}",
                    destination.display()
                )
            })?;
    }
    Ok(removed)
}

pub(super) fn cleanup_model_segmentation_attempt(
    input_root: &Path,
    result_name: &str,
    job_id: &str,
) -> Result<(), String> {
    let labels_root = input_root.join("labels");
    let tables_root = input_root.join("tables");
    let lock_name = format!(".{result_name}.rozt.lock");
    let lock = labels_root.join(&lock_name);
    let label = labels_root.join(result_name);
    let table = tables_root.join(result_name);
    let work = labels_root.join(format!(".{result_name}-blockflow-work"));
    let marker_owned = |bytes: Vec<u8>| -> Result<bool, String> {
        let value: Value = serde_json::from_slice(&bytes)
            .map_err(|error| format!("parse model cleanup marker: {error}"))?;
        Ok(value.get("jobId").and_then(Value::as_str) == Some(job_id))
    };
    let labels = crate::filesystem_capability::RetainedDirectory::open(&labels_root)?;
    let tables = if tables_root.is_dir() {
        Some(crate::filesystem_capability::RetainedDirectory::open(
            &tables_root,
        )?)
    } else {
        None
    };
    let lock_name = std::ffi::OsStr::new(&lock_name);
    let lock_owned =
        labels.child_exists(lock_name)? && marker_owned(labels.read_child(lock_name)?)?;
    let label_owned =
        capability_child_owned_by_job(&labels, std::ffi::OsStr::new(result_name), job_id)?;
    let table_owned = tables
        .as_ref()
        .map(|tables| {
            capability_child_owned_by_job(tables, std::ffi::OsStr::new(result_name), job_id)
        })
        .transpose()?
        .unwrap_or(false);
    if !lock_owned && !label_owned && !table_owned {
        if label.exists() || table.exists() || work.exists() {
            return Err("model output exists without this attempt's ownership marker".into());
        }
        return Ok(());
    }
    let work_name = work.file_name().ok_or("model work directory has no name")?;
    if lock_owned {
        remove_capability_child(&labels, work_name)?;
    }
    if label_owned {
        remove_owned_capability_child(&labels, std::ffi::OsStr::new(result_name), job_id)?;
    }
    if table_owned {
        remove_owned_capability_child(
            tables.as_ref().ok_or("model table root disappeared")?,
            std::ffi::OsStr::new(result_name),
            job_id,
        )?;
    }
    if lock_owned {
        labels
            .remove_child_file(lock_name)
            .map_err(|error| format!("remove model target lock {}: {error}", lock.display()))?;
    }
    if labels_root.is_dir() {
        blockflow::label_pyramid::refresh_label_registry(&labels_root)
            .map_err(|error| format!("refresh labels after model cleanup: {error}"))?;
    }
    Ok(())
}
