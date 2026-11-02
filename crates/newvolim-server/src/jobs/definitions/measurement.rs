use super::model::{
    JobAvailability, JobDefinitionDescriptor, JobExecutionClass, JobImplementationPolicy,
    JobPreviewPolicy, JobResourcePolicy, JobRetryPolicy, MutationContract, PayloadBindingHints,
    SeparateOutputStaging,
};
use crate::jobs::repository::domain::{OwnedArtifact, OwnedArtifactInventory};
use crate::jobs::repository::legacy_result::{legacy_dataset, legacy_string, legacy_u64};
use newvolim_protocol::{
    BuiltinJobDefinition, JobDefinition as TypedJobDefinition, JobManifest, JobResultDocument,
    MeasureLabelsJob, MeasureLabelsJobPayload, PublicationMode,
};
use serde_json::Value;

use super::{
    decode_job_payload, descriptor, push_owned, ArtifactCallback, PayloadBindingsCallback,
    ResultDecoderCallback, ServerJobDefinition, ValidationCallback,
};

fn measure_payload_bindings(payload: &Value) -> Result<PayloadBindingHints, String> {
    let payload: MeasureLabelsJobPayload = serde_json::from_value(payload.clone())
        .map_err(|error| format!("invalid measure-label payload: {error}"))?;
    Ok(PayloadBindingHints {
        channel: Some(payload.channel),
        timepoint: Some(payload.timepoint as usize),
        label: Some(payload.label_name),
        named_channel: None,
    })
}

fn measure_artifacts(m: &JobManifest) -> Result<OwnedArtifactInventory, String> {
    let p: MeasureLabelsJobPayload = serde_json::from_value(m.payload.clone())
        .map_err(|e| format!("stored measurement payload is invalid: {e}"))?;
    push_owned(
        m,
        vec![OwnedArtifact::ObjectTableAttempt {
            result_name: p.result_name.trim().into(),
        }],
    )
}

#[cfg(feature = "job-measure")]
impl ServerJobDefinition for MeasureLabelsJob {
    fn execute_external(
        context: &crate::jobs::execution_contract::RunnerContext<'_>,
        payload: Self::Payload,
    ) -> Result<(), String> {
        crate::jobs::runner::execute_measure_labels(context, payload)
    }
    const DESCRIPTOR: JobDefinitionDescriptor = descriptor!(
        MeasureLabels,
        1,
        "Measure label objects",
        "Build a native spatial object table from an existing label result.",
        true,
        Batch,
        Always,
        Default,
        None,
        &["tables"],
        true,
        true,
        true,
        ".zarr",
        CloneInput,
        None,
        None,
        false
    );
    const VALIDATE: ValidationCallback = validate_measure;
    const ARTIFACTS: ArtifactCallback = measure_artifacts;
    const DECODE_RESULT: ResultDecoderCallback = decode_labels;
    const PAYLOAD_BINDINGS: PayloadBindingsCallback = measure_payload_bindings;
}

pub(super) fn decode_labels(value: Value) -> Result<JobResultDocument, String> {
    Ok(JobResultDocument::LabelObjects {
        label: legacy_string(&value, "label"),
        table: legacy_string(&value, "table"),
        objects: legacy_u64(&value, "objects"),
        review_required: value
            .get("reviewRequired")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        reviewed_at_ms: legacy_u64(&value, "reviewedAtMs"),
        output_dataset: legacy_dataset(&value, "outputDataset"),
        output_root_id: legacy_string(&value, "outputRootId"),
    })
}

fn validate_measure(value: Value) -> Result<Value, String> {
    let payload = decode_job_payload::<MeasureLabelsJob>(MeasureLabelsJob::KIND.id(), value)?;
    let safe = |name: &str| {
        let name = name.trim();
        !name.is_empty() && !name.starts_with('.') && !name.contains('/') && !name.contains('\\')
    };
    if !safe(&payload.label_name) || !safe(&payload.result_name) {
        return Err("label and result names must each be one safe path component".into());
    }
    serde_json::to_value(payload).map_err(|error| error.to_string())
}
