use std::{
    collections::{BTreeMap, HashMap},
    env, fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Command,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use arrow_array::{ArrayRef, Float64Array, RecordBatch, UInt32Array, UInt64Array};
use arrow_schema::{DataType as ArrowDataType, Field as ArrowField, Schema as ArrowSchema};

use blockflow::model_registry::{
    AnnotationClass, ClassRole, Dimensionality, LabelSchema, ModelArtifact, ModelBundleManifest,
    ModelCapabilities, ModelRegistry, PromptCapability, TaskKind, TrainingLineage, TrainingScope,
    MODEL_BUNDLE_SCHEMA_VERSION,
};
use blockflow::model_training::{
    AnnotationSample, AnnotationSnapshotManifest, ClassEvaluationMetrics, DataSplit,
    EvaluationReport, ImageSourceRevision, NativeTrainerOptions, TrainingDevice, TrainingRecipe,
    ANNOTATION_SNAPSHOT_SCHEMA_VERSION, EVALUATION_REPORT_SCHEMA_VERSION,
    TRAINING_RECIPE_SCHEMA_VERSION,
};
use blockflow::sam::{
    AutomaticGenerator, AutomaticInstance, BoxPrompt, PointPrompt, PromptSet, Sam2Variant,
};
use blockflow::sam_training::{
    simulate_point_prompts, NativeSamDecoderExample, NativeSamDecoderTrainingSession,
    NativeSamEncodedImage, Sam1DecoderTrainingSession, Sam2DecoderLossConfig,
    Sam2DecoderTrainingSession, Sam2TrainingCheckpointMetadata, Sam2TrainingDevice,
};
use blockflow_embedding::{DenseFeatures, EmbeddingResult, UmapOptions};
use newvolim_portable::{
    routes::{portable_xy_crop_rgba, rgba_over_black_rgb},
    session::{DatasetPixels, LocalSession},
};
use newvolim_protocol::{
    AnnotationDataSplit, AnnotationSnapshot, BuildCollectionJobPayload, BuildPyramidJobPayload,
    CellposeJobPayload, CollectionColumn, CollectionColumnRole, CollectionColumnType,
    CollectionEmbedding, CollectionEmbeddingComputation, CollectionEmbeddingDiagnostics,
    CollectionManifest, CollectionProvenance, CollectionSource, InspectDatasetJobPayload,
    JobArtifactKind, JobManifest, MeasureLabelsJobPayload, RegisterMergeJobPayload,
    SamWholeImageJobPayload, SamWorkAreaImageRecipe, StardistJobPayload, TrainSamDecoderJobPayload,
};
use newvolim_scene::ChannelState;
use ngff_object_table::{
    ColumnRole, ColumnSpec, CoordinateColumn, DType, SpatialIndexSpec, TableSpec, TableWriter,
};
use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::{inspect_job, job_definition_catalog, job_review, pyramid_job};

const TRAINING_CHECKPOINT_POINTER_SCHEMA_VERSION: u32 = 1;

#[derive(serde::Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TrainingCheckpointPointer {
    schema_version: u32,
    completed_epochs: u32,
    resume_key: String,
}

pub fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let manifest_path = env::var_os("ROZT_JOB_MANIFEST")
        .map(PathBuf::from)
        .ok_or("ROZT_JOB_MANIFEST is not set")?;
    let input_root = env::var_os("ROZT_INPUT_DATASET_ROOT")
        .map(PathBuf::from)
        .ok_or("ROZT_INPUT_DATASET_ROOT is not set")?;
    let progress_path = env::var_os("JOBMAN_PROGRESS_FILE")
        .map(PathBuf::from)
        .ok_or("JOBMAN_PROGRESS_FILE is not set")?;
    let job_dir = manifest_path
        .parent()
        .ok_or("job manifest has no parent directory")?;
    let manifest: JobManifest = serde_json::from_slice(
        &fs::read(&manifest_path)
            .map_err(|error| format!("read {}: {error}", manifest_path.display()))?,
    )
    .map_err(|error| format!("parse {}: {error}", manifest_path.display()))?;
    validate_compute_environment(&manifest)?;
    validate_artifact(&manifest)?;

    let definition = job_definition_catalog::definition(&manifest.definition_id)?;
    if !job_definition_catalog::accepts_persisted_version(definition, manifest.definition_version) {
        return Err(format!(
            "runner definition {} version {} differs from registered version {}",
            manifest.definition_id, manifest.definition_version, definition.version
        ));
    }
    let context = RunnerContext {
        job_dir,
        progress_path: &progress_path,
        manifest: &manifest,
        input_root: &input_root,
    };
    definition.external_execution.ok_or_else(|| {
        format!(
            "definition {} is registered as embedded-only and cannot run in rozt-job-runner",
            manifest.definition_id
        )
    })?(&context)
}

pub struct RunnerContext<'a> {
    job_dir: &'a Path,
    progress_path: &'a Path,
    manifest: &'a JobManifest,
    input_root: &'a Path,
}

pub(crate) fn execute_definition<D: crate::job_store::ServerJobDefinition>(
    context: &RunnerContext<'_>,
) -> Result<(), String> {
    let payload: D::Payload = serde_json::from_value(context.manifest.payload.clone())
        .map_err(|error| format!("stored {} payload is invalid: {error}", D::KIND.id()))?;
    D::execute_external(context, payload)
}

pub(crate) fn execute_inspect(
    context: &RunnerContext<'_>,
    payload: InspectDatasetJobPayload,
) -> Result<(), String> {
    let cancelled = || false;
    let scan = inspect_job::run(
        inspect_job::JobContext {
            job_dir: context.job_dir,
            progress_path: context.progress_path,
            manifest: context.manifest,
            input_root: context.input_root,
            maximum_memory_per_node: context.manifest.resources.maximum_memory_per_node,
            cancelled: &cancelled,
        },
        payload,
    )?;
    println!(
        "dataset={}\nfiles={}\nbytes={}\nmaximum_memory_per_node={}",
        context.input_root.display(),
        scan.files,
        scan.bytes,
        context.manifest.resources.maximum_memory_per_node
    );
    Ok(())
}

pub(crate) fn execute_sam_whole_image(
    context: &RunnerContext<'_>,
    payload: SamWholeImageJobPayload,
) -> Result<(), String> {
    let checkpoint = env::var_os("ROZT_SAM_CHECKPOINT")
        .map(PathBuf::from)
        .ok_or("ROZT_SAM_CHECKPOINT is not set")?;
    run_whole_image_sam(
        context.job_dir,
        context.progress_path,
        context.manifest,
        context.input_root,
        &checkpoint,
        payload,
    )
}

pub(crate) fn execute_train_sam_decoder(
    context: &RunnerContext<'_>,
    payload: TrainSamDecoderJobPayload,
) -> Result<(), String> {
    let checkpoint_variable = match payload.base_model_family.as_deref() {
        Some("sam1-vit") => "ROZT_SAM1_CHECKPOINT",
        Some("sam2.1-hiera") => "ROZT_SAM_CHECKPOINT",
        Some("sam2.1-hiera-small") => "ROZT_SAM2_SMALL_CHECKPOINT",
        Some("sam2.1-hiera-base-plus") => "ROZT_SAM2_BASE_PLUS_CHECKPOINT",
        Some("sam2.1-hiera-large") => "ROZT_SAM2_LARGE_CHECKPOINT",
        _ => return Err("native SAM training payload has an unsupported family".into()),
    };
    let checkpoint = env::var_os(checkpoint_variable)
        .map(PathBuf::from)
        .ok_or_else(|| format!("{checkpoint_variable} is not set"))?;
    run_train_sam_decoder(
        context.job_dir,
        context.progress_path,
        context.manifest,
        context.input_root,
        &checkpoint,
        payload,
    )
}

pub(crate) fn execute_build_pyramid(
    context: &RunnerContext<'_>,
    payload: BuildPyramidJobPayload,
) -> Result<(), String> {
    run_build_pyramid(
        context.job_dir,
        context.progress_path,
        context.manifest,
        context.input_root,
        payload,
    )
}

pub(crate) fn execute_measure_labels(
    context: &RunnerContext<'_>,
    payload: MeasureLabelsJobPayload,
) -> Result<(), String> {
    run_label_measurement(
        context.job_dir,
        context.progress_path,
        context.manifest,
        context.input_root,
        payload,
    )
}

pub(crate) fn execute_cellpose(
    context: &RunnerContext<'_>,
    payload: CellposeJobPayload,
) -> Result<(), String> {
    run_model_executable(
        context.job_dir,
        context.progress_path,
        context.manifest,
        context.input_root,
        ModelInvocation::Cellpose(payload),
    )
}

pub(crate) fn execute_stardist(
    context: &RunnerContext<'_>,
    payload: StardistJobPayload,
) -> Result<(), String> {
    run_model_executable(
        context.job_dir,
        context.progress_path,
        context.manifest,
        context.input_root,
        ModelInvocation::Stardist(payload),
    )
}

pub(crate) fn execute_bead_layer_distance(
    context: &RunnerContext<'_>,
    payload: rozt_bead_job::Payload,
) -> Result<(), String> {
    let implementation = context
        .manifest
        .implementation_artifact
        .as_ref()
        .ok_or("bead job has no implementation artifact")?;
    let bead_manifest = rozt_bead_job::Manifest {
        schema_version: context.manifest.schema_version,
        id: context.manifest.id.clone(),
        definition_id: context.manifest.definition_id.clone(),
        definition_version: context.manifest.definition_version,
        payload_version: context.manifest.payload_version,
        input_dataset: context.manifest.input_dataset.0.clone(),
        payload,
        output: serde_json::to_value(&context.manifest.output)
            .map_err(|error| format!("serialize bead output contract: {error}"))?,
        resources: rozt_bead_job::Resources {
            cpus_per_node: context.manifest.resources.cpus_per_node,
            maximum_memory_per_node: context.manifest.resources.maximum_memory_per_node,
        },
        implementation_artifact: rozt_bead_job::Artifact {
            kind: match implementation.kind {
                JobArtifactKind::CompiledIn => "compiledIn",
                JobArtifactKind::Executable => "executable",
                JobArtifactKind::Model => "model",
            }
            .into(),
            identity: implementation.identity.clone(),
            sha256: implementation.sha256.clone(),
        },
    };
    let executable = env::var_os("ROZT_BEAD_EXECUTABLE")
        .map(PathBuf::from)
        .ok_or("ROZT_BEAD_EXECUTABLE is not set")?;
    let source_root = env::var_os("ROZT_SOURCE_DATASET_ROOT")
        .map(PathBuf::from)
        .ok_or("ROZT_SOURCE_DATASET_ROOT is not set")?;
    rozt_bead_job::run(
        &bead_manifest,
        &rozt_bead_job::Context {
            job_directory: context.job_dir,
            source_dataset: &source_root,
            staging_overlay: context.input_root,
            progress_file: context.progress_path,
            executable: &executable,
        },
    )?;
    let artifacts = context.job_dir.join("artifacts");
    fs::create_dir_all(&artifacts).map_err(|error| error.to_string())?;
    for name in [
        "beads.csv",
        "distance_summary.csv",
        "large_af488_objects.csv",
        "qc_xz.png",
        "qc_xz_objects.png",
        "job-provenance.json",
    ] {
        fs::copy(
            context
                .input_root
                .join(rozt_bead_job::REPORT_DIRECTORY)
                .join(name),
            artifacts.join(name),
        )
        .map_err(|error| format!("retain bead report {name}: {error}"))?;
    }
    Ok(())
}

pub(crate) fn execute_register_merge(
    context: &RunnerContext<'_>,
    payload: RegisterMergeJobPayload,
) -> Result<(), String> {
    run_register_merge(
        context.job_dir,
        context.manifest,
        context.input_root,
        payload,
    )
}

pub(crate) fn execute_build_collection(
    context: &RunnerContext<'_>,
    payload: BuildCollectionJobPayload,
) -> Result<(), String> {
    run_build_collection(
        context.job_dir,
        context.progress_path,
        context.manifest,
        context.input_root,
        payload,
    )
}

struct ComputedCollectionEmbedding {
    result: EmbeddingResult,
    algorithm: String,
    parameters: serde_json::Value,
    random_seed: Option<u64>,
}

fn compute_collection_embedding(
    payload: &BuildCollectionJobPayload,
    source_roots: &[PathBuf],
) -> Result<Option<ComputedCollectionEmbedding>, String> {
    let feature_columns = payload.embedding.computation.feature_columns();
    if feature_columns.is_empty() {
        return Ok(None);
    }
    let dimensions = 2
        + usize::from(payload.embedding.z_column.is_some())
        + payload.embedding.additional_columns.len();
    let mut row_count = 0_usize;
    for (source, root) in payload.sources.iter().zip(source_roots) {
        let reader =
            ngff_object_table::TableReader::open(&root.join("tables").join(&source.table_id.0))
                .map_err(|error| error.to_string())?;
        row_count = row_count
            .checked_add(
                usize::try_from(reader.spec().row_count)
                    .map_err(|_| "object table is too large for this worker")?,
            )
            .ok_or("collection row count overflow")?;
    }
    let capacity = row_count
        .checked_mul(feature_columns.len())
        .ok_or("feature matrix size overflow")?;
    let mut values = Vec::with_capacity(capacity);
    for (source, root) in payload.sources.iter().zip(source_roots) {
        let reader =
            ngff_object_table::TableReader::open(&root.join("tables").join(&source.table_id.0))
                .map_err(|error| error.to_string())?;
        for start in (0..reader.spec().row_count).step_by(65_536) {
            let end = (start + 65_536).min(reader.spec().row_count);
            let columns = feature_columns
                .iter()
                .map(|column| read_table_f64(&reader, column, start..end))
                .collect::<Result<Vec<_>, _>>()?;
            let batch_rows = usize::try_from(end - start)
                .map_err(|_| "feature batch is too large for this worker")?;
            for row in 0..batch_rows {
                for (column_index, column) in columns.iter().enumerate() {
                    let value = column[row];
                    if !value.is_finite() || value < -(f32::MAX as f64) || value > f32::MAX as f64 {
                        return Err(format!(
                            "non-finite or out-of-range feature in {}/{} row {} column {:?}",
                            source.dataset_id.0,
                            source.table_id.0,
                            start + row as u64,
                            feature_columns[column_index]
                        ));
                    }
                    values.push(value as f32);
                }
            }
        }
    }
    let features = DenseFeatures::new(row_count, feature_columns.len(), values)?;
    let computed = match &payload.embedding.computation {
        CollectionEmbeddingComputation::ExistingColumns => return Ok(None),
        CollectionEmbeddingComputation::Pca { .. } => {
            let result = blockflow_embedding::pca(&features, dimensions)?;
            let parameters = json!({
                "featureColumns": feature_columns,
                "standardization": "zScoreSampleVariance",
                "means": &result.preprocessing.means,
                "scales": &result.preprocessing.scales,
                "constantColumns": &result.preprocessing.constant_columns,
                "explainedVarianceRatio": &result.explained_variance_ratio,
                "implementation": "blockflow-embedding"
            });
            ComputedCollectionEmbedding {
                result,
                algorithm: "pca".into(),
                parameters,
                random_seed: None,
            }
        }
        CollectionEmbeddingComputation::Umap {
            n_neighbors,
            min_dist,
            spread,
            epochs,
            pca_dimensions,
            initialization_seed,
            ..
        } => {
            let options = UmapOptions {
                dimensions,
                n_neighbors: *n_neighbors,
                min_dist: *min_dist,
                spread: *spread,
                epochs: *epochs,
                pca_dimensions: *pca_dimensions,
                initialization_seed: *initialization_seed,
            };
            let result = blockflow_embedding::umap(&features, &options)?;
            let parameters = json!({
                "featureColumns": feature_columns,
                "standardization": "zScoreSampleVariance",
                "means": &result.preprocessing.means,
                "scales": &result.preprocessing.scales,
                "constantColumns": &result.preprocessing.constant_columns,
                "pcaExplainedVarianceRatio": &result.explained_variance_ratio,
                "nNeighbors": n_neighbors,
                "minDist": min_dist,
                "spread": spread,
                "epochs": epochs,
                "pcaDimensions": pca_dimensions,
                "initializationSeed": initialization_seed,
                "neighborSearch": "hnsw-rs",
                "implementation": "umap-rs"
            });
            ComputedCollectionEmbedding {
                result,
                algorithm: "umap".into(),
                parameters,
                // umap-rs uses internal thread-local randomness for negative
                // sampling, so this seed describes PCA initialization only.
                random_seed: None,
            }
        }
    };
    Ok(Some(computed))
}

fn run_build_collection(
    job_dir: &Path,
    progress_path: &Path,
    manifest: &JobManifest,
    output_root: &Path,
    payload: BuildCollectionJobPayload,
) -> Result<(), String> {
    use parquet::{
        arrow::ArrowWriter,
        basic::{Compression, ZstdLevel},
        file::properties::WriterProperties,
    };
    use std::sync::Arc;

    let source_roots: Vec<PathBuf> = serde_json::from_str(
        &env::var("ROZT_ADDITIONAL_INPUT_ROOTS")
            .map_err(|_| "ROZT_ADDITIONAL_INPUT_ROOTS is not set")?,
    )
    .map_err(|error| format!("parse resolved collection inputs: {error}"))?;
    if source_roots.len() != payload.sources.len() {
        return Err("resolved collection roots do not match its source list".into());
    }
    let artifact_plan = blockflow::analysis_artifact::AnalysisArtifactPlan::new(
        output_root,
        payload
            .sources
            .iter()
            .map(|source| source.dataset_id.0.clone()),
    )
    .map_err(|error| error.to_string())?;
    artifact_plan.prepare().map_err(|error| error.to_string())?;
    let mut value_columns = payload.measurement_columns.clone();
    for column in [
        Some(payload.embedding.x_column.clone()),
        Some(payload.embedding.y_column.clone()),
        payload.embedding.z_column.clone(),
    ]
    .into_iter()
    .flatten()
    .chain(payload.embedding.additional_columns.iter().cloned())
    {
        if !value_columns.contains(&column) {
            value_columns.push(column);
        }
    }
    let mut arrow_fields = vec![
        ArrowField::new("object_id", ArrowDataType::UInt64, false),
        ArrowField::new("timepoint", ArrowDataType::UInt32, true),
    ];
    for name in [
        "centroid_x",
        "centroid_y",
        "centroid_z",
        "bounds_min_x",
        "bounds_min_y",
        "bounds_min_z",
        "bounds_max_x",
        "bounds_max_y",
        "bounds_max_z",
    ] {
        arrow_fields.push(ArrowField::new(name, ArrowDataType::Float64, false));
    }
    arrow_fields.extend(
        value_columns
            .iter()
            .map(|name| ArrowField::new(name, ArrowDataType::Float64, false)),
    );
    let arrow_schema = Arc::new(ArrowSchema::new(arrow_fields));
    let computes_embedding = !matches!(
        &payload.embedding.computation,
        CollectionEmbeddingComputation::ExistingColumns
    );
    let task_offset = usize::from(computes_embedding);
    let task_count = payload.sources.len() + task_offset;
    let mut progress = blockflow_progress::StreamWriter::create(
        progress_path,
        json!({
            "type":"run_started","schema":blockflow_progress::SCHEMA,
            "version":blockflow_progress::VERSION,"level":"blocks","run":manifest.id,
            "t_unix_ms":now_ms(),"strategy":"collection-embedding-and-partitions",
            "volume":[task_count,1,1],"tasks":task_count,
            "phases":[{"phase":0,"grid":[task_count,1,1],
                "blocks":task_count,"ops":[{"slot":0,"name":"Compute embedding or materialize observation partition"}]}]
        }),
    )
    .map_err(|error| error.to_string())?;
    let mut sequence = 0_u64;
    let computed_embedding = if computes_embedding {
        sequence += 1;
        progress
            .event(
                json!({"type":"task_admitted","phase":0,"index":[0,0,0]}),
                sequence,
            )
            .map_err(|error| error.to_string())?;
        let computed = compute_collection_embedding(&payload, &source_roots)?;
        sequence += 1;
        progress
            .event(
                json!({"type":"task_completed","phase":0,"index":[0,0,0]}),
                sequence,
            )
            .map_err(|error| error.to_string())?;
        computed
    } else {
        None
    };
    let mut source_manifests = Vec::with_capacity(payload.sources.len());
    let mut total_rows = 0_u64;
    let mut global_row_offset = 0_usize;
    let coordinate_columns = [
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
    for (source_index, (source, source_root)) in
        payload.sources.iter().zip(&source_roots).enumerate()
    {
        sequence += 1;
        progress
            .event(
                json!({"type":"task_admitted","phase":0,"index":[source_index + task_offset,0,0]}),
                sequence,
            )
            .map_err(|error| error.to_string())?;
        let table_root = source_root.join("tables").join(&source.table_id.0);
        let reader =
            ngff_object_table::TableReader::open(&table_root).map_err(|error| error.to_string())?;
        let relative = artifact_plan.partitions[source_index]
            .relative_path
            .to_string_lossy()
            .into_owned();
        let output = fs::File::create(
            artifact_plan
                .partition_path(source_index)
                .map_err(|error| error.to_string())?,
        )
        .map_err(|error| format!("create collection partition: {error}"))?;
        let properties = WriterProperties::builder()
            .set_compression(Compression::ZSTD(
                ZstdLevel::try_new(3).map_err(|error| error.to_string())?,
            ))
            .build();
        let mut writer = ArrowWriter::try_new(output, arrow_schema.clone(), Some(properties))
            .map_err(|error| error.to_string())?;
        let rows = reader.spec().row_count;
        total_rows = total_rows.saturating_add(rows);
        for start in (0..rows).step_by(65_536) {
            let end = (start + 65_536).min(rows);
            let ids = read_table_u64(&reader, &source.identity_column, start..end)?;
            let timepoints = match source.timepoint_column.as_deref() {
                Some(column) => read_table_u64(&reader, column, start..end)?
                    .into_iter()
                    .map(|value| {
                        u32::try_from(value)
                            .map(Some)
                            .map_err(|_| "timepoint exceeds u32".to_owned())
                    })
                    .collect::<Result<Vec<_>, _>>()?,
                None => vec![None; ids.len()],
            };
            let x = read_table_f64(&reader, &source.x_column, start..end)?;
            let y = read_table_f64(&reader, &source.y_column, start..end)?;
            let z = read_table_f64(&reader, &source.z_column, start..end)?;
            let bounds = if let Some(names) = &source.bounds_columns {
                [
                    read_table_f64(&reader, &names.min_x, start..end)?,
                    read_table_f64(&reader, &names.min_y, start..end)?,
                    read_table_f64(&reader, &names.min_z, start..end)?,
                    read_table_f64(&reader, &names.max_x, start..end)?,
                    read_table_f64(&reader, &names.max_y, start..end)?,
                    read_table_f64(&reader, &names.max_z, start..end)?,
                ]
            } else if let Some(radius_column) = &source.radius_column {
                let radii = read_table_f64(&reader, radius_column, start..end)?;
                for (offset, radius) in radii.iter().copied().enumerate() {
                    if !radius.is_finite() || radius <= 0.0 {
                        return Err(format!(
                            "source {} row {} has invalid radius {radius} in column {radius_column:?}",
                            source_index,
                            start + u64::try_from(offset).map_err(|_| "row offset overflow")?
                        ));
                    }
                }
                [
                    x.iter()
                        .zip(&radii)
                        .map(|(value, radius)| value - radius)
                        .collect(),
                    y.iter()
                        .zip(&radii)
                        .map(|(value, radius)| value - radius)
                        .collect(),
                    z.iter()
                        .zip(&radii)
                        .map(|(value, radius)| value - radius)
                        .collect(),
                    x.iter()
                        .zip(&radii)
                        .map(|(value, radius)| value + radius)
                        .collect(),
                    y.iter()
                        .zip(&radii)
                        .map(|(value, radius)| value + radius)
                        .collect(),
                    z.iter()
                        .zip(&radii)
                        .map(|(value, radius)| value + radius)
                        .collect(),
                ]
            } else {
                let radius = source.fallback_radius;
                [
                    x.iter().map(|value| value - radius).collect(),
                    y.iter().map(|value| value - radius).collect(),
                    z.iter().map(|value| value - radius).collect(),
                    x.iter().map(|value| value + radius).collect(),
                    y.iter().map(|value| value + radius).collect(),
                    z.iter().map(|value| value + radius).collect(),
                ]
            };
            let mut values = HashMap::new();
            for column in &value_columns {
                let coordinate = coordinate_columns.iter().position(|name| *name == column);
                let column_values = match (&computed_embedding, coordinate) {
                    (Some(computed), Some(dimension)) => {
                        let first = global_row_offset
                            + usize::try_from(start).map_err(|_| "row offset overflow")?;
                        let count =
                            usize::try_from(end - start).map_err(|_| "row batch size overflow")?;
                        (first..first + count)
                            .map(|row| {
                                f64::from(
                                    computed.result.coordinates
                                        [row * computed.result.dimensions + dimension],
                                )
                            })
                            .collect()
                    }
                    _ => read_table_f64(&reader, column, start..end)?,
                };
                values.insert(column.clone(), column_values);
            }
            let mut arrays: Vec<ArrayRef> = vec![
                Arc::new(UInt64Array::from(ids)),
                Arc::new(UInt32Array::from(timepoints)),
                Arc::new(Float64Array::from(x)),
                Arc::new(Float64Array::from(y)),
                Arc::new(Float64Array::from(z)),
            ];
            arrays.extend(
                bounds
                    .into_iter()
                    .map(|column| Arc::new(Float64Array::from(column)) as ArrayRef),
            );
            arrays.extend(value_columns.iter().map(|name| {
                Arc::new(Float64Array::from(values.remove(name).unwrap_or_default())) as ArrayRef
            }));
            let batch = RecordBatch::try_new(arrow_schema.clone(), arrays)
                .map_err(|error| error.to_string())?;
            writer.write(&batch).map_err(|error| error.to_string())?;
        }
        writer.close().map_err(|error| error.to_string())?;
        global_row_offset = global_row_offset
            .checked_add(usize::try_from(rows).map_err(|_| "row offset overflow")?)
            .ok_or("row offset overflow")?;
        source_manifests.push(CollectionSource {
            authority: Some(
                source
                    .resolved_authority
                    .clone()
                    .ok_or("collection source authority was not resolved")?,
            ),
            dataset_id: source.dataset_id.clone(),
            table_id: source.table_id.clone(),
            identity_domain: source.identity_domain.clone(),
            revision: source
                .resolved_revision
                .clone()
                .ok_or("collection source revision was not resolved")?,
            locator_space: source.locator_space,
            uri: None,
            observation_path: relative,
            image_metadata_revision: source.resolved_image_metadata_revision.clone(),
            image_metadata: source.resolved_image_metadata.clone(),
        });
        sequence += 1;
        progress
            .event(
                json!({"type":"task_completed","phase":0,"index":[source_index + task_offset,0,0]}),
                sequence,
            )
            .map_err(|error| error.to_string())?;
    }
    let mut columns = value_columns
        .iter()
        .map(|name| CollectionColumn {
            name: name.clone(),
            data_type: CollectionColumnType::Float,
            role: if coordinate_columns.contains(&name.as_str()) {
                CollectionColumnRole::EmbeddingCoordinate
            } else {
                CollectionColumnRole::Measurement
            },
            scope: newvolim_protocol::CollectionColumnScope::Observation,
            display_name: None,
            unit: None,
            nullable: false,
            categories: Vec::new(),
        })
        .collect::<Vec<_>>();
    let mut metadata_columns = std::collections::BTreeMap::<
        String,
        (
            CollectionColumnType,
            Option<String>,
            Option<String>,
            std::collections::BTreeSet<String>,
            bool,
        ),
    >::new();
    for source in &source_manifests {
        for (name, property) in &source.image_metadata {
            let (data_type, display_name, unit, category) = match property {
                newvolim_protocol::ImageMetadataProperty::Categorical {
                    value,
                    display_name,
                    unit,
                    ..
                } => (
                    CollectionColumnType::Categorical,
                    display_name.clone(),
                    unit.clone(),
                    Some(value.clone()),
                ),
                newvolim_protocol::ImageMetadataProperty::String {
                    display_name, unit, ..
                } => (
                    CollectionColumnType::String,
                    display_name.clone(),
                    unit.clone(),
                    None,
                ),
                newvolim_protocol::ImageMetadataProperty::Boolean {
                    value,
                    display_name,
                    unit,
                    ..
                } => (
                    CollectionColumnType::Boolean,
                    display_name.clone(),
                    unit.clone(),
                    Some(value.to_string()),
                ),
                newvolim_protocol::ImageMetadataProperty::Integer {
                    display_name, unit, ..
                } => (
                    CollectionColumnType::SignedInteger,
                    display_name.clone(),
                    unit.clone(),
                    None,
                ),
                newvolim_protocol::ImageMetadataProperty::Float {
                    display_name, unit, ..
                } => (
                    CollectionColumnType::Float,
                    display_name.clone(),
                    unit.clone(),
                    None,
                ),
            };
            let entry = metadata_columns.entry(name.clone()).or_insert_with(|| {
                (
                    data_type,
                    display_name.clone(),
                    unit.clone(),
                    Default::default(),
                    false,
                )
            });
            if entry.0 != data_type {
                return Err(format!("image metadata {name:?} has inconsistent types"));
            }
            if entry.2.is_some() && unit.is_some() && entry.2 != unit {
                return Err(format!("image metadata {name:?} has inconsistent units"));
            }
            if let Some(category) = category {
                entry.3.insert(category);
            }
        }
    }
    for (name, (data_type, display_name, unit, categories, _)) in metadata_columns {
        if columns.iter().any(|column| column.name == name) {
            return Err(format!(
                "image metadata column {name:?} collides with an observation column"
            ));
        }
        let nullable = source_manifests
            .iter()
            .any(|source| !source.image_metadata.contains_key(&name));
        columns.push(CollectionColumn {
            name,
            data_type,
            role: CollectionColumnRole::ImageMetadata,
            scope: newvolim_protocol::CollectionColumnScope::Dataset,
            display_name,
            unit,
            nullable,
            categories: categories.into_iter().collect(),
        });
    }
    let (
        embedding_algorithm,
        embedding_parameters,
        embedding_seed,
        embedding_diagnostics,
        normalization,
    ) = match &computed_embedding {
        Some(computed) => (
            Some(computed.algorithm.clone()),
            Some(computed.parameters.clone()),
            computed.random_seed,
            Some(CollectionEmbeddingDiagnostics {
                explained_variance_ratio: computed.result.explained_variance_ratio.clone(),
                preprocessing_only: computed.algorithm == "umap",
            }),
            Some(json!({
                "method": "zScoreSampleVariance",
                "means": &computed.result.preprocessing.means,
                "scales": &computed.result.preprocessing.scales,
                "constantColumns": &computed.result.preprocessing.constant_columns,
            })),
        ),
        None => (
            payload.embedding.algorithm.clone(),
            payload.embedding.parameters.clone(),
            payload.embedding.random_seed,
            None,
            None,
        ),
    };
    let collection = CollectionManifest {
        schema_version: newvolim_protocol::COLLECTION_MANIFEST_VERSION,
        id: payload.collection_id.clone(),
        display_name: payload.display_name,
        observation_count: total_rows,
        sources: source_manifests,
        columns,
        embeddings: vec![CollectionEmbedding {
            id: payload.embedding.id,
            display_name: payload.embedding.display_name,
            coordinate_columns: [
                Some(payload.embedding.x_column),
                Some(payload.embedding.y_column),
                payload.embedding.z_column,
            ]
            .into_iter()
            .flatten()
            .chain(payload.embedding.additional_columns)
            .collect(),
            algorithm: embedding_algorithm,
            parameters: embedding_parameters,
            random_seed: embedding_seed,
            diagnostics: embedding_diagnostics,
        }],
        display_recipes: payload.display_recipes,
        dataset_display_recipes: payload.dataset_display_recipes,
        vector_store: None,
        provenance: CollectionProvenance {
            producing_job_id: Some(manifest.id.clone()),
            feature_model_id: None,
            feature_model_revision: None,
            normalization,
            created_at_ms: now_ms(),
        },
    };
    collection.validate()?;
    artifact_plan
        .publish_manifest(&collection)
        .map_err(|error| error.to_string())?;
    write_json_atomic(
        &job_dir.join("result.json"),
        &json!({
            "kind":"analysisCollection",
            "collectionId":collection.id.0,
            "observations":collection.observation_count,
            "viewerLinks":[{"label":"Open analysis in ROZT","datasetId":"","collectionId":collection.id.0}],
            "provenance":{"jobId":manifest.id,"definition":manifest.definition_id}
        }),
    )?;
    write_json_atomic(
        &job_dir.join("launch/terminal.json"),
        &json!({"atMs":now_ms(),"outcome":"succeeded","exitCode":0}),
    )?;
    Ok(())
}

fn read_table_f64(
    reader: &ngff_object_table::TableReader,
    column: &str,
    range: std::ops::Range<u64>,
) -> Result<Vec<f64>, String> {
    use ngff_object_table::DType;
    let dtype = reader
        .spec()
        .columns
        .iter()
        .find(|candidate| candidate.name == column)
        .ok_or_else(|| format!("object table lacks column {column:?}"))?
        .dtype;
    macro_rules! convert {
        ($method:ident) => {
            reader
                .$method(column, range)
                .map(|values| values.into_iter().map(|value| value as f64).collect())
                .map_err(|error| error.to_string())
        };
    }
    match dtype {
        DType::U8 => convert!(read_u8),
        DType::U16 => convert!(read_u16),
        DType::U32 => convert!(read_u32),
        DType::U64 => convert!(read_u64),
        DType::I32 => convert!(read_i32),
        DType::I64 => convert!(read_i64),
        DType::F32 => convert!(read_f32),
        DType::F64 => reader
            .read_f64(column, range)
            .map_err(|error| error.to_string()),
    }
}

fn read_table_u64(
    reader: &ngff_object_table::TableReader,
    column: &str,
    range: std::ops::Range<u64>,
) -> Result<Vec<u64>, String> {
    use ngff_object_table::DType;
    let dtype = reader
        .spec()
        .columns
        .iter()
        .find(|candidate| candidate.name == column)
        .ok_or_else(|| format!("object table lacks column {column:?}"))?
        .dtype;
    let invalid = || format!("object identity column {column:?} is not an unsigned integer");
    match dtype {
        DType::U8 => reader
            .read_u8(column, range)
            .map(|values| values.into_iter().map(u64::from).collect()),
        DType::U16 => reader
            .read_u16(column, range)
            .map(|values| values.into_iter().map(u64::from).collect()),
        DType::U32 => reader
            .read_u32(column, range)
            .map(|values| values.into_iter().map(u64::from).collect()),
        DType::U64 => reader.read_u64(column, range),
        DType::I32 => reader.read_i32(column, range).and_then(|values| {
            values
                .into_iter()
                .map(|value| {
                    u64::try_from(value).map_err(|_| ngff_object_table::Error::Invalid(invalid()))
                })
                .collect()
        }),
        DType::I64 => reader.read_i64(column, range).and_then(|values| {
            values
                .into_iter()
                .map(|value| {
                    u64::try_from(value).map_err(|_| ngff_object_table::Error::Invalid(invalid()))
                })
                .collect()
        }),
        DType::F32 | DType::F64 => {
            return Err(invalid());
        }
    }
    .map_err(|error| error.to_string())
}

fn run_register_merge(
    job_dir: &Path,
    manifest: &JobManifest,
    staging_root: &Path,
    payload: RegisterMergeJobPayload,
) -> Result<(), String> {
    let executable = env::var_os("ROZT_REGISTRATION_EXECUTABLE")
        .map(PathBuf::from)
        .ok_or("ROZT_REGISTRATION_EXECUTABLE is not set")?;
    validate_executable_implementation(manifest, &executable)?;
    let additional: Vec<PathBuf> = serde_json::from_str(
        &env::var("ROZT_ADDITIONAL_INPUT_ROOTS")
            .map_err(|_| "ROZT_ADDITIONAL_INPUT_ROOTS is not set")?,
    )
    .map_err(|error| format!("parse resolved registration inputs: {error}"))?;
    if additional.len() != payload.moving_datasets.len() || additional.is_empty() {
        return Err("resolved registration inputs do not match the submitted dataset list".into());
    }
    let channel_indices = payload
        .resolved_channel_indices
        .as_ref()
        .filter(|indices| indices.len() == additional.len() + 1)
        .ok_or("registration payload has no validated per-dataset channel indices")?;
    let reference = env::var_os("ROZT_PRIMARY_INPUT_ROOT")
        .map(PathBuf::from)
        .ok_or("ROZT_PRIMARY_INPUT_ROOT is not set")?;
    let mut datasets = vec![reference];
    datasets.extend(additional);
    let registration_dir = job_dir.join("registration");
    fs::create_dir_all(&registration_dir).map_err(|error| error.to_string())?;
    let pair_files = (0..datasets.len() - 1)
        .map(|index| registration_dir.join(format!("pair-{index}.json")))
        .collect::<Vec<_>>();
    for (index, pair) in pair_files.iter().enumerate() {
        let square = |value: u32| format!("{value},{value}");
        let status = Command::new(&executable)
            .arg("register-grid")
            .arg("--fixed")
            .arg(&datasets[index])
            .arg("--moving")
            .arg(&datasets[index + 1])
            .arg("--level")
            .arg(payload.level.to_string())
            .arg("--channel")
            .arg(channel_indices[index].to_string())
            .arg("--window")
            .arg(square(payload.window))
            .arg("--step")
            .arg(square(payload.step))
            .arg("--max-shift")
            .arg(square(payload.maximum_shift))
            .arg("--bspline-grid")
            .arg(square(payload.bspline_grid))
            .arg("--bspline-lambda")
            .arg(payload.bspline_lambda.to_string())
            .arg("--work")
            .arg(registration_dir.join(format!("work-{index}")))
            .arg("--out")
            .arg(pair)
            .status()
            .map_err(|error| format!("launch registration: {error}"))?;
        if !status.success() {
            return Err(format!(
                "registration pair {} exited with {status}",
                index + 1
            ));
        }
    }
    let merged = job_dir.join("merged-output.ome.zarr");
    let mut command = Command::new(&executable);
    command.arg("merge-registered-zarrs").arg("--zarr");
    for dataset in &datasets {
        command.arg(dataset);
    }
    command.arg("--registration");
    for pair in &pair_files {
        command.arg(pair);
    }
    command
        .arg("--out-dir")
        .arg(&merged)
        .arg("--output")
        .arg("merged_registered")
        .arg("--chunk-size")
        .arg(payload.chunk_size.to_string());
    let status = command
        .status()
        .map_err(|error| format!("launch registered merge: {error}"))?;
    if !status.success() {
        return Err(format!("registered merge exited with {status}"));
    }
    for entry in fs::read_dir(&merged).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        fs::rename(entry.path(), staging_root.join(entry.file_name()))
            .map_err(|error| format!("stage merged output: {error}"))?;
    }
    fs::remove_dir(&merged).map_err(|error| error.to_string())?;
    write_json_atomic(
        &job_dir.join("result.json"),
        &json!({
            "kind":"registeredMerge", "referenceDataset":manifest.input_dataset,
            "movingDatasets":payload.moving_datasets, "registrationChannel":payload.registration_channel,
            "provenance":{"jobId":manifest.id,"definition":manifest.definition_id,"implementation":manifest.implementation_artifact}
        }),
    )?;
    write_json_atomic(
        &job_dir.join("launch/terminal.json"),
        &json!({"atMs":now_ms(),"outcome":"succeeded","exitCode":0}),
    )?;
    Ok(())
}

enum ModelInvocation {
    Cellpose(CellposeJobPayload),
    Stardist(StardistJobPayload),
}

struct ModelTargetLock(PathBuf);

impl Drop for ModelTargetLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

impl ModelInvocation {
    fn result_name(&self) -> &str {
        match self {
            Self::Cellpose(payload) => &payload.result_name,
            Self::Stardist(payload) => &payload.result_name,
        }
    }
}

fn run_model_executable(
    job_dir: &Path,
    _progress_path: &Path,
    manifest: &JobManifest,
    input_root: &Path,
    invocation: ModelInvocation,
) -> Result<(), String> {
    let executable = env::var_os("ROZT_MODEL_EXECUTABLE")
        .map(PathBuf::from)
        .ok_or("ROZT_MODEL_EXECUTABLE is not set")?;
    let model = env::var_os("ROZT_MODEL_PATH")
        .map(PathBuf::from)
        .ok_or("ROZT_MODEL_PATH is not set")?;
    let weights = env::var_os("ROZT_MODEL_WEIGHTS").map(PathBuf::from);
    validate_implementation_artifact(manifest, &executable, &model, weights.as_deref())?;
    let result_name = invocation.result_name().trim().to_owned();
    let labels_root = input_root.join("labels");
    fs::create_dir_all(&labels_root).map_err(|error| error.to_string())?;
    let lock = labels_root.join(format!(".{result_name}.rozt.lock"));
    let mut lock_file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock)
        .map_err(|error| format!("lock model result {result_name}: {error}"))?;
    serde_json::to_writer(&mut lock_file, &json!({"jobId":manifest.id}))
        .map_err(|error| error.to_string())?;
    lock_file.sync_all().map_err(|error| error.to_string())?;
    let _target_lock = ModelTargetLock(lock.clone());
    let metrics_path = job_dir.join("launch/model-runtime.json");

    let mut command = Command::new(&executable);
    command
        .env("ROZT_JOB_METRICS_FILE", &metrics_path)
        .arg("--zarr")
        .arg(input_root)
        .arg("--model")
        .arg(&model)
        .arg("--layer")
        .arg(&result_name)
        .arg("--workers")
        .arg(manifest.resources.cpus_per_node.max(1).to_string());
    match &invocation {
        ModelInvocation::Cellpose(payload) => {
            command
                .arg("--channel")
                .arg(payload.channel.to_string())
                .arg("--halo")
                .arg(payload.halo.to_string())
                .arg("--blocks")
                .arg(join_u32(&payload.blocks))
                .arg("--empty-below")
                .arg(payload.empty_below.to_string())
                .arg("--cellprob-threshold")
                .arg(payload.cellprob_threshold.to_string())
                .arg("--flow-threshold")
                .arg(payload.flow_threshold.to_string())
                .arg("--min-size")
                .arg(payload.minimum_size.to_string())
                .arg("--batch-size")
                .arg(payload.batch_size.to_string());
            if let Some(diameter) = payload.diameter {
                command.arg("--diameter").arg(diameter.to_string());
            }
        }
        ModelInvocation::Stardist(payload) => {
            command
                .arg("--channel")
                .arg(payload.channel.to_string())
                .arg("--halo")
                .arg(payload.halo.to_string())
                .arg("--blocks")
                .arg(join_u32(&payload.blocks))
                .arg("--empty-below")
                .arg(payload.empty_below.to_string())
                .arg("--low")
                .arg(payload.low.to_string())
                .arg("--high")
                .arg(payload.high.to_string());
            if let Some(weights) = &weights {
                command.arg("--weights").arg(weights);
            }
            if let Some(value) = payload.probability_threshold {
                command.arg("--prob-threshold").arg(value.to_string());
            }
            if let Some(value) = payload.nms_threshold {
                command.arg("--nms-threshold").arg(value.to_string());
            }
        }
    }
    let status = command
        .status()
        .map_err(|error| format!("launch model executable {}: {error}", executable.display()))?;
    if !status.success() {
        return Err(format!("model executable exited with {status}"));
    }
    let runtime_metrics = read_model_runtime_metrics(&metrics_path, &manifest.id)?;
    for output in [
        input_root.join("labels").join(&result_name),
        input_root.join("tables").join(&result_name),
    ] {
        if output.is_dir() {
            fs::write(
                output.join(".rozt-job-owner.json"),
                serde_json::to_vec(&json!({"jobId":manifest.id})).map_err(|e| e.to_string())?,
            )
            .map_err(|error| error.to_string())?;
        }
    }
    write_json_atomic(
        &job_dir.join("result.json"),
        &json!({"label":result_name,"table":result_name,"provenance":{
            "jobId":manifest.id,"definition":manifest.definition_id,
            "implementation":manifest.implementation_artifact,"model":manifest.model_artifact,
            "weights":manifest.weights_artifact,"profile":manifest.resources,
            "runtime":runtime_metrics,
            "inputDataset":manifest.input_dataset,"payload":manifest.payload}}),
    )?;
    write_json_atomic(
        &job_dir.join("launch/terminal.json"),
        &json!({"atMs":now_ms(),"outcome":"succeeded","exitCode":0}),
    )?;
    Ok(())
}

fn read_model_runtime_metrics(path: &Path, job_id: &str) -> Result<serde_json::Value, String> {
    let metrics: serde_json::Value = serde_json::from_slice(&fs::read(path).map_err(|error| {
        format!(
            "model executable did not publish runtime metrics {}: {error}",
            path.display()
        )
    })?)
    .map_err(|error| format!("parse model runtime metrics {}: {error}", path.display()))?;
    if metrics.get("schema").and_then(serde_json::Value::as_str) != Some("rozt.model-runtime/v1")
        || metrics.get("jobId").and_then(serde_json::Value::as_str) != Some(job_id)
    {
        return Err("model runtime metrics have the wrong schema or job identity".into());
    }
    Ok(metrics)
}

fn join_u32(values: &[u32]) -> String {
    values
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

fn run_label_measurement(
    job_dir: &Path,
    progress_path: &Path,
    manifest: &JobManifest,
    input_root: &Path,
    payload: MeasureLabelsJobPayload,
) -> Result<(), String> {
    let started = now_ms();
    let mut progress = blockflow_progress::StreamWriter::create(
        progress_path,
        json!({
            "type":"run_started","schema":blockflow_progress::SCHEMA,
            "version":blockflow_progress::VERSION,"level":"blocks","run":manifest.id,
            "t_unix_ms":started,"strategy":"label-measurement-local-process",
            "resources":manifest.resources,"volume":[1,1,1],"tasks":1,
            "phases":[{"phase":0,"grid":[1,1,1],"blocks":1,
                "ops":[{"slot":0,"name":"measure label objects"}]}]
        }),
    )
    .map_err(|error| error.to_string())?;
    progress
        .event(json!({"type":"task_admitted","phase":0,"index":[0,0,0]}), 1)
        .map_err(|error| error.to_string())?;
    let pyramid = blockflow::ome_zarr::OmeVolumePyramid::open(
        input_root,
        payload.channel as usize,
        payload.timepoint as usize,
    )
    .map_err(|error| error.to_string())?;
    let published = blockflow::label_publish::publish_object_table_for_label(
        &pyramid,
        payload.label_name.trim(),
        payload.result_name.trim(),
        &manifest.id,
        payload.replace,
    )
    .map_err(|error| error.to_string())?;
    progress
        .event(json!({"type":"block_written","phase":0,"index":[0,0,0]}), 2)
        .map_err(|error| error.to_string())?;
    progress
        .write(
            &json!({"type":"run_finished","t_unix_ms":now_ms(),
                "elapsed_ms":now_ms().saturating_sub(started),"outcome":"ok","tasks":1,
                "done":[1],"events":2,"listener_faults":0}),
            true,
        )
        .map_err(|error| error.to_string())?;
    write_json_atomic(
        &job_dir.join("result.json"),
        &json!({"table":published.name,"objects":published.objects,"provenance":{
            "jobId":manifest.id,"definition":manifest.definition_id,
            "inputDataset":manifest.input_dataset,"profile":manifest.resources,
            "payload":payload}}),
    )?;
    write_json_atomic(
        &job_dir.join("launch/terminal.json"),
        &json!({"atMs":now_ms(),"outcome":"succeeded","exitCode":0}),
    )?;
    println!("table={}\nobjects={}", published.name, published.objects);
    Ok(())
}

fn run_build_pyramid(
    job_dir: &Path,
    progress_path: &Path,
    manifest: &JobManifest,
    input_root: &Path,
    payload: BuildPyramidJobPayload,
) -> Result<(), String> {
    let outcome = pyramid_job::run(
        pyramid_job::RunContext {
            job_dir,
            progress_path,
            manifest,
            input_root,
        },
        &payload,
    )?;
    let image_group = match outcome.image_group.strip_prefix(input_root) {
        Ok(relative) if relative.as_os_str().is_empty() => ".".to_owned(),
        Ok(relative) => relative.display().to_string(),
        Err(_) => outcome.image_group.display().to_string(),
    };
    write_json_atomic(
        &job_dir.join("result.json"),
        &json!({"addedLevels":outcome.added,"levels":outcome.levels,
            "imageGroup":image_group,"layout":outcome.layout,"uncompressedBytes":outcome.bytes,
            "provenance":{"jobId":manifest.id,"definition":manifest.definition_id,
            "inputDataset":manifest.input_dataset,"profile":manifest.resources,
            "payload":payload}}),
    )?;
    write_json_atomic(
        &job_dir.join("launch/terminal.json"),
        &json!({"atMs":now_ms(),"outcome":"succeeded","exitCode":0}),
    )?;
    println!(
        "added_levels={:?}\nlevels={}\nlayout={}",
        outcome.added, outcome.levels, outcome.layout
    );
    Ok(())
}

fn validate_artifact(manifest: &JobManifest) -> Result<(), String> {
    let artifact = manifest
        .artifact
        .as_ref()
        .ok_or("job manifest has no executable artifact identity")?;
    if artifact.kind != JobArtifactKind::Executable {
        return Err("external runner manifest does not name an executable artifact".into());
    }
    let executable = env::current_exe().map_err(|error| format!("locate job runner: {error}"))?;
    let actual = executable_sha256(&executable)?;
    if actual != artifact.sha256 {
        return Err(format!(
            "job runner digest differs from manifest artifact {}",
            artifact.identity
        ));
    }
    Ok(())
}

fn validate_implementation_artifact(
    manifest: &JobManifest,
    executable: &Path,
    model: &Path,
    weights: Option<&Path>,
) -> Result<(), String> {
    let artifact = manifest
        .implementation_artifact
        .as_ref()
        .ok_or("model job manifest has no implementation artifact identity")?;
    if artifact.kind != JobArtifactKind::Executable
        || artifact.identity != executable.display().to_string()
        || artifact.sha256 != executable_sha256(executable)?
    {
        return Err(
            "configured model executable differs from the immutable manifest artifact".into(),
        );
    }
    let model_artifact = manifest
        .model_artifact
        .as_ref()
        .ok_or("model job manifest has no model artifact identity")?;
    if model_artifact.kind != JobArtifactKind::Model
        || model_artifact.identity != model.display().to_string()
        || model_artifact.sha256 != path_sha256(model)?
    {
        return Err("configured model differs from the immutable manifest artifact".into());
    }
    match (&manifest.weights_artifact, weights) {
        (None, None) => {}
        (Some(artifact), Some(path))
            if artifact.kind == JobArtifactKind::Model
                && artifact.identity == path.display().to_string()
                && artifact.sha256 == path_sha256(path)? => {}
        _ => {
            return Err(
                "configured model weights differ from the immutable manifest artifact".into(),
            );
        }
    }
    Ok(())
}

fn validate_executable_implementation(
    manifest: &JobManifest,
    executable: &Path,
) -> Result<(), String> {
    let artifact = manifest
        .implementation_artifact
        .as_ref()
        .ok_or("job manifest has no implementation artifact identity")?;
    if artifact.kind != JobArtifactKind::Executable
        || artifact.identity != executable.display().to_string()
        || artifact.sha256 != executable_sha256(executable)?
    {
        return Err("configured executable differs from the immutable manifest artifact".into());
    }
    Ok(())
}

fn path_sha256(path: &Path) -> Result<String, String> {
    fn entries(root: &Path, at: &Path, output: &mut Vec<PathBuf>) -> Result<(), String> {
        for entry in fs::read_dir(at).map_err(|error| format!("read {}: {error}", at.display()))? {
            let entry = entry.map_err(|error| error.to_string())?;
            let path = entry.path();
            if entry
                .file_type()
                .map_err(|error| error.to_string())?
                .is_dir()
            {
                entries(root, &path, output)?;
            } else if path.is_file() {
                output.push(path.strip_prefix(root).unwrap_or(&path).to_path_buf());
            }
        }
        Ok(())
    }
    let mut digest = Sha256::new();
    if path.is_file() {
        digest.update(fs::read(path).map_err(|error| format!("read {}: {error}", path.display()))?);
    } else if path.is_dir() {
        let mut files = Vec::new();
        entries(path, path, &mut files)?;
        files.sort();
        for relative in files {
            digest.update(relative.to_string_lossy().as_bytes());
            digest.update([0]);
            digest
                .update(fs::read(path.join(&relative)).map_err(|error| {
                    format!("read {}: {error}", path.join(&relative).display())
                })?);
        }
    } else {
        return Err(format!("model artifact is missing: {}", path.display()));
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn executable_sha256(executable: &Path) -> Result<String, String> {
    let mut file = fs::File::open(executable)
        .map_err(|error| format!("open executable {}: {error}", executable.display()))?;
    let mut digest = Sha256::new();
    let mut buffer = [0_u8; 1024 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("hash job runner: {error}"))?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn validate_compute_environment(manifest: &JobManifest) -> Result<(), String> {
    let resources = &manifest.resources;
    let expected = [
        (
            "ROZT_MAX_MEMORY_PER_NODE_BYTES",
            resources.maximum_memory_per_node,
        ),
        ("ROZT_CPUS_PER_NODE", u64::from(resources.cpus_per_node)),
        ("ROZT_GPUS_PER_NODE", u64::from(resources.gpus_per_node)),
        ("ROZT_WALL_TIME_SECONDS", resources.wall_time_seconds),
        ("ROZT_SCRATCH_BYTES", resources.scratch_bytes),
    ];
    for (name, manifest_value) in expected {
        let environment_value = env::var(name)
            .map_err(|_| format!("{name} is not set"))?
            .parse::<u64>()
            .map_err(|error| format!("invalid {name}: {error}"))?;
        if environment_value != manifest_value {
            return Err(format!(
                "manifest value {manifest_value} differs from {name}={environment_value}"
            ));
        }
    }
    if env::var("ROZT_COMPUTE_PROFILE_ID").ok().as_deref() != Some(resources.profile_id.as_str()) {
        return Err("manifest and environment compute profile IDs differ".into());
    }
    if env::var("ROZT_GPU_KIND").ok().as_deref() != resources.gpu_kind.as_deref() {
        return Err("manifest and environment GPU kinds differ".into());
    }
    Ok(())
}

#[derive(Clone)]
struct AcceptedInstance {
    z: usize,
    bbox: [f64; 4],
    id: u64,
}

#[derive(Clone, Debug)]
struct ObjectStats {
    id: u64,
    count: u64,
    sum_xyz: [f64; 3],
    min_xyz: [u64; 3],
    max_xyz_exclusive: [u64; 3],
    predicted_iou: f32,
}

fn run_whole_image_sam(
    job_dir: &Path,
    progress_path: &Path,
    manifest: &JobManifest,
    input_root: &Path,
    checkpoint: &Path,
    payload: SamWholeImageJobPayload,
) -> Result<(), String> {
    let memory = manifest.resources.maximum_memory_per_node;
    let source_cache_bytes = (memory / 4).min(512 * 1024 * 1024);
    let reserved_workspace_bytes = memory.saturating_sub(source_cache_bytes);
    let pixels = DatasetPixels::new(memory, source_cache_bytes);
    let source_cache = pixels.cache();
    let mut session = LocalSession::with_dataset_pixels(pixels);
    let summary = session
        .open_local_omezarr(input_root)
        .map_err(|error| error.to_string())?;
    session
        .prepare_default_portable_image_layer()
        .map_err(|error| error.to_string())?;
    let [width, height, depth] = summary
        .voxel_shape_xyz
        .ok_or("dataset has no spatial volume")?;
    let spacing_xyz = newvolim_portable::routes::level_zero_spacing_xyz(&session)?;
    select_single_channel(&mut session, payload.channel as usize)?;
    let z0 = u64::from(payload.z_start.unwrap_or(0)).min(depth) as usize;
    let z1 = u64::from(payload.z_end.unwrap_or(depth as u32)).min(depth) as usize;
    if z0 >= z1 {
        return Err("whole-image SAM z range is empty".into());
    }
    let core = usize::try_from(payload.window_size - payload.overlap * 2)
        .map_err(|_| "invalid SAM window")?;
    let gx = (width as usize).div_ceil(core);
    let gy = (height as usize).div_ceil(core);
    let total = gx
        .checked_mul(gy)
        .and_then(|n| n.checked_mul(z1 - z0))
        .ok_or("SAM task count overflows")?;
    let started = now_ms();
    let mut progress = blockflow_progress::StreamWriter::create(progress_path, json!({
        "type":"run_started","schema":blockflow_progress::SCHEMA,"version":blockflow_progress::VERSION,
        "level":"blocks","run":manifest.id,"t_unix_ms":started,"strategy":"sam-windowed-local-process",
        "resources":{"profileId":manifest.resources.profile_id,"maximumMemoryPerNode":memory,
        "sourceCacheBytes":source_cache_bytes,"reservedWorkspaceBytes":reserved_workspace_bytes},
        "volume":[z1-z0,gy,gx],"tasks":total,"phases":[{"phase":0,"grid":[z1-z0,gy,gx],
        "blocks":total,"ops":[{"slot":0,"name":"SAM automatic masks"}]}]
    })).map_err(|error| error.to_string())?;
    let generator = AutomaticGenerator::load(
        Sam2Variant::HieraTiny,
        checkpoint,
        payload.points_per_side as usize,
        payload.points_per_batch as usize,
        payload.minimum_area as usize,
    )?;
    let pyramid = blockflow::ome_zarr::OmeVolumePyramid::open(
        input_root,
        payload.channel as usize,
        payload.timepoint as usize,
    )
    .map_err(|error| error.to_string())?;
    let writer = blockflow::label_publish::SparseLabelVolumeWriter::create(
        &pyramid,
        payload.result_name.trim(),
        [1, 256, 256],
        Some(&manifest.id),
    )
    .map_err(|error| error.to_string())?;
    writer
        .record_commit_provenance(&json!({
            "schema":"rozt.sam.whole-image/v1","jobId":manifest.id,
            "definition":manifest.definition_id,"submittedAtMs":manifest.submitted_at_ms,
            "submitter":manifest.submitter,"inputDataset":manifest.input_dataset,
            "resources":manifest.resources,"payload":payload,
        }))
        .map_err(|error| error.to_string())?;
    let mut accepted = Vec::<AcceptedInstance>::new();
    let mut scores = HashMap::<u64, f32>::new();
    let mut measurements = HashMap::<u64, ObjectStats>::new();
    let mut next_id = 1u64;
    let mut sequence = 0u64;
    for z in z0..z1 {
        for tile_y in 0..gy {
            for tile_x in 0..gx {
                let x0 = tile_x * core;
                let y0 = tile_y * core;
                let x1 = (x0 + core).min(width as usize);
                let y1 = (y0 + core).min(height as usize);
                let halo = payload.overlap as usize;
                let bx0 = x0.saturating_sub(halo);
                let by0 = y0.saturating_sub(halo);
                let bx1 = (x1 + halo).min(width as usize);
                let by1 = (y1 + halo).min(height as usize);
                sequence += 1;
                progress
                    .event(
                        json!({"type":"task_admitted","phase":0,"index":[z-z0,tile_y,tile_x]}),
                        sequence,
                    )
                    .map_err(|error| error.to_string())?;
                let crop = portable_xy_crop_rgba(
                    &session,
                    z as u32,
                    [bx0 as f64, by0 as f64, bx1 as f64, by1 as f64],
                    (bx1 - bx0).max(by1 - by0) as u32,
                )?;
                let rgb = rgba_over_black_rgb(&crop.rgba);
                let masks = generator.generate(&rgb, crop.width as usize, crop.height as usize)?;
                let labels = render_core_labels(
                    &masks,
                    &crop,
                    [x0, y0, x1, y1],
                    z,
                    &mut accepted,
                    &mut scores,
                    &mut next_id,
                );
                accumulate_object_stats(
                    &labels,
                    x1 - x0,
                    [x0 as u64, y0 as u64, z as u64],
                    &scores,
                    &mut measurements,
                );
                writer
                    .write_level_zero_patch([z, y0, x0], [1, y1 - y0, x1 - x0], &labels)
                    .map_err(|error| error.to_string())?;
                sequence += 1;
                progress
                    .event(
                        json!({"type":"block_written","phase":0,"index":[z-z0,tile_y,tile_x]}),
                        sequence,
                    )
                    .map_err(|error| error.to_string())?;
            }
        }
    }
    let object_count = measurements.len() as u64;
    let table_staging = write_sam_object_table_staging(
        pyramid.image_root(),
        payload.result_name.trim(),
        &manifest.id,
        [width, height, depth],
        spacing_xyz,
        measurements.into_values().collect(),
    )?;
    let result_name = payload.result_name.trim().to_owned();
    let review_required = payload.review_before_publish;
    let (label, table, terminal_outcome) = if review_required {
        let prepared = match writer.prepare_for_review(manifest.resources.cpus_per_node as usize) {
            Ok(prepared) => prepared,
            Err(error) => {
                let _ = fs::remove_dir_all(&table_staging);
                return Err(error.to_string());
            }
        };
        let review = job_review::SamJobReview {
            schema_version: job_review::SAM_REVIEW_SCHEMA_VERSION,
            job_id: manifest.id.clone(),
            result_name: result_name.clone(),
            label_staging: prepared.staging,
            label_destination: prepared.destination,
            label_lock: prepared.lock,
            table_staging: table_staging.clone(),
            table_destination: pyramid.image_root().join("tables").join(&result_name),
            object_count,
        };
        let review_directory = job_dir.join("review");
        let record = fs::create_dir_all(&review_directory)
            .map_err(|error| format!("create review directory: {error}"))
            .and_then(|()| write_json_atomic(&review_directory.join("artifacts.json"), &review));
        if let Err(error) = record {
            let _ = blockflow::label_publish::cleanup_job_label_attempt(
                &pyramid,
                &result_name,
                &manifest.id,
            );
            let _ = fs::remove_dir_all(&table_staging);
            return Err(error);
        }
        (result_name.clone(), result_name.clone(), "review")
    } else {
        let published = writer
            .finish(manifest.resources.cpus_per_node as usize)
            .map_err(|error| error.to_string())?;
        let table = publish_sam_object_table(
            pyramid.image_root(),
            &result_name,
            &manifest.id,
            &table_staging,
        )
        .map_err(|error| {
            let _ = blockflow::label_publish::cleanup_job_label_attempt(
                &pyramid,
                &result_name,
                &manifest.id,
            );
            error
        })?;
        (published.name, table, "succeeded")
    };
    let cache_stats = source_cache.stats();
    if cache_stats.resident_bytes > source_cache_bytes {
        return Err(format!(
            "source cache retained {} bytes beyond its {} byte profile allocation",
            cache_stats.resident_bytes, source_cache_bytes
        ));
    }
    let cache_provenance = json!({
        "capacityBytes": source_cache_bytes,
        "residentBytes": cache_stats.resident_bytes,
        "residentChunks": cache_stats.resident_chunks,
        "hitsDecoded": cache_stats.hits_decoded,
        "hitsEncoded": cache_stats.hits_encoded,
        "misses": cache_stats.misses,
        "hitRate": cache_stats.hit_rate(),
        "sourceReads": cache_stats.source_reads,
        "sourceBytes": cache_stats.source_bytes,
        "evictions": cache_stats.evictions,
        "refusals": cache_stats.refusals,
        "knownEmpty": cache_stats.known_empty,
        "prefetchIssued": cache_stats.prefetch_issued,
        "prefetchUsed": cache_stats.prefetch_used,
        "prefetchWastedEvicted": cache_stats.prefetch_wasted_evicted,
        "prefetchWastedRefused": cache_stats.prefetch_wasted_refused,
        "prefetchDeclined": cache_stats.prefetch_declined,
        "encodedRatio": cache_stats.encoded_ratio(),
    });
    progress.write(&json!({"type":"run_finished","t_unix_ms":now_ms(),"elapsed_ms":now_ms().saturating_sub(started),
        "outcome":if review_required {"review"} else {"ok"},"tasks":total,"done":[total],"events":sequence,"listener_faults":0,
        "sourceCache":cache_provenance.clone()}), true)
        .map_err(|error| error.to_string())?;
    write_json_atomic(
        &job_dir.join("result.json"),
        &json!({"label":label,"table":table,"objects":object_count,"reviewRequired":review_required,"provenance":{
            "jobId":manifest.id,"definition":manifest.definition_id,"profile":manifest.resources,
            "sourceCacheBytes":source_cache_bytes,"reservedWorkspaceBytes":reserved_workspace_bytes,
            "sourceCache":cache_provenance,
            "inputDataset":manifest.input_dataset,"payload":payload}}),
    )?;
    write_json_atomic(
        &job_dir.join("launch/terminal.json"),
        &json!({"atMs":now_ms(),"outcome":terminal_outcome,"exitCode":0}),
    )?;
    println!("label={}\ntable={}\nobjects={}", label, table, object_count);
    Ok(())
}

fn run_train_sam_decoder(
    job_dir: &Path,
    progress_path: &Path,
    manifest: &JobManifest,
    input_root: &Path,
    checkpoint: &Path,
    mut payload: TrainSamDecoderJobPayload,
) -> Result<(), String> {
    let snapshot = payload
        .snapshot
        .take()
        .ok_or("native SAM2 training payload has no immutable snapshot")?;
    if snapshot.snapshot_id != payload.snapshot_id || snapshot.schema_version < 3 {
        return Err("native SAM training snapshot identity or version is invalid".into());
    }
    let family = payload
        .base_model_family
        .as_deref()
        .ok_or("native SAM training payload has no trusted model family")?;
    let runtime_id = payload
        .base_runtime_id
        .as_deref()
        .ok_or("native SAM training payload has no trusted runtime ID")?;
    if !matches!(
        (family, runtime_id),
        ("sam2.1-hiera", "blockflow-sam2-rs-v1")
            | ("sam2.1-hiera-small", "blockflow-sam2-rs-v1")
            | ("sam2.1-hiera-base-plus", "blockflow-sam2-rs-v1")
            | ("sam2.1-hiera-large", "blockflow-sam2-rs-v1")
            | ("sam1-vit", "blockflow-sam1-candle-v1")
    ) {
        return Err("native SAM training parent family and runtime are incompatible".into());
    }
    let blockflow_snapshot = blockflow_training_snapshot(&snapshot)?;
    let recipe = TrainingRecipe {
        schema_version: TRAINING_RECIPE_SCHEMA_VERSION,
        recipe_id: format!("{}-recipe", manifest.id),
        base_model_revision_id: payload.base_model_revision_id.clone(),
        snapshot_id: snapshot.snapshot_id.clone(),
        output_model_id: payload.output_model_id.clone(),
        output_display_name: payload.output_display_name.clone(),
        scope: TrainingScope::MaskDecoder,
        random_seed: payload.random_seed,
        maximum_memory_bytes: manifest.resources.maximum_memory_per_node,
        device: if manifest.resources.gpus_per_node > 0 {
            TrainingDevice::Cuda { index: 0 }
        } else {
            TrainingDevice::Cpu
        },
        trainer: NativeTrainerOptions::SamMaskDecoder {
            learning_rate: payload.learning_rate,
            weight_decay: payload.weight_decay,
            epochs: payload.epochs,
            batch_size: 1,
            train_iou_head: true,
        },
    };
    recipe
        .validate(&blockflow_snapshot)
        .map_err(|error| error.to_string())?;
    let resume_key = training_resume_key(&snapshot, &recipe)?;
    let training_dir = job_dir.join("training");
    fs::create_dir_all(&training_dir).map_err(|error| error.to_string())?;
    let resume_source = env::var_os("ROZT_TRAINING_RESUME_FROM").map(PathBuf::from);
    let resume_checkpoint = resume_source
        .as_ref()
        .map(|source| load_training_checkpoint(source, &resume_key))
        .transpose()?;
    let start_epoch = resume_checkpoint
        .as_ref()
        .map(|(_, metadata)| metadata.completed_epochs)
        .unwrap_or(0);
    if start_epoch > payload.epochs {
        return Err("training checkpoint is beyond the requested epoch count".into());
    }

    let train = snapshot
        .samples
        .iter()
        .filter(|sample| sample.split == AnnotationDataSplit::Train)
        .collect::<Vec<_>>();
    if train.is_empty() {
        return Err("native SAM training snapshot has no training samples".into());
    }
    let validation = snapshot
        .samples
        .iter()
        .filter(|sample| sample.split == AnnotationDataSplit::Validation)
        .collect::<Vec<_>>();
    let (evaluation_samples, evaluation_split) = if validation.is_empty() {
        (train.clone(), DataSplit::Train)
    } else {
        (validation, DataSplit::Validation)
    };
    let remaining_epochs = payload.epochs.saturating_sub(start_epoch);
    let balanced_samples_per_epoch =
        class_balanced_training_epoch(&train, payload.random_seed, start_epoch).len();
    let training_tasks = balanced_samples_per_epoch.saturating_mul(remaining_epochs as usize);
    let total = training_tasks.saturating_add(evaluation_samples.len().saturating_mul(2));
    let started = now_ms();
    let mut progress = blockflow_progress::StreamWriter::create(
        progress_path,
        json!({
            "type":"run_started","schema":blockflow_progress::SCHEMA,
            "version":blockflow_progress::VERSION,"level":"blocks","run":manifest.id,
            "t_unix_ms":started,"strategy":"sam-native-mask-decoder-training",
            "modelFamily":family,"runtimeId":runtime_id,
            "resources":manifest.resources,"volume":[1,1,total],"tasks":total,
            "phases":[
                {"phase":0,"grid":[1,1,training_tasks],"blocks":training_tasks,
                 "ops":[{"slot":0,"name":"train native SAM mask decoder"}]},
                {"phase":1,"grid":[1,1,evaluation_samples.len()],"blocks":evaluation_samples.len(),
                 "ops":[{"slot":0,"name":"evaluate parent revision"}]},
                {"phase":2,"grid":[1,1,evaluation_samples.len()],"blocks":evaluation_samples.len(),
                 "ops":[{"slot":0,"name":"evaluate candidate revision"}]}
            ]
        }),
    )
    .map_err(|error| error.to_string())?;

    let memory = manifest.resources.maximum_memory_per_node;
    let source_cache_bytes = (memory / 4).min(512 * 1024 * 1024);
    let pixels = DatasetPixels::new(memory, source_cache_bytes);
    let mut image_session = LocalSession::with_dataset_pixels(pixels);
    image_session
        .open_local_omezarr(input_root)
        .map_err(|error| error.to_string())?;
    image_session
        .prepare_default_portable_image_layer()
        .map_err(|error| error.to_string())?;
    let parent_decoder =
        installed_parent_decoder(&payload.base_model_revision_id, family, runtime_id)?;
    let training_device = if manifest.resources.gpus_per_node > 0 {
        Sam2TrainingDevice::Cuda(0)
    } else {
        Sam2TrainingDevice::Cpu
    };
    let sam2_variant = match family {
        "sam2.1-hiera" => Some(Sam2Variant::HieraTiny),
        "sam2.1-hiera-small" => Some(Sam2Variant::HieraSmall),
        "sam2.1-hiera-base-plus" => Some(Sam2Variant::HieraBasePlus),
        "sam2.1-hiera-large" => Some(Sam2Variant::HieraLarge),
        _ => None,
    };
    let mut trainer = if let Some(variant) = sam2_variant {
        NativeSamDecoderTrainingSession::Sam2(
            Sam2DecoderTrainingSession::load_on_device(
                variant,
                checkpoint,
                parent_decoder.as_deref(),
                training_device,
                payload.learning_rate,
                payload.weight_decay,
                Sam2DecoderLossConfig::default(),
            )
            .map_err(|error| error.to_string())?,
        )
    } else if family == "sam1-vit" {
        NativeSamDecoderTrainingSession::Sam1(
            Sam1DecoderTrainingSession::load_on_device(
                checkpoint,
                parent_decoder.as_deref(),
                training_device,
                payload.learning_rate,
                payload.weight_decay,
                Sam2DecoderLossConfig::default(),
            )
            .map_err(|error| error.to_string())?,
        )
    } else {
        unreachable!()
    };
    if let Some((source_checkpoint, expected_metadata)) = &resume_checkpoint {
        let restored = trainer
            .restore_checkpoint(source_checkpoint, &resume_key)
            .map_err(|error| format!("restore native training checkpoint: {error}"))?;
        if restored.completed_epochs != start_epoch
            || restored.optimizer_steps != expected_metadata.optimizer_steps
        {
            return Err("training checkpoint epoch changed while retry was starting".into());
        }
    }
    if let Some(source) = &resume_source {
        let source_history = source.join("history.jsonl");
        if source_history.is_file() {
            copy_training_history(
                &source_history,
                &training_dir.join("history.jsonl"),
                start_epoch,
            )?;
        }
    }

    let mut sequence = 0_u64;
    let mut completed = 0_usize;
    let mut training_images = TrainingImageCache::new((memory / 4).min(4 * 1024 * 1024 * 1024));
    let mut parent_per_class = HashMap::<u32, (u64, f64, f64, f64)>::new();
    let mut parent_latencies = Vec::with_capacity(evaluation_samples.len());
    let mut parent_preview = None;
    for (sample_index, sample) in evaluation_samples.iter().enumerate() {
        sequence += 1;
        progress
            .event(
                json!({"type":"task_admitted","phase":1,"index":[0,0,sample_index]}),
                sequence,
            )
            .map_err(|error| error.to_string())?;
        let example = prepare_training_example(
            &mut trainer,
            &mut image_session,
            &mut training_images,
            sample,
            None,
        )?;
        let evaluated_at = Instant::now();
        let metrics = if sample_index == 0 {
            let (metrics, comparison) = trainer
                .evaluate_with_prediction(&example)
                .map_err(|error| error.to_string())?;
            parent_preview = Some(comparison);
            metrics
        } else {
            trainer
                .evaluate(&example)
                .map_err(|error| error.to_string())?
        };
        parent_latencies.push(evaluated_at.elapsed().as_micros() as u64);
        let aggregate = parent_per_class.entry(sample.class_id).or_default();
        aggregate.0 += 1;
        aggregate.1 += f64::from(metrics.hard_dice);
        aggregate.2 += f64::from(metrics.hard_iou);
        aggregate.3 += f64::from(metrics.boundary_f_score);
        completed += 1;
        sequence += 1;
        progress
            .event(
                json!({"type":"block_written","phase":1,"index":[0,0,sample_index],
                    "sampleId":sample.sample_id,"classId":sample.class_id,
                    "dice":metrics.hard_dice,"iou":metrics.hard_iou,
                    "boundaryFScore":metrics.boundary_f_score}),
                sequence,
            )
            .map_err(|error| error.to_string())?;
    }
    for epoch in start_epoch..payload.epochs {
        let mut epoch_loss = 0.0_f64;
        let mut epoch_dice = 0.0_f64;
        let balanced_train = class_balanced_training_epoch(&train, payload.random_seed, epoch);
        for (sample_index, sample) in balanced_train.iter().enumerate() {
            sequence += 1;
            progress
                .event(
                    json!({"type":"task_admitted","phase":0,"index":[0,epoch,sample_index]}),
                    sequence,
                )
                .map_err(|error| error.to_string())?;
            let prompt_seed = (epoch > 0)
                .then_some(payload.random_seed ^ (u64::from(epoch) << 32) ^ sample_index as u64);
            let example = prepare_training_example(
                &mut trainer,
                &mut image_session,
                &mut training_images,
                sample,
                prompt_seed,
            )?;
            let metrics = trainer.step(&example).map_err(|error| error.to_string())?;
            epoch_loss += f64::from(metrics.total_loss);
            epoch_dice += f64::from(metrics.soft_dice);
            completed += 1;
            sequence += 1;
            progress
                .event(
                    json!({"type":"block_written","phase":0,"index":[0,epoch,sample_index],
                        "sampleId":sample.sample_id,"classId":sample.class_id,
                        "loss":metrics.total_loss,"dice":metrics.soft_dice}),
                    sequence,
                )
                .map_err(|error| error.to_string())?;
        }
        let sample_count = balanced_train.len().max(1) as f64;
        append_jsonl(
            &training_dir.join("history.jsonl"),
            &json!({
                "schema":"rozt.training-epoch/v1",
                "epoch":epoch + 1,
                "optimizerSteps":trainer.steps(),
                "samples":balanced_train.len(),
                "uniqueSamples":train.len(),
                "meanLoss":epoch_loss / sample_count,
                "meanSoftDice":epoch_dice / sample_count,
                "resumed":start_epoch > 0,
                "atMs":now_ms()
            }),
        )?;
        let completed_epochs = epoch + 1;
        let checkpoint_directory = training_dir
            .join("checkpoints")
            .join(format!("epoch-{completed_epochs}"));
        trainer
            .save_checkpoint(&checkpoint_directory, &resume_key, completed_epochs)
            .map_err(|error| format!("save native training checkpoint: {error}"))?;
        write_json_atomic(
            &training_dir.join("checkpoint.json"),
            &TrainingCheckpointPointer {
                schema_version: TRAINING_CHECKPOINT_POINTER_SCHEMA_VERSION,
                completed_epochs,
                resume_key: resume_key.clone(),
            },
        )?;
        if completed_epochs > start_epoch.saturating_add(1) {
            let previous = training_dir
                .join("checkpoints")
                .join(format!("epoch-{}", completed_epochs - 1));
            match fs::remove_dir_all(&previous) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(format!(
                        "remove superseded checkpoint {}: {error}",
                        previous.display()
                    ));
                }
            }
        }
    }

    let mut per_class = HashMap::<u32, (u64, f64, f64, f64)>::new();
    let mut evaluation_latencies = Vec::with_capacity(evaluation_samples.len());
    let mut candidate_preview = None;
    for (sample_index, sample) in evaluation_samples.iter().enumerate() {
        sequence += 1;
        progress
            .event(
                json!({"type":"task_admitted","phase":2,"index":[0,0,sample_index]}),
                sequence,
            )
            .map_err(|error| error.to_string())?;
        let example = prepare_training_example(
            &mut trainer,
            &mut image_session,
            &mut training_images,
            sample,
            None,
        )?;
        let evaluated_at = Instant::now();
        let metrics = if sample_index == 0 {
            let (metrics, comparison) = trainer
                .evaluate_with_prediction(&example)
                .map_err(|error| error.to_string())?;
            candidate_preview = Some(comparison);
            metrics
        } else {
            trainer
                .evaluate(&example)
                .map_err(|error| error.to_string())?
        };
        evaluation_latencies.push(evaluated_at.elapsed().as_micros() as u64);
        let aggregate = per_class.entry(sample.class_id).or_default();
        aggregate.0 += 1;
        aggregate.1 += f64::from(metrics.hard_dice);
        aggregate.2 += f64::from(metrics.hard_iou);
        aggregate.3 += f64::from(metrics.boundary_f_score);
        completed += 1;
        sequence += 1;
        progress
            .event(
                json!({"type":"block_written","phase":2,"index":[0,0,sample_index],
                    "sampleId":sample.sample_id,"classId":sample.class_id,
                    "dice":metrics.hard_dice,"iou":metrics.hard_iou,
                    "boundaryFScore":metrics.boundary_f_score}),
                sequence,
            )
            .map_err(|error| error.to_string())?;
    }

    let registry_root = env::var_os("ROZT_MODEL_REGISTRY")
        .map(PathBuf::from)
        .ok_or("ROZT_MODEL_REGISTRY is not set")?;
    let registry = ModelRegistry::open(&registry_root).map_err(|error| error.to_string())?;
    let bundle = registry
        .staging_path(&manifest.id)
        .map_err(|error| error.to_string())?;
    if bundle.exists() {
        return Err("model training staging directory already exists".into());
    }
    fs::create_dir_all(&bundle).map_err(|error| error.to_string())?;
    let decoder_path = bundle.join("decoder.safetensors");
    trainer
        .save_decoder(&decoder_path)
        .map_err(|error| error.to_string())?;
    let snapshot_path = bundle.join("annotation-snapshot.json");
    let recipe_path = bundle.join("training-recipe.json");
    let history_path = bundle.join("history.jsonl");
    write_json_atomic(&snapshot_path, &snapshot)?;
    write_json_atomic(&recipe_path, &recipe)?;
    fs::copy(training_dir.join("history.jsonl"), &history_path)
        .map_err(|error| format!("copy training history into model bundle: {error}"))?;
    let parent_preview =
        parent_preview.ok_or("parent evaluation produced no qualitative preview")?;
    let candidate_preview =
        candidate_preview.ok_or("candidate evaluation produced no qualitative preview")?;
    if (parent_preview.width, parent_preview.height)
        != (candidate_preview.width, candidate_preview.height)
        || parent_preview.target != candidate_preview.target
    {
        return Err(
            "parent and candidate qualitative previews use different target geometry".into(),
        );
    }
    let target_preview_path = bundle.join("preview-target.png");
    let parent_preview_path = bundle.join("preview-parent.png");
    let candidate_preview_path = bundle.join("preview-candidate.png");
    write_binary_mask_png(
        &target_preview_path,
        parent_preview.width,
        parent_preview.height,
        &parent_preview.target,
    )?;
    write_binary_mask_png(
        &parent_preview_path,
        parent_preview.width,
        parent_preview.height,
        &parent_preview.prediction,
    )?;
    write_binary_mask_png(
        &candidate_preview_path,
        candidate_preview.width,
        candidate_preview.height,
        &candidate_preview.prediction,
    )?;

    let per_class = per_class
        .into_iter()
        .map(
            |(class_id, (object_count, sum_dice, sum_iou, sum_boundary_f))| {
                let mean_dice = sum_dice / object_count.max(1) as f64;
                ClassEvaluationMetrics {
                    class_id,
                    object_count,
                    mean_dice,
                    mean_iou: sum_iou / object_count.max(1) as f64,
                    boundary_f_score: sum_boundary_f / object_count.max(1) as f64,
                    splits: 0,
                    merges: 0,
                    missed: 0,
                    spurious: 0,
                }
            },
        )
        .collect::<Vec<_>>();
    let parent_per_class = parent_per_class
        .into_iter()
        .map(
            |(class_id, (object_count, sum_dice, sum_iou, sum_boundary_f))| {
                ClassEvaluationMetrics {
                    class_id,
                    object_count,
                    mean_dice: sum_dice / object_count.max(1) as f64,
                    mean_iou: sum_iou / object_count.max(1) as f64,
                    boundary_f_score: sum_boundary_f / object_count.max(1) as f64,
                    splits: 0,
                    merges: 0,
                    missed: 0,
                    spurious: 0,
                }
            },
        )
        .collect::<Vec<_>>();
    evaluation_latencies.sort_unstable();
    parent_latencies.sort_unstable();
    let median_latency_micros = evaluation_latencies
        .get(evaluation_latencies.len() / 2)
        .copied()
        .unwrap_or(0);
    let mut evaluation = EvaluationReport {
        schema_version: EVALUATION_REPORT_SCHEMA_VERSION,
        candidate_model_revision_id: "pending".into(),
        parent_model_revision_id: payload.base_model_revision_id.clone(),
        snapshot_id: snapshot.snapshot_id.clone(),
        split: evaluation_split,
        per_class,
        parent_per_class,
        median_latency_micros,
        parent_median_latency_micros: parent_latencies
            .get(parent_latencies.len() / 2)
            .copied()
            .unwrap_or(0),
        // Native peak tracking is not wired yet. Zero is an explicit unknown, rather than
        // misreporting the admission ceiling as measured usage.
        peak_memory_bytes: 0,
        preview_sample_id: evaluation_samples
            .first()
            .map(|sample| sample.sample_id.clone()),
    };
    let evaluation_path = bundle.join("evaluation.json");
    write_json_atomic(&evaluation_path, &evaluation)?;

    let decoder_sha = path_sha256(&decoder_path)?;
    let snapshot_sha = path_sha256(&snapshot_path)?;
    let recipe_sha = path_sha256(&recipe_path)?;
    let mut revision = Sha256::new();
    for value in [
        payload.base_model_revision_id.as_str(),
        decoder_sha.as_str(),
        snapshot_sha.as_str(),
        recipe_sha.as_str(),
    ] {
        revision.update((value.len() as u64).to_le_bytes());
        revision.update(value.as_bytes());
    }
    let revision_id = format!("sha256-{:x}", revision.finalize());
    evaluation.candidate_model_revision_id = revision_id.clone();
    write_json_atomic(&evaluation_path, &evaluation)?;
    let evaluation_sha = path_sha256(&evaluation_path)?;
    evaluation
        .validate(&blockflow_snapshot)
        .map_err(|error| error.to_string())?;

    let artifacts = [
        (
            &decoder_path,
            "decoder.safetensors",
            "application/vnd.safetensors",
            "maskDecoder",
        ),
        (
            &snapshot_path,
            "annotation-snapshot.json",
            "application/json",
            "annotationSnapshot",
        ),
        (
            &recipe_path,
            "training-recipe.json",
            "application/json",
            "trainingRecipe",
        ),
        (
            &evaluation_path,
            "evaluation.json",
            "application/json",
            "evaluationReport",
        ),
        (
            &history_path,
            "history.jsonl",
            "application/x-ndjson",
            "trainingHistory",
        ),
        (
            &target_preview_path,
            "preview-target.png",
            "image/png",
            "evaluationTargetPreview",
        ),
        (
            &parent_preview_path,
            "preview-parent.png",
            "image/png",
            "evaluationParentPreview",
        ),
        (
            &candidate_preview_path,
            "preview-candidate.png",
            "image/png",
            "evaluationCandidatePreview",
        ),
    ]
    .into_iter()
    .map(|(path, relative, media_type, role)| {
        Ok(ModelArtifact {
            path: PathBuf::from(relative),
            sha256: path_sha256(path)?,
            size: fs::metadata(path).map_err(|error| error.to_string())?.len(),
            media_type: media_type.into(),
            role: role.into(),
        })
    })
    .collect::<Result<Vec<_>, String>>()?;
    let model = ModelBundleManifest {
        schema_version: MODEL_BUNDLE_SCHEMA_VERSION,
        model_id: payload.output_model_id.clone(),
        revision_id: revision_id.clone(),
        display_name: payload.output_display_name.clone(),
        family: family.into(),
        runtime_id: runtime_id.into(),
        parent_revision_id: Some(payload.base_model_revision_id.clone()),
        training_lineage: Some(TrainingLineage {
            annotation_snapshot_id: snapshot.snapshot_id.clone(),
            training_recipe_id: recipe.recipe_id.clone(),
            training_recipe_sha256: recipe_sha,
            evaluation_report_sha256: evaluation_sha,
        }),
        capabilities: ModelCapabilities {
            tasks: vec![TaskKind::InteractiveBinaryInstance],
            prompts: vec![
                PromptCapability::PositivePoints,
                PromptCapability::NegativePoints,
                PromptCapability::Boxes,
                PromptCapability::DenseMask,
                PromptCapability::PriorLogits,
            ],
            dimensionality: vec![Dimensionality::TwoD],
            training_scopes: vec![TrainingScope::MaskDecoder],
        },
        label_schema: Some(blockflow_label_schema(&snapshot)?),
        class_role: Some(ClassRole::SamplingMetadata),
        artifacts,
        pretrained: false,
        archived: false,
    };
    model.validate().map_err(|error| error.to_string())?;
    write_json_atomic(&bundle.join("manifest.json"), &model)?;
    write_json_atomic(
        &bundle.join(".rozt-job-owner.json"),
        &json!({"schema":"rozt.model-owner/v1","jobId":manifest.id}),
    )?;
    model
        .verify_artifacts(&bundle)
        .map_err(|error| error.to_string())?;
    registry
        .install_staged(&bundle)
        .map_err(|error| error.to_string())?;
    fs::remove_dir_all(&training_dir)
        .map_err(|error| format!("remove completed training scratch: {error}"))?;

    progress
        .write(
            &json!({"type":"run_finished","t_unix_ms":now_ms(),
                "elapsed_ms":now_ms().saturating_sub(started),"outcome":"ok","tasks":total,
                "done":[training_tasks,evaluation_samples.len(),evaluation_samples.len()],"events":sequence,
                "listener_faults":0}),
            true,
        )
        .map_err(|error| error.to_string())?;
    write_json_atomic(
        &job_dir.join("result.json"),
        &json!({"modelId":model.model_id,"revisionId":model.revision_id,
            "snapshotId":snapshot.snapshot_id,
            "completed":completed,"tasks":total,"embeddingCache":{
                "bytes":training_images.used_bytes,"entries":training_images.images.len(),
                "hits":training_images.hits,"misses":training_images.misses}}),
    )?;
    write_json_atomic(
        &job_dir.join("launch/terminal.json"),
        &json!({"atMs":now_ms(),"outcome":"succeeded","exitCode":0}),
    )?;
    println!("model={}\nrevision={}", model.model_id, model.revision_id);
    Ok(())
}

fn training_resume_key(
    snapshot: &AnnotationSnapshot,
    recipe: &TrainingRecipe,
) -> Result<String, String> {
    let mut stable_recipe = serde_json::to_value(recipe).map_err(|error| error.to_string())?;
    if let Some(object) = stable_recipe.as_object_mut() {
        // A retry receives a new job ID, so the audit-facing recipe ID cannot be part of the
        // optimization identity. Every field that controls data, initialization, or steps remains.
        object.remove("recipeId");
    }
    let bytes =
        serde_json::to_vec(&(snapshot, stable_recipe)).map_err(|error| error.to_string())?;
    Ok(format!("sha256-{:x}", Sha256::digest(bytes)))
}

fn load_training_checkpoint(
    training_directory: &Path,
    expected_resume_key: &str,
) -> Result<(PathBuf, Sam2TrainingCheckpointMetadata), String> {
    let pointer_path = training_directory.join("checkpoint.json");
    let pointer: TrainingCheckpointPointer = serde_json::from_slice(
        &fs::read(&pointer_path)
            .map_err(|error| format!("read {}: {error}", pointer_path.display()))?,
    )
    .map_err(|error| format!("parse {}: {error}", pointer_path.display()))?;
    if pointer.schema_version != TRAINING_CHECKPOINT_POINTER_SCHEMA_VERSION
        || pointer.resume_key != expected_resume_key
    {
        return Err("retry training checkpoint pointer belongs to another recipe".into());
    }
    let checkpoint = training_directory
        .join("checkpoints")
        .join(format!("epoch-{}", pointer.completed_epochs));
    let metadata_path = checkpoint.join("metadata.json");
    let metadata: Sam2TrainingCheckpointMetadata = serde_json::from_slice(
        &fs::read(&metadata_path)
            .map_err(|error| format!("read {}: {error}", metadata_path.display()))?,
    )
    .map_err(|error| format!("parse {}: {error}", metadata_path.display()))?;
    if metadata.completed_epochs != pointer.completed_epochs
        || metadata.resume_key != pointer.resume_key
    {
        return Err("retry training checkpoint metadata does not match its pointer".into());
    }
    Ok((checkpoint, metadata))
}

fn copy_training_history(
    source: &Path,
    destination: &Path,
    completed_epochs: u32,
) -> Result<(), String> {
    let text = fs::read_to_string(source)
        .map_err(|error| format!("read retry training history {}: {error}", source.display()))?;
    let mut epochs = std::collections::BTreeMap::<u32, String>::new();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let value: serde_json::Value = serde_json::from_str(line)
            .map_err(|error| format!("parse retry training history: {error}"))?;
        let epoch = value
            .get("epoch")
            .and_then(serde_json::Value::as_u64)
            .and_then(|value| u32::try_from(value).ok())
            .ok_or("retry training history row has no valid epoch")?;
        if epoch <= completed_epochs {
            epochs.insert(epoch, line.to_owned());
        }
    }
    let mut output = epochs.into_values().collect::<Vec<_>>().join("\n");
    if !output.is_empty() {
        output.push('\n');
    }
    fs::write(destination, output).map_err(|error| {
        format!(
            "write retry training history {}: {error}",
            destination.display()
        )
    })
}

/// Resolve a trained parent to its complete decoder overlay. The configured pretrained revision
/// is intentionally absent from the local registry and therefore returns `None`.
fn installed_parent_decoder(
    revision_id: &str,
    expected_family: &str,
    expected_runtime_id: &str,
) -> Result<Option<PathBuf>, String> {
    let Some(root) = env::var_os("ROZT_MODEL_REGISTRY").map(PathBuf::from) else {
        return Ok(None);
    };
    let registry = ModelRegistry::open(root).map_err(|error| error.to_string())?;
    let Some(parent) = registry
        .list()
        .map_err(|error| error.to_string())?
        .into_iter()
        .find(|model| model.revision_id == revision_id)
    else {
        return Ok(None);
    };
    if parent.runtime_id != expected_runtime_id || parent.family != expected_family {
        return Err("training parent is not a compatible native SAM revision".into());
    }
    let artifact = parent
        .artifacts
        .iter()
        .find(|artifact| artifact.role == "maskDecoder")
        .ok_or("trained parent has no complete mask-decoder artifact")?;
    let directory = registry
        .revision_path(&parent.model_id, &parent.revision_id)
        .map_err(|error| error.to_string())?;
    Ok(Some(directory.join(&artifact.path)))
}

/// Oversample named annotation types to the largest class, interleave classes, and rotate each
/// class deterministically between epochs. Every original sample remains present at least once.
fn class_balanced_training_epoch<'a>(
    samples: &[&'a newvolim_protocol::AnnotationSnapshotSample],
    seed: u64,
    epoch: u32,
) -> Vec<&'a newvolim_protocol::AnnotationSnapshotSample> {
    let mut classes = BTreeMap::<u32, Vec<_>>::new();
    for sample in samples {
        classes.entry(sample.class_id).or_default().push(*sample);
    }
    for values in classes.values_mut() {
        values.sort_by(|left, right| left.sample_id.cmp(&right.sample_id));
    }
    let rounds = classes.values().map(Vec::len).max().unwrap_or(0);
    let mut output = Vec::with_capacity(rounds.saturating_mul(classes.len()));
    for round in 0..rounds {
        for (class_id, values) in &classes {
            let offset =
                (seed ^ (u64::from(epoch) << 32) ^ u64::from(*class_id)) as usize % values.len();
            output.push(values[(round + offset) % values.len()]);
        }
    }
    output
}

fn prepare_training_example(
    trainer: &mut NativeSamDecoderTrainingSession,
    session: &mut LocalSession,
    cache: &mut TrainingImageCache,
    sample: &newvolim_protocol::AnnotationSnapshotSample,
    simulated_prompt_seed: Option<u64>,
) -> Result<NativeSamDecoderExample, String> {
    let mask = sample
        .final_mask
        .as_ref()
        .ok_or("training sample has no corrected final mask")?;
    let prompts = sample
        .prompts
        .as_ref()
        .ok_or("training sample has no saved prompts")?;
    let mut uncached = None;
    if cache.images.contains_key(&sample.sample_id) {
        cache.hits = cache.hits.saturating_add(1);
    } else {
        cache.misses = cache.misses.saturating_add(1);
        let image = load_training_image(trainer, session, sample, mask)?;
        if cache.used_bytes.saturating_add(image.bytes) <= cache.maximum_bytes {
            cache.used_bytes = cache.used_bytes.saturating_add(image.bytes);
            cache.images.insert(sample.sample_id.clone(), image);
        } else {
            uncached = Some(image);
        }
    }
    let image = cache
        .images
        .get(&sample.sample_id)
        .or(uncached.as_ref())
        .ok_or("training image cache lost a prepared image")?;
    let crop = &image.crop;
    let scale = [
        crop.width as f32 / crop.extent_xy[0].max(1.0) as f32,
        crop.height as f32 / crop.extent_xy[1].max(1.0) as f32,
    ];
    let saved_prompt_set = PromptSet {
        points: prompts
            .points
            .iter()
            .map(|point| PointPrompt {
                x: (point.xy[0] - crop.origin_xy[0]) as f32 * scale[0],
                y: (point.xy[1] - crop.origin_xy[1]) as f32 * scale[1],
                positive: point.positive,
            })
            .collect(),
        bounding_box: prompts.boxes.last().map(|bounds| BoxPrompt {
            x0: (bounds.min_xy[0] - crop.origin_xy[0]) as f32 * scale[0],
            y0: (bounds.min_xy[1] - crop.origin_xy[1]) as f32 * scale[1],
            x1: (bounds.max_xy[0] - crop.origin_xy[0]) as f32 * scale[0],
            y1: (bounds.max_xy[1] - crop.origin_xy[1]) as f32 * scale[1],
        }),
        mask_input: None,
    };
    let target = decode_training_mask(mask)?;
    let prompt_set = if let Some(seed) = simulated_prompt_seed {
        let mut simulated =
            simulate_point_prompts(&target, mask.width as usize, mask.height as usize, seed)?;
        let scale_x = crop.width as f32 / mask.width.max(1) as f32;
        let scale_y = crop.height as f32 / mask.height.max(1) as f32;
        for point in &mut simulated.points {
            point.x *= scale_x;
            point.y *= scale_y;
        }
        simulated
    } else {
        saved_prompt_set
    };
    trainer
        .prepare_example_from_encoded(
            &image.encoded,
            &prompt_set,
            &target,
            mask.width as usize,
            mask.height as usize,
        )
        .map_err(|error| error.to_string())
}

struct CachedTrainingImage {
    encoded: NativeSamEncodedImage,
    crop: newvolim_portable::routes::PortableXyCrop,
    bytes: u64,
}

struct TrainingImageCache {
    images: HashMap<String, CachedTrainingImage>,
    used_bytes: u64,
    maximum_bytes: u64,
    hits: u64,
    misses: u64,
}

impl TrainingImageCache {
    fn new(maximum_bytes: u64) -> Self {
        Self {
            images: HashMap::new(),
            used_bytes: 0,
            maximum_bytes,
            hits: 0,
            misses: 0,
        }
    }
}

fn load_training_image(
    trainer: &NativeSamDecoderTrainingSession,
    session: &mut LocalSession,
    sample: &newvolim_protocol::AnnotationSnapshotSample,
    mask: &newvolim_protocol::SamRleMask,
) -> Result<CachedTrainingImage, String> {
    apply_training_image_recipe(session, &sample.image_recipe)?;
    let crop = portable_xy_crop_rgba(
        session,
        sample.bounds_xyz[2] as u32,
        [
            mask.origin_xy[0],
            mask.origin_xy[1],
            mask.origin_xy[0] + mask.extent_xy[0],
            mask.origin_xy[1] + mask.extent_xy[1],
        ],
        1024,
    )?;
    let rgb = rgba_over_black_rgb(&crop.rgba);
    let expected_image = sample
        .image_rgb_sha256
        .as_deref()
        .ok_or("training sample predates exact image crop digests")?;
    let actual_image = training_image_digest(&crop, &rgb);
    if actual_image != expected_image {
        return Err(format!(
            "training sample {} image pixels or recipe changed after snapshot creation",
            sample.sample_id
        ));
    }
    let encoded = trainer
        .encode_image(&rgb, crop.width as usize, crop.height as usize)
        .map_err(|error| error.to_string())?;
    let bytes = encoded.estimated_bytes();
    Ok(CachedTrainingImage {
        encoded,
        crop,
        bytes,
    })
}

fn training_image_digest(crop: &newvolim_portable::routes::PortableXyCrop, rgb: &[u8]) -> String {
    let mut digest = Sha256::new();
    digest.update(b"rozt.training-rgb-crop/v1\0");
    digest.update(crop.width.to_le_bytes());
    digest.update(crop.height.to_le_bytes());
    digest.update(crop.z.to_le_bytes());
    for value in crop.origin_xy.into_iter().chain(crop.extent_xy) {
        digest.update(value.to_bits().to_le_bytes());
    }
    digest.update(rgb);
    format!("{:x}", digest.finalize())
}

fn write_binary_mask_png(
    path: &Path,
    width: usize,
    height: usize,
    mask: &[bool],
) -> Result<(), String> {
    if mask.len() != width.saturating_mul(height) {
        return Err("qualitative preview mask dimensions do not match its pixels".into());
    }
    let width = u32::try_from(width).map_err(|_| "qualitative preview width exceeds u32")?;
    let height = u32::try_from(height).map_err(|_| "qualitative preview height exceeds u32")?;
    let mut rgba = Vec::with_capacity(mask.len().saturating_mul(4));
    for foreground in mask {
        rgba.extend_from_slice(if *foreground {
            &[255, 255, 255, 255]
        } else {
            &[0, 0, 0, 255]
        });
    }
    let frame =
        palace_png::RgbaFrame::new(width, height, rgba).map_err(|error| error.to_string())?;
    fs::write(path, palace_png::encode_rgba(&frame))
        .map_err(|error| format!("write qualitative preview {}: {error}", path.display()))
}

fn decode_training_mask(mask: &newvolim_protocol::SamRleMask) -> Result<Vec<bool>, String> {
    let pixels = (mask.width as usize)
        .checked_mul(mask.height as usize)
        .ok_or("training mask dimensions overflow")?;
    let mut decoded = Vec::with_capacity(pixels);
    let mut foreground = false;
    for run in &mask.runs {
        let end = decoded
            .len()
            .checked_add(*run as usize)
            .filter(|end| *end <= pixels)
            .ok_or("training mask RLE exceeds its dimensions")?;
        decoded.resize(end, foreground);
        foreground = !foreground;
    }
    if decoded.len() != pixels {
        return Err("training mask RLE is shorter than its dimensions".into());
    }
    Ok(decoded)
}

fn apply_training_image_recipe(
    session: &mut LocalSession,
    recipe: &SamWorkAreaImageRecipe,
) -> Result<(), String> {
    let layers = session.layer_channels();
    for layer in layers {
        let configured = recipe
            .channels
            .iter()
            .filter(|channel| channel.layer_id == layer.layer_id)
            .collect::<Vec<_>>();
        let visible = configured.iter().any(|channel| channel.enabled);
        session
            .set_layer_visible(newvolim_scene::LayerId(layer.layer_id), visible)
            .map_err(|error| error.to_string())?;
        if !visible {
            continue;
        }
        for enabled in [true, false] {
            for channel in configured
                .iter()
                .filter(|channel| channel.enabled == enabled)
            {
                let index = layer
                    .channels
                    .iter()
                    .position(|candidate| candidate.source_index == channel.source_index)
                    .ok_or("training image recipe refers to an absent channel")?;
                session
                    .set_channel_state(
                        newvolim_scene::LayerId(layer.layer_id),
                        index,
                        ChannelState {
                            enabled: channel.enabled,
                            color_srgb: channel.color_srgb,
                            window: newvolim_scene::ChannelWindow::new(
                                channel.window[0],
                                channel.window[1],
                            )
                            .map_err(|error| error.to_string())?,
                            opacity: channel.opacity,
                            inverted: channel.inverted,
                            volume_mode: newvolim_scene::ChannelVolumeMode::Volume,
                            isosurface_value: ((channel.window[0] + channel.window[1]) * 0.5)
                                as f32,
                        },
                    )
                    .map_err(|error| error.to_string())?;
            }
        }
    }
    Ok(())
}

fn blockflow_label_schema(snapshot: &AnnotationSnapshot) -> Result<LabelSchema, String> {
    let schema = LabelSchema {
        schema_id: snapshot.label_schema.schema_id.clone(),
        revision_id: snapshot.label_schema.revision_id.clone(),
        name: snapshot.label_schema.name.clone(),
        classes: snapshot
            .label_schema
            .classes
            .iter()
            .map(|class| AnnotationClass {
                class_id: class.class_id,
                name: class.name.clone(),
                color_rgba: class.color_rgba,
                parent_class_id: class.parent_class_id,
                description: class.description.clone(),
                ontology_term: class.ontology_term.clone(),
                disabled: class.disabled,
            })
            .collect(),
    };
    schema.validate().map_err(|error| error.to_string())?;
    Ok(schema)
}

fn blockflow_training_snapshot(
    snapshot: &AnnotationSnapshot,
) -> Result<AnnotationSnapshotManifest, String> {
    let manifest = AnnotationSnapshotManifest {
        schema_version: ANNOTATION_SNAPSHOT_SCHEMA_VERSION,
        snapshot_id: snapshot.snapshot_id.clone(),
        label_schema: blockflow_label_schema(snapshot)?,
        samples: snapshot
            .samples
            .iter()
            .map(|sample| {
                Ok(AnnotationSample {
                    sample_id: sample.sample_id.clone(),
                    image_source: ImageSourceRevision {
                        dataset_id: snapshot.dataset.clone(),
                        dataset_revision_id: snapshot.dataset_revision_id.clone(),
                        timepoint: sample.timepoint,
                        channel_indices: sample
                            .image_recipe
                            .channels
                            .iter()
                            .filter(|channel| channel.enabled)
                            .map(|channel| channel.source_index as u32)
                            .collect(),
                    },
                    result_id: sample.result_name.clone(),
                    result_revision_id: sample.result_revision_id.clone(),
                    object_id: sample.object_id,
                    class_id: sample.class_id,
                    mask_sha256: sample.final_mask_sha256.clone(),
                    image_sha256: sample
                        .image_rgb_sha256
                        .clone()
                        .ok_or("training sample has no image crop digest")?,
                    split: match sample.split {
                        AnnotationDataSplit::Train => DataSplit::Train,
                        AnnotationDataSplit::Validation => DataSplit::Validation,
                        AnnotationDataSplit::Test => DataSplit::Test,
                    },
                    bounds_xyz: sample.bounds_xyz,
                })
            })
            .collect::<Result<Vec<_>, String>>()?,
        split_seed: snapshot.split_seed,
        selection_query: snapshot.selection_query.clone(),
        created_by: Some(snapshot.created_by.clone()),
        created_at: Some(snapshot.created_at_ms.to_string()),
    };
    manifest.validate().map_err(|error| error.to_string())?;
    Ok(manifest)
}

fn select_single_channel(session: &mut LocalSession, selected: usize) -> Result<(), String> {
    let layer = session
        .layer_channels()
        .into_iter()
        .next()
        .ok_or("dataset has no image layer")?;
    let chosen = layer
        .channels
        .get(selected)
        .ok_or_else(|| format!("channel {selected} does not exist"))?
        .clone();
    session
        .set_channel_state(
            newvolim_scene::LayerId(layer.layer_id),
            selected,
            ChannelState {
                enabled: true,
                color_srgb: [255; 3],
                window: newvolim_scene::ChannelWindow::new(chosen.window_start, chosen.window_end)
                    .map_err(|e| e.to_string())?,
                opacity: 1.0,
                inverted: chosen.inverted,
                volume_mode: newvolim_scene::ChannelVolumeMode::Volume,
                isosurface_value: ((chosen.window_start + chosen.window_end) * 0.5) as f32,
            },
        )
        .map_err(|error| error.to_string())?;
    for channel in layer
        .channels
        .iter()
        .filter(|channel| channel.source_index != selected)
    {
        session
            .set_channel_state(
                newvolim_scene::LayerId(layer.layer_id),
                channel.source_index,
                ChannelState {
                    enabled: false,
                    color_srgb: channel.color_srgb,
                    window: newvolim_scene::ChannelWindow::new(
                        channel.window_start,
                        channel.window_end,
                    )
                    .map_err(|e| e.to_string())?,
                    opacity: channel.opacity,
                    inverted: channel.inverted,
                    volume_mode: newvolim_scene::ChannelVolumeMode::Volume,
                    isosurface_value: ((channel.window_start + channel.window_end) * 0.5) as f32,
                },
            )
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn render_core_labels(
    masks: &[AutomaticInstance],
    crop: &newvolim_portable::routes::PortableXyCrop,
    core: [usize; 4],
    z: usize,
    accepted: &mut Vec<AcceptedInstance>,
    scores: &mut HashMap<u64, f32>,
    next_id: &mut u64,
) -> Vec<u64> {
    let [x0, y0, x1, y1] = core;
    let mut labels = vec![0u64; (x1 - x0) * (y1 - y0)];
    let mut ordered = (0..masks.len()).collect::<Vec<_>>();
    ordered.sort_by(|&a, &b| {
        masks[a]
            .predicted_iou
            .total_cmp(&masks[b].predicted_iou)
            .then(a.cmp(&b))
    });
    for index in ordered {
        let mask = &masks[index];
        let sx = crop.extent_xy[0] / mask.width as f64;
        let sy = crop.extent_xy[1] / mask.height as f64;
        let seed = [
            crop.origin_xy[0] + mask.seed_xy[0] as f64 * sx,
            crop.origin_xy[1] + mask.seed_xy[1] as f64 * sy,
        ];
        if seed[0] < x0 as f64
            || seed[0] >= x1 as f64
            || seed[1] < y0 as f64
            || seed[1] >= y1 as f64
        {
            continue;
        }
        let bbox = [
            crop.origin_xy[0] + mask.bbox_xywh[0] as f64 * sx,
            crop.origin_xy[1] + mask.bbox_xywh[1] as f64 * sy,
            crop.origin_xy[0] + (mask.bbox_xywh[0] + mask.bbox_xywh[2]) as f64 * sx,
            crop.origin_xy[1] + (mask.bbox_xywh[1] + mask.bbox_xywh[3]) as f64 * sy,
        ];
        let id = accepted
            .iter()
            .filter(|old| old.z == z)
            .filter(|old| bbox_iou(old.bbox, bbox) >= 0.65)
            .min_by_key(|old| old.id)
            .map(|old| old.id)
            .unwrap_or_else(|| {
                let id = *next_id;
                *next_id = next_id.saturating_add(1);
                id
            });
        accepted.push(AcceptedInstance { z, bbox, id });
        scores
            .entry(id)
            .and_modify(|score| *score = score.max(mask.predicted_iou))
            .or_insert(mask.predicted_iou);
        for yy in y0..y1 {
            for xx in x0..x1 {
                let mx = ((xx as f64 + 0.5 - crop.origin_xy[0]) / sx).floor() as isize;
                let my = ((yy as f64 + 0.5 - crop.origin_xy[1]) / sy).floor() as isize;
                if mx >= 0
                    && my >= 0
                    && (mx as usize) < mask.width
                    && (my as usize) < mask.height
                    && mask.row_major[my as usize * mask.width + mx as usize]
                {
                    labels[(yy - y0) * (x1 - x0) + xx - x0] = id;
                }
            }
        }
    }
    labels
}

fn accumulate_object_stats(
    labels: &[u64],
    width: usize,
    origin_xyz: [u64; 3],
    scores: &HashMap<u64, f32>,
    measurements: &mut HashMap<u64, ObjectStats>,
) {
    for (index, &id) in labels.iter().enumerate() {
        if id == 0 {
            continue;
        }
        let xyz = [
            origin_xyz[0] + (index % width) as u64,
            origin_xyz[1] + (index / width) as u64,
            origin_xyz[2],
        ];
        let entry = measurements.entry(id).or_insert_with(|| ObjectStats {
            id,
            count: 0,
            sum_xyz: [0.0; 3],
            min_xyz: xyz,
            max_xyz_exclusive: xyz.map(|value| value + 1),
            predicted_iou: scores.get(&id).copied().unwrap_or(0.0),
        });
        entry.count += 1;
        for axis in 0..3 {
            entry.sum_xyz[axis] += xyz[axis] as f64;
            entry.min_xyz[axis] = entry.min_xyz[axis].min(xyz[axis]);
            entry.max_xyz_exclusive[axis] = entry.max_xyz_exclusive[axis].max(xyz[axis] + 1);
        }
        entry.predicted_iou = entry
            .predicted_iou
            .max(scores.get(&id).copied().unwrap_or(0.0));
    }
}

fn write_sam_object_table_staging(
    image_root: &Path,
    name: &str,
    job_id: &str,
    shape_xyz: [u64; 3],
    spacing_xyz: [f32; 3],
    mut rows: Vec<ObjectStats>,
) -> Result<PathBuf, String> {
    const ROW_CHUNK: usize = 2048;
    const TILE_ZYX: [u64; 3] = [32, 256, 256];
    let tables_root = image_root.join("tables");
    fs::create_dir_all(&tables_root)
        .map_err(|error| format!("create object-table parent: {error}"))?;
    ensure_zarr_group(&tables_root)?;
    let destination = tables_root.join(name);
    if destination.exists() {
        return Err(format!("object table {name} already exists"));
    }
    let staging = tables_root.join(format!(".{name}.rozt-{job_id}.partial"));
    if staging.exists() {
        return Err(format!(
            "object-table staging {} already exists",
            staging.display()
        ));
    }
    fs::create_dir_all(&staging)
        .map_err(|error| format!("create object-table staging: {error}"))?;
    write_json_atomic(
        &staging.join(".rozt-job-owner.json"),
        &json!({"jobId":job_id}),
    )?;

    let shape_zyx = [shape_xyz[2], shape_xyz[1], shape_xyz[0]];
    let grid_shape = shape_zyx
        .into_iter()
        .zip(TILE_ZYX)
        .map(|(extent, tile)| extent.div_ceil(tile))
        .collect::<Vec<_>>();
    let tile_id = |row: &ObjectStats| {
        let centroid = row.sum_xyz.map(|sum| sum / row.count.max(1) as f64);
        let tile = [
            centroid[2].max(0.0) as u64 / TILE_ZYX[0],
            centroid[1].max(0.0) as u64 / TILE_ZYX[1],
            centroid[0].max(0.0) as u64 / TILE_ZYX[2],
        ];
        (tile[0] * grid_shape[1] + tile[1]) * grid_shape[2] + tile[2]
    };
    rows.sort_unstable_by(|left, right| {
        let lc = left.sum_xyz.map(|sum| sum / left.count.max(1) as f64);
        let rc = right.sum_xyz.map(|sum| sum / right.count.max(1) as f64);
        tile_id(left)
            .cmp(&tile_id(right))
            .then(lc[2].total_cmp(&rc[2]))
            .then(lc[1].total_cmp(&rc[1]))
            .then(lc[0].total_cmp(&rc[0]))
            .then(left.id.cmp(&right.id))
    });

    let mut columns = vec![
        ColumnSpec::new("label_id", DType::U64, ColumnRole::Identity),
        ColumnSpec::new("centroid_z", DType::F32, ColumnRole::Coordinate),
        ColumnSpec::new("centroid_y", DType::F32, ColumnRole::Coordinate),
        ColumnSpec::new("centroid_x", DType::F32, ColumnRole::Coordinate),
        ColumnSpec::new("area_pixels", DType::U64, ColumnRole::Measurement),
        ColumnSpec::new("area_um2", DType::F32, ColumnRole::Measurement),
        ColumnSpec::new("volume_voxels", DType::U64, ColumnRole::Measurement),
        ColumnSpec::new("volume_um3", DType::F32, ColumnRole::Measurement),
        ColumnSpec::new("sam_score", DType::F32, ColumnRole::Measurement),
    ];
    for axis in ["z", "y", "x"] {
        columns.push(ColumnSpec::new(
            format!("bbox_{axis}0"),
            DType::U64,
            ColumnRole::Measurement,
        ));
        columns.push(ColumnSpec::new(
            format!("bbox_{axis}1"),
            DType::U64,
            ColumnRole::Measurement,
        ));
    }
    for column in &mut columns {
        match column.name.as_str() {
            "area_um2" => column.unit = Some("µm²".into()),
            "volume_um3" => column.unit = Some("µm³".into()),
            _ => {}
        }
    }
    let spatial_index = SpatialIndexSpec {
        coordinates: ["z", "y", "x"]
            .into_iter()
            .map(|axis| CoordinateColumn {
                axis: axis.into(),
                column: format!("centroid_{axis}"),
            })
            .collect(),
        tile_shape: TILE_ZYX.to_vec(),
        grid_shape: grid_shape.clone(),
        tile_order: "row_major".into(),
        within_tile_order: "lexicographic_coordinates_then_identity".into(),
        downsample: None,
    };
    let mut spec = TableSpec::new(
        rows.len() as u64,
        ROW_CHUNK as u64,
        "../../",
        "label_id",
        columns,
        spatial_index,
    );
    spec.region = Some(format!("../../labels/{name}"));
    let writer = TableWriter::create(&staging, spec).map_err(|error| error.to_string())?;
    let area_per_pixel = f64::from(spacing_xyz[0]) * f64::from(spacing_xyz[1]);
    let volume_per_voxel = area_per_pixel * f64::from(spacing_xyz[2]);
    for (chunk_index, chunk) in rows.chunks(ROW_CHUNK).enumerate() {
        let start = (chunk_index * ROW_CHUNK) as u64;
        let centroid =
            |row: &ObjectStats, axis: usize| (row.sum_xyz[axis] / row.count.max(1) as f64) as f32;
        writer
            .write_u64(
                "label_id",
                start,
                &chunk.iter().map(|row| row.id).collect::<Vec<_>>(),
            )
            .map_err(|error| error.to_string())?;
        for (name, axis) in [("centroid_z", 2), ("centroid_y", 1), ("centroid_x", 0)] {
            writer
                .write_f32(
                    name,
                    start,
                    &chunk
                        .iter()
                        .map(|row| centroid(row, axis))
                        .collect::<Vec<_>>(),
                )
                .map_err(|error| error.to_string())?;
        }
        for name in ["area_pixels", "volume_voxels"] {
            writer
                .write_u64(
                    name,
                    start,
                    &chunk.iter().map(|row| row.count).collect::<Vec<_>>(),
                )
                .map_err(|error| error.to_string())?;
        }
        writer
            .write_f32(
                "area_um2",
                start,
                &chunk
                    .iter()
                    .map(|row| (row.count as f64 * area_per_pixel) as f32)
                    .collect::<Vec<_>>(),
            )
            .map_err(|error| error.to_string())?;
        writer
            .write_f32(
                "volume_um3",
                start,
                &chunk
                    .iter()
                    .map(|row| (row.count as f64 * volume_per_voxel) as f32)
                    .collect::<Vec<_>>(),
            )
            .map_err(|error| error.to_string())?;
        writer
            .write_f32(
                "sam_score",
                start,
                &chunk
                    .iter()
                    .map(|row| row.predicted_iou)
                    .collect::<Vec<_>>(),
            )
            .map_err(|error| error.to_string())?;
        for (name, axis, maximum) in [
            ("bbox_z0", 2, false),
            ("bbox_z1", 2, true),
            ("bbox_y0", 1, false),
            ("bbox_y1", 1, true),
            ("bbox_x0", 0, false),
            ("bbox_x1", 0, true),
        ] {
            writer
                .write_u64(
                    name,
                    start,
                    &chunk
                        .iter()
                        .map(|row| {
                            if maximum {
                                row.max_xyz_exclusive[axis]
                            } else {
                                row.min_xyz[axis]
                            }
                        })
                        .collect::<Vec<_>>(),
                )
                .map_err(|error| error.to_string())?;
        }
    }
    let mut identities = rows
        .iter()
        .enumerate()
        .map(|(physical, row)| (row.id, physical as u64))
        .collect::<Vec<_>>();
    identities.sort_unstable();
    for (chunk_index, chunk) in identities.chunks(ROW_CHUNK).enumerate() {
        writer
            .write_identity_index(
                (chunk_index * ROW_CHUNK) as u64,
                &chunk.iter().map(|row| row.0).collect::<Vec<_>>(),
                &chunk.iter().map(|row| row.1).collect::<Vec<_>>(),
            )
            .map_err(|error| error.to_string())?;
    }
    let mut counts = vec![0_u64; grid_shape.iter().product::<u64>() as usize];
    for row in &rows {
        counts[tile_id(row) as usize] += 1;
    }
    let mut starts = vec![0_u64; counts.len()];
    let mut next = 0_u64;
    for (start, count) in starts.iter_mut().zip(&counts) {
        *start = next;
        next += count;
    }
    writer
        .write_spatial_index(&starts, &counts)
        .map_err(|error| error.to_string())?;
    writer.finish().map_err(|error| error.to_string())?;
    Ok(staging)
}

fn publish_sam_object_table(
    image_root: &Path,
    name: &str,
    job_id: &str,
    staging: &Path,
) -> Result<String, String> {
    if !marker_owned_by_job(staging, job_id)? {
        return Err("object-table staging ownership does not match this job".into());
    }
    let destination = image_root.join("tables").join(name);
    if destination.exists() {
        return Err(format!("object table {name} already exists"));
    }
    fs::rename(staging, &destination)
        .map_err(|error| format!("publish object table {}: {error}", destination.display()))?;
    Ok(name.into())
}

fn marker_owned_by_job(directory: &Path, job_id: &str) -> Result<bool, String> {
    let marker: serde_json::Value = serde_json::from_slice(
        &fs::read(directory.join(".rozt-job-owner.json"))
            .map_err(|error| format!("read object-table ownership: {error}"))?,
    )
    .map_err(|error| format!("parse object-table ownership: {error}"))?;
    Ok(marker.get("jobId").and_then(serde_json::Value::as_str) == Some(job_id))
}

fn ensure_zarr_group(root: &Path) -> Result<(), String> {
    let metadata = root.join("zarr.json");
    if metadata.exists() {
        return Ok(());
    }
    write_json_atomic(
        &metadata,
        &json!({"zarr_format":3,"node_type":"group","attributes":{}}),
    )
}

fn bbox_iou(a: [f64; 4], b: [f64; 4]) -> f64 {
    let ix = (a[2].min(b[2]) - a[0].max(b[0])).max(0.0);
    let iy = (a[3].min(b[3]) - a[1].max(b[1])).max(0.0);
    let i = ix * iy;
    let aa = (a[2] - a[0]).max(0.0) * (a[3] - a[1]).max(0.0);
    let ba = (b[2] - b[0]).max(0.0) * (b[3] - b[1]).max(0.0);
    if aa + ba - i > 0.0 {
        i / (aa + ba - i)
    } else {
        0.0
    }
}

fn write_json_atomic(path: &Path, value: &impl Serialize) -> Result<(), String> {
    let parent = path.parent().ok_or("output path has no parent")?;
    fs::create_dir_all(parent).map_err(|error| format!("create {}: {error}", parent.display()))?;
    let temporary = path.with_extension("tmp");
    let bytes = serde_json::to_vec_pretty(value).map_err(|error| error.to_string())?;
    fs::write(&temporary, bytes)
        .map_err(|error| format!("write {}: {error}", temporary.display()))?;
    fs::rename(&temporary, path).map_err(|error| format!("publish {}: {error}", path.display()))
}

fn append_jsonl(path: &Path, value: &impl Serialize) -> Result<(), String> {
    let parent = path.parent().ok_or("history path has no parent")?;
    fs::create_dir_all(parent).map_err(|error| format!("create {}: {error}", parent.display()))?;
    let mut output = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|error| format!("open {}: {error}", path.display()))?;
    serde_json::to_writer(&mut output, value).map_err(|error| error.to_string())?;
    output.write_all(b"\n").map_err(|error| error.to_string())?;
    output.sync_data().map_err(|error| error.to_string())
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sam_measurements_publish_as_native_spatial_table() {
        let root = tempfile::tempdir().unwrap();
        let rows = vec![
            ObjectStats {
                id: 9,
                count: 4,
                sum_xyz: [42.0, 82.0, 0.0],
                min_xyz: [9, 19, 0],
                max_xyz_exclusive: [12, 22, 1],
                predicted_iou: 0.91,
            },
            ObjectStats {
                id: 3,
                count: 2,
                sum_xyz: [620.0, 20.0, 2.0],
                min_xyz: [309, 9, 1],
                max_xyz_exclusive: [312, 12, 2],
                predicted_iou: 0.8,
            },
        ];
        let staging = write_sam_object_table_staging(
            root.path(),
            "sam-cells",
            "job-1",
            [512, 256, 4],
            [0.5, 0.5, 2.0],
            rows,
        )
        .unwrap();
        publish_sam_object_table(root.path(), "sam-cells", "job-1", &staging).unwrap();
        let reader =
            ngff_object_table::TableReader::open(root.path().join("tables/sam-cells")).unwrap();
        assert_eq!(reader.spec().row_count, 2);
        let mut ids = reader.read_u64("label_id", 0..2).unwrap();
        ids.sort_unstable();
        assert_eq!(ids, [3, 9]);
        assert_eq!(reader.read_u64("area_pixels", 0..2).unwrap(), [4, 2]);
        assert_eq!(
            reader.spec().region.as_deref(),
            Some("../../labels/sam-cells")
        );
    }
}
