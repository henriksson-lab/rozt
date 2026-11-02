//! Browser-local catalog presentation persistence and stable dataset tab identity.

use newvolim_protocol::{CatalogSource, DatasetListEntry};
use crate::catalog::CatalogDatasetKey;
use leptos::prelude::window;
use std::collections::{HashMap, HashSet};

pub(in crate::app) fn saved_metadata_columns() -> HashSet<String> {
    window()
        .local_storage()
        .ok()
        .flatten()
        .and_then(|storage| {
            storage
                .get_item("rozt.catalogMetadataColumns")
                .ok()
                .flatten()
        })
        .and_then(|value| serde_json::from_str(&value).ok())
        .unwrap_or_default()
}

pub(in crate::app) fn saved_catalog_source() -> Option<String> {
    window()
        .local_storage()
        .ok()
        .flatten()
        .and_then(|storage| storage.get_item("rozt.catalogSource").ok().flatten())
}

pub(in crate::app) fn saved_open_datasets() -> Vec<CatalogDatasetKey> {
    window()
        .local_storage()
        .ok()
        .flatten()
        .and_then(|storage| storage.get_item("rozt.openDatasets").ok().flatten())
        .and_then(|value| serde_json::from_str(&value).ok())
        .unwrap_or_default()
}

pub(in crate::app) fn save_open_datasets(datasets: &[CatalogDatasetKey]) {
    if let (Ok(Some(storage)), Ok(value)) =
        (window().local_storage(), serde_json::to_string(datasets))
    {
        let _ = storage.set_item("rozt.openDatasets", &value);
    }
}

pub(in crate::app) fn saved_catalog_expanded_paths() -> HashMap<String, HashSet<String>> {
    window()
        .local_storage()
        .ok()
        .flatten()
        .and_then(|storage| storage.get_item("rozt.catalogExpandedPaths").ok().flatten())
        .and_then(|value| serde_json::from_str(&value).ok())
        .unwrap_or_default()
}

pub(in crate::app) fn save_catalog_expanded_paths(paths: &HashMap<String, HashSet<String>>) {
    if let (Ok(Some(storage)), Ok(value)) = (window().local_storage(), serde_json::to_string(paths))
    {
        let _ = storage.set_item("rozt.catalogExpandedPaths", &value);
    }
}

pub(in crate::app) fn save_catalog_source(source: &str) {
    if let Ok(Some(storage)) = window().local_storage() {
        let _ = storage.set_item("rozt.catalogSource", source);
    }
}

pub(in crate::app) fn save_metadata_columns(columns: &HashSet<String>) {
    if let (Ok(Some(storage)), Ok(value)) =
        (window().local_storage(), serde_json::to_string(columns))
    {
        let _ = storage.set_item("rozt.catalogMetadataColumns", &value);
    }
}

/// Human-facing tab text and its unabridged catalog location. Route/cache identity remains the
/// stable source-qualified dataset key rather than either presentation string.
pub(in crate::app) fn dataset_tab_identity(
    entries: &[DatasetListEntry],
    sources: &[CatalogSource],
    dataset: &CatalogDatasetKey,
) -> (String, String) {
    let Some(entry) = entries.iter().find(|entry| {
        entry.source_id == dataset.source_id && entry.dataset_id == dataset.dataset_id
    }) else {
        let id = dataset.dataset_id.as_str().to_owned();
        return (id.clone(), id);
    };
    let label = entry
        .path
        .last()
        .filter(|part| !part.is_empty())
        .cloned()
        .unwrap_or_else(|| entry.name.clone());
    if let Some(path) = entry.absolute_path.as_ref() {
        return (label, path.clone());
    }
    let path = entry.path.join("/");
    let source = sources
        .iter()
        .find(|source| source.id == entry.source_id)
        .map(|source| source.display_name.as_str())
        .unwrap_or(entry.source_id.as_str());
    let title = if path.is_empty() {
        source.to_owned()
    } else {
        format!("{source}/{path}")
    };
    (label, title)
}
