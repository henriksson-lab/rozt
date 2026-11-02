//! Read-only catalog resolution and protocol projection service.

use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::{Arc, RwLock},
};

use axum::http::StatusCode;
use newvolim_protocol::{
    CatalogSource, CatalogSourceCapabilities, CatalogSourceKind, DatasetId, DatasetKind,
    DatasetList, DatasetLocator, DatasetRecord,
};

use super::{
    config::RegistryConfig, coordinator::CatalogScanCoordinator,
    identity_index::CatalogIdentityIndex, metadata_summary::metadata_key_summaries,
    model::LiveCatalogSnapshot,
};
use crate::{
    collections::store::CollectionCatalog, http::error::CanonicalApiError,
    session_store::SessionStore,
};

pub(crate) type CatalogSnapshotStore = Arc<RwLock<Arc<LiveCatalogSnapshot>>>;

/// A borrowed typed view over the one catalog generation and its projection dependencies.
#[derive(Clone, Copy)]
pub(crate) struct CatalogAccess<'a> {
    catalog: &'a CatalogSnapshotStore,
    scan: &'a CatalogScanCoordinator,
    config: &'a RegistryConfig,
    sessions: &'a SessionStore,
}

impl<'a> CatalogAccess<'a> {
    pub(crate) fn new(
        catalog: &'a CatalogSnapshotStore,
        scan: &'a CatalogScanCoordinator,
        config: &'a RegistryConfig,
        sessions: &'a SessionStore,
    ) -> Self {
        Self {
            catalog,
            scan,
            config,
            sessions,
        }
    }

    pub(crate) fn snapshot(self) -> Result<Arc<LiveCatalogSnapshot>, CanonicalApiError> {
        self.catalog
            .read()
            .map(|snapshot| snapshot.clone())
            .map_err(|_| {
                CanonicalApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "catalog snapshot lock failed".into(),
                )
            })
    }

    pub(crate) fn install(
        self,
        mut snapshot: LiveCatalogSnapshot,
    ) -> Result<(), CanonicalApiError> {
        snapshot.identity = CatalogIdentityIndex::build(&snapshot.datasets, &snapshot.overlays)
            .map_err(|message| {
                CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message)
            })?;
        *self.catalog.write().map_err(|_| {
            CanonicalApiError::from((
                StatusCode::INTERNAL_SERVER_ERROR,
                "catalog snapshot lock failed".to_owned(),
            ))
        })? = Arc::new(snapshot);
        Ok(())
    }

    pub(crate) fn collections(self) -> Result<CollectionCatalog, CanonicalApiError> {
        self.snapshot().map(|snapshot| snapshot.collections.clone())
    }

    pub(crate) fn resolve_canonical_dataset_record(
        self,
        locator: impl AsRef<str>,
    ) -> Result<(newvolim_protocol::CanonicalDatasetId, String, PathBuf), CanonicalApiError> {
        let snapshot = self.snapshot()?;
        Self::resolve_canonical_dataset_record_in(&snapshot, locator.as_ref())
    }

    fn resolve_canonical_dataset_record_in(
        snapshot: &LiveCatalogSnapshot,
        locator: &str,
    ) -> Result<(newvolim_protocol::CanonicalDatasetId, String, PathBuf), CanonicalApiError> {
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
            return Err(CanonicalApiError::new(
                StatusCode::NOT_FOUND,
                "unknown configured dataset identity or legacy name".into(),
            ));
        };
        snapshot
            .identity
            .by_id
            .get(&id)
            .map(|(legacy_name, image_root, _)| (id, legacy_name.clone(), image_root.clone()))
            .ok_or_else(|| {
                CanonicalApiError::from((
                    StatusCode::NOT_FOUND,
                    "unknown configured dataset identity or legacy name".to_owned(),
                ))
            })
    }

    pub(crate) fn resolve_dataset_record(
        self,
        locator: impl AsRef<str>,
    ) -> Result<(DatasetId, String, PathBuf), CanonicalApiError> {
        self.resolve_canonical_dataset_record(locator)
            .map(|(id, name, root)| (DatasetId::from(id.as_str()), name, root))
    }

    pub(crate) fn resolve_dataset(
        self,
        locator: impl AsRef<str>,
    ) -> Result<PathBuf, CanonicalApiError> {
        self.resolve_canonical_dataset_record(locator)
            .map(|(_, _, root)| root)
    }

    pub(crate) fn resolve_features(
        self,
        locator: impl AsRef<str>,
    ) -> Result<PathBuf, CanonicalApiError> {
        let snapshot = self.snapshot()?;
        let (id, _, _) = Self::resolve_canonical_dataset_record_in(&snapshot, locator.as_ref())?;
        snapshot
            .identity
            .by_id
            .get(&id)
            .map(|(_, _, feature_root)| feature_root.clone())
            .ok_or_else(|| {
                CanonicalApiError::new(StatusCode::NOT_FOUND, "unknown dataset identity".into())
            })
    }

    pub(crate) fn dataset_list(self) -> Result<DatasetList, CanonicalApiError> {
        let snapshot = self.snapshot()?;
        let mut entries = snapshot.entries.clone();
        let entry_by_name = entries
            .iter()
            .map(|entry| (entry.name.clone(), entry.clone()))
            .collect::<HashMap<_, _>>();
        let mut records = BTreeMap::<newvolim_protocol::CanonicalDatasetId, DatasetRecord>::new();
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
            let version = self
                .sessions
                .dataset_versions
                .version(id.as_str())
                .map_err(|message| {
                    CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message)
                })?
                .try_into()
                .map_err(|message: &'static str| {
                    CanonicalApiError::from((StatusCode::INTERNAL_SERVER_ERROR, message.to_owned()))
                })?;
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
}
