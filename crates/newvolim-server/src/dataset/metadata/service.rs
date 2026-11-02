//! Dataset metadata queries, mutations, and catalog publication coordination.

use std::{
    collections::HashSet,
    sync::{atomic::Ordering, Mutex},
};

use newvolim_portable::{routes::portable_pyramid_shapes_xyz, session::LayerChannelSummary};
use newvolim_protocol::{
    BulkImageMetadataPatchRequest, BulkImageMetadataPatchResponse, DatasetCatalogMetadata,
    DatasetImageDescriptor, DatasetImageMetadata, ImageMetadataPatchOperation,
    ImageMetadataPatchResult, ImageMetadataPatchStatus, ReplaceImageMetadataRequest,
};

use crate::{
    app_state::AppState,
    catalog::{
        config::RegistryConfig,
        coordinator::CatalogScanCoordinator,
        lifecycle::snapshot::persist_catalog_generation_to_index,
        service::{CatalogAccess, CatalogSnapshotStore},
    },
    session_store::SessionStore,
};

use super::{
    document::{protocol_metadata_document, resolved_image_group},
    error::{DatasetMetadataError, DatasetMetadataErrorKind},
};
use crate::dataset::metadata_values::blockflow_metadata_document;

#[derive(Clone)]
pub(crate) struct DatasetMetadataService {
    catalog: CatalogSnapshotStore,
    catalog_scan: CatalogScanCoordinator,
    registry_config: RegistryConfig,
    sessions: SessionStore,
}

impl DatasetMetadataService {
    fn from_app_state(state: &AppState) -> Self {
        Self {
            catalog: state.catalog.clone(),
            catalog_scan: state.catalog_scan.clone(),
            registry_config: state.registry_config.clone(),
            sessions: state.sessions.clone(),
        }
    }

    fn catalog(&self) -> CatalogAccess<'_> {
        CatalogAccess::new(
            &self.catalog,
            &self.catalog_scan,
            &self.registry_config,
            &self.sessions,
        )
    }

    fn catalog_result<T>(
        result: Result<T, crate::http::error::CanonicalApiError>,
    ) -> Result<T, DatasetMetadataError> {
        result.map_err(|error| {
            let (status, message) = error.into_parts();
            let kind = match status {
                axum::http::StatusCode::BAD_REQUEST => DatasetMetadataErrorKind::Invalid,
                axum::http::StatusCode::CONFLICT => DatasetMetadataErrorKind::Conflict,
                axum::http::StatusCode::NOT_FOUND => DatasetMetadataErrorKind::NotFound,
                _ => DatasetMetadataErrorKind::Internal,
            };
            DatasetMetadataError::new(kind, message)
        })
    }

    pub(super) fn channels(
        &self,
        dataset: &str,
    ) -> Result<Vec<LayerChannelSummary>, DatasetMetadataError> {
        let root = Self::catalog_result(self.catalog().resolve_dataset(dataset))?;
        self.sessions
            .session_for(dataset, &root)
            .map(|session| session.layer_channels())
            .map_err(DatasetMetadataError::invalid)
    }

    pub(super) fn image_descriptor(
        &self,
        dataset: &str,
    ) -> Result<DatasetImageDescriptor, DatasetMetadataError> {
        let (dataset_id, _, root) =
            Self::catalog_result(self.catalog().resolve_canonical_dataset_record(dataset))?;
        let source_id = if let Some((source_id, _)) = dataset.split_once("::") {
            source_id.to_owned()
        } else {
            let snapshot = Self::catalog_result(self.catalog().snapshot())?;
            let mut sources = snapshot
                .entries
                .iter()
                .filter(|entry| entry.dataset_id == dataset_id)
                .map(|entry| entry.source_id.clone());
            let source = sources.next().ok_or_else(|| {
                DatasetMetadataError::new(
                    DatasetMetadataErrorKind::NotFound,
                    "dataset has no catalogue source authority",
                )
            })?;
            if sources.any(|candidate| candidate != source) {
                return Err(DatasetMetadataError::new(
                    DatasetMetadataErrorKind::Conflict,
                    "dataset source is ambiguous; use a source-qualified route",
                ));
            }
            source
        };
        let publication = self
            .sessions
            .dataset_versions
            .version(dataset_id.as_str())
            .map_err(DatasetMetadataError::internal)?
            .try_into()
            .map_err(|message: &'static str| DatasetMetadataError::internal(message))?;
        let session = self
            .sessions
            .session_for(dataset, &root)
            .map_err(DatasetMetadataError::invalid)?;
        let source_revision = self
            .sessions
            .revision_for(dataset, &root)
            .map_err(DatasetMetadataError::invalid)?;
        let shape = session
            .summary()
            .voxel_shape_xyz
            .ok_or_else(|| DatasetMetadataError::invalid("dataset has no spatial shape"))?;
        let voxel_shape_xyz = [
            u32::try_from(shape[0])
                .map_err(|_| DatasetMetadataError::invalid("dataset spatial shape exceeds u32"))?,
            u32::try_from(shape[1])
                .map_err(|_| DatasetMetadataError::invalid("dataset spatial shape exceeds u32"))?,
            u32::try_from(shape[2])
                .map_err(|_| DatasetMetadataError::invalid("dataset spatial shape exceeds u32"))?,
        ];
        let (voxel_spacing_xyz, spatial_units_xyz) = session
            .spatial_calibration()
            .map_err(|error| DatasetMetadataError::invalid(error.to_string()))?;
        Ok(DatasetImageDescriptor {
            source_id,
            dataset_id: dataset_id.as_str().to_owned(),
            publication,
            source_revision,
            voxel_shape_xyz,
            pyramid_shapes_xyz: portable_pyramid_shapes_xyz(&session)
                .map_err(DatasetMetadataError::invalid)?,
            voxel_spacing_xyz,
            spatial_units_xyz,
            timepoint_count: session.timepoint_count(),
            layers: session.layer_channels(),
        })
    }

    pub(super) fn read(&self, dataset: &str) -> Result<DatasetImageMetadata, DatasetMetadataError> {
        let root = Self::catalog_result(self.catalog().resolve_dataset(dataset))?;
        let image_group = resolved_image_group(&root).map_err(DatasetMetadataError::invalid)?;
        let snapshot = blockflow::image_metadata::read_image_metadata(&image_group)
            .map_err(|error| DatasetMetadataError::invalid(error.to_string()))?;
        let writable = std::fs::metadata(if image_group.join("zarr.json").is_file() {
            image_group.join("zarr.json")
        } else {
            image_group.join(".zattrs")
        })
        .map(|metadata| !metadata.permissions().readonly())
        .unwrap_or(false);
        let response = DatasetImageMetadata {
            dataset_id: dataset.to_owned(),
            revision: snapshot.revision,
            writable,
            document: protocol_metadata_document(snapshot.document),
            standard_fields: Default::default(),
        };
        self.refresh_catalog_entry(dataset, metadata_catalog_projection(&response))?;
        Ok(response)
    }

    pub(super) fn replace(
        &self,
        dataset: &str,
        request: ReplaceImageMetadataRequest,
    ) -> Result<DatasetImageMetadata, DatasetMetadataError> {
        let root = Self::catalog_result(self.catalog().resolve_dataset(dataset))?;
        let image_group = resolved_image_group(&root).map_err(DatasetMetadataError::invalid)?;
        let replacement =
            blockflow_metadata_document(request.document).map_err(DatasetMetadataError::invalid)?;
        let snapshot = blockflow::image_metadata::replace_image_metadata(
            &image_group,
            Some(&request.expected_revision),
            &replacement,
        )
        .map_err(|error| {
            let message = error.to_string();
            let kind = if message.contains("revision conflict") {
                DatasetMetadataErrorKind::Conflict
            } else {
                DatasetMetadataErrorKind::Invalid
            };
            DatasetMetadataError::new(kind, message)
        })?;
        let response = DatasetImageMetadata {
            dataset_id: dataset.to_owned(),
            revision: snapshot.revision,
            writable: true,
            document: protocol_metadata_document(snapshot.document),
            standard_fields: Default::default(),
        };
        self.refresh_catalog_entry(dataset, metadata_catalog_projection(&response))?;
        Ok(response)
    }

    pub(super) fn patch_bulk(
        &self,
        request: BulkImageMetadataPatchRequest,
    ) -> Result<BulkImageMetadataPatchResponse, DatasetMetadataError> {
        validate_bulk_request(&request)?;
        let dataset_ids = request.dataset_ids;
        let next = std::sync::atomic::AtomicUsize::new(0);
        let collected = Mutex::new(Vec::with_capacity(dataset_ids.len()));
        let workers = dataset_ids.len().min(8).max(1);
        std::thread::scope(|scope| {
            for _ in 0..workers {
                let dataset_ids = &dataset_ids;
                let next = &next;
                let collected = &collected;
                let expected = &request.expected_revisions;
                let operation = &request.operation;
                scope.spawn(move || loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(dataset_id) = dataset_ids.get(index) else {
                        break;
                    };
                    let result =
                        self.patch_one(dataset_id.clone(), expected.get(dataset_id), operation);
                    if let Ok(mut collected) = collected.lock() {
                        collected.push((index, result));
                    }
                });
            }
        });
        let mut collected = collected.into_inner().unwrap_or_default();
        collected.sort_by_key(|(index, _)| *index);
        let results = collected
            .into_iter()
            .map(|(_, result)| result)
            .collect::<Vec<_>>();
        let updates = results.iter().filter_map(|result| {
            result
                .metadata
                .clone()
                .map(|metadata| (result.dataset_id.clone(), metadata))
        });
        self.commit_catalog_metadata_updates(updates)?;
        Ok(BulkImageMetadataPatchResponse { results })
    }

    fn patch_one(
        &self,
        dataset_id: String,
        expected: Option<&String>,
        operation: &ImageMetadataPatchOperation,
    ) -> ImageMetadataPatchResult {
        let fail = |status, message| ImageMetadataPatchResult {
            dataset_id: dataset_id.clone(),
            status,
            metadata: None,
            message: Some(message),
        };
        let Some(expected) = expected else {
            return fail(
                ImageMetadataPatchStatus::Error,
                "missing expected revision".into(),
            );
        };
        let root = match self.catalog().resolve_dataset(&dataset_id) {
            Ok(root) => root,
            Err(error) => return fail(ImageMetadataPatchStatus::Error, error.into_message()),
        };
        let image_group = match resolved_image_group(&root) {
            Ok(root) => root,
            Err(message) => return fail(ImageMetadataPatchStatus::Error, message),
        };
        let current = match blockflow::image_metadata::read_image_metadata(&image_group) {
            Ok(snapshot) => snapshot,
            Err(error) => return fail(ImageMetadataPatchStatus::Error, error.to_string()),
        };
        if &current.revision != expected {
            return fail(
                ImageMetadataPatchStatus::Conflict,
                format!("revision conflict: current {}", current.revision),
            );
        }
        let mut document = protocol_metadata_document(current.document);
        match operation {
            ImageMetadataPatchOperation::Set { key, property } => {
                document.properties.insert(key.clone(), property.clone());
            }
            ImageMetadataPatchOperation::Remove { key } => {
                document.properties.remove(key);
            }
        }
        let replacement = match blockflow_metadata_document(document) {
            Ok(document) => document,
            Err(message) => return fail(ImageMetadataPatchStatus::Error, message),
        };
        let next = match blockflow::image_metadata::replace_image_metadata(
            &image_group,
            Some(expected),
            &replacement,
        ) {
            Ok(snapshot) => snapshot,
            Err(error) => {
                let message = error.to_string();
                let status = if message.contains("revision conflict") {
                    ImageMetadataPatchStatus::Conflict
                } else if message.contains("Permission denied") || message.contains("read-only") {
                    ImageMetadataPatchStatus::ReadOnly
                } else {
                    ImageMetadataPatchStatus::Error
                };
                return fail(status, message);
            }
        };
        let status = if next.revision == current.revision {
            ImageMetadataPatchStatus::Unchanged
        } else {
            ImageMetadataPatchStatus::Updated
        };
        let protocol = protocol_metadata_document(next.document);
        ImageMetadataPatchResult {
            dataset_id,
            status,
            metadata: Some(DatasetCatalogMetadata {
                revision: next.revision,
                writable: true,
                properties: protocol.properties,
                error: None,
            }),
            message: None,
        }
    }

    fn refresh_catalog_entry(
        &self,
        dataset: &str,
        metadata: DatasetCatalogMetadata,
    ) -> Result<u64, DatasetMetadataError> {
        self.commit_catalog_metadata_updates([(dataset.to_owned(), metadata)])
    }

    fn commit_catalog_metadata_updates(
        &self,
        updates: impl IntoIterator<Item = (String, DatasetCatalogMetadata)>,
    ) -> Result<u64, DatasetMetadataError> {
        let _gate = self
            .catalog_scan
            .gate
            .lock()
            .map_err(|_| DatasetMetadataError::internal("catalog gate failed"))?;
        let current = Self::catalog_result(self.catalog().snapshot())?;
        let mut next = (*current).clone();
        let mut changed = false;
        for (dataset, metadata) in updates {
            let entry = next
                .entries
                .iter_mut()
                .find(|entry| entry.name == dataset)
                .ok_or_else(|| {
                    DatasetMetadataError::new(
                        DatasetMetadataErrorKind::NotFound,
                        format!("unknown dataset {dataset}"),
                    )
                })?;
            if entry.metadata.as_ref() == Some(&metadata) {
                continue;
            }
            let root = next.datasets.get(&dataset).ok_or_else(|| {
                DatasetMetadataError::new(
                    DatasetMetadataErrorKind::NotFound,
                    format!("dataset {dataset} has no image root"),
                )
            })?;
            let signature = crate::catalog::index::metadata_signature(root)
                .map_err(DatasetMetadataError::internal)?;
            self.registry_config
                .catalog_index
                .save_metadata(root, &signature, &metadata)
                .map_err(DatasetMetadataError::internal)?;
            entry.metadata = Some(metadata);
            changed = true;
        }
        if !changed {
            return Ok(current.revision);
        }
        next.revision = current.revision.saturating_add(1);
        persist_catalog_generation_to_index(&self.registry_config.catalog_index, &next)
            .map_err(DatasetMetadataError::internal)?;
        Self::catalog_result(self.catalog().install(next))?;
        if let Ok(mut status) = self.catalog_scan.status.write() {
            status.catalog_revision = current.revision.saturating_add(1);
        }
        Ok(current.revision.saturating_add(1))
    }
}

impl axum::extract::FromRef<AppState> for DatasetMetadataService {
    fn from_ref(state: &AppState) -> Self {
        Self::from_app_state(state)
    }
}

fn metadata_catalog_projection(response: &DatasetImageMetadata) -> DatasetCatalogMetadata {
    DatasetCatalogMetadata {
        revision: response.revision.clone(),
        writable: response.writable,
        properties: response.document.properties.clone(),
        error: None,
    }
}

fn validate_bulk_request(
    request: &BulkImageMetadataPatchRequest,
) -> Result<(), DatasetMetadataError> {
    if request.dataset_ids.is_empty() || request.dataset_ids.len() > 10_000 {
        return Err(DatasetMetadataError::invalid(
            "bulk metadata edit needs 1 to 10000 datasets",
        ));
    }
    let unique = request.dataset_ids.iter().collect::<HashSet<_>>();
    if unique.len() != request.dataset_ids.len() {
        return Err(DatasetMetadataError::invalid("duplicate dataset ID"));
    }
    let operation_key = match &request.operation {
        ImageMetadataPatchOperation::Set { key, .. }
        | ImageMetadataPatchOperation::Remove { key } => key,
    };
    let valid_key = !operation_key.is_empty()
        && operation_key.as_bytes()[0].is_ascii_lowercase()
        && operation_key.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'.' | b'-')
        });
    if !valid_key {
        return Err(DatasetMetadataError::invalid("invalid metadata key"));
    }
    Ok(())
}
