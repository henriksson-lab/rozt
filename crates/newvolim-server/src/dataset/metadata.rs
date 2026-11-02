use crate::catalog::lifecycle::context::CatalogContext;
use crate::catalog::lifecycle::snapshot::persist_catalog_generation;
use crate::{
    endpoints, portable_pyramid_shapes_xyz, scoped_blocking, AppState, AxumPath, BTreeMap,
    BulkImageMetadataPatchRequest, BulkImageMetadataPatchResponse, CanonicalApiError,
    DatasetCatalogMetadata, DatasetImageDescriptor, DatasetListEntry, HashSet,
    ImageMetadataKeySummary, ImageMetadataPatchOperation, ImageMetadataPatchResult,
    ImageMetadataPatchStatus, Json, LayerChannelSummary, Mutex, Ordering, Path, PathBuf, State,
    StatusCode,
};

use super::metadata_values::{
    blockflow_metadata_document, metadata_property_kind, metadata_property_value,
    protocol_metadata_property,
};

/// Every image layer's channels of a dataset's portable session, as the desktop's
/// `layer_channels` command reports them.
pub(crate) async fn dataset_channels(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
) -> Result<Json<Vec<LayerChannelSummary>>, CanonicalApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let session = scoped_blocking(move || state.sessions.session_for(&dataset, &root))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "session task failed".to_owned(),
            )
        })?
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    Ok(Json(session.layer_channels()))
}

pub(crate) async fn dataset_image_descriptor(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
) -> Result<Json<DatasetImageDescriptor>, CanonicalApiError> {
    let (dataset_id, _, root) = state.resolve_canonical_dataset_record(&dataset)?;
    let source_id = if let Some((source_id, _)) = dataset.split_once("::") {
        source_id.to_owned()
    } else {
        let snapshot = state.catalog_snapshot()?;
        let mut sources = snapshot
            .entries
            .iter()
            .filter(|entry| entry.dataset_id == dataset_id)
            .map(|entry| entry.source_id.clone());
        let source = sources.next().ok_or_else(|| {
            CanonicalApiError::new(
                StatusCode::NOT_FOUND,
                "dataset has no catalogue source authority".into(),
            )
        })?;
        if sources.any(|candidate| candidate != source) {
            return Err(CanonicalApiError::new(
                StatusCode::CONFLICT,
                "dataset source is ambiguous; use a source-qualified route".into(),
            ));
        }
        source
    };
    let publication = state
        .sessions
        .dataset_versions
        .version(dataset_id.as_str())
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?
        .try_into()
        .map_err(|message: &'static str| {
            CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message.to_owned())
        })?;
    let sessions = state.sessions.clone();
    scoped_blocking(move || {
        let session = sessions.session_for(&dataset, &root)?;
        let source_revision = sessions.revision_for(&dataset, &root)?;
        let shape = session
            .summary()
            .voxel_shape_xyz
            .ok_or_else(|| "dataset has no spatial shape".to_owned())?;
        let voxel_shape_xyz = shape.map(|value| {
            u32::try_from(value).map_err(|_| "dataset spatial shape exceeds u32".to_owned())
        });
        let voxel_shape_xyz = [
            voxel_shape_xyz[0].clone()?,
            voxel_shape_xyz[1].clone()?,
            voxel_shape_xyz[2].clone()?,
        ];
        let (voxel_spacing_xyz, spatial_units_xyz) = session
            .spatial_calibration()
            .map_err(|error| error.to_string())?;
        Ok(DatasetImageDescriptor {
            source_id,
            dataset_id: dataset_id.as_str().to_owned(),
            publication,
            source_revision,
            voxel_shape_xyz,
            pyramid_shapes_xyz: portable_pyramid_shapes_xyz(&session)?,
            voxel_spacing_xyz,
            spatial_units_xyz,
            timepoint_count: session.timepoint_count(),
            layers: session.layer_channels(),
        })
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "image descriptor task failed".to_owned(),
        )
    })?
    .map(Json)
    .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(crate) fn protocol_metadata_document(
    value: blockflow::image_metadata::ImageMetadataDocument,
) -> newvolim_protocol::ImageMetadataDocument {
    newvolim_protocol::ImageMetadataDocument {
        schema_version: value.schema_version,
        properties: value
            .properties
            .into_iter()
            .map(|(key, value)| (key, protocol_metadata_property(value)))
            .collect(),
        provenance: value
            .provenance
            .map(|value| newvolim_protocol::ImageMetadataProvenance {
                writer: value.writer,
                updated_at_ms: value.updated_at_ms,
            }),
    }
}

pub(crate) fn resolved_image_group(root: &Path) -> Result<PathBuf, String> {
    blockflow::ome_zarr::resolve_ome_image_group(root).map_err(|error| error.to_string())
}

pub(crate) fn catalog_metadata(root: &Path) -> DatasetCatalogMetadata {
    let loaded = (|| -> Result<DatasetCatalogMetadata, String> {
        let image_group = resolved_image_group(root)?;
        let snapshot = blockflow::image_metadata::read_image_metadata(&image_group)
            .map_err(|error| error.to_string())?;
        let metadata_path = if image_group.join("zarr.json").is_file() {
            image_group.join("zarr.json")
        } else {
            image_group.join(".zattrs")
        };
        let writable = std::fs::metadata(metadata_path)
            .map(|metadata| !metadata.permissions().readonly())
            .unwrap_or(false);
        Ok(DatasetCatalogMetadata {
            revision: snapshot.revision,
            writable,
            properties: protocol_metadata_document(snapshot.document).properties,
            error: None,
        })
    })();
    loaded.unwrap_or_else(|error| DatasetCatalogMetadata {
        revision: String::new(),
        writable: false,
        properties: BTreeMap::new(),
        error: Some(error),
    })
}

fn commit_catalog_metadata_updates(
    state: &AppState,
    updates: impl IntoIterator<Item = (String, DatasetCatalogMetadata)>,
) -> Result<u64, CanonicalApiError> {
    let _gate = state.catalog_scan.gate.lock().map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "catalog gate failed".to_owned(),
        )
    })?;
    let current = state.catalog_snapshot()?;
    let mut next = (*current).clone();
    let mut changed = false;
    for (dataset, metadata) in updates {
        let entry = next
            .entries
            .iter_mut()
            .find(|entry| entry.name == dataset)
            .ok_or_else(|| (StatusCode::NOT_FOUND, format!("unknown dataset {dataset}")))?;
        if entry.metadata.as_ref() == Some(&metadata) {
            continue;
        }
        let root = next.datasets.get(&dataset).ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                format!("dataset {dataset} has no image root"),
            )
        })?;
        let signature = crate::catalog::index::metadata_signature(root).map_err(|message| {
            CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message)
        })?;
        state
            .registry_config
            .catalog_index
            .save_metadata(root, &signature, &metadata)
            .map_err(|message| {
                CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message)
            })?;
        entry.metadata = Some(metadata);
        changed = true;
    }
    if !changed {
        return Ok(current.revision);
    }
    next.revision = current.revision.saturating_add(1);
    persist_catalog_generation(&CatalogContext::from_state(state), &next)
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    state.install_catalog(next)?;
    if let Ok(mut status) = state.catalog_scan.status.write() {
        status.catalog_revision = current.revision.saturating_add(1);
    }
    Ok(current.revision.saturating_add(1))
}

fn refresh_catalog_entry(
    state: &AppState,
    dataset: &str,
    metadata: DatasetCatalogMetadata,
) -> Result<u64, CanonicalApiError> {
    commit_catalog_metadata_updates(state, [(dataset.to_owned(), metadata)])
}

pub(crate) fn metadata_key_summaries(entries: &[DatasetListEntry]) -> Vec<ImageMetadataKeySummary> {
    let mut summaries = BTreeMap::<String, (String, usize, HashSet<String>, bool)>::new();
    for metadata in entries.iter().filter_map(|entry| entry.metadata.as_ref()) {
        for (key, property) in &metadata.properties {
            let kind = metadata_property_kind(property).to_owned();
            let value = metadata_property_value(property);
            let summary = summaries
                .entry(key.clone())
                .or_insert_with(|| (kind.clone(), 0, HashSet::new(), false));
            summary.1 += 1;
            summary.3 |= summary.0 != kind;
            if summary.2.len() < 128 {
                summary.2.insert(value);
            }
        }
    }
    summaries
        .into_iter()
        .map(
            |(key, (property_type, present, values, inconsistent_type))| {
                let mut values = values.into_iter().collect::<Vec<_>>();
                values.sort();
                ImageMetadataKeySummary {
                    key,
                    property_type,
                    present,
                    values,
                    inconsistent_type,
                }
            },
        )
        .collect()
}

pub(crate) async fn dataset_image_metadata(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
) -> Result<Json<newvolim_protocol::DatasetImageMetadata>, CanonicalApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let update_state = state.clone();
    let update_dataset = dataset.clone();
    let response = scoped_blocking(move || {
        let image_group = resolved_image_group(&root)?;
        let snapshot = blockflow::image_metadata::read_image_metadata(&image_group)
            .map_err(|error| error.to_string())?;
        let writable = std::fs::metadata(if image_group.join("zarr.json").is_file() {
            image_group.join("zarr.json")
        } else {
            image_group.join(".zattrs")
        })
        .map(|metadata| !metadata.permissions().readonly())
        .unwrap_or(false);
        Ok(newvolim_protocol::DatasetImageMetadata {
            dataset_id: dataset,
            revision: snapshot.revision,
            writable,
            document: protocol_metadata_document(snapshot.document),
            standard_fields: Default::default(),
        })
    })
    .await
    .map_err(|error| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?
    .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    refresh_catalog_entry(
        &update_state,
        &update_dataset,
        DatasetCatalogMetadata {
            revision: response.revision.clone(),
            writable: response.writable,
            properties: response.document.properties.clone(),
            error: None,
        },
    )?;
    Ok(Json(response))
}

pub(crate) async fn replace_dataset_image_metadata(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Json(request): Json<newvolim_protocol::ReplaceImageMetadataRequest>,
) -> Result<Json<newvolim_protocol::DatasetImageMetadata>, CanonicalApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let update_state = state.clone();
    let update_dataset = dataset.clone();
    let response = scoped_blocking(move || {
        let image_group = resolved_image_group(&root)?;
        let replacement = blockflow_metadata_document(request.document)?;
        let snapshot = blockflow::image_metadata::replace_image_metadata(
            &image_group,
            Some(&request.expected_revision),
            &replacement,
        )
        .map_err(|error| error.to_string())?;
        Ok(newvolim_protocol::DatasetImageMetadata {
            dataset_id: dataset,
            revision: snapshot.revision,
            writable: true,
            document: protocol_metadata_document(snapshot.document),
            standard_fields: Default::default(),
        })
    })
    .await
    .map_err(|error| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?
    .map_err(|message: String| {
        let status = if message.contains("revision conflict") {
            StatusCode::CONFLICT
        } else {
            StatusCode::BAD_REQUEST
        };
        (status, message)
    })?;
    refresh_catalog_entry(
        &update_state,
        &update_dataset,
        DatasetCatalogMetadata {
            revision: response.revision.clone(),
            writable: response.writable,
            properties: response.document.properties.clone(),
            error: None,
        },
    )?;
    Ok(Json(response))
}

pub(crate) async fn patch_dataset_metadata(
    State(state): State<AppState>,
    Json(request): Json<BulkImageMetadataPatchRequest>,
) -> Result<Json<BulkImageMetadataPatchResponse>, CanonicalApiError> {
    if request.dataset_ids.is_empty() || request.dataset_ids.len() > 10_000 {
        return Err(CanonicalApiError::from((
            StatusCode::BAD_REQUEST,
            "bulk metadata edit needs 1 to 10000 datasets".into(),
        )));
    }
    let unique = request.dataset_ids.iter().collect::<HashSet<_>>();
    if unique.len() != request.dataset_ids.len() {
        return Err(CanonicalApiError::new(
            StatusCode::BAD_REQUEST,
            "duplicate dataset ID".into(),
        ));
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
        return Err(CanonicalApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid metadata key".into(),
        ));
    }

    let worker_state = state.clone();
    let results = scoped_blocking(move || {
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
                let worker_state = &worker_state;
                scope.spawn(move || loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(dataset_id) = dataset_ids.get(index) else {
                        break;
                    };
                    let result = patch_one_dataset_metadata(
                        worker_state,
                        dataset_id.clone(),
                        expected.get(dataset_id),
                        operation,
                    );
                    if let Ok(mut collected) = collected.lock() {
                        collected.push((index, result));
                    }
                });
            }
        });
        let mut collected = collected.into_inner().unwrap_or_default();
        collected.sort_by_key(|(index, _)| *index);
        collected
            .into_iter()
            .map(|(_, result)| result)
            .collect::<Vec<ImageMetadataPatchResult>>()
    })
    .await
    .map_err(|error| {
        CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
    })?;
    let updates = results
        .iter()
        .filter_map(|result| {
            result
                .metadata
                .clone()
                .map(|metadata| (result.dataset_id.clone(), metadata))
        })
        .collect::<Vec<_>>();
    if !updates.is_empty() {
        commit_catalog_metadata_updates(&state, updates)?;
    }
    Ok(Json(BulkImageMetadataPatchResponse { results }))
}

fn patch_one_dataset_metadata(
    state: &AppState,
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
    let root = match state.resolve_dataset(&dataset_id) {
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
