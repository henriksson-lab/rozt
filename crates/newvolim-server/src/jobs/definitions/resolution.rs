//! Definition-selected scientific resolution callbacks.
//!
//! Each installed definition selects one immutable callback bundle.  These functions may only use
//! the read-only `JobResolutionPort`; durable orchestration remains in the admission service.

use std::path::Path;

use newvolim_protocol::{
    JobOutputConflictPolicy, JobOutputTarget, JobSubmission, ModelTrainingScope,
    MovieRenderJobPayload, TrainSamDecoderJobPayload,
};

use super::model::{
    JobResolutionCallbacks, JobResolutionPort, ResolvedAdditionalInputs, ResolvedPrimaryInput,
};
use crate::dataset::metadata::document::{protocol_metadata_document, resolved_image_group};
use crate::features::table_revision::object_table_revision;
use crate::jobs::admission_error::{JobAdmissionError, JobAdmissionErrorKind};

pub(crate) const STANDARD_RESOLUTION: JobResolutionCallbacks = JobResolutionCallbacks {
    hydrate: hydrate_identity,
    primary: resolve_dataset_primary,
    additional: resolve_no_additional,
    annotations: resolve_no_annotations,
    preview_output: preview_in_place,
    reduce_batch: None,
};

pub(crate) const MOVIE_RESOLUTION: JobResolutionCallbacks = JobResolutionCallbacks {
    hydrate: hydrate_movie,
    primary: resolve_dataset_primary,
    additional: resolve_movie_additional,
    annotations: resolve_movie_annotations,
    preview_output: preview_in_place,
    reduce_batch: None,
};

pub(crate) const TRAINING_RESOLUTION: JobResolutionCallbacks = JobResolutionCallbacks {
    hydrate: hydrate_training,
    ..STANDARD_RESOLUTION
};

pub(crate) const COLLECTION_RESOLUTION: JobResolutionCallbacks = JobResolutionCallbacks {
    hydrate: hydrate_collection,
    primary: resolve_dataset_primary,
    additional: resolve_collection_additional,
    annotations: resolve_no_annotations,
    preview_output: preview_separate,
    reduce_batch: None,
};

pub(crate) const CONVERSION_RESOLUTION: JobResolutionCallbacks = JobResolutionCallbacks {
    hydrate: hydrate_identity,
    primary: resolve_upload_primary,
    additional: resolve_no_additional,
    annotations: resolve_no_annotations,
    preview_output: preview_separate,
    reduce_batch: None,
};

pub(crate) const REGISTRATION_RESOLUTION: JobResolutionCallbacks = JobResolutionCallbacks {
    hydrate: hydrate_identity,
    primary: resolve_dataset_primary,
    additional: resolve_registration_additional,
    annotations: resolve_no_annotations,
    preview_output: preview_separate,
    reduce_batch: Some(resolve_registration_batch),
};

fn resolve_registration_batch(
    mut payload: serde_json::Value,
    datasets: &[newvolim_protocol::DatasetInputRef],
) -> Result<(newvolim_protocol::DatasetInputRef, serde_json::Value), String> {
    let first = datasets
        .first()
        .cloned()
        .ok_or_else(|| "registration needs a fixed dataset".to_owned())?;
    let object = payload
        .as_object_mut()
        .ok_or_else(|| "registration payload must be an object".to_owned())?;
    object.insert(
        "movingDatasets".into(),
        serde_json::to_value(
            datasets
                .iter()
                .skip(1)
                .map(|dataset| dataset.dataset_id.0.clone())
                .collect::<Vec<_>>(),
        )
        .expect("dataset identifiers serialize"),
    );
    Ok((first, payload))
}

fn preview_in_place() -> JobOutputTarget {
    JobOutputTarget::default()
}

fn preview_separate() -> JobOutputTarget {
    JobOutputTarget::SeparateDataset {
        configured_root_id: "__compatibility_preview__".into(),
        relative_name: "__compatibility_preview__".into(),
        conflict_policy: JobOutputConflictPolicy::Fail,
    }
}

fn hydrate_identity(
    _port: &dyn JobResolutionPort,
    _actor: &str,
    _request: &mut JobSubmission,
) -> Result<(), JobAdmissionError> {
    Ok(())
}

fn hydrate_movie(
    port: &dyn JobResolutionPort,
    actor: &str,
    request: &mut JobSubmission,
) -> Result<(), JobAdmissionError> {
    let mut payload: MovieRenderJobPayload = serde_json::from_value(request.payload.clone())
        .map_err(|error| {
            (
                JobAdmissionErrorKind::Invalid,
                format!("invalid movie payload: {error}"),
            )
        })?;
    let project = match payload.project.take() {
        // Retry uses the immutable project embedded at the original admission boundary.
        Some(project) => project,
        None => port
            .movie_project(actor, request.input_dataset.as_str(), &payload.project_id)
            .map_err(|message| JobAdmissionError::new(JobAdmissionErrorKind::Invalid, message))?,
    };
    if project.revision != payload.project_revision {
        return Err(JobAdmissionError::from((
            JobAdmissionErrorKind::Conflict,
            format!(
                "movie revision changed: expected {}, current {}",
                payload.project_revision, project.revision
            ),
        )));
    }
    payload.project = Some(project);
    request.payload = serde_json::to_value(payload).map_err(|error| {
        (
            JobAdmissionErrorKind::Internal,
            format!("serialize frozen movie payload: {error}"),
        )
    })?;
    Ok(())
}

fn hydrate_training(
    port: &dyn JobResolutionPort,
    _actor: &str,
    request: &mut JobSubmission,
) -> Result<(), JobAdmissionError> {
    let mut payload: TrainSamDecoderJobPayload = serde_json::from_value(request.payload.clone())
        .map_err(|error| {
            (
                JobAdmissionErrorKind::Invalid,
                format!("invalid training payload: {error}"),
            )
        })?;
    let snapshot = match payload.snapshot.take() {
        // Persisted retries retain the exact training examples originally admitted.
        Some(snapshot) => snapshot,
        None => port
            .annotation_snapshot(&payload.snapshot_id)
            .map_err(|message| JobAdmissionError::new(JobAdmissionErrorKind::Invalid, message))?,
    };
    if snapshot.dataset != request.input_dataset.as_str() {
        return Err(JobAdmissionError::from((
            JobAdmissionErrorKind::Invalid,
            "training snapshot belongs to another input dataset".into(),
        )));
    }
    let parent = port
        .model_revision(&payload.base_model_revision_id)
        .map_err(|message| JobAdmissionError::new(JobAdmissionErrorKind::Internal, message))?
        .ok_or_else(|| {
            (
                JobAdmissionErrorKind::Invalid,
                "training parent model revision is not installed".into(),
            )
        })?;
    if !parent
        .training_scopes
        .contains(&ModelTrainingScope::MaskDecoder)
    {
        return Err(JobAdmissionError::from((
            JobAdmissionErrorKind::Invalid,
            "selected parent model cannot train its mask decoder".into(),
        )));
    }
    payload.base_model_family = Some(parent.family.clone());
    payload.base_runtime_id = Some(parent.runtime_id.clone());
    payload.snapshot = Some(snapshot);
    request.payload = serde_json::to_value(payload).map_err(|error| {
        (
            JobAdmissionErrorKind::Internal,
            format!("serialize training payload: {error}"),
        )
    })?;
    Ok(())
}

fn hydrate_collection(
    port: &dyn JobResolutionPort,
    _actor: &str,
    request: &mut JobSubmission,
) -> Result<(), JobAdmissionError> {
    if !matches!(request.output, JobOutputTarget::SeparateDataset { .. }) {
        return Err(JobAdmissionError::from((
            JobAdmissionErrorKind::Invalid,
            "cross-dataset analysis requires a separate .rozt-analysis output".into(),
        )));
    }
    let mut payload: newvolim_protocol::BuildCollectionJobPayload =
        serde_json::from_value(request.payload.clone()).map_err(|error| {
            (
                JobAdmissionErrorKind::Invalid,
                format!("invalid collection payload: {error}"),
            )
        })?;
    if payload
        .sources
        .first()
        .map(|source| source.dataset_id.0.as_str())
        != Some(request.input_dataset.as_str())
    {
        return Err(JobAdmissionError::from((
            JobAdmissionErrorKind::Invalid,
            "the first collection source must be the selected input dataset".into(),
        )));
    }
    for source in &mut payload.sources {
        let feature_root = port.datasets().resolve_features(&source.dataset_id.0)?;
        source.dataset_id = port
            .datasets()
            .resolve_dataset_record(&source.dataset_id.0)?
            .0;
        let table_root = feature_root.join("tables").join(&source.table_id.0);
        let reader = ngff_object_table::TableReader::open(&table_root).map_err(|error| {
            (
                JobAdmissionErrorKind::Invalid,
                format!(
                    "cannot open object table {}/{}: {error}",
                    source.dataset_id.0, source.table_id.0
                ),
            )
        })?;
        let mut required = vec![
            source.identity_column.as_str(),
            source.x_column.as_str(),
            source.y_column.as_str(),
            source.z_column.as_str(),
        ];
        match &payload.embedding.computation {
            newvolim_protocol::CollectionEmbeddingComputation::ExistingColumns => {
                required.push(payload.embedding.x_column.as_str());
                required.push(payload.embedding.y_column.as_str());
                required.extend(payload.embedding.z_column.as_deref());
                required.extend(
                    payload
                        .embedding
                        .additional_columns
                        .iter()
                        .map(String::as_str),
                );
            }
            computation => {
                required.extend(computation.feature_columns().iter().map(String::as_str))
            }
        }
        required.extend(source.timepoint_column.as_deref());
        required.extend(source.radius_column.as_deref());
        required.extend(payload.measurement_columns.iter().map(String::as_str));
        required.extend(source.bounds_columns.iter().flat_map(|bounds| {
            [
                bounds.min_x.as_str(),
                bounds.min_y.as_str(),
                bounds.min_z.as_str(),
                bounds.max_x.as_str(),
                bounds.max_y.as_str(),
                bounds.max_z.as_str(),
            ]
        }));
        for column in required {
            if !reader
                .spec()
                .columns
                .iter()
                .any(|candidate| candidate.name == column)
            {
                return Err(JobAdmissionError::from((
                    JobAdmissionErrorKind::Invalid,
                    format!(
                        "object table {}/{} has no column {column:?}",
                        source.dataset_id.0, source.table_id.0
                    ),
                )));
            }
        }
        if reader.spec().identity != source.identity_column {
            return Err(JobAdmissionError::from((
                JobAdmissionErrorKind::Invalid,
                format!(
                    "object table {}/{} identifies rows by {:?}, not {:?}",
                    source.dataset_id.0,
                    source.table_id.0,
                    reader.spec().identity,
                    source.identity_column
                ),
            )));
        }
        source.resolved_revision = Some(
            object_table_revision(&feature_root, &source.table_id.0).map_err(|message| {
                JobAdmissionError::new(JobAdmissionErrorKind::Internal, message)
            })?,
        );
        let (canonical_id, _, canonical_root) = port
            .datasets()
            .resolve_canonical_dataset_record(&source.dataset_id.0)?;
        let record = port
            .datasets()
            .dataset_list()?
            .records
            .into_iter()
            .find(|record| record.id == canonical_id)
            .ok_or_else(|| {
                JobAdmissionError::new(
                    JobAdmissionErrorKind::Conflict,
                    "collection source disappeared while its authority was pinned",
                )
            })?;
        source.resolved_authority = Some(newvolim_protocol::CollectionDatasetAuthority {
            source_id: record.source_id,
            dataset_id: record.id,
            publication: record.publication_version,
            source_revision: port
                .datasets()
                .source_revision(canonical_id.as_str(), &canonical_root)
                .map_err(|message| {
                    JobAdmissionError::new(JobAdmissionErrorKind::Internal, message)
                })?,
        });
        let image_root = port.datasets().resolve_dataset(&source.dataset_id.0)?;
        let image_group = resolved_image_group(&image_root)
            .map_err(|message| JobAdmissionError::new(JobAdmissionErrorKind::Invalid, message))?;
        let metadata =
            blockflow::image_metadata::read_image_metadata(&image_group).map_err(|error| {
                JobAdmissionError::new(JobAdmissionErrorKind::Invalid, error.to_string())
            })?;
        source.resolved_image_metadata_revision = Some(metadata.revision);
        source.resolved_image_metadata = protocol_metadata_document(metadata.document).properties;
    }
    // Capture one named recipe per source while the registry and image metadata are available.
    // This keeps channel meaning stable when a selected point switches between datasets with
    // different channel orders. Explicit recipes supplied by an API client take precedence.
    if payload.display_recipes.is_empty() && payload.dataset_display_recipes.is_empty() {
        let source_datasets = payload
            .sources
            .iter()
            .map(|source| source.dataset_id.clone())
            .collect::<std::collections::BTreeSet<_>>();
        for (index, dataset_id) in source_datasets.into_iter().enumerate() {
            let image_root = port.datasets().resolve_dataset(&dataset_id.0)?;
            let session = port
                .datasets()
                .session_for(&dataset_id.0, &image_root)
                .map_err(|message| {
                    JobAdmissionError::new(JobAdmissionErrorKind::Invalid, message)
                })?;
            let channels = session
                .layer_channels()
                .into_iter()
                .next()
                .map(|layer| {
                    layer
                        .channels
                        .into_iter()
                        .map(|channel| newvolim_protocol::ChannelDisplayRecipe {
                            channel_id: Some(channel.source_index.to_string()),
                            channel_name: channel.label,
                            fallback_names: Vec::new(),
                            color: channel.color_srgb,
                            inverted: channel.inverted,
                            visible: channel.enabled,
                            window: Some([channel.window_start, channel.window_end]),
                        })
                        .collect()
                })
                .unwrap_or_default();
            let recipe_id = newvolim_protocol::DisplayRecipeId(format!("source-{index}"));
            payload
                .display_recipes
                .push(newvolim_protocol::ImageDisplayRecipe {
                    id: recipe_id.clone(),
                    display_name: format!("{} collection view", dataset_id.0),
                    channels,
                    crop: newvolim_protocol::CropPolicy::default(),
                });
            payload
                .dataset_display_recipes
                .push(newvolim_protocol::DatasetDisplayRecipe {
                    dataset_id,
                    recipe_id,
                });
        }
    }
    request.payload = serde_json::to_value(payload).map_err(|error| {
        (
            JobAdmissionErrorKind::Internal,
            format!("serialize resolved collection payload: {error}"),
        )
    })?;
    Ok(())
}

fn resolve_dataset_primary(
    port: &dyn JobResolutionPort,
    _actor: &str,
    request: &mut JobSubmission,
) -> Result<ResolvedPrimaryInput, JobAdmissionError> {
    request.input_dataset = port
        .datasets()
        .resolve_dataset_record(&request.input_dataset.0)?
        .0;
    let root = port.datasets().resolve_dataset(&request.input_dataset.0)?;
    if request.input_dataset_version.is_none() {
        request.input_dataset_version = Some(
            port.datasets()
                .dataset_version(request.input_dataset.as_str())
                .map_err(|message| {
                    JobAdmissionError::new(JobAdmissionErrorKind::Internal, message)
                })?,
        );
    }
    Ok(ResolvedPrimaryInput {
        root,
        is_upload: false,
        external: false,
    })
}

fn resolve_upload_primary(
    port: &dyn JobResolutionPort,
    actor: &str,
    request: &mut JobSubmission,
) -> Result<ResolvedPrimaryInput, JobAdmissionError> {
    if !matches!(request.output, JobOutputTarget::SeparateDataset { .. }) {
        return Err(JobAdmissionError::from((
            JobAdmissionErrorKind::Invalid,
            "image conversion requires a separate OME-Zarr output".into(),
        )));
    }
    let payload: newvolim_protocol::ConvertOmeZarrJobPayload =
        serde_json::from_value(request.payload.clone()).map_err(|error| {
            (
                JobAdmissionErrorKind::Invalid,
                format!("invalid conversion payload: {error}"),
            )
        })?;
    if request.input_dataset
        != newvolim_protocol::DatasetId(format!("upload:{}", payload.upload_id))
    {
        return Err(JobAdmissionError::from((
            JobAdmissionErrorKind::Invalid,
            "conversion input must identify its upload session".into(),
        )));
    }
    let root = port
        .completed_upload_root(&payload.upload_id, actor)
        .map_err(|message| JobAdmissionError::new(JobAdmissionErrorKind::Invalid, message))?;
    Ok(ResolvedPrimaryInput {
        root,
        is_upload: true,
        external: false,
    })
}

fn resolve_no_additional(
    _port: &dyn JobResolutionPort,
    _request: &mut JobSubmission,
) -> Result<ResolvedAdditionalInputs, JobAdmissionError> {
    Ok(ResolvedAdditionalInputs::default())
}

fn resolve_collection_additional(
    port: &dyn JobResolutionPort,
    request: &mut JobSubmission,
) -> Result<ResolvedAdditionalInputs, JobAdmissionError> {
    let payload: newvolim_protocol::BuildCollectionJobPayload =
        serde_json::from_value(request.payload.clone()).map_err(|error| {
            (
                JobAdmissionErrorKind::Invalid,
                format!("invalid collection payload: {error}"),
            )
        })?;
    let dataset_ids = payload
        .sources
        .iter()
        .skip(1)
        .map(|source| source.dataset_id.0.clone())
        .collect::<Vec<_>>();
    let roots = payload
        .sources
        .iter()
        .skip(1)
        .map(|source| port.datasets().resolve_features(&source.dataset_id.0))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(ResolvedAdditionalInputs { roots, dataset_ids })
}

fn resolve_registration_additional(
    port: &dyn JobResolutionPort,
    request: &mut JobSubmission,
) -> Result<ResolvedAdditionalInputs, JobAdmissionError> {
    if !matches!(request.output, JobOutputTarget::SeparateDataset { .. }) {
        return Err(JobAdmissionError::from((
            JobAdmissionErrorKind::Invalid,
            "register-and-merge requires a separate output dataset".into(),
        )));
    }
    let mut payload: newvolim_protocol::RegisterMergeJobPayload =
        serde_json::from_value(request.payload.clone()).map_err(|error| {
            (
                JobAdmissionErrorKind::Invalid,
                format!("invalid registration payload: {error}"),
            )
        })?;
    let moving_dataset_ids = payload
        .moving_datasets
        .iter()
        .map(|dataset| {
            port.datasets()
                .resolve_dataset_record(dataset)
                .map(|record| record.0 .0)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let roots = payload
        .moving_datasets
        .iter()
        .map(|dataset| port.datasets().resolve_dataset(dataset))
        .collect::<Result<Vec<_>, _>>()?;
    // Channel indices are produced once by compatibility evaluation below.  Never scan the
    // sessions again here: doing so was the source of preview/admission contract drift.
    payload.resolved_channel_indices = None;
    payload.moving_datasets = moving_dataset_ids.clone();
    request.payload = serde_json::to_value(payload).map_err(|error| {
        (
            JobAdmissionErrorKind::Internal,
            format!("serialize registration payload: {error}"),
        )
    })?;
    Ok(ResolvedAdditionalInputs {
        roots,
        dataset_ids: moving_dataset_ids,
    })
}

fn resolve_movie_additional(
    port: &dyn JobResolutionPort,
    request: &mut JobSubmission,
) -> Result<ResolvedAdditionalInputs, JobAdmissionError> {
    let payload: MovieRenderJobPayload =
        serde_json::from_value(request.payload.clone()).map_err(|error| {
            (
                JobAdmissionErrorKind::Invalid,
                format!("invalid movie payload: {error}"),
            )
        })?;
    let project = payload.project.ok_or_else(|| {
        (
            JobAdmissionErrorKind::Invalid,
            "movie payload has no frozen project".to_owned(),
        )
    })?;
    let sources = project
        .scene_keyframes
        .first()
        .into_iter()
        .flat_map(|keyframe| &keyframe.scene.layers)
        .filter(|layer| layer.kind == newvolim_protocol::MovieLayerKind::Image)
        .filter_map(|layer| layer.source_dataset.clone())
        .collect::<Vec<_>>();
    let canonical_sources = sources
        .iter()
        .map(|dataset| {
            port.datasets()
                .resolve_dataset_record(dataset)
                .map(|record| record.0 .0)
        })
        .collect::<Result<Vec<_>, _>>()?;
    if canonical_sources.first().map(String::as_str) != Some(request.input_dataset.as_str())
        || project.scene_keyframes.iter().any(|keyframe| {
            keyframe
                .scene
                .layers
                .iter()
                .filter(|layer| layer.kind == newvolim_protocol::MovieLayerKind::Image)
                .filter_map(|layer| layer.source_dataset.as_deref())
                .ne(sources.iter().map(String::as_str))
        })
    {
        return Err(JobAdmissionError::from((
            JobAdmissionErrorKind::Invalid,
            "movie image layers changed between keyframes".into(),
        )));
    }
    let dataset_ids = canonical_sources.into_iter().skip(1).collect::<Vec<_>>();
    let roots = dataset_ids
        .iter()
        .map(|dataset| port.datasets().resolve_dataset(&dataset))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(ResolvedAdditionalInputs { roots, dataset_ids })
}

fn resolve_no_annotations(
    _port: &dyn JobResolutionPort,
    _request: &JobSubmission,
    _feature_root: &Path,
) -> Result<Option<Vec<crate::annotation_store::layer::AnnotationLayer>>, JobAdmissionError> {
    Ok(None)
}

fn resolve_movie_annotations(
    port: &dyn JobResolutionPort,
    request: &JobSubmission,
    feature_root: &Path,
) -> Result<Option<Vec<crate::annotation_store::layer::AnnotationLayer>>, JobAdmissionError> {
    port.compatibility()
        .annotation_layers(request.input_dataset.as_str(), feature_root)
        .map(Some)
        .map_err(|message| JobAdmissionError::new(JobAdmissionErrorKind::Internal, message))
}

/// External search jobs read and write a registered search catalog, not a catalogued dataset. The
/// submission names the source as `search:<id>`, matching the payload's `source`.
#[cfg(feature = "job-search")]
pub(crate) const SEARCH_RESOLUTION: JobResolutionCallbacks = JobResolutionCallbacks {
    hydrate: hydrate_identity,
    primary: resolve_search_primary,
    additional: resolve_no_additional,
    annotations: resolve_no_annotations,
    preview_output: preview_in_place,
    reduce_batch: None,
};

#[cfg(feature = "job-search")]
fn resolve_search_primary(
    port: &dyn JobResolutionPort,
    _actor: &str,
    request: &mut JobSubmission,
) -> Result<ResolvedPrimaryInput, JobAdmissionError> {
    let payload: newvolim_search_status::api::SearchJobPayload =
        serde_json::from_value(request.payload.clone()).map_err(|error| {
            (
                JobAdmissionErrorKind::Invalid,
                format!("invalid search job payload: {error}"),
            )
        })?;
    if request.input_dataset != newvolim_protocol::DatasetId(format!("search:{}", payload.source))
    {
        return Err(JobAdmissionError::from((
            JobAdmissionErrorKind::Invalid,
            "a search job's input must name its status source as search:<source>".into(),
        )));
    }
    let root = port
        .search_catalog_root(&payload.source)
        .map_err(|message| JobAdmissionError::new(JobAdmissionErrorKind::Invalid, message))?;
    Ok(ResolvedPrimaryInput {
        root,
        is_upload: false,
        external: true,
    })
}
