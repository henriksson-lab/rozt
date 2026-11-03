use std::ffi::OsString;

use super::model::{
    DefinitionRuntime, EmbeddedExecution, EmbeddedExecutionFuture, EmbeddedExecutionPort,
    JobAvailability, JobDefinitionDescriptor, JobExecutionClass, JobImplementationPolicy,
    JobPreviewPolicy, JobResourcePolicy, JobRetryPolicy, MutationContract, SeparateOutputStaging,
};
use crate::jobs::repository::domain::{OwnedArtifact, OwnedArtifactInventory, ResolvedJobInput};
use crate::jobs::repository::legacy_result::{legacy_string, legacy_u64, legacy_viewer_links};
use newvolim_protocol::{
    BuildCollectionJob, BuildCollectionJobPayload, BuildPyramidJob, BuiltinJobDefinition,
    CountRange, DatasetCardinality, JobBatchMode, JobDefinition as TypedJobDefinition,
    JobInputContract, JobManifest, JobOutputContract, JobResultDocument, OutputTopology,
    PublicationMode, RenderMovieJob,
};
use serde_json::{json, Value};

use super::{
    contract_result, dataset_input_contract, decode_job_payload, descriptor, push_owned,
    ArtifactCallback, ContractCallback, EnvironmentCallback, ResultDecoderCallback,
    ServerJobDefinition, ValidationCallback,
};

#[cfg(feature = "job-collection")]
impl ServerJobDefinition for BuildCollectionJob {
    fn execute_external(
        context: &crate::jobs::execution_contract::RunnerContext<'_>,
        payload: Self::Payload,
    ) -> Result<(), String> {
        crate::jobs::runner::execute_build_collection(context, payload)
    }
    const DESCRIPTOR: JobDefinitionDescriptor = descriptor!(
        BuildCollection,
        2,
        "Build cross-dataset analysis",
        "Materialize selected object tables and compute or import a PCA/UMAP embedding into a portable cross-dataset analysis collection.",
        true,
        Batch,
        Always,
        Default,
        None,
        &[],
        true,
        true,
        true,
        ".rozt-analysis",
        Empty,
        None,
        None,
        false
    );
    const VALIDATE: ValidationCallback = validate_collection;
    const CONTRACTS: ContractCallback = collection_contracts;
    const DECODE_RESULT: ResultDecoderCallback = decode_collection;
    const ENVIRONMENT: EnvironmentCallback = collection_definition_environment;
    const CATALOG_ADVERTISED: bool = false;
    const RESOLUTION: super::model::JobResolutionCallbacks =
        super::resolution::COLLECTION_RESOLUTION;
}

#[cfg(feature = "job-movie")]
impl ServerJobDefinition for RenderMovieJob {
    fn execute_external(
        _: &crate::jobs::execution_contract::RunnerContext<'_>,
        _: Self::Payload,
    ) -> Result<(), String> {
        Err("movie.render is embedded-only".into())
    }
    const DESCRIPTOR: JobDefinitionDescriptor = descriptor!(
        RenderMovie,
        1,
        "Render movie",
        "Render a frozen movie project and atomically publish its video or frame sequence.",
        false,
        Embedded,
        Always,
        EmbeddedShort,
        None,
        &[],
        true,
        false,
        false,
        ".zarr",
        CloneInput,
        None,
        None,
        false
    );
    const VALIDATE: ValidationCallback = validate_movie;
    const ARTIFACTS: ArtifactCallback = movie_artifacts;
    const DECODE_RESULT: ResultDecoderCallback = decode_movie;
    const EXECUTE_EMBEDDED: Option<EmbeddedExecution> = Some(execute_movie);
    const CATALOG_ADVERTISED: bool = false;
    const RESOLUTION: super::model::JobResolutionCallbacks = super::resolution::MOVIE_RESOLUTION;
}

#[cfg(feature = "job-pyramid")]
impl ServerJobDefinition for BuildPyramidJob {
    fn execute_external(
        context: &crate::jobs::execution_contract::RunnerContext<'_>,
        payload: Self::Payload,
    ) -> Result<(), String> {
        crate::jobs::runner::execute_build_pyramid(context, payload)
    }
    const DESCRIPTOR: JobDefinitionDescriptor = descriptor!(
        BuildPyramid,
        1,
        "Build image pyramid",
        "Append coarser intensity levels with renderable (unsharded, page-sized) chunks to the dataset image; existing levels are not modified.",
        true,
        Batch,
        Always,
        Default,
        None,
        &["image"],
        true,
        true,
        true,
        ".zarr",
        CloneInput,
        None,
        None,
        false
    );
    const VALIDATE: ValidationCallback = validate_pyramid;
    const CONTRACTS: ContractCallback = pyramid_contracts;
    const ARTIFACTS: ArtifactCallback = pyramid_artifacts;
    const DECODE_RESULT: ResultDecoderCallback = decode_pyramid;
}

pub(super) fn execute_movie<'a>(
    runtime: &'a dyn EmbeddedExecutionPort,
    id: &'a str,
    input: &'a ResolvedJobInput,
) -> EmbeddedExecutionFuture<'a> {
    runtime.run_embedded_movie(id, input)
}

pub(super) fn collection_definition_environment(
    _runtime: &DefinitionRuntime<'_>,
    _manifest: &JobManifest,
    input: &ResolvedJobInput,
    environment: &mut Vec<(OsString, OsString)>,
) -> Result<(), String> {
    environment.push((
        "ROZT_ADDITIONAL_INPUT_ROOTS".into(),
        serde_json::to_string(&input.additional_input_roots)
            .map_err(|error| format!("serialize collection inputs: {error}"))?
            .into(),
    ));
    Ok(())
}

pub(super) fn collection_contracts(
    d: JobDefinitionDescriptor,
) -> Result<(JobInputContract, JobOutputContract, JobBatchMode), String> {
    contract_result(
        d,
        dataset_input_contract(
            DatasetCardinality::Reduce {
                inputs: CountRange {
                    minimum: 1,
                    maximum: None,
                },
            },
            false,
            false,
        ),
        OutputTopology::Collection,
        PublicationMode::AtomicRename,
        JobBatchMode::Reduce,
    )
}

pub(super) fn pyramid_contracts(
    d: JobDefinitionDescriptor,
) -> Result<(JobInputContract, JobOutputContract, JobBatchMode), String> {
    contract_result(
        d,
        dataset_input_contract(
            DatasetCardinality::MapEach {
                selection: CountRange {
                    minimum: 1,
                    maximum: None,
                },
            },
            true,
            false,
        ),
        OutputTopology::MutateInput {
            namespaces: d
                .mutation
                .in_place_namespaces
                .iter()
                .map(|v| (*v).into())
                .collect(),
        },
        PublicationMode::InPlace,
        JobBatchMode::MapEach,
    )
}

pub(super) fn pyramid_artifacts(m: &JobManifest) -> Result<OwnedArtifactInventory, String> {
    push_owned(m, vec![OwnedArtifact::PyramidLevelsAttempt])
}

pub(super) fn movie_artifacts(m: &JobManifest) -> Result<OwnedArtifactInventory, String> {
    push_owned(
        m,
        vec![OwnedArtifact::JobDirectory {
            relative_path: "artifacts".into(),
        }],
    )
}

pub(super) fn decode_collection(value: Value) -> Result<JobResultDocument, String> {
    Ok(JobResultDocument::AnalysisCollection {
        collection_id: legacy_string(&value, "collectionId").unwrap_or_default(),
        observations: legacy_u64(&value, "observations").unwrap_or(0),
        viewer_links: legacy_viewer_links(&value)?,
    })
}

pub(super) fn decode_pyramid(value: Value) -> Result<JobResultDocument, String> {
    Ok(JobResultDocument::Pyramid {
        added_levels: value
            .get("addedLevels")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_u64)
            .map(|level| {
                u32::try_from(level)
                    .map_err(|_| "pyramid level exceeds the wire contract".to_owned())
            })
            .collect::<Result<Vec<_>, String>>()?,
        levels: legacy_u64(&value, "levels").unwrap_or(0),
        image_group: legacy_string(&value, "imageGroup").unwrap_or_default(),
        layout: legacy_string(&value, "layout").unwrap_or_else(|| {
            value
                .get("layout")
                .map(Value::to_string)
                .unwrap_or_default()
        }),
        uncompressed_bytes: legacy_u64(&value, "uncompressedBytes").unwrap_or(0),
    })
}

pub(super) fn decode_movie(value: Value) -> Result<JobResultDocument, String> {
    Ok(JobResultDocument::Movie {
        movie_project_id: legacy_string(&value, "movieProjectId").unwrap_or_default(),
        movie_project_revision: legacy_u64(&value, "movieProjectRevision").unwrap_or(0),
        frames: legacy_u64(&value, "frames").unwrap_or(0),
        artifact: legacy_string(&value, "artifact").unwrap_or_default(),
        manifest: legacy_string(&value, "manifest").unwrap_or_default(),
        poster: legacy_string(&value, "poster").unwrap_or_default(),
    })
}

pub(super) fn validate_pyramid(value: Value) -> Result<Value, String> {
    let value = if value.is_null() { json!({}) } else { value };
    let payload = decode_job_payload::<BuildPyramidJob>(BuildPyramidJob::KIND.id(), value)?;
    crate::pyramid_job::validate_payload(&payload)?;
    serde_json::to_value(payload).map_err(|error| error.to_string())
}

pub(super) fn validate_movie(value: Value) -> Result<Value, String> {
    let payload = decode_job_payload::<RenderMovieJob>(RenderMovieJob::KIND.id(), value)?;
    let project = payload
        .project
        .as_ref()
        .ok_or("movie payload was not hydrated from the server project store")?;
    project.validate().map_err(|error| error.to_string())?;
    if project.id != payload.project_id
        || project.revision != payload.project_revision
        || payload.filename.trim().is_empty()
        || payload.filename.starts_with('.')
        || payload.filename.contains('/')
        || payload.filename.contains('\\')
        || payload.settings.width == 0
        || payload.settings.height == 0
        || payload.settings.width > 8192
        || payload.settings.height > 8192
        || payload.settings.frames_per_second == 0
        || payload.settings.frames_per_second > 240
        || project.default_render.frame_count(project.duration_seconds) > 1_000_000
    {
        return Err("invalid movie project, output name, dimensions, or frame rate".into());
    }
    serde_json::to_value(payload).map_err(|error| error.to_string())
}

pub(super) fn validate_collection(value: Value) -> Result<Value, String> {
    let definition = BuildCollectionJob::KIND.id();
    let payload = decode_job_payload::<BuildCollectionJob>(definition, value)?;
    validate_collection_payload(definition, payload)
}

fn validate_collection_payload(
    definition: &str,
    payload: BuildCollectionJobPayload,
) -> Result<Value, String> {
    let safe = |value: &str| {
        !value.trim().is_empty()
            && !value.starts_with('.')
            && !value.contains('/')
            && !value.contains('\\')
    };
    let coordinate_names = [
        Some(payload.embedding.x_column.as_str()),
        Some(payload.embedding.y_column.as_str()),
        payload.embedding.z_column.as_deref(),
    ]
    .into_iter()
    .flatten()
    .chain(
        payload
            .embedding
            .additional_columns
            .iter()
            .map(String::as_str),
    )
    .collect::<Vec<_>>();
    let embedding_valid = match &payload.embedding.computation {
        newvolim_protocol::CollectionEmbeddingComputation::ExistingColumns => true,
        newvolim_protocol::CollectionEmbeddingComputation::Pca { feature_columns } => {
            feature_columns.len() >= coordinate_names.len()
                && feature_columns.iter().all(|column| safe(column))
        }
        newvolim_protocol::CollectionEmbeddingComputation::Umap {
            feature_columns,
            n_neighbors,
            min_dist,
            spread,
            epochs,
            pca_dimensions,
            ..
        } => {
            feature_columns.len() >= coordinate_names.len()
                && feature_columns.iter().all(|column| safe(column))
                && *n_neighbors >= 2
                && min_dist.is_finite()
                && spread.is_finite()
                && *min_dist >= 0.0
                && *spread > 0.0
                && *min_dist <= *spread
                && epochs.is_none_or(|epochs| epochs > 0)
                && u64::from(*pca_dimensions) >= coordinate_names.len() as u64
        }
    };
    if !safe(&payload.collection_id.0)
        || payload.display_name.trim().is_empty()
        || payload.sources.is_empty()
        || !(2..=64).contains(&coordinate_names.len())
        || coordinate_names
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len()
            != coordinate_names.len()
        || coordinate_names.iter().any(|name| !safe(name))
        || payload.sources.iter().any(|source| {
            !safe(&source.dataset_id.0)
                || !safe(&source.table_id.0)
                || source.identity_domain.0.trim().is_empty()
                || source
                    .radius_column
                    .as_deref()
                    .is_some_and(|column| !safe(column))
                || source.fallback_radius <= 0.0
                || !source.fallback_radius.is_finite()
                || source
                    .resolved_revision
                    .as_deref()
                    .is_none_or(str::is_empty)
        })
        || !safe(&payload.embedding.id.0)
        || payload.embedding.display_name.trim().is_empty()
        || coordinate_names.iter().any(|name| !safe(name))
        || coordinate_names
            .iter()
            .enumerate()
            .any(|(index, name)| coordinate_names[..index].contains(name))
        || !embedding_valid
    {
        return Err(format!(
            "invalid {definition} identifiers, sources, or embedding"
        ));
    }
    serde_json::to_value(payload).map_err(|error| error.to_string())
}
