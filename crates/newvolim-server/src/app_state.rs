//! Application state and immutable service wiring.
use crate::annotation_snapshot_store::AnnotationSnapshotStore;
use crate::annotation_store::AnnotationStore;
use crate::auth_store::AuthStore;
use crate::catalog::coordinator::CatalogScanCoordinator;
use crate::catalog::identity_index::CatalogIdentityIndex;
use crate::catalog::metadata_summary::metadata_key_summaries;
use crate::collection_store::CollectionCatalog;
use crate::config::{LiveCatalogSnapshot, RegistryConfig};
use crate::features::store::FeatureStore;
use crate::http::error::CanonicalApiError;
use crate::jobs::store::JobStore;
use crate::model_catalog::ModelCatalog;
use crate::movie_store::MovieStore;
use crate::plates::model::PlateCatalog;
use crate::render::model::RenderDispatchCommand;
use crate::sam_mask_store::SamMaskStore;
use crate::sam_worker::SamWorker;
use crate::session_store::SessionStore;
use crate::upload_store::UploadStore;
use crate::view_store::ViewStore;
use axum::http::StatusCode;
use newvolim_protocol::{
    CatalogSource, CatalogSourceCapabilities, CatalogSourceKind, DatasetId, DatasetKind,
    DatasetList, DatasetListEntry, DatasetLocator, DatasetRecord,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::{atomic::AtomicU64, Arc, RwLock},
};
use tokio::sync::mpsc;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PersistedCatalogSnapshot {
    /// Durable canonical identity records. The path maps below remain a backward-compatible
    /// locator representation for snapshots written before stable IDs existed.
    #[serde(default)]
    pub(super) identity_records: Vec<PersistedDatasetIdentity>,
    pub(super) datasets: BTreeMap<String, String>,
    #[serde(default)]
    pub(super) overlays: BTreeMap<String, String>,
    #[serde(default)]
    pub(super) entries: Vec<DatasetListEntry>,
    #[serde(default)]
    pub(super) plates: PlateCatalog,
    #[serde(default)]
    pub(super) collection_manifests: Vec<PathBuf>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct PersistedDatasetIdentity {
    pub(super) id: newvolim_protocol::CanonicalDatasetId,
    pub(super) legacy_name: String,
    pub(super) image_path: String,
    pub(super) feature_path: String,
}

#[derive(Clone)]
pub(super) struct AppState {
    /// One immutable catalog generation. Image roots, feature roots, browser entries and plates
    /// are never installed independently, so a request cannot observe a mixed publication.
    pub(super) catalog: Arc<RwLock<Arc<LiveCatalogSnapshot>>>,
    pub(super) catalog_scan: CatalogScanCoordinator,
    pub(super) registry_config: RegistryConfig,
    /// One portable-renderer session per configured dataset, opened on first use. It is the
    /// same `LocalSession` the desktop runs, so a frame served here is the frame the desktop
    /// would display, rendered by the same route, and channel edits sent to it persist across
    /// requests from every client of that dataset.
    pub(super) sessions: SessionStore,
    pub(super) annotations: AnnotationStore,
    pub(super) features: FeatureStore,
    pub(super) jobs: JobStore,
    pub(super) uploads: UploadStore,
    pub(super) auth: AuthStore,
    /// Browser-safe immutable model revisions. Checkpoint paths remain private to the server.
    pub(super) model_catalog: ModelCatalog,
    pub(super) sam: Option<SamWorker>,
    pub(super) sam_masks: SamMaskStore,
    pub(super) annotation_snapshots: AnnotationSnapshotStore,
    pub(super) movies: MovieStore,
    pub(super) views: ViewStore,
    /// Palace tasks are not yet cancellable. The dispatcher retains one active task and only
    /// the newest waiting request, preventing an unbounded stale-render backlog.
    pub(super) render_queue: mpsc::Sender<RenderDispatchCommand>,
    pub(super) next_session_id: Arc<AtomicU64>,
}

impl AppState {
    pub(super) fn catalog_snapshot(&self) -> Result<Arc<LiveCatalogSnapshot>, CanonicalApiError> {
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

    pub(super) fn install_catalog(
        &self,
        mut snapshot: LiveCatalogSnapshot,
    ) -> Result<(), CanonicalApiError> {
        snapshot.identity = CatalogIdentityIndex::build(&snapshot.datasets, &snapshot.overlays)
            .map_err(|message| {
                CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message)
            })?;
        *self.catalog.write().map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "catalog snapshot lock failed".into(),
            )
        })? = Arc::new(snapshot);
        Ok(())
    }

    pub(super) fn collection_catalog(&self) -> Result<CollectionCatalog, CanonicalApiError> {
        self.catalog_snapshot()
            .map(|snapshot| snapshot.collections.clone())
    }

    pub(super) fn resolve_canonical_dataset_record(
        &self,
        locator: impl AsRef<str>,
    ) -> Result<(newvolim_protocol::CanonicalDatasetId, String, PathBuf), CanonicalApiError> {
        let locator = locator.as_ref();
        let snapshot = self.catalog_snapshot()?;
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
        if let Some((legacy_name, image_root, _)) = snapshot.identity.by_id.get(&id) {
            return Ok((id, legacy_name.clone(), image_root.clone()));
        }
        Err(CanonicalApiError::from((
            StatusCode::NOT_FOUND,
            "unknown configured dataset identity or legacy name".into(),
        )))
    }

    /// Compatibility adapter for job payloads whose historical `DatasetId` field is a resolver
    /// input on admission and a canonical string after pinning. New cache/publication code must
    /// call `resolve_canonical_dataset_record` and retain the distinct canonical type.
    pub(super) fn resolve_dataset_record(
        &self,
        locator: impl AsRef<str>,
    ) -> Result<(DatasetId, String, PathBuf), CanonicalApiError> {
        self.resolve_canonical_dataset_record(locator)
            .map(|(id, name, root)| (DatasetId::from(id.as_str()), name, root))
    }

    pub(super) fn resolve_dataset(
        &self,
        name: impl AsRef<str>,
    ) -> Result<PathBuf, CanonicalApiError> {
        self.resolve_canonical_dataset_record(name)
            .map(|(_, _, root)| root)
    }

    /// The root a dataset's labels, tables and review state live under: an overlay dataset's
    /// own root, otherwise the image root.
    pub(super) fn resolve_features(
        &self,
        name: impl AsRef<str>,
    ) -> Result<PathBuf, CanonicalApiError> {
        let snapshot = self.catalog_snapshot()?;
        let (id, _, _) = self.resolve_canonical_dataset_record(name)?;
        snapshot
            .identity
            .by_id
            .get(&id)
            .map(|(_, _, feature_root)| feature_root.clone())
            .ok_or_else(|| {
                CanonicalApiError::new(StatusCode::NOT_FOUND, "unknown dataset identity".into())
            })
    }

    pub(super) fn dataset_list(&self) -> Result<DatasetList, CanonicalApiError> {
        let snapshot = self.catalog_snapshot()?;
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
                    (StatusCode::INTERNAL_SERVER_ERROR, message.to_owned())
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
                .registry_config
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
            scan: self.catalog_scan.status(),
        })
    }
}
