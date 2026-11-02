use std::{
    collections::{BTreeMap, HashMap},
    env, fs,
    path::{Path, PathBuf},
    time::Instant,
};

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
use blockflow::sam::{BoxPrompt, PointPrompt, PromptSet, Sam2Variant};
use blockflow::sam_training::{
    simulate_point_prompts, NativeSamDecoderExample, NativeSamDecoderTrainingSession,
    NativeSamEncodedImage, Sam1DecoderTrainingSession, Sam2DecoderLossConfig,
    Sam2DecoderTrainingSession, Sam2TrainingCheckpointMetadata, Sam2TrainingDevice,
};
use newvolim_portable::{
    render::slices::{portable_xy_crop_rgba, rgba_over_black_rgb},
    session::{DatasetPixels, LocalSession},
};
use newvolim_protocol::{
    AnnotationDataSplit, AnnotationSnapshot, JobManifest, SamWorkAreaImageRecipe,
    TrainSamDecoderJobPayload,
};
use newvolim_scene::ChannelState;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

use super::execution_support::{append_jsonl, now_ms, path_sha256, write_json_atomic};

const TRAINING_CHECKPOINT_POINTER_SCHEMA_VERSION: u32 = 1;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TrainingCheckpointPointer {
    schema_version: u32,
    completed_epochs: u32,
    resume_key: String,
}

struct CachedTrainingImage {
    encoded: NativeSamEncodedImage,
    crop: newvolim_portable::render::model::PortableXyCrop,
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

pub(super) fn run_train_sam_decoder(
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

fn training_image_digest(
    crop: &newvolim_portable::render::model::PortableXyCrop,
    rgb: &[u8],
) -> String {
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
