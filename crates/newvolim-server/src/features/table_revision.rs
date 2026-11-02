//! Content identity for one object/measurement table.

use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

pub(crate) fn object_table_revision(root: &Path, table_id: &str) -> Result<String, String> {
    if !matches!(
        Path::new(table_id)
            .components()
            .collect::<Vec<_>>()
            .as_slice(),
        [std::path::Component::Normal(_)]
    ) {
        return Err("object table id must be one path component".into());
    }
    let table = root.join("tables").join(table_id);
    let mut files = Vec::new();
    collect_files(&table, &table, &mut files)?;
    files.sort_by(|left, right| left.0.cmp(&right.0));
    let mut digest = Sha256::new();
    digest.update(b"rozt-object-table-revision/v2\0");
    for (relative, path) in files {
        digest.update((relative.len() as u64).to_le_bytes());
        digest.update(relative.as_bytes());
        let mut file = fs::File::open(&path)
            .map_err(|error| format!("open object table file {}: {error}", path.display()))?;
        let length = file.metadata().map_err(|error| error.to_string())?.len();
        digest.update(length.to_le_bytes());
        let mut buffer = [0_u8; 64 * 1024];
        loop {
            let count = file
                .read(&mut buffer)
                .map_err(|error| format!("read object table file {}: {error}", path.display()))?;
            if count == 0 {
                break;
            }
            digest.update(&buffer[..count]);
        }
    }
    Ok(format!("sha256:{:x}", digest.finalize()))
}

fn collect_files(
    root: &Path,
    directory: &Path,
    output: &mut Vec<(String, PathBuf)>,
) -> Result<(), String> {
    let mut entries = fs::read_dir(directory)
        .map_err(|error| format!("read object table {}: {error}", directory.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| error.to_string())?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let file_type = entry.file_type().map_err(|error| error.to_string())?;
        if file_type.is_symlink() {
            return Err(format!(
                "object table contains symlink {}",
                entry.path().display()
            ));
        }
        if file_type.is_dir() {
            collect_files(root, &entry.path(), output)?;
        } else if file_type.is_file() {
            let relative = entry
                .path()
                .strip_prefix(root)
                .map_err(|error| error.to_string())?
                .to_string_lossy()
                .replace('\\', "/");
            output.push((relative, entry.path()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::object_table_revision;

    #[test]
    fn revision_tracks_table_content_not_only_metadata() {
        let temp = tempfile::tempdir().unwrap();
        let table = temp.path().join("tables/cells");
        std::fs::create_dir_all(&table).unwrap();
        std::fs::write(table.join("zarr.json"), b"{}").unwrap();
        std::fs::write(table.join("table.parquet"), b"first").unwrap();
        let first = object_table_revision(temp.path(), "cells").unwrap();
        std::fs::write(table.join("table.parquet"), b"other").unwrap();
        assert_ne!(first, object_table_revision(temp.path(), "cells").unwrap());
        assert!(object_table_revision(temp.path(), "../cells").is_err());
    }
}
