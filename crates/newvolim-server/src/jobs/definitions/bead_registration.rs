use std::ffi::OsString;

use newvolim_protocol::{
    BuiltinJobDefinition, CountRange, DatasetCardinality, DatasetCompatibility, DatasetId,
    JobBatchMode, JobDefinition as TypedJobDefinition, JobInputContract, JobManifest,
    JobOutputContract, JobResultDocument, OutputTopology, PublicationMode, RegisterMergeJob,
};
use serde_json::{json, Value};

use super::model::{
    DefinitionRuntime, JobAvailability, JobDefinitionDescriptor, JobExecutionClass,
    JobImplementationPolicy, JobPreviewPolicy, JobResourcePolicy, JobRetryPolicy, MutationContract,
    PayloadBindingHints, SeparateOutputStaging,
};
#[cfg(feature = "job-bead")]
use crate::jobs::definitions::catalog::BeadLayerDistanceJob;
use crate::jobs::repository::domain::{OwnedArtifact, OwnedArtifactInventory, ResolvedJobInput};
use crate::jobs::repository::legacy_result::{legacy_dataset, legacy_string, legacy_viewer_links};

use super::{
    contract_result, dataset_input_contract, decode_job_payload, descriptor, push_owned,
    ArtifactCallback, ContractCallback, EnvironmentCallback, LaunchValidationCallback,
    PayloadBindingsCallback, ResolvePayloadCallback, ResultDecoderCallback, ServerJobDefinition,
    ValidationCallback,
};

#[cfg(feature = "job-bead")]
impl ServerJobDefinition for BeadLayerDistanceJob {
    fn execute_external(
        context: &crate::jobs::execution_contract::RunnerContext<'_>,
        payload: Self::Payload,
    ) -> Result<(), String> {
        crate::jobs::runner::execute_bead_layer_distance(context, payload)
    }
    const DESCRIPTOR: JobDefinitionDescriptor = descriptor!(
        BeadLayerDistance,
        rozt_bead_job::DEFINITION_VERSION,
        "Bead to epithelium distance",
        "Fit mucus and epithelium surfaces, detect beads and publish labels, tables and reports into each input image.",
        true,
        Batch,
        BeadExecutable,
        BeadCpu,
        Bead,
        &["labels", "tables", "reports"],
        true,
        true,
        true,
        ".zarr",
        BeadOverlay,
        None,
        None,
        true
    );
    const VALIDATE: ValidationCallback = validate_bead;
    const CONTRACTS: ContractCallback = bead_contracts;
    const ARTIFACTS: ArtifactCallback = bead_artifacts;
    const DECODE_RESULT: ResultDecoderCallback = decode_bead;
    const ENVIRONMENT: EnvironmentCallback = bead_definition_environment;
}

#[cfg(feature = "job-registration")]
impl ServerJobDefinition for RegisterMergeJob {
    fn execute_external(
        context: &crate::jobs::execution_contract::RunnerContext<'_>,
        payload: Self::Payload,
    ) -> Result<(), String> {
        crate::jobs::runner::execute_register_merge(context, payload)
    }
    const DESCRIPTOR: JobDefinitionDescriptor = descriptor!(
        RegisterMerge,
        1,
        "Register and merge rounds",
        "Align consecutive datasets on a shared channel, then write their channels into one merged OME-Zarr.",
        true,
        Batch,
        RegistrationExecutable,
        Default,
        Registration,
        &[],
        true,
        true,
        true,
        ".zarr",
        Empty,
        None,
        None,
        false
    );
    const VALIDATE: ValidationCallback = validate_registration;
    const VALIDATE_LAUNCH: LaunchValidationCallback = registration_launch_validation;
    const CONTRACTS: ContractCallback = registration_contracts;
    const DECODE_RESULT: ResultDecoderCallback = decode_registration;
    const ENVIRONMENT: EnvironmentCallback = registration_definition_environment;
    const RESOLVE_PAYLOAD: ResolvePayloadCallback = registration_resolve_payload;
    const RESOLUTION: super::model::JobResolutionCallbacks =
        super::resolution::REGISTRATION_RESOLUTION;
    const PAYLOAD_BINDINGS: PayloadBindingsCallback = registration_payload_bindings;
}

pub(super) fn registration_payload_bindings(
    payload: &Value,
) -> Result<PayloadBindingHints, String> {
    let payload: newvolim_protocol::RegisterMergeJobPayload =
        serde_json::from_value(payload.clone())
            .map_err(|error| format!("invalid registration payload: {error}"))?;
    Ok(PayloadBindingHints {
        named_channel: Some(payload.registration_channel),
        ..Default::default()
    })
}

pub(super) fn registration_resolve_payload(
    payload: Value,
    datasets: &[DatasetCompatibility],
) -> Result<Value, String> {
    let mut payload: newvolim_protocol::RegisterMergeJobPayload =
        serde_json::from_value(payload)
            .map_err(|error| format!("invalid registration payload: {error}"))?;
    let indices = datasets
        .iter()
        .map(|dataset| {
            dataset
                .resolved
                .channels
                .get(&payload.registration_channel)
                .copied()
                .map(|index| index as usize)
                .ok_or_else(|| {
                    format!(
                        "compatibility evaluator did not resolve channel {:?} for {:?}",
                        payload.registration_channel, dataset.dataset_id.0
                    )
                })
        })
        .collect::<Result<Vec<_>, _>>()?;
    if indices.windows(2).any(|pair| pair[0] != pair[1]) {
        return Err("registration channel has different source positions across inputs".into());
    }
    payload.resolved_channel_indices = Some(indices);
    serde_json::to_value(payload).map_err(|error| error.to_string())
}

pub(super) fn registration_launch_validation(id: &str, value: Value) -> Result<Value, String> {
    let payload: newvolim_protocol::RegisterMergeJobPayload =
        serde_json::from_value(value).map_err(|error| format!("invalid {id} payload: {error}"))?;
    if payload.registration_channel.trim().is_empty()
        || payload.window == 0
        || payload.step == 0
        || payload.maximum_shift == 0
        || payload.bspline_grid < 2
        || !payload.bspline_lambda.is_finite()
        || payload.bspline_lambda < 0.0
        || payload.chunk_size == 0
    {
        return Err(format!("invalid {id} registration parameters"));
    }
    serde_json::to_value(payload).map_err(|error| error.to_string())
}

#[cfg(feature = "job-bead")]
pub(super) fn bead_definition_environment(
    runtime: &DefinitionRuntime<'_>,
    _manifest: &JobManifest,
    input: &ResolvedJobInput,
    environment: &mut Vec<(OsString, OsString)>,
) -> Result<(), String> {
    let executable = runtime
        .bead_executable
        .ok_or("bead workflow executable is not configured")?;
    environment.push((
        "ROZT_BEAD_EXECUTABLE".into(),
        executable.as_os_str().to_owned(),
    ));
    environment.push((
        "ROZT_SOURCE_DATASET_ROOT".into(),
        input.input_root.as_os_str().to_owned(),
    ));
    Ok(())
}

pub(super) fn registration_definition_environment(
    runtime: &DefinitionRuntime<'_>,
    _manifest: &JobManifest,
    input: &ResolvedJobInput,
    environment: &mut Vec<(OsString, OsString)>,
) -> Result<(), String> {
    let executable = runtime
        .registration_executable
        .ok_or("registration executable is not configured")?;
    environment.push((
        "ROZT_REGISTRATION_EXECUTABLE".into(),
        executable.as_os_str().to_owned(),
    ));
    environment.push((
        "ROZT_ADDITIONAL_INPUT_ROOTS".into(),
        serde_json::to_string(&input.additional_input_roots)
            .map_err(|error| format!("serialize registration inputs: {error}"))?
            .into(),
    ));
    environment.push((
        "ROZT_PRIMARY_INPUT_ROOT".into(),
        input.input_root.as_os_str().to_owned(),
    ));
    Ok(())
}

pub(super) fn registration_contracts(
    d: JobDefinitionDescriptor,
) -> Result<(JobInputContract, JobOutputContract, JobBatchMode), String> {
    contract_result(
        d,
        dataset_input_contract(
            DatasetCardinality::Reduce {
                inputs: CountRange {
                    minimum: 2,
                    maximum: None,
                },
            },
            false,
            true,
        ),
        OutputTopology::AggregateDataset,
        PublicationMode::AtomicRename,
        JobBatchMode::Reduce,
    )
}

#[cfg(feature = "job-bead")]
pub(super) fn bead_contracts(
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
            false,
            false,
        ),
        OutputTopology::MutateInput {
            namespaces: vec![
                "labels/bjorn-*".into(),
                "tables/bjorn-*".into(),
                "bjorn-report".into(),
            ],
        },
        PublicationMode::InPlace,
        JobBatchMode::MapEach,
    )
}

#[cfg(feature = "job-bead")]
pub(super) fn bead_artifacts(m: &JobManifest) -> Result<OwnedArtifactInventory, String> {
    push_owned(
        m,
        vec![OwnedArtifact::JobDirectory {
            relative_path: "artifacts".into(),
        }],
    )
}

pub(super) fn decode_registration(value: Value) -> Result<JobResultDocument, String> {
    Ok(JobResultDocument::RegisteredMerge {
        reference_dataset: legacy_dataset(&value, "referenceDataset")
            .ok_or("legacy registration result lacks referenceDataset")?,
        moving_datasets: value
            .get("movingDatasets")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(DatasetId::from)
            .collect(),
        registration_channel: legacy_string(&value, "registrationChannel").unwrap_or_default(),
        output_dataset: legacy_dataset(&value, "outputDataset"),
    })
}

#[cfg(feature = "job-bead")]
pub(super) fn decode_bead(value: Value) -> Result<JobResultDocument, String> {
    Ok(JobResultDocument::BuiltinCompletion {
        definition_id: BuiltinJobDefinition::BeadLayerDistance.id().to_owned(),
        output_dataset: legacy_dataset(&value, "outputDataset"),
        viewer_links: legacy_viewer_links(&value)?,
    })
}

#[cfg(feature = "job-bead")]
pub(super) fn validate_bead(value: Value) -> Result<Value, String> {
    let value = if value.is_null() { json!({}) } else { value };
    let payload: rozt_bead_job::Payload = serde_json::from_value(value)
        .map_err(|error| format!("invalid bead analysis payload: {error}"))?;
    payload.validate()?;
    serde_json::to_value(payload).map_err(|error| error.to_string())
}

pub(super) fn validate_registration(value: Value) -> Result<Value, String> {
    let definition = RegisterMergeJob::KIND.id();
    let payload = decode_job_payload::<RegisterMergeJob>(definition, value)?;
    if payload.moving_datasets.is_empty()
        || payload
            .moving_datasets
            .iter()
            .any(|name| name.trim().is_empty())
        || payload.registration_channel.trim().is_empty()
        || payload
            .resolved_channel_indices
            .as_ref()
            .is_none_or(|v| v.len() != payload.moving_datasets.len() + 1)
        || payload.window == 0
        || payload.step == 0
        || payload.maximum_shift == 0
        || payload.bspline_grid < 2
        || !payload.bspline_lambda.is_finite()
        || payload.bspline_lambda < 0.0
        || payload.chunk_size == 0
    {
        return Err(format!("invalid {definition} registration parameters"));
    }
    serde_json::to_value(payload).map_err(|error| error.to_string())
}
