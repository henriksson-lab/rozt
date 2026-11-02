//! Catalog scan, publication, restoration, and snapshot lifecycle ownership.

use super::context::CatalogContext;
use super::snapshot::persisted_catalog_snapshot;

use crate::catalog::application::{CatalogCommandError, CatalogCommandErrorKind};
use crate::catalog::discovery::{
    build_incremental_registry, dataset_list_entries, hydrate_dataset_metadata,
    with_overlay_entries,
};
use crate::catalog::identity_index::CatalogIdentityIndex;
use crate::catalog::model::LiveCatalogSnapshot;
use crate::clock::unix_now_ms;
use crate::dataset_revision::zarr_metadata_revision;
use crate::server_services::scoped_blocking;
use crate::versioned_document::next_durable_revision;
use newvolim_protocol::{CatalogScanMode, CatalogScanStatus, DatasetVersion};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
};

pub(crate) fn invalidate_publication_authority(
    state: &CatalogContext,
    datasets: &[(String, PathBuf)],
    roots: &HashSet<PathBuf>,
    invalidate_features: bool,
) -> Result<Vec<(String, DatasetVersion)>, CatalogCommandError> {
    let mut versions = Vec::with_capacity(datasets.len());
    for (dataset, root) in datasets {
        let (_, version) = state
            .sessions
            .evict_dataset(dataset, root)
            .map_err(|message| {
                CatalogCommandError::new(
                    CatalogCommandErrorKind::Internal,
                    format!("session and prepared-scene invalidation failed: {message}"),
                )
            })?;
        versions.push((dataset.clone(), version));
    }
    if invalidate_features {
        state.features.invalidate_roots(roots).map_err(|message| {
            CatalogCommandError::new(
                CatalogCommandErrorKind::Internal,
                format!("feature cache invalidation failed: {message}"),
            )
        })?;
    }
    state
        .annotations
        .invalidate_roots(roots)
        .map_err(|message| {
            CatalogCommandError::new(
                CatalogCommandErrorKind::Internal,
                format!("annotation cache invalidation failed: {message}"),
            )
        })?;
    Ok(versions)
}

pub(crate) fn catalog_candidate_is_installable(partial_errors: &[String]) -> bool {
    partial_errors.is_empty()
}

pub(crate) fn mark_catalog_scan_failed(state: &CatalogContext, message: String) {
    if let Ok(mut status) = state.catalog_scan.status.write() {
        let now = unix_now_ms();
        status.running = false;
        status.phase = "failed".into();
        status.completed_at_ms = Some(now);
        status.elapsed_ms = status
            .started_at_ms
            .map(|started| now.saturating_sub(started));
        status.error = Some(message);
    }
}

pub(crate) async fn rescan_datasets_impl(
    scan_state: CatalogContext,
    invalidate_features: bool,
    full_audit: bool,
    mode: CatalogScanMode,
) -> Result<CatalogScanStatus, CatalogCommandError> {
    let task_state = scan_state.clone();
    let result = scoped_blocking(move || {
        let _gate = task_state.catalog_scan.gate.lock().map_err(|_| {
            (
                CatalogCommandErrorKind::Internal,
                "catalog gate failed".into(),
            )
        })?;
        if let Ok(mut status) = task_state.catalog_scan.status.write() {
            status.phase = "discovering".into();
        }
        let scan_state = &task_state;
        let config = &scan_state.registry_config;
        let (datasets, overlays, plate_catalog, manifests, partial_errors) =
            build_incremental_registry(config, full_audit).map_err(|error| {
                CatalogCommandError::new(CatalogCommandErrorKind::Internal, error.to_string())
            })?;
        // A candidate assembled without one of its configured sources is not a catalog
        // generation.  Installing it would turn a transient mount/network failure into durable
        // dataset deletion.  Retain the complete live/persisted generation and expose the partial
        // observation only through scan status; a later successful scan advances atomically.
        if !catalog_candidate_is_installable(&partial_errors) {
            let now = unix_now_ms();
            let retained = scan_state.snapshot()?;
            let mut partial = scan_state.catalog_scan.status();
            partial.running = false;
            partial.mode = mode;
            partial.phase = "partial".into();
            partial.completed_at_ms = Some(now);
            partial.elapsed_ms = partial
                .started_at_ms
                .map(|started| now.saturating_sub(started));
            partial.datasets = retained.datasets.len() as u64;
            partial.authoritative = false;
            partial.error = Some(format!(
                "partial catalog scan retained the previous generation; unavailable sources: {}",
                partial_errors.join("; ")
            ));
            *scan_state.catalog_scan.status.write().map_err(|_| {
                (
                    CatalogCommandErrorKind::Internal,
                    "catalog scan lock failed".into(),
                )
            })? = partial.clone();
            return Ok(partial);
        }
        let collections = config
            .collections
            .generation_from_manifests(&manifests)
            .map_err(|message| {
                CatalogCommandError::new(CatalogCommandErrorKind::Internal, message)
            })?;
        if let Ok(mut status) = scan_state.catalog_scan.status.write() {
            status.phase = "metadata".into();
        }
        let mut entries = with_overlay_entries(
            dataset_list_entries(&datasets, &config.sources),
            &datasets,
            &overlays,
            &config.sources,
        );
        let (metadata_reused, metadata_loaded) =
            hydrate_dataset_metadata(&mut entries, &datasets, &config.catalog_index, full_audit);
        let old_catalog = scan_state.snapshot()?;
        let old_datasets = old_catalog.datasets.clone();
        let old_overlays = old_catalog.overlays.clone();
        let fingerprints = datasets
            .iter()
            .filter_map(|(name, root)| {
                zarr_metadata_revision(root)
                    .ok()
                    .map(|fingerprint| (name.clone(), fingerprint))
            })
            .collect::<HashMap<_, _>>();
        let feature_root = |name: &str,
                            dataset_map: &HashMap<String, PathBuf>,
                            overlay_map: &HashMap<String, PathBuf>| {
            overlay_map
                .get(name)
                .or_else(|| dataset_map.get(name))
                .cloned()
        };
        let mut changed_roots = HashSet::new();
        let mut changed_datasets = Vec::new();
        for name in old_datasets
            .keys()
            .chain(datasets.keys())
            .collect::<HashSet<_>>()
        {
            let old = feature_root(name, &old_datasets, &old_overlays);
            let new = feature_root(name, &datasets, &overlays);
            if dataset_publication_changed(
                name,
                &old_datasets,
                &datasets,
                &old_catalog.fingerprints,
                &fingerprints,
            ) {
                changed_roots.extend(old);
                changed_roots.extend(new);
                if let Some(root) = old_datasets.get(name).or_else(|| datasets.get(name)) {
                    changed_datasets.push((name.clone(), root.clone()));
                }
            }
        }
        let revision = next_durable_revision(scan_state.catalog_scan.status().catalog_revision)
            .map_err(|error| {
                CatalogCommandError::new(CatalogCommandErrorKind::Internal, error.to_string())
            })?;
        let persisted =
            persisted_catalog_snapshot(&datasets, &overlays, &entries, &plate_catalog, &manifests);
        config
            .catalog_index
            .save_snapshot(revision, unix_now_ms(), &persisted)
            .map_err(|message| {
                CatalogCommandError::new(CatalogCommandErrorKind::Internal, message)
            })?;
        let dataset_count = datasets.len();
        // Retire every authority derived from the previous catalog before the replacement
        // snapshot becomes observable.
        invalidate_publication_authority(
            scan_state,
            &changed_datasets,
            &changed_roots,
            invalidate_features,
        )?;
        scan_state.install(LiveCatalogSnapshot {
            identity: CatalogIdentityIndex::default(),
            datasets,
            overlays,
            fingerprints,
            entries,
            plates: plate_catalog,
            collections,
            revision,
        })?;
        let now = unix_now_ms();
        let mut completed = scan_state.catalog_scan.status();
        completed.catalog_revision = revision;
        completed.running = false;
        completed.mode = mode;
        completed.phase = "complete".into();
        completed.completed_at_ms = Some(now);
        completed.elapsed_ms = completed
            .started_at_ms
            .map(|started| now.saturating_sub(started));
        completed.datasets = dataset_count as u64;
        completed.metadata_reused = metadata_reused as u64;
        completed.metadata_loaded = metadata_loaded as u64;
        completed.error = None;
        match mode {
            CatalogScanMode::FullAudit => {
                completed.authoritative = true;
                completed.last_full_audit_ms = Some(now);
                completed.next_full_audit_due_ms = Some(now.saturating_add(24 * 60 * 60 * 1_000));
            }
            CatalogScanMode::Incremental => completed.authoritative = false,
            CatalogScanMode::Publication => {}
        }
        *scan_state.catalog_scan.status.write().map_err(|_| {
            (
                CatalogCommandErrorKind::Internal,
                "catalog scan lock failed".into(),
            )
        })? = completed.clone();
        Ok(completed)
    })
    .await
    .map_err(|_| {
        (
            CatalogCommandErrorKind::Internal,
            "dataset rescan task failed".into(),
        )
    })?;
    result
}

pub(crate) fn dataset_publication_changed(
    name: &str,
    old_datasets: &HashMap<String, PathBuf>,
    new_datasets: &HashMap<String, PathBuf>,
    old_fingerprints: &HashMap<String, String>,
    new_fingerprints: &HashMap<String, String>,
) -> bool {
    old_datasets.get(name) != new_datasets.get(name)
        || old_fingerprints.get(name) != new_fingerprints.get(name)
}
