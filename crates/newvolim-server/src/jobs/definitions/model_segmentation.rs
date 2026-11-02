use std::ffi::OsString;

use super::model::{
    DefinitionRuntime, JobAvailability, JobDefinitionDescriptor, JobExecutionClass,
    JobImplementationPolicy, JobPreviewPolicy, JobResourcePolicy, JobRetryPolicy, MutationContract,
    PayloadBindingHints, SeparateOutputStaging,
};
use crate::jobs::repository::artifact_identity::model_artifact;
use crate::jobs::repository::domain::{
    ModelJobConfig, OwnedArtifact, OwnedArtifactInventory, ResolvedJobInput,
};
use newvolim_protocol::{
    BuiltinJobDefinition, CellposeJob, CellposeJobPayload, JobArtifact,
    JobDefinition as TypedJobDefinition, JobManifest, PublicationMode, StardistJob,
    StardistJobPayload,
};
use serde_json::Value;

use super::{
    decode_job_payload, decode_labels, descriptor, push_owned, validate_model_payload,
    ArtifactCallback, EnvironmentCallback, ModelArtifactCallback, PayloadBindingsCallback,
    ResultDecoderCallback, ServerJobDefinition, ValidationCallback,
};

#[cfg(feature = "job-cellpose")]
impl ServerJobDefinition for CellposeJob {
    fn execute_external(
        context: &crate::jobs::execution_contract::RunnerContext<'_>,
        payload: Self::Payload,
    ) -> Result<(), String> {
        crate::jobs::runner::execute_cellpose(context, payload)
    }
    const DESCRIPTOR: JobDefinitionDescriptor = descriptor!(
        Cellpose,
        1,
        "Cellpose segmentation",
        "Run the configured Cellpose OME-Zarr executable as a durable batch job.",
        true,
        Batch,
        Cellpose,
        Default,
        Cellpose,
        &["labels", "tables"],
        true,
        true,
        true,
        ".zarr",
        CloneInput,
        None,
        None,
        false
    );
    const VALIDATE: ValidationCallback = validate_cellpose;
    const ARTIFACTS: ArtifactCallback = cellpose_artifacts;
    const DECODE_RESULT: ResultDecoderCallback = decode_labels;
    const ENVIRONMENT: EnvironmentCallback = cellpose_definition_environment;
    const MODEL_ARTIFACTS: ModelArtifactCallback = cellpose_model_artifacts;
    const PAYLOAD_BINDINGS: PayloadBindingsCallback = cellpose_payload_bindings;
}

#[cfg(feature = "job-stardist")]
impl ServerJobDefinition for StardistJob {
    fn execute_external(
        context: &crate::jobs::execution_contract::RunnerContext<'_>,
        payload: Self::Payload,
    ) -> Result<(), String> {
        crate::jobs::runner::execute_stardist(context, payload)
    }
    const DESCRIPTOR: JobDefinitionDescriptor = descriptor!(
        Stardist,
        1,
        "StarDist segmentation",
        "Run the configured StarDist OME-Zarr executable as a durable batch job.",
        true,
        Batch,
        Stardist,
        Default,
        Stardist,
        &["labels", "tables"],
        true,
        true,
        true,
        ".zarr",
        CloneInput,
        None,
        None,
        false
    );
    const VALIDATE: ValidationCallback = validate_stardist;
    const ARTIFACTS: ArtifactCallback = stardist_artifacts;
    const DECODE_RESULT: ResultDecoderCallback = decode_labels;
    const ENVIRONMENT: EnvironmentCallback = stardist_definition_environment;
    const MODEL_ARTIFACTS: ModelArtifactCallback = stardist_model_artifacts;
    const PAYLOAD_BINDINGS: PayloadBindingsCallback = stardist_payload_bindings;
}

pub(super) fn cellpose_payload_bindings(payload: &Value) -> Result<PayloadBindingHints, String> {
    let payload: CellposeJobPayload = serde_json::from_value(payload.clone())
        .map_err(|error| format!("invalid Cellpose payload: {error}"))?;
    Ok(PayloadBindingHints {
        channel: Some(payload.channel),
        timepoint: Some(0),
        ..Default::default()
    })
}

pub(super) fn stardist_payload_bindings(payload: &Value) -> Result<PayloadBindingHints, String> {
    let payload: StardistJobPayload = serde_json::from_value(payload.clone())
        .map_err(|error| format!("invalid StarDist payload: {error}"))?;
    Ok(PayloadBindingHints {
        channel: Some(payload.channel),
        timepoint: Some(0),
        ..Default::default()
    })
}

fn configured_model_environment(
    definition_id: &str,
    config: Option<&ModelJobConfig>,
    _input: &ResolvedJobInput,
    environment: &mut Vec<(OsString, OsString)>,
) -> Result<(), String> {
    let config =
        config.ok_or_else(|| format!("{definition_id} model runtime is not configured"))?;
    environment.push((
        "ROZT_MODEL_EXECUTABLE".into(),
        config.executable.as_os_str().to_owned(),
    ));
    environment.push((
        "ROZT_MODEL_PATH".into(),
        config.model.as_os_str().to_owned(),
    ));
    if let Some(weights) = &config.weights {
        environment.push(("ROZT_MODEL_WEIGHTS".into(), weights.as_os_str().to_owned()));
    }
    Ok(())
}

pub(super) fn cellpose_definition_environment(
    runtime: &DefinitionRuntime<'_>,
    _manifest: &JobManifest,
    input: &ResolvedJobInput,
    environment: &mut Vec<(OsString, OsString)>,
) -> Result<(), String> {
    configured_model_environment(CellposeJob::KIND.id(), runtime.cellpose, input, environment)
}

pub(super) fn stardist_definition_environment(
    runtime: &DefinitionRuntime<'_>,
    _manifest: &JobManifest,
    input: &ResolvedJobInput,
    environment: &mut Vec<(OsString, OsString)>,
) -> Result<(), String> {
    configured_model_environment(StardistJob::KIND.id(), runtime.stardist, input, environment)
}

pub(super) fn cellpose_artifacts(m: &JobManifest) -> Result<OwnedArtifactInventory, String> {
    let p: CellposeJobPayload = serde_json::from_value(m.payload.clone())
        .map_err(|e| format!("stored Cellpose payload is invalid for ownership: {e}"))?;
    push_owned(
        m,
        vec![OwnedArtifact::ModelSegmentationAttempt {
            result_name: p.result_name.trim().into(),
        }],
    )
}

pub(super) fn stardist_artifacts(m: &JobManifest) -> Result<OwnedArtifactInventory, String> {
    let p: StardistJobPayload = serde_json::from_value(m.payload.clone())
        .map_err(|e| format!("stored StarDist payload is invalid for ownership: {e}"))?;
    push_owned(
        m,
        vec![OwnedArtifact::ModelSegmentationAttempt {
            result_name: p.result_name.trim().into(),
        }],
    )
}

fn configured_model_artifacts(
    config: Option<&ModelJobConfig>,
) -> Result<(Option<JobArtifact>, Option<JobArtifact>), String> {
    let Some(config) = config else {
        return Ok((None, None));
    };
    Ok((
        Some(model_artifact(&config.model)?),
        config.weights.as_deref().map(model_artifact).transpose()?,
    ))
}

pub(super) fn cellpose_model_artifacts(
    runtime: &DefinitionRuntime<'_>,
    _payload: &Value,
) -> Result<(Option<JobArtifact>, Option<JobArtifact>), String> {
    configured_model_artifacts(runtime.cellpose)
}

pub(super) fn stardist_model_artifacts(
    runtime: &DefinitionRuntime<'_>,
    _payload: &Value,
) -> Result<(Option<JobArtifact>, Option<JobArtifact>), String> {
    configured_model_artifacts(runtime.stardist)
}

pub(super) fn validate_cellpose(value: Value) -> Result<Value, String> {
    let definition = CellposeJob::KIND.id();
    let payload = decode_job_payload::<CellposeJob>(definition, value)?;
    validate_model_payload(
        definition,
        &payload.result_name,
        payload.halo,
        &payload.blocks,
    )?;
    if payload.batch_size == 0
        || payload.replace
        || payload.diameter.is_some_and(|v| !v.is_finite() || v <= 0.0)
        || !payload.cellprob_threshold.is_finite()
        || !payload.flow_threshold.is_finite()
        || !payload.empty_below.is_finite()
    {
        return Err(format!("invalid {definition} model parameters"));
    }
    serde_json::to_value(payload).map_err(|error| error.to_string())
}

pub(super) fn validate_stardist(value: Value) -> Result<Value, String> {
    let definition = StardistJob::KIND.id();
    let payload = decode_job_payload::<StardistJob>(definition, value)?;
    validate_model_payload(
        definition,
        &payload.result_name,
        payload.halo,
        &payload.blocks,
    )?;
    let probability = payload.probability_threshold;
    let nms = payload.nms_threshold;
    if !payload.low.is_finite()
        || payload.replace
        || !payload.high.is_finite()
        || payload.low >= payload.high
        || probability.is_some_and(|v| !v.is_finite() || !(0.0..=1.0).contains(&v))
        || nms.is_some_and(|v| !v.is_finite() || !(0.0..=1.0).contains(&v))
        || !payload.empty_below.is_finite()
    {
        return Err(format!("invalid {definition} model parameters"));
    }
    serde_json::to_value(payload).map_err(|error| error.to_string())
}
