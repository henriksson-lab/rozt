//! Immutable source identity derived from OME-Zarr metadata only.

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

pub(crate) fn zarr_metadata_revision(root: &Path) -> Result<String, String> {
    fn collect(root: &Path, directory: &Path, files: &mut Vec<PathBuf>) -> Result<(), String> {
        // A Zarr array is a leaf in the node hierarchy. Descending below it would walk chunks.
        let v3_metadata = directory.join("zarr.json");
        if v3_metadata.is_file() {
            let bytes = std::fs::read(&v3_metadata).map_err(|error| error.to_string())?;
            let is_array = serde_json::from_slice::<serde_json::Value>(&bytes)
                .ok()
                .and_then(|json| {
                    json.get("node_type")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned)
                })
                .as_deref()
                == Some("array");
            files.push(v3_metadata.clone());
            if is_array {
                return Ok(());
            }
        }
        let v2_array = directory.join(".zarray");
        if v2_array.is_file() {
            files.push(v2_array);
            let attributes = directory.join(".zattrs");
            if attributes.is_file() {
                files.push(attributes);
            }
            return Ok(());
        }
        for entry in std::fs::read_dir(directory).map_err(|error| error.to_string())? {
            let entry = entry.map_err(|error| error.to_string())?;
            let path = entry.path();
            let relative = path.strip_prefix(root).map_err(|error| error.to_string())?;
            if entry
                .file_type()
                .map_err(|error| error.to_string())?
                .is_dir()
            {
                if relative.components().next().is_some_and(|part| {
                    matches!(
                        part.as_os_str().to_str(),
                        Some("labels" | "tables" | "annotations")
                    )
                }) {
                    continue;
                }
                collect(root, &path, files)?;
            } else if path != v3_metadata
                && path != v2_array
                && matches!(
                    path.file_name().and_then(|name| name.to_str()),
                    Some("zarr.json" | ".zarray" | ".zattrs" | ".zgroup")
                )
            {
                files.push(path);
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    collect(root, root, &mut files)?;
    files.sort();
    if files.is_empty() {
        return Err("dataset contains no Zarr metadata to identify".into());
    }
    let mut digest = Sha256::new();
    digest.update(b"rozt.zarr-metadata-revision/v1\0");
    for path in files {
        let relative = path.strip_prefix(root).map_err(|error| error.to_string())?;
        let mut bytes = std::fs::read(&path).map_err(|error| error.to_string())?;
        if matches!(
            path.file_name().and_then(|name| name.to_str()),
            Some("zarr.json" | ".zattrs")
        ) {
            if let Ok(mut json) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                let attributes =
                    if path.file_name().and_then(|name| name.to_str()) == Some("zarr.json") {
                        json.get_mut("attributes")
                    } else {
                        Some(&mut json)
                    };
                if let Some(attributes) = attributes.and_then(serde_json::Value::as_object_mut) {
                    attributes.remove(blockflow::image_metadata::ATTRIBUTE_KEY);
                    bytes = serde_json::to_vec(&json).map_err(|error| error.to_string())?;
                }
            }
        }
        digest.update((relative.as_os_str().len() as u64).to_le_bytes());
        digest.update(relative.as_os_str().as_encoded_bytes());
        digest.update((bytes.len() as u64).to_le_bytes());
        digest.update(bytes);
    }
    Ok(format!("zarr-metadata-sha256:{:x}", digest.finalize()))
}
