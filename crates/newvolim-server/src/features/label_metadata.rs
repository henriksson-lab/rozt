//! Label metadata declarations shared by discovery and editing services.

use std::path::{Path, PathBuf};

/// The `attributes.region_graph` of a label group, resolved to the file, if declared and valid.
pub(super) fn discover_region_graph(label_dir: &Path) -> Option<PathBuf> {
    let attributes = [label_dir.join("zarr.json"), label_dir.join(".zattrs")]
        .into_iter()
        .filter_map(|path| std::fs::read(path).ok())
        .filter_map(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .find_map(|json| {
            json.get("attributes")
                .unwrap_or(&json)
                .get("region_graph")
                .cloned()
        })?;
    let version = attributes.get("version").and_then(|value| value.as_u64());
    let format = attributes.get("format").and_then(|value| value.as_str());
    let path = attributes.get("path").and_then(|value| value.as_str())?;
    let relative = Path::new(path);
    if version != Some(1)
        || format.is_some_and(|format| format != "blockflow-rag")
        || relative.is_absolute()
        || relative
            .components()
            .any(|component| !matches!(component, std::path::Component::Normal(_)))
    {
        eprintln!(
            "label {}: ignoring its region graph declaration {attributes}",
            label_dir.display()
        );
        return None;
    }
    Some(label_dir.join(relative))
}
