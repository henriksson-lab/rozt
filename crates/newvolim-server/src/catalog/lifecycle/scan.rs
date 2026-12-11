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
    collections::{BTreeSet, HashMap, HashSet},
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

/// Keep the `previous` entries whose roots lie below an unreadable folder and are not in `current`.
pub(crate) fn retain_unreadable_entries(
    current: &mut HashMap<String, PathBuf>,
    previous: &HashMap<String, PathBuf>,
    unreadable: &[(PathBuf, String)],
) {
    for (name, root) in previous {
        if !current.contains_key(name) && unreadable.iter().any(|(folder, _)| root.starts_with(folder)) {
            current.insert(name.clone(), root.clone());
        }
    }
}

/// Scan status note for skipped folders (the scan itself completed).
pub(crate) fn unreadable_note(unreadable: &[(PathBuf, String)]) -> String {
    let listed = unreadable
        .iter()
        .take(5)
        .map(|(folder, error)| format!("{} ({error})", folder.display()))
        .collect::<Vec<_>>()
        .join("; ");
    let more = unreadable.len().saturating_sub(5);
    format!(
        "skipped {} unreadable folder{}, keeping their previous catalog entries: {listed}{}",
        unreadable.len(),
        if unreadable.len() == 1 { "" } else { "s" },
        if more > 0 { format!("; and {more} more") } else { String::new() }
    )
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
        let (mut datasets, mut overlays, plate_catalog, manifests, partial_errors, unreadable) =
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
        // Folders that could not be read this time keep the entries the catalog had below them: a
        // private or half-written folder is not evidence that its datasets were deleted.
        if !unreadable.is_empty() {
            let previous = scan_state.snapshot()?;
            retain_unreadable_entries(&mut datasets, &previous.datasets, &unreadable);
            retain_unreadable_entries(&mut overlays, &previous.overlays, &unreadable);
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
        let mut changed_roots = HashSet::new();
        let mut changed_datasets = Vec::new();
        // The snapshot restored at startup has no fingerprints. Treating that absence as a
        // metadata change evicted and version-bumped every dataset on the first scan after each
        // restart, so every shared view (pinned to the previous versions) failed its restore with
        // "source revision changed". A missing old fingerprint means "not computed yet": compare
        // such roots by path only. Metadata edited while the server was down still changes the
        // source revision, which includes the metadata hash.
        let old_fingerprints = old_datasets
            .keys()
            .filter_map(|name| {
                old_catalog
                    .fingerprints
                    .get(name)
                    .or_else(|| fingerprints.get(name))
                    .map(|fingerprint| (name.clone(), fingerprint.clone()))
            })
            .collect::<HashMap<_, _>>();
        let old_publications = publication_signatures(&old_datasets, &old_fingerprints);
        let new_publications = publication_signatures(&datasets, &fingerprints);
        for identity in old_publications
            .keys()
            .chain(new_publications.keys())
            .collect::<HashSet<_>>()
        {
            let old = old_publications.get(identity);
            let new = new_publications.get(identity);
            if old == new {
                continue;
            }
            let roots = old
                .into_iter()
                .chain(new)
                .flat_map(|signatures| signatures.iter().map(|(root, _)| root.clone()))
                .collect::<Vec<_>>();
            changed_roots.extend(roots.iter().cloned());
            if let Some(root) = roots.first() {
                changed_datasets.push((identity.clone(), root.clone()));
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
        completed.error = (!unreadable.is_empty()).then(|| unreadable_note(&unreadable));
        match mode {
            CatalogScanMode::FullAudit => {
                // A full audit that had to skip folders did not see everything.
                completed.authoritative = unreadable.is_empty();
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

/// Catalog names are presentation aliases, not scientific publication identities. A recursive
/// scan may add/remove/rename aliases for one OME-Zarr root; comparing by alias caused the same
/// stable dataset to be evicted and version-bumped hundreds of times during one scan. Grouping by
/// the on-disk canonical ID makes alias-only catalog changes cache-neutral while path or metadata
/// changes still produce exactly one publication transition.
fn publication_signatures(
    datasets: &HashMap<String, PathBuf>,
    fingerprints: &HashMap<String, String>,
) -> HashMap<String, BTreeSet<(PathBuf, Option<String>)>> {
    let mut grouped = HashMap::<String, BTreeSet<(PathBuf, Option<String>)>>::new();
    for (name, root) in datasets {
        let identity = crate::dataset_identity::stable_dataset_id(root)
            .map(|identity| identity.to_string())
            .unwrap_or_else(|_| format!("legacy:{name}"));
        grouped.entry(identity).or_default().insert((
            root.canonicalize().unwrap_or_else(|_| root.clone()),
            fingerprints.get(name).cloned(),
        ));
    }
    grouped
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

#[cfg(test)]
mod publication_signature_tests {
    use super::publication_signatures;
    use std::collections::HashMap;

    #[test]
    fn alias_only_catalog_changes_preserve_the_scientific_publication() {
        let directory = tempfile::tempdir().unwrap();
        let dataset = directory.path().join("image.ome.zarr");
        std::fs::create_dir(&dataset).unwrap();
        let old = HashMap::from([("old-name".to_owned(), dataset.clone())]);
        let new = HashMap::from([
            ("new-name".to_owned(), dataset.clone()),
            ("second-alias".to_owned(), dataset),
        ]);
        let old_fingerprints = HashMap::from([("old-name".to_owned(), "sha256:x".to_owned())]);
        let new_fingerprints = HashMap::from([
            ("new-name".to_owned(), "sha256:x".to_owned()),
            ("second-alias".to_owned(), "sha256:x".to_owned()),
        ]);
        assert_eq!(
            publication_signatures(&old, &old_fingerprints),
            publication_signatures(&new, &new_fingerprints)
        );
    }
}
