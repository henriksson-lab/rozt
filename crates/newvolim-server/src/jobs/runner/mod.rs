use std::{
    collections::HashMap,
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

use arrow_array::{ArrayRef, Float64Array, RecordBatch, UInt32Array, UInt64Array};
use arrow_schema::{DataType as ArrowDataType, Field as ArrowField, Schema as ArrowSchema};

use crate::jobs::execution_contract::RunnerContext;
#[cfg(feature = "job-sam")]
use blockflow::sam::{AutomaticGenerator, AutomaticInstance, Sam2Variant};
#[cfg(feature = "job-collection")]
use blockflow_embedding::{DenseFeatures, EmbeddingResult, UmapOptions};
use newvolim_portable::{
    render::slices::{portable_xy_crop_rgba, rgba_over_black_rgb},
    session::{DatasetPixels, LocalSession},
};
use newvolim_protocol::{
    BuildCollectionJobPayload, BuildPyramidJobPayload, CellposeJobPayload, CollectionColumn,
    CollectionColumnRole, CollectionColumnType, CollectionEmbedding,
    CollectionEmbeddingComputation, CollectionEmbeddingDiagnostics, CollectionManifest,
    CollectionProvenance, CollectionSource, InspectDatasetJobPayload, JobArtifactKind, JobManifest,
    MeasureLabelsJobPayload, RegisterMergeJobPayload, StardistJobPayload,
};
#[cfg(feature = "job-sam")]
use newvolim_protocol::{SamWholeImageJobPayload, TrainSamDecoderJobPayload};
#[cfg(feature = "job-sam")]
use newvolim_scene::ChannelState;
use ngff_object_table::{
    ColumnRole, ColumnSpec, CoordinateColumn, DType, SpatialIndexSpec, TableSpec, TableWriter,
};
use serde_json::json;

use crate::inspect_job;

mod execution_support;
#[cfg(feature = "job-search")]
mod search;
#[cfg(feature = "job-search")]
pub(crate) use search::execute_external_search;
use execution_support::{now_ms, write_json_atomic};

/// Stack for the job thread. Job code recurses through deep decoder and pyramid call chains that
/// fit Linux's 8 MiB main-thread stack but overflow the 1 MiB main thread of Windows executables.
const RUNNER_STACK_BYTES: usize = 64 * 1024 * 1024;

pub fn main() {
    let result = std::thread::Builder::new()
        .name("rozt-job".into())
        .stack_size(RUNNER_STACK_BYTES)
        .spawn(run)
        .map_err(|error| format!("start the job thread: {error}"))
        .and_then(|job| job.join().map_err(|_| "the job thread panicked".to_owned())?);
    if let Err(error) = result {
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

    let definition = crate::jobs::definitions::catalog::definition(&manifest.definition_id)?;
    if !crate::jobs::definitions::catalog::accepts_persisted_version(
        definition,
        manifest.definition_version,
    ) {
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
    crate::jobs::definitions::external_execution_for(&manifest.definition_id)?.ok_or_else(|| {
        format!(
            "definition {} is registered as embedded-only and cannot run in rozt-job-runner",
            manifest.definition_id
        )
    })?(&context)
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

#[cfg(feature = "job-sam")]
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

#[cfg(feature = "job-sam")]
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

#[cfg(feature = "job-bead")]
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

#[cfg(feature = "job-collection")]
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

#[cfg(feature = "job-collection")]
mod collection;
#[cfg(feature = "job-collection")]
mod collection_embedding;
#[cfg(feature = "job-collection")]
mod collection_io;
#[cfg(feature = "job-collection")]
use collection::run_build_collection;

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

mod model_execution;
use model_execution::{run_model_executable, ModelInvocation};

mod label_measurement;
use label_measurement::run_label_measurement;

mod pyramid;
use pyramid::run_build_pyramid;

mod artifact_validation;
use artifact_validation::{
    validate_artifact, validate_compute_environment, validate_executable_implementation,
};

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

#[cfg(feature = "job-sam")]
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
    let spacing_xyz = newvolim_portable::render::rays::level_zero_spacing_xyz(&session)?;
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
        let review = crate::jobs::review::SamJobReview {
            schema_version: crate::jobs::review::SAM_REVIEW_SCHEMA_VERSION,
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

#[cfg(feature = "job-sam")]
mod training;
#[cfg(feature = "job-sam")]
use training::run_train_sam_decoder;

#[cfg(feature = "job-sam")]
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
        .filter(|channel| usize::try_from(channel.source_index).ok() != Some(selected))
    {
        let source_index = usize::try_from(channel.source_index)
            .map_err(|_| "channel index exceeds this platform")?;
        session
            .set_channel_state(
                newvolim_scene::LayerId(layer.layer_id),
                source_index,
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

#[cfg(feature = "job-sam")]
fn render_core_labels(
    masks: &[AutomaticInstance],
    crop: &newvolim_portable::render::model::PortableXyCrop,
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
