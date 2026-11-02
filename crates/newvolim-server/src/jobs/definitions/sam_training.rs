use std::ffi::OsString;

use newvolim_protocol::{
    BuiltinJobDefinition, JobArtifact, JobDefinition as TypedJobDefinition, JobManifest,
    JobResultDocument, LegacyTrainSam2DecoderJob, PublicationMode, SamWholeImageJob,
    SamWholeImageJobPayload, TrainSamDecoderJob, TrainSamDecoderJobPayload,
};
use serde_json::Value;
use uuid::Uuid;

use super::model::{
    DefinitionRuntime, JobAvailability, JobDefinitionDescriptor, JobExecutionClass,
    JobImplementationPolicy, JobPreviewPolicy, JobResourcePolicy, JobRetryPolicy, MutationContract,
    PayloadBindingHints, SeparateOutputStaging,
};
use super::{
    decode_job_payload, decode_labels, descriptor, push_owned, validate_training_payload,
    ArtifactCallback, EnvironmentCallback, LaunchValidationCallback, ModelArtifactCallback,
    PayloadBindingsCallback, ResultDecoderCallback, ServerJobDefinition, ValidationCallback,
    TRAIN_SAM_DECODER_DEFINITION,
};
use crate::jobs::repository::artifact_identity::model_artifact;
use crate::jobs::repository::domain::{OwnedArtifact, OwnedArtifactInventory, ResolvedJobInput};
use crate::jobs::repository::legacy_result::{legacy_string, legacy_u64};
use crate::jobs::repository::persistence::read_json;

#[cfg(feature = "job-sam")]
impl ServerJobDefinition for SamWholeImageJob {
    fn execute_external(
        context: &crate::jobs::execution_contract::RunnerContext<'_>,
        payload: Self::Payload,
    ) -> Result<(), String> {
        crate::jobs::runner::execute_sam_whole_image(context, payload)
    }
    const DESCRIPTOR: JobDefinitionDescriptor = descriptor!(
        SamWholeImage,
        1,
        "SAM whole image",
        "Run windowed automatic SAM and publish an OME-Zarr label pyramid.",
        true,
        Batch,
        SamAutomatic,
        Default,
        None,
        &["labels", "tables"],
        true,
        true,
        true,
        ".zarr",
        CloneInput,
        SamLabel,
        None,
        false
    );
    const VALIDATE: ValidationCallback = validate_sam;
    const ARTIFACTS: ArtifactCallback = sam_artifacts;
    const DECODE_RESULT: ResultDecoderCallback = decode_labels;
    const MODEL_ARTIFACTS: ModelArtifactCallback = sam_model_artifacts;
    const PAYLOAD_BINDINGS: PayloadBindingsCallback = sam_payload_bindings;
}

#[cfg(feature = "job-sam")]
impl ServerJobDefinition for TrainSamDecoderJob {
    fn execute_external(
        context: &crate::jobs::execution_contract::RunnerContext<'_>,
        payload: Self::Payload,
    ) -> Result<(), String> {
        crate::jobs::runner::execute_train_sam_decoder(context, payload)
    }
    const DESCRIPTOR: JobDefinitionDescriptor = descriptor!(
        TrainSamDecoder,
        1,
        "Train SAM mask decoder",
        "Fine-tune the selected native SAM mask decoder and publish an immutable child model revision.",
        true,
        Batch,
        SamTraining,
        Default,
        None,
        &[],
        true,
        true,
        true,
        ".zarr",
        CloneInput,
        None,
        None,
        false
    );
    const VALIDATE: ValidationCallback = validate_training;
    const VALIDATE_LAUNCH: LaunchValidationCallback = training_launch_validation;
    const ARTIFACTS: ArtifactCallback = training_artifacts;
    const DECODE_RESULT: ResultDecoderCallback = decode_training;
    const ENVIRONMENT: EnvironmentCallback = training_definition_environment;
    const CATALOG_ADVERTISED: bool = false;
    const RESOLUTION: super::model::JobResolutionCallbacks = super::resolution::TRAINING_RESOLUTION;
    const MODEL_ARTIFACTS: ModelArtifactCallback = training_model_artifacts;
}

#[cfg(feature = "job-sam")]
impl ServerJobDefinition for LegacyTrainSam2DecoderJob {
    fn execute_external(
        context: &crate::jobs::execution_contract::RunnerContext<'_>,
        payload: Self::Payload,
    ) -> Result<(), String> {
        crate::jobs::runner::execute_train_sam_decoder(context, payload)
    }
    const DESCRIPTOR: JobDefinitionDescriptor = descriptor!(
        LegacyTrainSam2Decoder,
        1,
        "Legacy SAM2 decoder training",
        "Legacy persisted definition retained for recovery and retry migration.",
        true,
        Batch,
        LegacyOnly,
        Default,
        None,
        &[],
        true,
        true,
        true,
        ".zarr",
        CloneInput,
        None,
        Some(TRAIN_SAM_DECODER_DEFINITION),
        false
    );
    const VALIDATE: ValidationCallback = validate_legacy_training;
    const VALIDATE_LAUNCH: LaunchValidationCallback = training_launch_validation;
    const ARTIFACTS: ArtifactCallback = training_artifacts;
    const DECODE_RESULT: ResultDecoderCallback = decode_training;
    const ENVIRONMENT: EnvironmentCallback = training_definition_environment;
    const CATALOG_ADVERTISED: bool = false;
    const RESOLUTION: super::model::JobResolutionCallbacks = super::resolution::TRAINING_RESOLUTION;
    const MODEL_ARTIFACTS: ModelArtifactCallback = training_model_artifacts;
}

pub(super) fn sam_payload_bindings(payload: &Value) -> Result<PayloadBindingHints, String> {
    let payload: SamWholeImageJobPayload = serde_json::from_value(payload.clone())
        .map_err(|error| format!("invalid SAM payload: {error}"))?;
    Ok(PayloadBindingHints {
        channel: Some(payload.channel),
        timepoint: Some(payload.timepoint as usize),
        ..Default::default()
    })
}

pub(super) fn training_launch_validation(id: &str, value: Value) -> Result<Value, String> {
    let payload: TrainSamDecoderJobPayload =
        serde_json::from_value(value).map_err(|error| format!("invalid {id} payload: {error}"))?;
    if payload.snapshot_id.trim().is_empty()
        || payload.base_model_revision_id.trim().is_empty()
        || payload.output_model_id.trim().is_empty()
        || payload.epochs == 0
        || !payload.learning_rate.is_finite()
        || payload.learning_rate <= 0.0
    {
        return Err(format!("invalid {id} training parameters"));
    }
    serde_json::to_value(payload).map_err(|error| error.to_string())
}

pub(super) fn training_definition_environment(
    runtime: &DefinitionRuntime<'_>,
    manifest: &JobManifest,
    _input: &ResolvedJobInput,
    environment: &mut Vec<(OsString, OsString)>,
) -> Result<(), String> {
    let Some(source_id) = manifest.retry_of.as_deref() else {
        return Ok(());
    };
    Uuid::parse_str(source_id)
        .map_err(|_| "training retry source is not a valid job ID".to_owned())?;
    let source_directory = runtime.job_root.join(source_id);
    let source_manifest: JobManifest = read_json(&source_directory.join("manifest.json"))?;
    if source_manifest.definition_id != manifest.definition_id
        || source_manifest.payload != manifest.payload
    {
        return Err("training retry source contract differs from this job".into());
    }
    let source_training = source_directory.join("training");
    if source_training.join("checkpoint.json").is_file() {
        environment.push((
            "ROZT_TRAINING_RESUME_FROM".into(),
            source_training.as_os_str().to_owned(),
        ));
    }
    Ok(())
}

pub(super) fn sam_artifacts(m: &JobManifest) -> Result<OwnedArtifactInventory, String> {
    let p: SamWholeImageJobPayload = serde_json::from_value(m.payload.clone())
        .map_err(|e| format!("stored SAM payload is invalid for ownership: {e}"))?;
    push_owned(
        m,
        vec![
            OwnedArtifact::SamLabelAttempt {
                result_name: p.result_name.trim().into(),
            },
            OwnedArtifact::SamObjectTableAttempt {
                result_name: p.result_name.trim().into(),
            },
        ],
    )
}

pub(super) fn training_artifacts(m: &JobManifest) -> Result<OwnedArtifactInventory, String> {
    let p: TrainSamDecoderJobPayload = serde_json::from_value(m.payload.clone())
        .map_err(|e| format!("stored training payload is invalid for ownership: {e}"))?;
    push_owned(
        m,
        vec![
            OwnedArtifact::ModelTrainingAttempt {
                model_id: p.output_model_id,
            },
            OwnedArtifact::JobDirectory {
                relative_path: "training".into(),
            },
        ],
    )
}

pub(super) fn sam_model_artifacts(
    runtime: &DefinitionRuntime<'_>,
    _payload: &Value,
) -> Result<(Option<JobArtifact>, Option<JobArtifact>), String> {
    runtime
        .sam_checkpoint
        .map(|path| model_artifact(path).map(|artifact| (Some(artifact), None)))
        .unwrap_or(Ok((None, None)))
}

pub(super) fn training_model_artifacts(
    runtime: &DefinitionRuntime<'_>,
    payload: &Value,
) -> Result<(Option<JobArtifact>, Option<JobArtifact>), String> {
    let family = payload
        .get("baseModelFamily")
        .and_then(Value::as_str)
        .ok_or("training payload has no trusted base model family")?;
    let path = match family {
        "sam1-vit" => runtime.sam1_checkpoint,
        "sam2.1-hiera" => runtime.sam_checkpoint,
        "sam2.1-hiera-small" => runtime.sam2_small_checkpoint,
        "sam2.1-hiera-base-plus" => runtime.sam2_base_plus_checkpoint,
        "sam2.1-hiera-large" => runtime.sam2_large_checkpoint,
        _ => None,
    }
    .ok_or_else(|| format!("no checkpoint configured for model family {family}"))?;
    Ok((Some(model_artifact(path)?), None))
}

pub(super) fn decode_training(value: Value) -> Result<JobResultDocument, String> {
    Ok(JobResultDocument::ModelTraining {
        model_id: legacy_string(&value, "modelId").unwrap_or_default(),
        revision_id: legacy_string(&value, "revisionId").unwrap_or_default(),
        snapshot_id: legacy_string(&value, "snapshotId").unwrap_or_default(),
        completed: legacy_u64(&value, "completed").unwrap_or(0),
        tasks: legacy_u64(&value, "tasks").unwrap_or(0),
    })
}

pub(super) fn validate_sam(value: Value) -> Result<Value, String> {
    let definition = SamWholeImageJob::KIND.id();
    let payload = decode_job_payload::<SamWholeImageJob>(definition, value)?;
    if payload.result_name.trim().is_empty()
        || payload.window_size < 256
        || payload.window_size > 2048
        || payload.overlap.saturating_mul(2) >= payload.window_size
        || payload.points_per_side == 0
        || payload.points_per_batch == 0
        || payload
            .z_start
            .zip(payload.z_end)
            .is_some_and(|(start, end)| start >= end)
    {
        return Err(format!(
            "invalid {definition} window, z range, or result name"
        ));
    }
    serde_json::to_value(payload).map_err(|error| error.to_string())
}

pub(super) fn validate_training(value: Value) -> Result<Value, String> {
    validate_training_payload::<TrainSamDecoderJob>(TrainSamDecoderJob::KIND.id(), value)
}

pub(super) fn validate_legacy_training(value: Value) -> Result<Value, String> {
    validate_training_payload::<LegacyTrainSam2DecoderJob>(
        LegacyTrainSam2DecoderJob::KIND.id(),
        value,
    )
}
