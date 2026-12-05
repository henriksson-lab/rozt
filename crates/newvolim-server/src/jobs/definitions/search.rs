//! Generic external search job: runs the server-configured search executable on the catalog of a
//! registered search status source. The search writes `search-status/1` snapshots and events into
//! the catalog, which the search status page reads; ROZT neither interprets nor publishes outputs.

use std::ffi::OsString;

use newvolim_protocol::{
    BuiltinJobDefinition, JobBatchMode, JobInputContract, JobManifest, JobOutputContract,
    JobResultDocument, OutputTopology, PublicationMode,
};
use serde_json::Value;

use super::model::{
    DefinitionRuntime, JobAvailability, JobDefinitionDescriptor, JobExecutionClass,
    JobImplementationPolicy, JobPreviewPolicy, JobResourcePolicy, JobRetryPolicy, MutationContract,
    SeparateOutputStaging,
};
use super::{
    canonical_payload, contract_result, descriptor, ContractCallback, EnvironmentCallback,
    ResultDecoderCallback, ServerJobDefinition, ValidationCallback,
};
use crate::jobs::definitions::catalog::ExternalSearchJob;
use crate::jobs::repository::domain::ResolvedJobInput;

impl ServerJobDefinition for ExternalSearchJob {
    fn execute_external(
        context: &crate::jobs::execution_contract::RunnerContext<'_>,
        payload: Self::Payload,
    ) -> Result<(), String> {
        crate::jobs::runner::execute_external_search(context, payload)
    }
    const DESCRIPTOR: JobDefinitionDescriptor = descriptor!(
        ExternalSearch,
        1,
        "External search",
        "Run the configured search manager on a search catalog. It runs until it settles what it can, then stops; progress and questions appear on the search status page.",
        false,
        Batch,
        SearchExecutable,
        Default,
        Search,
        &[],
        false,
        false,
        false,
        "",
        Empty,
        None,
        None,
        false
    );
    const VALIDATE: ValidationCallback = validate_search;
    const CONTRACTS: ContractCallback = search_contracts;
    const DECODE_RESULT: ResultDecoderCallback = decode_search;
    const ENVIRONMENT: EnvironmentCallback = search_environment;
    const CATALOG_ADVERTISED: bool = false;
    const RESOLUTION: super::model::JobResolutionCallbacks = super::resolution::SEARCH_RESOLUTION;
}

fn validate_search(value: Value) -> Result<Value, String> {
    let canonical = canonical_payload::<ExternalSearchJob>(value)?;
    let payload: newvolim_search_status::api::SearchJobPayload =
        serde_json::from_value(canonical.clone()).map_err(|error| error.to_string())?;
    payload.validate()?;
    Ok(canonical)
}

fn search_contracts(
    d: JobDefinitionDescriptor,
) -> Result<(JobInputContract, JobOutputContract, JobBatchMode), String> {
    contract_result(
        d,
        JobInputContract::None,
        OutputTopology::None,
        PublicationMode::None,
        JobBatchMode::Single,
    )
}

fn decode_search(_value: Value) -> Result<JobResultDocument, String> {
    Ok(JobResultDocument::BuiltinCompletion {
        definition_id: BuiltinJobDefinition::ExternalSearch.id().to_owned(),
        output_dataset: None,
        viewer_links: Vec::new(),
    })
}

fn search_environment(
    runtime: &DefinitionRuntime<'_>,
    _manifest: &JobManifest,
    input: &ResolvedJobInput,
    environment: &mut Vec<(OsString, OsString)>,
) -> Result<(), String> {
    let executable = runtime
        .search_executable
        .ok_or("search job executable is not configured")?;
    environment.push((
        "ROZT_SEARCH_EXECUTABLE".into(),
        executable.as_os_str().to_owned(),
    ));
    environment.push((
        "ROZT_SEARCH_CATALOG".into(),
        input.input_root.as_os_str().to_owned(),
    ));
    // The batch backends start the runner with a cleared environment; a search manager usually
    // needs a search path for its own helpers (interpreters, srun).
    environment.push((
        "PATH".into(),
        std::env::var_os("PATH").unwrap_or_else(|| "/usr/local/bin:/usr/bin:/bin".into()),
    ));
    if let Some(home) = std::env::var_os("HOME") {
        environment.push(("HOME".into(), home));
    }
    Ok(())
}
