//! Read-only catalog resolution and protocol projection service.

use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::{Arc, RwLock},
};

use newvolim_protocol::{
    CatalogSource, CatalogSourceCapabilities, CatalogSourceKind, DatasetId, DatasetKind,
    DatasetList, DatasetLocator, DatasetRecord,
};

use super::{
    config::RegistryConfig, coordinator::CatalogScanCoordinator,
    metadata_summary::metadata_key_summaries, model::LiveCatalogSnapshot,
};
use crate::{collections::store::CollectionCatalog, session_store::SessionStore};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CatalogAccessErrorKind {
    NotFound,
    Internal,
}

#[derive(Debug)]
pub(crate) struct CatalogAccessError {
    pub(crate) kind: CatalogAccessErrorKind,
    pub(crate) message: String,
}

impl CatalogAccessError {
    fn not_found(message: impl Into<String>) -> Self {
        Self {
            kind: CatalogAccessErrorKind::NotFound,
            message: message.into(),
        }
    }

    fn internal(message: impl Into<String>) -> Self {
        Self {
            kind: CatalogAccessErrorKind::Internal,
            message: message.into(),
        }
    }

    pub(crate) fn into_message(self) -> String {
        self.message
    }
}

pub(crate) type CatalogSnapshotStore = Arc<RwLock<Arc<LiveCatalogSnapshot>>>;

/// Immutable catalog query capability, composed once at the application boundary.
#[derive(Clone)]
pub(crate) struct CatalogQuery {
    catalog: CatalogSnapshotStore,
    scan: CatalogScanCoordinator,
    config: RegistryConfig,
    sessions: SessionStore,
}

impl CatalogQuery {
    pub(crate) fn new(
        catalog: CatalogSnapshotStore,
        scan: CatalogScanCoordinator,
        config: RegistryConfig,
        sessions: SessionStore,
    ) -> Self {
        Self {
            catalog,
            scan,
            config,
            sessions,
        }
    }

    pub(crate) fn local_source_roots(&self) -> &[PathBuf] {
        self.config.policy.roots()
    }

    pub(crate) fn snapshot(&self) -> Result<Arc<LiveCatalogSnapshot>, CatalogAccessError> {
        self.catalog
            .read()
            .map(|snapshot| snapshot.clone())
            .map_err(|_| CatalogAccessError::internal("catalog snapshot lock failed"))
    }

    pub(crate) fn collections(&self) -> Result<CollectionCatalog, CatalogAccessError> {
        self.snapshot().map(|snapshot| snapshot.collections.clone())
    }

    pub(crate) fn resolve_canonical_dataset_record(
        &self,
        locator: impl AsRef<str>,
    ) -> Result<(newvolim_protocol::CanonicalDatasetId, String, PathBuf), CatalogAccessError> {
        let snapshot = self.snapshot()?;
        Self::resolve_canonical_dataset_record_in(&snapshot, locator.as_ref())
    }

    fn resolve_canonical_dataset_record_in(
        snapshot: &LiveCatalogSnapshot,
        locator: &str,
    ) -> Result<(newvolim_protocol::CanonicalDatasetId, String, PathBuf), CatalogAccessError> {
        let qualified = locator
            .split_once("::")
            .and_then(|(source_id, dataset_id)| {
                let id = newvolim_protocol::CanonicalDatasetId::new(dataset_id.to_owned()).ok()?;
                snapshot
                    .entries
                    .iter()
                    .any(|entry| {
                        entry.source_id == source_id
                            && snapshot.identity.legacy_routes.get(&entry.name) == Some(&id)
                    })
                    .then_some(id)
            });
        let id = qualified
            .or_else(|| snapshot.identity.legacy_routes.get(locator).cloned())
            .or_else(|| {
                newvolim_protocol::CanonicalDatasetId::new(locator.to_owned())
                    .ok()
                    .filter(|id| snapshot.identity.by_id.contains_key(id))
            });
        let Some(id) = id else {
            return Err(CatalogAccessError::not_found(
                "unknown configured dataset identity or legacy name",
            ));
        };
        snapshot
            .identity
            .by_id
            .get(&id)
            .map(|(legacy_name, image_root, _)| (id, legacy_name.clone(), image_root.clone()))
            .ok_or_else(|| {
                CatalogAccessError::not_found("unknown configured dataset identity or legacy name")
            })
    }

    pub(crate) fn resolve_dataset_record(
        &self,
        locator: impl AsRef<str>,
    ) -> Result<(DatasetId, String, PathBuf), CatalogAccessError> {
        self.resolve_canonical_dataset_record(locator)
            .map(|(id, name, root)| (DatasetId::from(id.as_str()), name, root))
    }

    pub(crate) fn resolve_dataset(
        &self,
        locator: impl AsRef<str>,
    ) -> Result<PathBuf, CatalogAccessError> {
        self.resolve_canonical_dataset_record(locator)
            .map(|(_, _, root)| root)
    }

    /// Resolve the exact immutable source revision through the same session-owned cache used by
    /// image descriptors. A direct dataset URL can therefore create one exact browser owner
    /// without first mounting a provisional owner and then replacing all of its signals.
    pub(crate) fn resolve_source_revision(
        &self,
        locator: impl AsRef<str>,
    ) -> Result<String, CatalogAccessError> {
        let (id, name, root) = self.resolve_canonical_dataset_record(locator)?;
        self.sessions
            .revision_for(id.as_str(), &root)
            .map_err(|error| {
                CatalogAccessError::internal(format!("resolve source revision for {name}: {error}"))
            })
    }

    pub(crate) fn resolve_features(
        &self,
        locator: impl AsRef<str>,
    ) -> Result<PathBuf, CatalogAccessError> {
        let snapshot = self.snapshot()?;
        let (id, _, _) = Self::resolve_canonical_dataset_record_in(&snapshot, locator.as_ref())?;
        snapshot
            .identity
            .by_id
            .get(&id)
            .map(|(_, _, feature_root)| feature_root.clone())
            .ok_or_else(|| CatalogAccessError::not_found("unknown dataset identity"))
    }

    pub(crate) fn dataset_list(&self) -> Result<DatasetList, CatalogAccessError> {
        let snapshot = self.snapshot()?;
        let mut entries = snapshot.entries.clone();
        let entry_by_name = entries
            .iter()
            .map(|entry| (entry.name.clone(), entry.clone()))
            .collect::<HashMap<_, _>>();
        let mut records = BTreeMap::<newvolim_protocol::CanonicalDatasetId, DatasetRecord>::new();
        // One versions-file read for the whole list. Resolving each entry separately re-read
        // and re-parsed the file once per dataset (quadratic in catalog size, ~2 s at 1,500
        // datasets) under the store's mutex, which stalled every request needing a version.
        let versions = self
            .sessions
            .dataset_versions
            .versions_for(
                entries
                    .iter()
                    .filter_map(|entry| snapshot.identity.legacy_routes.get(&entry.name))
                    .map(|id| id.as_str()),
            )
            .map_err(CatalogAccessError::internal)?;
        for entry in &mut entries {
            let Some(id) = snapshot.identity.legacy_routes.get(&entry.name).cloned() else {
                continue;
            };
            entry.dataset_id = id.clone();
            let feature_entry = entry
                .overlays
                .iter()
                .find_map(|name| entry_by_name.get(name))
                .unwrap_or(entry);
            let version = versions
                .get(id.as_str())
                .copied()
                .ok_or_else(|| CatalogAccessError::internal("dataset version was not allocated"))?
                .try_into()
                .map_err(CatalogAccessError::internal)?;
            let record = records.entry(id.clone()).or_insert_with(|| DatasetRecord {
                id: id.clone(),
                source_id: entry.source_id.clone(),
                logical_path: entry.path.clone(),
                image_locator: DatasetLocator {
                    source_id: entry.source_id.clone(),
                    logical_path: entry.path.clone(),
                },
                feature_locator: DatasetLocator {
                    source_id: feature_entry.source_id.clone(),
                    logical_path: feature_entry.path.clone(),
                },
                kind: if entry.overlay_of.is_some() {
                    DatasetKind::Overlay
                } else {
                    DatasetKind::Image
                },
                publication_version: version,
                fingerprint: snapshot
                    .fingerprints
                    .get(&entry.name)
                    .cloned()
                    .unwrap_or_default(),
                legacy_names: Vec::new(),
            });
            if !record.legacy_names.contains(&entry.name) {
                record.legacy_names.push(entry.name.clone());
                record.legacy_names.sort();
            }
        }
        let plates = snapshot
            .plates
            .records
            .iter()
            .map(|record| record.summary.clone())
            .collect();
        Ok(DatasetList {
            partial: false,
            records: records.into_values().collect(),
            legacy_datasets: Vec::new(),
            sources: self
                .config
                .sources
                .iter()
                .map(|source| CatalogSource {
                    id: source.id.clone(),
                    display_name: source.display_name.clone(),
                    kind: CatalogSourceKind::Local,
                    capabilities: CatalogSourceCapabilities {
                        refresh: true,
                        write_metadata: source.writable,
                        organize: source.writable && source.root.is_some(),
                    },
                    error: None,
                })
                .collect(),
            metadata_keys: metadata_key_summaries(&entries),
            entries,
            plates,
            catalog_revision: snapshot.revision,
            scan: self.scan.status(),
        })
    }

    /// Project the catalog record needed by one direct dataset route without rebuilding the
    /// complete browser catalog. This path is deliberately indexed by canonical identity: a
    /// direct open must be O(the aliases for that dataset), not O(all configured datasets).
    pub(crate) fn dataset_list_for(
        &self,
        locator: impl AsRef<str>,
    ) -> Result<DatasetList, CatalogAccessError> {
        let snapshot = self.snapshot()?;
        let (id, canonical_name, _) =
            Self::resolve_canonical_dataset_record_in(&snapshot, locator.as_ref())?;
        let primary = snapshot
            .entries
            .iter()
            .find(|entry| entry.name == canonical_name)
            .ok_or_else(|| CatalogAccessError::internal("canonical catalog entry is missing"))?;
        let feature_entry = primary
            .overlays
            .iter()
            .find_map(|name| snapshot.entries.iter().find(|entry| entry.name == *name))
            .unwrap_or(primary);
        let publication_version = self
            .sessions
            .dataset_versions
            .version(id.as_str())
            .map_err(CatalogAccessError::internal)?
            .try_into()
            .map_err(CatalogAccessError::internal)?;
        let mut entries = snapshot
            .entries
            .iter()
            .filter(|entry| snapshot.identity.legacy_routes.get(&entry.name) == Some(&id))
            .cloned()
            .collect::<Vec<_>>();
        for entry in &mut entries {
            entry.dataset_id = id.clone();
        }
        let mut legacy_names = entries
            .iter()
            .map(|entry| entry.name.clone())
            .collect::<Vec<_>>();
        legacy_names.sort();
        legacy_names.dedup();
        let record = DatasetRecord {
            id: id.clone(),
            source_id: primary.source_id.clone(),
            logical_path: primary.path.clone(),
            image_locator: DatasetLocator {
                source_id: primary.source_id.clone(),
                logical_path: primary.path.clone(),
            },
            feature_locator: DatasetLocator {
                source_id: feature_entry.source_id.clone(),
                logical_path: feature_entry.path.clone(),
            },
            kind: if primary.overlay_of.is_some() {
                DatasetKind::Overlay
            } else {
                DatasetKind::Image
            },
            publication_version,
            fingerprint: snapshot
                .fingerprints
                .get(&primary.name)
                .cloned()
                .unwrap_or_default(),
            legacy_names,
        };
        let source = self
            .config
            .sources
            .iter()
            .find(|source| source.id == primary.source_id)
            .ok_or_else(|| CatalogAccessError::internal("catalog source is missing"))?;
        Ok(DatasetList {
            partial: true,
            records: vec![record],
            legacy_datasets: Vec::new(),
            sources: vec![CatalogSource {
                id: source.id.clone(),
                display_name: source.display_name.clone(),
                kind: CatalogSourceKind::Local,
                capabilities: CatalogSourceCapabilities {
                    refresh: true,
                    write_metadata: source.writable,
                    organize: source.writable && source.root.is_some(),
                },
                error: None,
            }],
            metadata_keys: Vec::new(),
            entries,
            plates: Vec::new(),
            catalog_revision: snapshot.revision,
            scan: self.scan.status(),
        })
    }
}
