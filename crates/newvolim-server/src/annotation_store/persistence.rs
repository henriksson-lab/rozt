use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::Path,
    sync::atomic::Ordering,
};

use fs2::FileExt;
use rayon::prelude::*;

use super::{
    interchange::qupath_geojson,
    layer::AnnotationLayer,
    model::{AnnotationLayerDescriptor, MAX_ANNOTATION_BYTES},
    state::AnnotationDataset,
};

static METADATA_TEMP_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub(super) fn atomic_write_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("{} has no parent directory", path.display()))?;
    fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("{} has no UTF-8 file name", path.display()))?;
    let temporary = parent.join(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        METADATA_TEMP_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let mut output = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temporary)
        .map_err(|error| format!("create {}: {error}", temporary.display()))?;
    output
        .write_all(bytes)
        .and_then(|()| output.sync_all())
        .map_err(|error| format!("write {}: {error}", temporary.display()))?;
    drop(output);
    fs::rename(&temporary, path).map_err(|error| format!("publish {}: {error}", path.display()))?;
    File::open(parent)
        .and_then(|directory| directory.sync_all())
        .map_err(|error| format!("sync {}: {error}", parent.display()))
}

fn with_group_metadata_lock<T>(
    parent: &Path,
    action: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    let lock_path = parent.join(".rozt-metadata.lock");
    let lock = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|error| format!("open {}: {error}", lock_path.display()))?;
    lock.lock_exclusive()
        .map_err(|error| format!("lock {}: {error}", lock_path.display()))?;
    action()
}

pub(super) fn with_retained_annotation_group<T>(
    root: &Path,
    group: &str,
    name: &str,
    action: impl FnOnce(&Path, &Path) -> Result<T, String>,
) -> Result<T, String> {
    let root_capability = crate::filesystem_capability::RetainedDirectory::open(root)?;
    let parent_capability = root_capability.descendant(Path::new(group), true)?;
    let parent = parent_capability.anchored_path();
    if parent.as_os_str().is_empty() {
        return Err("anchored annotation writes are unsupported on this platform".into());
    }
    with_group_metadata_lock(&parent, || {
        let name_os = std::ffi::OsStr::new(name);
        if !parent_capability.child_exists(name_os)? {
            parent_capability.create_child_directory(name_os)?;
        }
        let child_capability = parent_capability.descendant(Path::new(name), false)?;
        let child = child_capability.anchored_path();
        action(&child, &parent)
    })
}

pub(super) fn write_roi_group_metadata_locked(
    root: &Path,
    name: &str,
    parent: &Path,
) -> Result<(), String> {
    let set = parent.join(name);
    let v3 = root.join("zarr.json").is_file();
    let parent_file = parent.join(if v3 { "zarr.json" } else { ".zattrs" });
    let mut parent_metadata: serde_json::Value = if parent_file.exists() {
        serde_json::from_slice(&fs::read(&parent_file).map_err(|error| error.to_string())?)
            .map_err(|error: serde_json::Error| error.to_string())?
    } else if v3 {
        serde_json::json!({"zarr_format":3,"node_type":"group","attributes":{}})
    } else {
        serde_json::json!({})
    };
    let listed = if v3 {
        &mut parent_metadata["attributes"]["tables"]
    } else {
        &mut parent_metadata["tables"]
    };
    let mut names = listed.as_array().cloned().unwrap_or_default();
    if !names.iter().any(|value| value.as_str() == Some(name)) {
        names.push(serde_json::json!(name));
    }
    *listed = serde_json::Value::Array(names);
    atomic_write_file(
        &parent_file,
        &serde_json::to_vec_pretty(&parent_metadata).map_err(|error| error.to_string())?,
    )?;
    let attrs = serde_json::json!({"type":"roi_table", "table_version":"1", "backend":"csv", "index_key":"FieldIndex", "index_type":"str"});
    if v3 {
        atomic_write_file(
            &set.join("zarr.json"),
            &serde_json::to_vec_pretty(
                &serde_json::json!({"zarr_format":3,"node_type":"group","attributes":attrs}),
            )
            .map_err(|error| error.to_string())?,
        )?;
    } else {
        atomic_write_file(&parent.join(".zgroup"), b"{\"zarr_format\":2}")?;
        atomic_write_file(&set.join(".zgroup"), b"{\"zarr_format\":2}")?;
        atomic_write_file(
            &set.join(".zattrs"),
            &serde_json::to_vec_pretty(&attrs).map_err(|error| error.to_string())?,
        )?;
    }
    Ok(())
}

pub(super) fn write_group_metadata_locked(
    root: &Path,
    name: &str,
    parent: &Path,
) -> Result<(), String> {
    let set = parent.join(name);
    let v3 = root.join("zarr.json").is_file();
    let attrs = serde_json::json!({
        "type": "geojson_annotations", "version": "1", "dialect": "qupath",
        "coordinate_space": {"axes": ["x", "y"], "units": "pixel", "level": 0, "origin": "top-left", "y_axis": "down"},
        "extensions": ["zExtent", "tExtent", "strokeWidth", "denseRegion"],
        "supervision": {"default": "sparse", "dense_within": "denseRegion"},
        "rasterisation": {"stroke": "pixels within strokeWidth/2 of the path", "cap": "round", "join": "round",
            "region": "even-odd over the rings; ring 0 is the exterior", "sampling": "4x4 subsamples per pixel, on at 7 of 16 or more",
            "pixel_centre": "the integer coordinate", "sampling_applies_to": ["stroke", "region"],
            "fill_and_stroke": "union", "collision": "highest shape id", "level": 0},
        "written_by": "newvolim"
    });
    let parent_file = parent.join(if v3 { "zarr.json" } else { ".zattrs" });
    let mut parent_metadata: serde_json::Value = if parent_file.exists() {
        serde_json::from_slice(&fs::read(&parent_file).map_err(|error| error.to_string())?)
            .map_err(|error: serde_json::Error| error.to_string())?
    } else if v3 {
        serde_json::json!({"zarr_format":3,"node_type":"group","attributes":{}})
    } else {
        serde_json::json!({})
    };
    let listed = if v3 {
        &mut parent_metadata["attributes"]["annotations"]
    } else {
        &mut parent_metadata["annotations"]
    };
    let mut names = listed.as_array().cloned().unwrap_or_default();
    if !names.iter().any(|value| value.as_str() == Some(name)) {
        names.push(serde_json::json!(name));
    }
    *listed = serde_json::Value::Array(names);
    atomic_write_file(
        &parent_file,
        &serde_json::to_vec_pretty(&parent_metadata).map_err(|error| error.to_string())?,
    )?;
    if v3 {
        atomic_write_file(
            &set.join("zarr.json"),
            &serde_json::to_vec_pretty(
                &serde_json::json!({"zarr_format":3,"node_type":"group","attributes":attrs}),
            )
            .map_err(|error| error.to_string())?,
        )?;
    } else {
        atomic_write_file(&parent.join(".zgroup"), b"{\"zarr_format\":2}")?;
        atomic_write_file(&set.join(".zgroup"), b"{\"zarr_format\":2}")?;
        atomic_write_file(
            &set.join(".zattrs"),
            &serde_json::to_vec_pretty(&attrs).map_err(|error| error.to_string())?,
        )?;
    }
    Ok(())
}

pub(super) fn safe_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.len() > 120
        || name
            .chars()
            .any(|ch| ch == '/' || ch == '\\' || ch.is_control())
    {
        return Err(
            "layer name must be 1–120 characters without path separators or controls".into(),
        );
    }
    Ok(name.into())
}

pub(super) fn load_dataset(root: &Path) -> Result<AnnotationDataset, String> {
    let mut state = AnnotationDataset::default();
    let dir = root.join("annotations");
    if !dir.exists() {
        return Ok(state);
    }
    let mut entries = fs::read_dir(&dir)
        .map_err(|error| error.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| error.to_string())?;
    // NGFF lists annotation groups in save/creation order. Shared views bind their
    // numeric layer slots in that order; alphabetic directory order reattached those
    // slots to unrelated layers after restart (for example vessels -> landmark tracks).
    // Unlisted legacy groups retain a deterministic alphabetical fallback.
    let metadata_file = dir.join(if root.join("zarr.json").is_file() {
        "zarr.json"
    } else {
        ".zattrs"
    });
    let declared = if metadata_file.is_file() {
        let metadata: serde_json::Value =
            serde_json::from_slice(&fs::read(&metadata_file).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
        let list = if metadata.get("attributes").is_some() {
            &metadata["attributes"]["annotations"]
        } else {
            &metadata["annotations"]
        };
        list.as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_owned))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    entries.sort_by_key(|entry| {
        let name = entry.file_name().to_string_lossy().into_owned();
        (
            declared
                .iter()
                .position(|n| n == &name)
                .unwrap_or(usize::MAX),
            name,
        )
    });
    let root = root.canonicalize().map_err(|error| error.to_string())?;
    let candidates = entries
        .into_iter()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            match entry.file_type() {
                Ok(kind) if safe_name(&name).is_ok() && kind.is_dir() => {
                    Some(Ok((name, entry.path())))
                }
                Ok(_) => None,
                Err(error) => Some(Err(error.to_string())),
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
    // Each layer is an independent file. Large datasets commonly contain several alternative
    // graph results; parsing their GeoJSON serially made the first viewer request wait for the
    // sum of every parser. Rayon preserves the sorted candidate order while using the server's
    // bounded worker pool, and IDs are assigned deterministically afterward.
    let loaded = candidates
        .par_iter()
        .map(|(name, path)| load_annotation_layer(&root, name, path))
        .collect::<Vec<_>>();
    for layer in loaded {
        let Some(mut layer) = layer? else { continue };
        layer.id = state.next_layer_id;
        state.next_layer_id += 1;
        state.layers.push(layer);
    }
    Ok(state)
}

fn load_annotation_layer(
    canonical_root: &Path,
    name: &str,
    directory: &Path,
) -> Result<Option<AnnotationLayer>, String> {
    let file = directory.join("annotations.geojson");
    if !file.is_file() {
        return Ok(None);
    }
    if !file
        .canonicalize()
        .map_err(|error| error.to_string())?
        .starts_with(canonical_root)
    {
        return Err(format!("{} escapes the configured dataset", file.display()));
    }
    if fs::metadata(&file)
        .map_err(|error| error.to_string())?
        .len()
        > MAX_ANNOTATION_BYTES as u64
    {
        return Err(format!("{} exceeds 128 MiB", file.display()));
    }
    let bytes = fs::read(&file).map_err(|error| error.to_string())?;
    let document = qupath_geojson::parse_document(&bytes)
        .map_err(|error| format!("{}: {error}", file.display()))?;
    let mut layer = AnnotationLayer::new(0, name.to_owned(), document.annotations);
    layer.qupath_foreign = document.foreign_collection;
    let descriptor_file = directory.join("rozt-layer.json");
    if descriptor_file.is_file() {
        if !descriptor_file
            .canonicalize()
            .map_err(|error| error.to_string())?
            .starts_with(canonical_root)
        {
            return Err(format!(
                "{} escapes the configured dataset",
                descriptor_file.display()
            ));
        }
        let descriptor: AnnotationLayerDescriptor =
            serde_json::from_slice(&fs::read(&descriptor_file).map_err(|error| error.to_string())?)
                .map_err(|error| format!("{}: {error}", descriptor_file.display()))?;
        layer.kind = descriptor.kind;
        layer.schema_version = descriptor.schema_version;
        layer.dataset_id = descriptor.dataset_id;
        layer.source_revision = descriptor.source_revision;
        layer.coordinate_system = descriptor.coordinate_system;
    }
    Ok(Some(layer))
}
