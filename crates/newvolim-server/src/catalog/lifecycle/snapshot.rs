//! Catalog scan, publication, restoration, and snapshot lifecycle ownership.

use super::context::CatalogContext;

use crate::catalog::identity_index::CatalogIdentityIndex;
use crate::catalog::model::is_dataset_name;
use crate::catalog::model::LiveCatalogSnapshot;
use crate::catalog::storage::{PersistedCatalogSnapshot, PersistedDatasetIdentity};
use crate::clock::unix_now_ms;
use crate::plates::model::PlateCatalog;
use newvolim_io::LocalSourcePolicy;
use newvolim_protocol::DatasetListEntry;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::PathBuf,
};

type RestoredCatalog = (
    HashMap<String, PathBuf>,
    HashMap<String, PathBuf>,
    Vec<DatasetListEntry>,
    PlateCatalog,
    Vec<PathBuf>,
);

pub(crate) fn restore_persisted_catalog(
    snapshot: PersistedCatalogSnapshot,
    policy: &LocalSourcePolicy,
) -> Result<RestoredCatalog, String> {
    let load_paths = |paths: BTreeMap<String, String>| -> HashMap<String, PathBuf> {
        paths
            .into_iter()
            .filter_map(|(name, path)| {
                is_dataset_name(&name)
                    .then(|| policy.authorize(path).ok())
                    .flatten()
                    .filter(|path| path.is_dir())
                    .map(|path| (name, path))
            })
            .collect()
    };
    let datasets = load_paths(snapshot.datasets);
    if datasets.is_empty() {
        return Err("persistent catalog contains no authorized datasets".into());
    }
    let overlays = load_paths(snapshot.overlays)
        .into_iter()
        .filter(|(name, _)| datasets.contains_key(name))
        .collect();
    let available = datasets.keys().collect::<HashSet<_>>();
    let entries = snapshot
        .entries
        .into_iter()
        .filter(|entry| available.contains(&entry.name))
        .collect();
    let manifests = snapshot
        .collection_manifests
        .into_iter()
        .filter_map(|path| policy.authorize(path).ok())
        .filter(|path| path.is_file())
        .collect();
    Ok((datasets, overlays, entries, snapshot.plates, manifests))
}

pub(super) fn persisted_catalog_snapshot(
    datasets: &HashMap<String, PathBuf>,
    overlays: &HashMap<String, PathBuf>,
    entries: &[DatasetListEntry],
    plates: &PlateCatalog,
    manifests: &[PathBuf],
) -> PersistedCatalogSnapshot {
    let mut identity_records = CatalogIdentityIndex::build(datasets, overlays)
        .map(|index| {
            index
                .by_id
                .into_iter()
                .map(
                    |(id, (legacy_name, image_path, feature_path))| PersistedDatasetIdentity {
                        id,
                        legacy_name,
                        image_path: image_path.display().to_string(),
                        feature_path: feature_path.display().to_string(),
                    },
                )
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    identity_records.sort_by(|left, right| left.id.cmp(&right.id));
    PersistedCatalogSnapshot {
        identity_records,
        datasets: datasets
            .iter()
            .map(|(name, path)| (name.clone(), path.display().to_string()))
            .collect(),
        overlays: overlays
            .iter()
            .map(|(name, path)| (name.clone(), path.display().to_string()))
            .collect(),
        entries: entries.to_vec(),
        plates: plates.clone(),
        collection_manifests: manifests.to_vec(),
    }
}

pub(crate) fn persist_catalog_generation(
    state: &CatalogContext,
    live: &LiveCatalogSnapshot,
) -> Result<(), String> {
    persist_catalog_generation_to_index(&state.registry_config.catalog_index, live)
}

pub(crate) fn persist_catalog_generation_to_index(
    index: &crate::catalog::index::CatalogIndex,
    live: &LiveCatalogSnapshot,
) -> Result<(), String> {
    let manifests = live.collections.manifest_paths()?;
    let snapshot = persisted_catalog_snapshot(
        &live.datasets,
        &live.overlays,
        &live.entries,
        &live.plates,
        &manifests,
    );
    index.save_snapshot(live.revision, unix_now_ms(), &snapshot)
}
