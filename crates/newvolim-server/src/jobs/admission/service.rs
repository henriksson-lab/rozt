use std::path::PathBuf;

use newvolim_protocol::{
    DatasetInputRef, JobCompatibilityRequest, JobCompatibilityResult, JobDefinitionId,
    JobDefinitionVersion, JobInputSelection, JobOutputTarget, JobSubmission, JobSummary,
    ModelTrainingScope, MovieRenderJobPayload, TrainSamDecoderJobPayload,
};
use sha2::{Digest, Sha256};

use crate::annotation_store::layer::AnnotationLayer;
use crate::catalog::service::{CatalogAccessError, CatalogAccessErrorKind};
use crate::dataset::metadata::document::{protocol_metadata_document, resolved_image_group};
use crate::features::table_revision::object_table_revision;
use crate::jobs::application::compatibility::compatibility_for;
use crate::jobs::application::context::{JobAdmissionContext, JobResolutionContext};
use crate::jobs::store::owner::JobStore;
use crate::server_services::BlockingWorkLimiter;

/// The immutable result of definition evaluation.  No scheduler or persistence code is allowed
/// to rediscover inputs from the JSON payload: it consumes this value verbatim.  Keeping the
/// canonical request together with every resolved root also makes retry and batch admission use
/// the same authority as direct submission.
pub(crate) struct ResolvedSubmission {
    pub(crate) request: JobSubmission,
    pub(crate) input_root: PathBuf,
    pub(crate) feature_root: PathBuf,
    pub(crate) additional_input_roots: Vec<PathBuf>,
    pub(crate) additional_inputs: Vec<newvolim_protocol::PinnedDatasetInput>,
    pub(crate) movie_annotations: Option<Vec<AnnotationLayer>>,
    pub(crate) compatibility: JobCompatibilityResult,
    digest: String,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum JobAdmissionErrorKind {
    Invalid,
    Conflict,
    Unavailable,
    Internal,
}

#[derive(Debug)]
pub(crate) struct JobAdmissionError {
    kind: JobAdmissionErrorKind,
    message: String,
}

impl JobAdmissionError {
    pub(crate) fn new(kind: JobAdmissionErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub(crate) fn into_parts(self) -> (JobAdmissionErrorKind, String) {
        (self.kind, self.message)
    }

    pub(crate) fn into_message(self) -> String {
        self.message
    }
}

impl From<(JobAdmissionErrorKind, String)> for JobAdmissionError {
    fn from((kind, message): (JobAdmissionErrorKind, String)) -> Self {
        Self { kind, message }
    }
}

impl From<CatalogAccessError> for JobAdmissionError {
    fn from(error: CatalogAccessError) -> Self {
        let kind = match error.kind {
            CatalogAccessErrorKind::NotFound => JobAdmissionErrorKind::Invalid,
            CatalogAccessErrorKind::Internal => JobAdmissionErrorKind::Internal,
        };
        Self::new(kind, error.message)
    }
}

#[derive(Clone)]
struct JobAdmissionService {
    jobs: JobStore,
    audit: crate::auth_store::AuditEventStore,
    blocking_work: BlockingWorkLimiter,
}

impl JobAdmissionService {
    fn new(
        jobs: JobStore,
        audit: crate::auth_store::AuditEventStore,
        blocking_work: BlockingWorkLimiter,
    ) -> Self {
        Self {
            jobs,
            audit,
            blocking_work,
        }
    }

    async fn admit(
        self,
        actor: String,
        resolved: ResolvedSubmission,
        deferred: bool,
        reserved_job_id: Option<String>,
    ) -> Result<JobSummary, JobAdmissionError> {
        let _admission_evidence = (
            &resolved.compatibility.compatibility_token,
            &resolved.digest,
        );
        let jobs = self.jobs.clone();
        let persisted_actor = actor.clone();
        let job = self
            .blocking_work
            .run(move || {
                crate::jobs::application::store_service::JobApplicationStore::new(jobs.clone())
                    .coordinator()
                    .submit_resolved(
                        resolved.request,
                        resolved.input_root,
                        resolved.feature_root,
                        resolved.additional_input_roots,
                        resolved.additional_inputs,
                        resolved.movie_annotations,
                        persisted_actor,
                        None,
                        deferred,
                        reserved_job_id,
                    )
            })
            .await
            .map_err(|message| JobAdmissionError {
                kind: JobAdmissionErrorKind::Unavailable,
                message,
            })?
            .map_err(|message| JobAdmissionError {
                kind: JobAdmissionErrorKind::Invalid,
                message,
            })?;
        if let Err(message) = self.audit.record(&actor, "job.submit", &job.id) {
            eprintln!("job submit audit failed after commit: {message}");
        }
        Ok(job)
    }
}

pub(crate) async fn resolve_submission(
    state: JobResolutionContext,
    actor: &str,
    mut request: JobSubmission,
) -> Result<ResolvedSubmission, JobAdmissionError> {
    let policy = crate::jobs::definitions::DEFINITION_REGISTRY
        .submission_policy(&request.definition_id)
        .map_err(|message| JobAdmissionError::new(JobAdmissionErrorKind::Invalid, message))?;
    if policy == crate::jobs::definitions::model::SubmissionPolicy::Movie {
        let mut payload: MovieRenderJobPayload =
            serde_json::from_value(request.payload).map_err(|error| {
                (
                    JobAdmissionErrorKind::Invalid,
                    format!("invalid movie payload: {error}"),
                )
            })?;
        let project = match payload.project.take() {
            // Retry uses the immutable project embedded at the original admission boundary.
            Some(project) => project,
            None => state
                .movie_project(actor, request.input_dataset.as_str(), &payload.project_id)
                .map_err(|message| {
                    JobAdmissionError::new(JobAdmissionErrorKind::Invalid, message)
                })?,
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
    }
    if policy == crate::jobs::definitions::model::SubmissionPolicy::Training {
        let mut payload: TrainSamDecoderJobPayload = serde_json::from_value(request.payload)
            .map_err(|error| {
                (
                    JobAdmissionErrorKind::Invalid,
                    format!("invalid training payload: {error}"),
                )
            })?;
        let snapshot = match payload.snapshot.take() {
            // Persisted retries retain the exact training examples originally admitted.
            Some(snapshot) => snapshot,
            None => state
                .annotation_snapshot(&payload.snapshot_id)
                .map_err(|message| {
                    JobAdmissionError::new(JobAdmissionErrorKind::Invalid, message)
                })?,
        };
        if snapshot.dataset != request.input_dataset.as_str() {
            return Err(JobAdmissionError::from((
                JobAdmissionErrorKind::Invalid,
                "training snapshot belongs to another input dataset".into(),
            )));
        }
        let parent = state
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
    }
    if policy == crate::jobs::definitions::model::SubmissionPolicy::Collection {
        if !matches!(request.output, JobOutputTarget::SeparateDataset { .. }) {
            return Err(JobAdmissionError::from((
                JobAdmissionErrorKind::Invalid,
                "cross-dataset analysis requires a separate .rozt-analysis output".into(),
            )));
        }
        let mut payload: newvolim_protocol::BuildCollectionJobPayload =
            serde_json::from_value(request.payload).map_err(|error| {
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
            let feature_root = state.resolver().resolve_features(&source.dataset_id.0)?;
            source.dataset_id = state
                .resolver()
                .resolve_dataset_record(&source.dataset_id)?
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
            let (canonical_id, _, canonical_root) = state
                .resolver()
                .resolve_canonical_dataset_record(&source.dataset_id.0)?;
            let record = state
                .resolver()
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
                source_revision: state
                    .resolver()
                    .source_revision(canonical_id.as_str(), &canonical_root)
                    .map_err(|message| {
                        JobAdmissionError::new(JobAdmissionErrorKind::Internal, message)
                    })?,
            });
            let image_root = state.resolver().resolve_dataset(&source.dataset_id.0)?;
            let image_group = resolved_image_group(&image_root).map_err(|message| {
                JobAdmissionError::new(JobAdmissionErrorKind::Invalid, message)
            })?;
            let metadata =
                blockflow::image_metadata::read_image_metadata(&image_group).map_err(|error| {
                    JobAdmissionError::new(JobAdmissionErrorKind::Invalid, error.to_string())
                })?;
            source.resolved_image_metadata_revision = Some(metadata.revision);
            source.resolved_image_metadata =
                protocol_metadata_document(metadata.document).properties;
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
                let image_root = state.resolver().resolve_dataset(&dataset_id.0)?;
                let session = state
                    .resolver()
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
    }
    let conversion_upload =
        if policy == crate::jobs::definitions::model::SubmissionPolicy::Conversion {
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
            Some(
                state
                    .completed_upload_root(&payload.upload_id, actor)
                    .map_err(|message| {
                        JobAdmissionError::new(JobAdmissionErrorKind::Invalid, message)
                    })?,
            )
        } else {
            None
        };
    let conversion_input = conversion_upload.is_some();
    if !conversion_input {
        request.input_dataset = state
            .resolver()
            .resolve_dataset_record(&request.input_dataset)?
            .0;
    }
    let root = match conversion_upload {
        Some(root) => root,
        None => state.resolver().resolve_dataset(&request.input_dataset)?,
    };
    if !conversion_input && request.input_dataset_version.is_none() {
        request.input_dataset_version = Some(
            state
                .resolver()
                .dataset_version(request.input_dataset.as_str())
                .map_err(|message| {
                    JobAdmissionError::new(JobAdmissionErrorKind::Internal, message)
                })?,
        );
    }
    let (additional_roots, additional_dataset_ids) =
        if policy == crate::jobs::definitions::model::SubmissionPolicy::Collection {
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
                .map(|source| state.resolver().resolve_features(&source.dataset_id.0))
                .collect::<Result<Vec<_>, _>>()?;
            (roots, dataset_ids)
        } else if policy == crate::jobs::definitions::model::SubmissionPolicy::Registration {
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
                    state
                        .resolver()
                        .resolve_dataset_record(dataset)
                        .map(|record| record.0 .0)
                })
                .collect::<Result<Vec<_>, _>>()?;
            let roots = payload
                .moving_datasets
                .iter()
                .map(|dataset| state.resolver().resolve_dataset(dataset))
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
            (roots, moving_dataset_ids)
        } else if policy == crate::jobs::definitions::model::SubmissionPolicy::Movie {
            let payload: MovieRenderJobPayload = serde_json::from_value(request.payload.clone())
                .map_err(|error| {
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
                    state
                        .resolver()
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
                .map(|dataset| state.resolver().resolve_dataset(&dataset))
                .collect::<Result<Vec<_>, _>>()?;
            (roots, dataset_ids)
        } else {
            (Vec::new(), Vec::new())
        };
    let additional_versions = state
        .resolver()
        .dataset_versions(additional_dataset_ids.iter().map(String::as_str))
        .map_err(|message| JobAdmissionError::new(JobAdmissionErrorKind::Internal, message))?;
    let additional_inputs = additional_dataset_ids
        .into_iter()
        .map(|dataset_id| {
            Ok(newvolim_protocol::PinnedDatasetInput {
                expected_version: additional_versions[&dataset_id].try_into().map_err(
                    |message: &'static str| (JobAdmissionErrorKind::Invalid, message.to_owned()),
                )?,
                dataset_id: newvolim_protocol::DatasetId(dataset_id),
                // JobStore binds the resolved immutable roots below before persistence.
                locator: newvolim_protocol::PinnedDatasetLocator::default(),
                source_revision: String::new(),
                access: newvolim_protocol::DatasetAccess::Read,
            })
        })
        .collect::<Result<Vec<_>, JobAdmissionError>>()?;
    let feature_root = if policy == crate::jobs::definitions::model::SubmissionPolicy::Conversion {
        root.clone()
    } else {
        state.resolver().resolve_features(&request.input_dataset)?
    };
    let movie_annotations = if policy == crate::jobs::definitions::model::SubmissionPolicy::Movie {
        Some(
            state
                .compatibility()
                .annotation_layers(request.input_dataset.as_str(), &feature_root)
                .map_err(|message| {
                    JobAdmissionError::new(JobAdmissionErrorKind::Internal, message)
                })?,
        )
    } else {
        None
    };
    let definition = state
        .compatibility()
        .definitions()
        .into_iter()
        .find(|definition| definition.id == request.definition_id)
        .ok_or_else(|| {
            (
                JobAdmissionErrorKind::Invalid,
                "unknown job definition".into(),
            )
        })?;
    let inputs = if conversion_input {
        let payload: newvolim_protocol::ConvertOmeZarrJobPayload =
            serde_json::from_value(request.payload.clone()).map_err(|error| {
                (
                    JobAdmissionErrorKind::Invalid,
                    format!("invalid conversion payload: {error}"),
                )
            })?;
        JobInputSelection::Uploads {
            uploads: vec![newvolim_protocol::UploadInputRef {
                upload_id: newvolim_protocol::UploadId(payload.upload_id),
                expected_version: 1,
                file_name: "resolved upload".into(),
                ordinal: 0,
            }],
        }
    } else {
        let mut datasets = vec![DatasetInputRef {
            dataset_id: request.input_dataset.clone(),
            expected_version: request.input_dataset_version,
            role: newvolim_protocol::InputRole("primary".into()),
            ordinal: 0,
        }];
        datasets.extend(additional_inputs.iter().enumerate().map(|(index, input)| {
            DatasetInputRef {
                dataset_id: input.dataset_id.clone(),
                expected_version: Some(newvolim_protocol::DatasetVersion(
                    input.expected_version.get(),
                )),
                role: newvolim_protocol::InputRole("additional".into()),
                ordinal: u32::try_from(index + 1).unwrap_or(u32::MAX),
            }
        }));
        JobInputSelection::Datasets { datasets }
    };
    let mut compatibility = compatibility_for(
        state.compatibility(),
        &JobCompatibilityRequest {
            definition_id: JobDefinitionId(request.definition_id.clone()),
            definition_version: JobDefinitionVersion(definition.version),
            inputs: inputs.clone(),
            payload: request.payload.clone(),
        },
    );
    if !compatibility.compatible {
        return Err(JobAdmissionError::from((
            JobAdmissionErrorKind::Conflict,
            serde_json::to_string(&compatibility)
                .unwrap_or_else(|_| "resolved inputs are incompatible".into()),
        )));
    }
    let resolved_payload = crate::jobs::definitions::DEFINITION_REGISTRY
        .resolve_submission_payload(
            &request.definition_id,
            request.payload.clone(),
            &compatibility.datasets,
        )
        .map_err(|message| JobAdmissionError::new(JobAdmissionErrorKind::Conflict, message))?;
    if resolved_payload != request.payload {
        request.payload = resolved_payload;
        compatibility = compatibility_for(
            state.compatibility(),
            &JobCompatibilityRequest {
                definition_id: JobDefinitionId(request.definition_id.clone()),
                definition_version: JobDefinitionVersion(definition.version),
                inputs,
                payload: request.payload.clone(),
            },
        );
        if !compatibility.compatible {
            return Err(JobAdmissionError::from((
                JobAdmissionErrorKind::Conflict,
                serde_json::to_string(&compatibility)
                    .unwrap_or_else(|_| "resolved inputs are incompatible".into()),
            )));
        }
    }
    // This is the compatibility authority shared by preview, drafts and admission. Output
    // placement is intentionally absent: it is validated/reserved after scientific admission and
    // cannot change the resolved pixels, tables, model snapshot or semantic bindings.
    let compatibility_payload = serde_json::to_vec(&(
        actor,
        &request.definition_id,
        request.input_dataset.as_str(),
        request.input_dataset_version,
        &request.payload,
        &compatibility.datasets,
        &compatibility.group_issues,
        &root,
        &feature_root,
        &additional_roots,
        &additional_inputs,
        &movie_annotations,
    ))
    .map_err(|error| {
        (
            JobAdmissionErrorKind::Internal,
            format!("serialize compatibility evidence: {error}"),
        )
    })?;
    compatibility.compatibility_token =
        format!("sha256:{:x}", Sha256::digest(compatibility_payload));
    let digest_payload = serde_json::to_vec(&(
        &request,
        &compatibility,
        &root,
        &feature_root,
        &additional_roots,
        &additional_inputs,
        &movie_annotations,
    ))
    .map_err(|error| {
        (
            JobAdmissionErrorKind::Internal,
            format!("serialize resolved submission: {error}"),
        )
    })?;
    Ok(ResolvedSubmission {
        request,
        input_root: root,
        feature_root,
        additional_input_roots: additional_roots,
        additional_inputs,
        movie_annotations,
        compatibility,
        digest: format!("sha256:{:x}", Sha256::digest(digest_payload)),
    })
}

pub(crate) async fn submit_job_impl(
    state: JobAdmissionContext,
    actor: String,
    request: JobSubmission,
    deferred: bool,
    reserved_job_id: Option<String>,
) -> Result<JobSummary, JobAdmissionError> {
    let resolved = resolve_submission(state.resolution().clone(), &actor, request).await?;
    let (_, jobs, auth, blocking_work) = state.into_parts();
    JobAdmissionService::new(jobs, auth, blocking_work)
        .admit(actor, resolved, deferred, reserved_job_id)
        .await
}
