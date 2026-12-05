use std::{
    collections::HashSet,
    path::{Component, Path, PathBuf},
};

use crate::filesystem_capability::RetainedDirectory;
use crate::plates::model::PlateCatalog;
use newvolim_protocol::DatasetListEntry;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PersistedCatalogSnapshot {
    /// Durable canonical identity records. Path maps remain compatible with snapshots written
    /// before stable dataset IDs existed.
    #[serde(default)]
    pub(crate) identity_records: Vec<PersistedDatasetIdentity>,
    pub(crate) datasets: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub(crate) overlays: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub(crate) entries: Vec<DatasetListEntry>,
    #[serde(default)]
    pub(crate) plates: PlateCatalog,
    #[serde(default)]
    pub(crate) collection_manifests: Vec<PathBuf>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PersistedDatasetIdentity {
    pub(crate) id: newvolim_protocol::CanonicalDatasetId,
    pub(crate) legacy_name: String,
    pub(crate) image_path: String,
    pub(crate) feature_path: String,
}

#[cfg(test)]
pub(crate) fn move_catalog_paths(pairs: &[(PathBuf, PathBuf)]) -> Result<(), String> {
    let mut completed = Vec::<(PathBuf, PathBuf)>::new();
    for (source, target) in pairs {
        if target.exists() {
            return Err(format!("destination already exists: {}", target.display()));
        }
        if let Err(error) = std::fs::rename(source, target) {
            let mut rollback_errors = Vec::new();
            for (moved_source, moved_target) in completed.iter().rev() {
                if let Err(rollback) = std::fs::rename(moved_target, moved_source) {
                    rollback_errors.push(rollback.to_string());
                }
            }
            return Err(if rollback_errors.is_empty() {
                format!("move {}: {error}", source.display())
            } else {
                format!(
                    "move {}: {error}; rollback also failed: {}",
                    source.display(),
                    rollback_errors.join("; ")
                )
            });
        }
        completed.push((source.clone(), target.clone()));
    }
    Ok(())
}

fn move_catalog_paths_beneath(root: &Path, pairs: &[(PathBuf, PathBuf)]) -> Result<(), String> {
    let root_capability = RetainedDirectory::open(root)?;
    let split = |path: &Path| -> Result<(PathBuf, std::ffi::OsString), String> {
        let relative = path
            .strip_prefix(root)
            .map_err(|_| format!("catalog path escapes retained root: {}", path.display()))?;
        let name = relative
            .file_name()
            .ok_or_else(|| "catalog path has no child name".to_owned())?
            .to_owned();
        Ok((
            relative
                .parent()
                .unwrap_or_else(|| Path::new(""))
                .to_owned(),
            name,
        ))
    };
    let mut completed = Vec::<(PathBuf, std::ffi::OsString, PathBuf, std::ffi::OsString)>::new();
    for (source, target) in pairs {
        let (source_parent, source_name) = split(source)?;
        let (target_parent, target_name) = split(target)?;
        let source_capability = root_capability.descendant(&source_parent, false)?;
        let target_capability = root_capability.descendant(&target_parent, false)?;
        if let Err(error) =
            source_capability.rename_child_to(&source_name, &target_capability, &target_name)
        {
            let mut rollback_errors = Vec::new();
            for (old_parent, old_name, new_parent, new_name) in completed.iter().rev() {
                let old_capability = root_capability.descendant(old_parent, false)?;
                let new_capability = root_capability.descendant(new_parent, false)?;
                if let Err(rollback) =
                    new_capability.rename_child_to(new_name, &old_capability, old_name)
                {
                    rollback_errors.push(rollback);
                }
            }
            return Err(if rollback_errors.is_empty() {
                format!("move {}: {error}", source.display())
            } else {
                format!(
                    "move {}: {error}; rollback also failed: {}",
                    source.display(),
                    rollback_errors.join("; ")
                )
            });
        }
        completed.push((source_parent, source_name, target_parent, target_name));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, serde::Deserialize, serde::Serialize, PartialEq, Eq)]
enum CatalogMovePhase {
    Prepared,
    DiskCommitted,
    Reconciled,
}

#[derive(Debug, serde::Deserialize, serde::Serialize)]
pub(crate) struct CatalogMoveJournal {
    id: String,
    phase: CatalogMovePhase,
    pairs: Vec<(Vec<Vec<u8>>, Vec<Vec<u8>>)>,
}

fn encoded_relative_path(root: &Path, path: &Path) -> Result<Vec<Vec<u8>>, String> {
    path.strip_prefix(root)
        .map_err(|_| format!("catalog path escapes retained root: {}", path.display()))?
        .components()
        .map(|component| match component {
            Component::Normal(value) => Ok(value.as_encoded_bytes().to_vec()),
            _ => Err("catalog move contains a non-normal path component".into()),
        })
        .collect()
}

fn decoded_relative_path(root: &Path, path: &[Vec<u8>]) -> Result<PathBuf, String> {
    path.iter().try_fold(root.to_owned(), |parent, component| {
        #[cfg(unix)]
        let component = {
            use std::os::unix::ffi::OsStringExt;
            std::ffi::OsString::from_vec(component.clone())
        };
        // Other targets encode names as WTF-8; only the UTF-8 subset is decoded back.
        #[cfg(not(unix))]
        let component = std::ffi::OsString::from(
            String::from_utf8(component.clone())
                .map_err(|_| "catalog move journal contains a non-UTF-8 name".to_owned())?,
        );
        Ok(parent.join(component))
    })
}

fn sync_catalog_directory(path: &Path) -> Result<(), String> {
    crate::durable_dir::sync_directory(path)
        .map_err(|error| format!("sync catalog directory {}: {error}", path.display()))
}

fn catalog_move_journal_directory(root: &Path, create: bool) -> Result<RetainedDirectory, String> {
    RetainedDirectory::open(root)?.descendant(Path::new(".rozt-catalog-moves"), create)
}

fn catalog_move_journal_name(path: &Path) -> Result<&std::ffi::OsStr, String> {
    path.file_name()
        .ok_or_else(|| "catalog move journal has no file name".into())
}

fn write_catalog_move_journal(
    root: &Path,
    path: &Path,
    journal: &CatalogMoveJournal,
) -> Result<(), String> {
    let directory = catalog_move_journal_directory(root, true)?;
    let bytes = serde_json::to_vec(journal)
        .map_err(|error| format!("encode catalog move journal: {error}"))?;
    directory.write_child_atomic(catalog_move_journal_name(path)?, &bytes)
}

pub(crate) fn prepare_catalog_move(
    root: &Path,
    pairs: &[(PathBuf, PathBuf)],
) -> Result<(PathBuf, CatalogMoveJournal), String> {
    let id = uuid::Uuid::new_v4().to_string();
    let journal_path = root.join(".rozt-catalog-moves").join(format!("{id}.json"));
    let mut encoded = Vec::with_capacity(pairs.len());
    for (source, target) in pairs {
        encoded.push((
            encoded_relative_path(root, source)?,
            encoded_relative_path(root, target)?,
        ));
    }
    let journal = CatalogMoveJournal {
        id,
        phase: CatalogMovePhase::Prepared,
        pairs: encoded,
    };
    write_catalog_move_journal(root, &journal_path, &journal)?;
    Ok((journal_path, journal))
}

pub(crate) fn commit_catalog_move(
    root: &Path,
    pairs: &[(PathBuf, PathBuf)],
    journal_path: &Path,
    journal: &mut CatalogMoveJournal,
) -> Result<(), String> {
    if let Err(error) = move_catalog_paths_beneath(root, pairs) {
        let rollback_proven = pairs
            .iter()
            .all(|(source, target)| source.exists() && !target.exists());
        if rollback_proven {
            catalog_move_journal_directory(root, false)?
                .remove_child_file(catalog_move_journal_name(journal_path)?)
                .map_err(|remove| format!("{error}; remove rolled-back journal: {remove}"))?;
        }
        return Err(if rollback_proven {
            error
        } else {
            format!(
                "catalog move has an ambiguous durable Prepared journal and must not be retried: {error}"
            )
        });
    }
    let mut parents = HashSet::new();
    for (source, target) in pairs {
        if let Some(parent) = source.parent() {
            parents.insert(parent.to_owned());
        }
        if let Some(parent) = target.parent() {
            parents.insert(parent.to_owned());
        }
    }
    for parent in parents {
        sync_catalog_directory(&parent)?;
    }
    journal.phase = CatalogMovePhase::DiskCommitted;
    write_catalog_move_journal(root, journal_path, journal)
}

pub(crate) fn recover_catalog_moves(root: &Path) -> Result<(), String> {
    let Ok(directory) = catalog_move_journal_directory(root, false) else {
        return Ok(());
    };
    let entries = std::fs::read_dir(directory.anchored_path())
        .map_err(|error| format!("read catalog move journal directory: {error}"))?;
    for entry in entries {
        let path = entry
            .map_err(|error| format!("read catalog move journal: {error}"))?
            .path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
            continue;
        }
        let bytes = directory.read_child(catalog_move_journal_name(&path)?)?;
        let mut journal: CatalogMoveJournal = serde_json::from_slice(&bytes)
            .map_err(|error| format!("decode catalog move journal {}: {error}", path.display()))?;
        if journal.phase != CatalogMovePhase::Prepared {
            continue;
        }
        let pairs = journal
            .pairs
            .iter()
            .map(|(source, target)| {
                Ok((
                    decoded_relative_path(root, source)?,
                    decoded_relative_path(root, target)?,
                ))
            })
            .collect::<Result<Vec<_>, String>>()?;
        for (source, target) in &pairs {
            match (source.exists(), target.exists()) {
                (true, false) => {
                    move_catalog_paths_beneath(root, &[(source.to_owned(), target.to_owned())])?
                }
                (false, true) => {}
                _ => {
                    return Err(format!(
                        "catalog move recovery is ambiguous for {} -> {}",
                        source.display(),
                        target.display()
                    ));
                }
            }
        }
        {
            let mut parents = HashSet::new();
            for (source, target) in &pairs {
                if let Some(parent) = source.parent() {
                    parents.insert(parent.to_owned());
                }
                if let Some(parent) = target.parent() {
                    parents.insert(parent.to_owned());
                }
            }
            for parent in parents {
                sync_catalog_directory(&parent)?;
            }
        }
        journal.phase = CatalogMovePhase::DiskCommitted;
        write_catalog_move_journal(root, &path, &journal)?;
    }
    Ok(())
}

pub(crate) fn retire_reconciled_catalog_moves(root: &Path) -> Result<(), String> {
    let Ok(directory) = catalog_move_journal_directory(root, false) else {
        return Ok(());
    };
    let entries = std::fs::read_dir(directory.anchored_path())
        .map_err(|error| format!("read reconciled catalog move journal directory: {error}"))?;
    for entry in entries {
        let path = entry
            .map_err(|error| format!("read reconciled catalog move journal: {error}"))?
            .path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
            continue;
        }
        let journal: CatalogMoveJournal =
            serde_json::from_slice(&directory.read_child(catalog_move_journal_name(&path)?)?)
                .map_err(|error| format!("decode catalog move journal: {error}"))?;
        if matches!(
            journal.phase,
            CatalogMovePhase::DiskCommitted | CatalogMovePhase::Reconciled
        ) {
            finish_catalog_move_journal(root, &path)?;
        }
    }
    Ok(())
}

pub(crate) fn finish_catalog_move_journal(root: &Path, journal_path: &Path) -> Result<(), String> {
    let directory = catalog_move_journal_directory(root, false)?;
    let name = catalog_move_journal_name(journal_path)?;
    let bytes = directory.read_child(name)?;
    let mut journal: CatalogMoveJournal = serde_json::from_slice(&bytes)
        .map_err(|error| format!("decode committed catalog move journal: {error}"))?;
    journal.phase = CatalogMovePhase::Reconciled;
    write_catalog_move_journal(root, journal_path, &journal)?;
    directory.remove_child_file(name)
}
