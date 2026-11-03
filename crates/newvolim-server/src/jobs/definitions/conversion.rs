use std::path::{Component, Path};

use super::model::{
    EmbeddedExecution, EmbeddedExecutionFuture, EmbeddedExecutionPort, JobAvailability,
    JobDefinitionDescriptor, JobExecutionClass, JobImplementationPolicy, JobPreviewPolicy,
    JobResourcePolicy, JobRetryPolicy, MutationContract, SeparateOutputStaging,
};
use crate::jobs::repository::domain::ResolvedJobInput;
use crate::jobs::repository::legacy_result::legacy_string;
use newvolim_protocol::{
    BuiltinJobDefinition, ConvertOmeZarrJob, CountRange, JobBatchMode,
    JobDefinition as TypedJobDefinition, JobInputContract, JobOutputContract, JobResultDocument,
    OutputTopology, PublicationMode,
};
use serde_json::Value;

use super::{
    contract_result, decode_job_payload, descriptor, ContractCallback, ResultDecoderCallback,
    ServerJobDefinition, ValidationCallback,
};

fn execute_conversion<'a>(
    runtime: &'a dyn EmbeddedExecutionPort,
    id: &'a str,
    input: &'a ResolvedJobInput,
) -> EmbeddedExecutionFuture<'a> {
    runtime.run_embedded_conversion(id, input)
}

fn conversion_contracts(
    d: JobDefinitionDescriptor,
) -> Result<(JobInputContract, JobOutputContract, JobBatchMode), String> {
    contract_result(
        d,
        JobInputContract::Uploads {
            cardinality: CountRange {
                minimum: 1,
                maximum: None,
            },
            accepted_media_types: Vec::new(),
            accepted_suffixes: vec![".tif".into(), ".tiff".into(), ".nd2".into(), ".ims".into()],
        },
        OutputTopology::SeparateDatasetPerInput {
            suggested_suffix: ".ome.zarr".into(),
        },
        PublicationMode::AtomicRename,
        JobBatchMode::MapEach,
    )
}

impl ServerJobDefinition for ConvertOmeZarrJob {
    fn execute_external(
        _: &crate::jobs::execution_contract::RunnerContext<'_>,
        _: Self::Payload,
    ) -> Result<(), String> {
        Err("dataset.convert-ome-zarr is embedded-only".into())
    }
    const DESCRIPTOR: JobDefinitionDescriptor = descriptor!(
        ConvertOmeZarr,
        1,
        "Convert uploaded image to OME-Zarr",
        "Convert a completed raw-image upload into a pyramidal OME-Zarr dataset.",
        false,
        Embedded,
        Always,
        EmbeddedShort,
        None,
        &[],
        false,
        true,
        true,
        ".zarr",
        Empty,
        None,
        None,
        false
    );
    const VALIDATE: ValidationCallback = validate_conversion;
    const CONTRACTS: ContractCallback = conversion_contracts;
    const DECODE_RESULT: ResultDecoderCallback = decode_convert;
    const EXECUTE_EMBEDDED: Option<EmbeddedExecution> = Some(execute_conversion);
    const CATALOG_ADVERTISED: bool = false;
    const RESOLUTION: super::model::JobResolutionCallbacks =
        super::resolution::CONVERSION_RESOLUTION;
}

fn decode_convert(value: Value) -> Result<JobResultDocument, String> {
    Ok(JobResultDocument::ImageConversion {
        series_written: value
            .get("seriesWritten")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_u64)
            .map(|item| {
                u32::try_from(item).map_err(|_| "series index exceeds the wire contract".to_owned())
            })
            .collect::<Result<Vec<_>, String>>()?,
        input_file: legacy_string(&value, "inputFile").unwrap_or_default(),
    })
}

fn validate_conversion(value: Value) -> Result<Value, String> {
    let definition = ConvertOmeZarrJob::KIND.id();
    let payload = decode_job_payload::<ConvertOmeZarrJob>(definition, value)?;
    let safe_relative = |name: &str| {
        let path = Path::new(name);
        !name.is_empty()
            && !path.is_absolute()
            && path
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
    };
    if payload.upload_id.is_empty()
        || !payload
            .upload_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        || !safe_relative(&payload.input_file)
        || payload
            .chunk_zyx
            .iter()
            .any(|side| *side == 0 || *side > 4096)
        || payload.target_min_size == 0
        || !(-7..=22).contains(&payload.compression_level)
    {
        return Err(format!(
            "invalid {definition} upload, input file, or conversion settings"
        ));
    }
    serde_json::to_value(payload).map_err(|error| error.to_string())
}
