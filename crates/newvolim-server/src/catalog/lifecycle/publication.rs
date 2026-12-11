//! Catalog scan, publication, restoration, and snapshot lifecycle ownership.

use super::context::CatalogContext;
use super::scan::invalidate_publication_authority;
use super::snapshot::persisted_catalog_snapshot;

use crate::catalog::application::{CatalogCommandError, CatalogCommandErrorKind};
use crate::catalog::discovery::{
    dataset_list_entries, hydrate_dataset_metadata, unified_dataset_name, walk_catalog_subtree,
    with_overlay_entries,
};
use crate::catalog::identity_index::CatalogIdentityIndex;
use crate::catalog::model::LiveCatalogSnapshot;
use crate::catalog::storage::PersistedCatalogSnapshot;
use crate::clock::unix_now_ms;
use crate::dataset_revision::zarr_metadata_revision;
use crate::jobs::repository::domain::DatasetPublication;
use crate::server_services::scoped_blocking;
use crate::versioned_document::next_durable_revision;
use newvolim_protocol::{CatalogScanMode, CatalogScanStatus};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Component, Path, PathBuf},
};

#[derive(Clone)]
struct CatalogPublicationProof {
    publication_id: String,
    job_id: String,
    dataset_name: String,
    destination_root: PathBuf,
    discovered_source: PathBuf,
    source_revision: String,
    conflict_policy: newvolim_protocol::JobOutputConflictPolicy,
    /// Every identity introduced by this publication, proven before catalog mutation.
    identities: BTreeMap<String, PathBuf>,
    overlay_identities: BTreeMap<String, PathBuf>,
}

pub(crate) fn validate_publication_identities(
    current_datasets: &HashMap<String, PathBuf>,
    current_overlays: &HashMap<String, PathBuf>,
    proposed_datasets: &BTreeMap<String, PathBuf>,
    proposed_overlays: &BTreeMap<String, PathBuf>,
) -> Result<(), String> {
    for (name, proposed) in proposed_datasets {
        if let Some(existing) = current_datasets.get(name) {
            if existing != proposed {
                return Err(format!(
                    "catalog identity {name} already belongs to {}",
                    existing.display()
                ));
            }
        }
        match (current_overlays.get(name), proposed_overlays.get(name)) {
            (Some(existing), Some(proposed)) if existing == proposed => {}
            (Some(existing), _) => {
                return Err(format!(
                    "catalog overlay identity {name} already belongs to {}",
                    existing.display()
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

/// Advance the generation of the immediate configured-root child containing a managed write.
/// Incremental discovery signs exactly this node, so deep chunk/metadata changes cannot remain
/// hidden behind an unchanged ancestor mtime.
pub(crate) fn mark_managed_catalog_generation(
    config: &crate::catalog::config::RegistryConfig,
    dataset_root: &Path,
) -> Result<(), String> {
    let root = config
        .sources
        .iter()
        .filter(|source| source.writable)
        .filter_map(|source| source.root.as_ref())
        .filter(|root| dataset_root.starts_with(root))
        .max_by_key(|root| root.components().count());
    let Some(root) = root else { return Ok(()) };
    let relative = dataset_root
        .strip_prefix(root)
        .map_err(|error| format!("resolve managed catalog generation root: {error}"))?;
    let Some(first) = relative.components().next() else {
        return Ok(());
    };
    let root = crate::filesystem_capability::RetainedDirectory::open(root)?;
    let child = root.descendant(Path::new(first.as_os_str()), false)?;
    child.write_child_atomic(
        std::ffi::OsStr::new(".rozt-generation"),
        format!("{}\n", unix_now_ms()).as_bytes(),
    )
}
pub(crate) async fn publish_catalog_path_transaction(
    state: CatalogContext,
    publication: DatasetPublication,
) -> Result<CatalogScanStatus, CatalogCommandError> {
    let task_state = state.clone();
    scoped_blocking(move || {
        let _gate = task_state.catalog_scan.gate.lock().map_err(|_| {
            (
                CatalogCommandErrorKind::Internal,
                "catalog gate failed".into(),
            )
        })?;
        let root = task_state
            .registry_config
            .policy
            .authorize(&publication.root)
            .map_err(|error| CatalogCommandError::new(CatalogCommandErrorKind::Invalid, error.to_string()))?;
        mark_managed_catalog_generation(&task_state.registry_config, &root).map_err(|message| {
            CatalogCommandError::new(CatalogCommandErrorKind::Internal, message)
        })?;
        let source = task_state
            .registry_config
            .sources
            .iter()
            .filter(|source| {
                source
                    .root
                    .as_ref()
                    .is_some_and(|source_root| root.starts_with(source_root))
            })
            .max_by_key(|source| {
                source
                    .root
                    .as_ref()
                    .map_or(0, |root| root.components().count())
            })
            .cloned()
            .ok_or_else(|| {
                (
                    CatalogCommandErrorKind::Invalid,
                    "published dataset is outside every catalog source".into(),
                )
            })?;
        if let Some(source_root) = source.root.as_ref() {
            let cached_subtree = root
                .strip_prefix(source_root)
                .ok()
                .and_then(|relative| relative.components().next())
                .and_then(|component| match component {
                    Component::Normal(name) => Some(source_root.join(name)),
                    _ => None,
                });
            if let Some(cached_subtree) = cached_subtree {
                task_state
                    .registry_config
                    .catalog_index
                    .remove_subtree(&source.id, &cached_subtree)
                    .map_err(|message| {
                        CatalogCommandError::new(CatalogCommandErrorKind::Internal, message)
                    })?;
            }
        }
        if let Ok(mut status) = task_state.catalog_scan.status.write() {
            status.phase = "publishing".into();
        }
        let discovered = walk_catalog_subtree(&root, &source).map_err(|error| {
            CatalogCommandError::new(CatalogCommandErrorKind::Internal, error.to_string())
        })?;
        if let Some((_, error)) = discovered.unreadable.iter().find(|(path, _)| path == &root) {
            return Err(CatalogCommandError::new(CatalogCommandErrorKind::Internal, error.clone()));
        }
        let declared = discovered
            .datasets
            .iter()
            .filter(|path| *path == &root)
            .map(|path| path.clone())
            .chain(
                discovered
                    .overlays
                    .iter()
                    .filter(|overlay| overlay.root == root)
                    .map(|overlay| overlay.source.clone()),
            )
            .collect::<Vec<_>>();
        if declared.len() != 1 {
            return Err(CatalogCommandError::new(
                CatalogCommandErrorKind::Conflict,
                format!(
                    "published output must declare exactly one image or overlay at its destination; found {}",
                    declared.len()
                ),
            ));
        }
        let discovered_source = task_state
            .registry_config
            .policy
            .authorize(&declared[0])
            .map_err(|error| CatalogCommandError::new(CatalogCommandErrorKind::Invalid, error.to_string()))?;
        let source_revision = zarr_metadata_revision(&discovered_source).map_err(|message| {
            CatalogCommandError::new(
                CatalogCommandErrorKind::Conflict,
                format!("published image has no stable scientific revision: {message}"),
            )
        })?;
        let current_catalog = task_state.snapshot()?;
        // Derive the complete identity set before touching a catalog generation. Nested images
        // and overlays are just as authoritative as the requested top-level alias.
        let single_dataset = discovered.datasets.len() == 1;
        let mut proposed_datasets = BTreeMap::<String, PathBuf>::new();
        let mut proposed_overlays = BTreeMap::<String, PathBuf>::new();
        for path in &discovered.datasets {
            let name = if path == &root || single_dataset {
                publication.dataset_name.clone()
            } else {
                unified_dataset_name(&task_state.registry_config, &source, path)
            };
            if proposed_datasets.insert(name.clone(), path.clone()).is_some() {
                return Err(CatalogCommandError::new(
                    CatalogCommandErrorKind::Conflict,
                    format!("publication derives duplicate catalog identity {name}"),
                ));
            }
        }
        for overlay in &discovered.overlays {
            let name = if overlay.root == root {
                publication.dataset_name.clone()
            } else {
                unified_dataset_name(&task_state.registry_config, &source, &overlay.root)
            };
            let image = task_state
                .registry_config
                .policy
                .authorize(&overlay.source)
                .map_err(|error| {
                    CatalogCommandError::new(CatalogCommandErrorKind::Invalid, error.to_string())
                })?;
            if proposed_datasets.insert(name.clone(), image).is_some()
                || proposed_overlays
                    .insert(name.clone(), overlay.root.clone())
                    .is_some()
            {
                return Err(CatalogCommandError::new(
                    CatalogCommandErrorKind::Conflict,
                    format!("publication derives duplicate catalog identity {name}"),
                ));
            }
        }
        validate_publication_identities(
            &current_catalog.datasets,
            &current_catalog.overlays,
            &proposed_datasets,
            &proposed_overlays,
        )
        .map_err(|message| CatalogCommandError::new(CatalogCommandErrorKind::Conflict, message))?;
        let proof = CatalogPublicationProof {
            publication_id: publication.publication_id.clone(),
            job_id: publication.job_id.clone(),
            dataset_name: publication.dataset_name.clone(),
            destination_root: root.clone(),
            discovered_source,
            source_revision,
            conflict_policy: publication.conflict_policy,
            identities: proposed_datasets.clone(),
            overlay_identities: proposed_overlays.clone(),
        };
        if proof.publication_id != proof.job_id
            || proof.dataset_name != publication.dataset_name
            || proof.destination_root != root
            || proof.discovered_source != declared[0]
            || proof.source_revision.is_empty()
            || proof.identities.is_empty()
            || proof
                .overlay_identities
                .keys()
                .any(|name| !proof.identities.contains_key(name))
        {
            return Err(CatalogCommandError::new(
                CatalogCommandErrorKind::Conflict,
                "catalog publication proof is internally inconsistent".into(),
            ));
        }
        let _conflict_policy = proof.conflict_policy;
        let mut datasets = current_catalog.datasets.clone();
        let mut overlays = current_catalog.overlays.clone();
        let mut fingerprints = current_catalog.fingerprints.clone();
        let published_identities = proposed_datasets;
        datasets.extend(published_identities.clone());
        overlays.extend(proposed_overlays);
        // Publication is the atomic content boundary. Invalidate old readers and persist a new
        // generation before the catalog exposes the replacement path.
        for (name, path) in &published_identities {
            if let Ok(fingerprint) = zarr_metadata_revision(path) {
                fingerprints.insert(name.clone(), fingerprint);
            }
        }
        let mut plate_catalog = current_catalog.plates.clone();
        for record in discovered.plates {
            plate_catalog
                .records
                .retain(|existing| existing.directory != record.directory);
            plate_catalog.records.push(record);
        }
        plate_catalog
            .records
            .sort_by(|left, right| left.summary.path.cmp(&right.summary.path));
        let collections = current_catalog
            .collections
            .generation_with_upserts(&discovered.collection_manifests)
            .map_err(|message| {
                CatalogCommandError::new(CatalogCommandErrorKind::Internal, message)
            })?;
        let old_entries = current_catalog.entries.clone();
        let old_metadata = old_entries
            .iter()
            .filter_map(|entry| {
                entry
                    .metadata
                    .clone()
                    .map(|metadata| (entry.name.clone(), (entry.absolute_path.clone(), metadata)))
            })
            .collect::<HashMap<_, _>>();
        let mut entries = with_overlay_entries(
            dataset_list_entries(&datasets, &task_state.registry_config.sources),
            &datasets,
            &overlays,
            &task_state.registry_config.sources,
        );
        for entry in &mut entries {
            if let Some((path, metadata)) = old_metadata.get(&entry.name) {
                if path == &entry.absolute_path {
                    entry.metadata = Some(metadata.clone());
                }
            }
        }
        let carried_metadata = entries
            .iter()
            .filter(|entry| entry.metadata.is_some())
            .count();
        let (cached_metadata, metadata_loaded) = hydrate_dataset_metadata(
            &mut entries,
            &datasets,
            &task_state.registry_config.catalog_index,
            false,
        );
        let mut manifests = task_state
            .registry_config
            .catalog_index
            .load_snapshot::<PersistedCatalogSnapshot>()
            .ok()
            .flatten()
            .map(|(_, snapshot)| snapshot.collection_manifests)
            .unwrap_or_default();
        manifests.extend(discovered.collection_manifests);
        manifests.sort_unstable();
        manifests.dedup();
        let revision = next_durable_revision(
            task_state.catalog_scan.status().catalog_revision,
        )
        .map_err(|error| {
            CatalogCommandError::new(CatalogCommandErrorKind::Internal, error.to_string())
        })?;
        let persisted =
            persisted_catalog_snapshot(&datasets, &overlays, &entries, &plate_catalog, &manifests);
        task_state
            .registry_config
            .catalog_index
            .save_snapshot(revision, unix_now_ms(), &persisted)
            .map_err(|message| {
                CatalogCommandError::new(CatalogCommandErrorKind::Internal, message)
            })?;
        let published_authorities = published_identities.into_iter().collect::<Vec<_>>();
        invalidate_publication_authority(
            &task_state,
            &published_authorities,
            &HashSet::from([root.clone()]),
            true,
        )?;
        let dataset_count = datasets.len();
        task_state.install(LiveCatalogSnapshot {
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
        let mut completed = task_state.catalog_scan.status();
        completed.catalog_revision = revision;
        completed.running = false;
        completed.mode = CatalogScanMode::Publication;
        completed.phase = "complete".into();
        completed.completed_at_ms = Some(now);
        completed.elapsed_ms = completed
            .started_at_ms
            .map(|started| now.saturating_sub(started));
        completed.datasets = dataset_count as u64;
        completed.metadata_reused = carried_metadata.saturating_add(cached_metadata) as u64;
        completed.metadata_loaded = metadata_loaded as u64;
        completed.error = None;
        *task_state.catalog_scan.status.write().map_err(|_| {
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
            "catalog publication task failed".into(),
        )
    })?
}
