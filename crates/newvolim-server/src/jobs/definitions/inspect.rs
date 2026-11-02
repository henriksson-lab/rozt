use super::model::{
    EmbeddedExecution, EmbeddedExecutionFuture, EmbeddedExecutionPort, JobAvailability,
    JobDefinitionDescriptor, JobExecutionClass, JobImplementationPolicy, JobPreviewPolicy,
    JobResourcePolicy, JobRetryPolicy, MutationContract, SeparateOutputStaging,
};
use crate::jobs::repository::domain::ResolvedJobInput;
use crate::jobs::repository::legacy_result::legacy_u64;
use newvolim_protocol::{
    BuiltinJobDefinition, InspectDatasetJob, InspectDatasetProcessJob, JobResultDocument,
    PublicationMode,
};
use serde_json::{json, Value};

use super::{
    canonical_payload, descriptor, ResultDecoderCallback, ServerJobDefinition, ValidationCallback,
};

fn execute_inspection<'a>(
    runtime: &'a dyn EmbeddedExecutionPort,
    id: &'a str,
    input: &'a ResolvedJobInput,
) -> EmbeddedExecutionFuture<'a> {
    runtime.run_embedded_inspection(id, &input.input_root)
}

impl ServerJobDefinition for InspectDatasetJob {
    fn execute_external(
        context: &crate::jobs::execution_contract::RunnerContext<'_>,
        payload: Self::Payload,
    ) -> Result<(), String> {
        crate::jobs::runner::execute_inspect(context, payload)
    }
    const DESCRIPTOR: JobDefinitionDescriptor = descriptor!(
        InspectDataset,
        1,
        "Inspect dataset",
        "Read the selected dataset tree and report its stored files and bytes.",
        false,
        Embedded,
        Always,
        EmbeddedShort,
        None,
        &[],
        true,
        true,
        false,
        ".zarr",
        CloneInput,
        None,
        None,
        false
    );
    const VALIDATE: ValidationCallback = validate_inspect;
    const DECODE_RESULT: ResultDecoderCallback = decode_inspect;
    const EXECUTE_EMBEDDED: Option<EmbeddedExecution> = Some(execute_inspection);
    const CATALOG_ADVERTISED: bool = false;
}

impl ServerJobDefinition for InspectDatasetProcessJob {
    fn execute_external(
        context: &crate::jobs::execution_contract::RunnerContext<'_>,
        payload: Self::Payload,
    ) -> Result<(), String> {
        crate::jobs::runner::execute_inspect(context, payload)
    }
    const DESCRIPTOR: JobDefinitionDescriptor = descriptor!(
        InspectDatasetProcess,
        1,
        "Inspect dataset (isolated process)",
        "Run the same typed inspection through the durable process or scheduler backend.",
        true,
        Batch,
        Always,
        Default,
        None,
        &[],
        true,
        true,
        false,
        ".zarr",
        CloneInput,
        None,
        None,
        false
    );
    const VALIDATE: ValidationCallback = validate_inspect_process;
    const DECODE_RESULT: ResultDecoderCallback = decode_inspect;
    const CATALOG_ADVERTISED: bool = false;
}

fn decode_inspect(value: Value) -> Result<JobResultDocument, String> {
    Ok(JobResultDocument::DatasetInspection {
        files: legacy_u64(&value, "files").ok_or("inspection result has no files")?,
        bytes: legacy_u64(&value, "bytes").ok_or("inspection result has no bytes")?,
    })
}

fn validate_inspect(value: Value) -> Result<Value, String> {
    canonical_payload::<InspectDatasetJob>(if value.is_null() { json!({}) } else { value })
}

fn validate_inspect_process(value: Value) -> Result<Value, String> {
    canonical_payload::<InspectDatasetProcessJob>(if value.is_null() { json!({}) } else { value })
}
