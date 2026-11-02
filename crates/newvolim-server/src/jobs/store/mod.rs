use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    fs::OpenOptions,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};

use newvolim_protocol::{
    BuiltinJobDefinition, ChannelRequirement, ConvertOmeZarrJobPayload, CountRange,
    CreateJobLaunchDraftRequest, DatasetAccess, DatasetCardinality, DatasetCompatibility,
    DatasetId, DatasetKind, DatasetRequirements, DatasetRoleContract, InputRole,
    InspectDatasetJobPayload, JobArtifact, JobBatchChild, JobBatchId, JobBatchMode, JobBatchState,
    JobBatchSubmissionResult, JobBatchSummary, JobCleanupStatus, JobCompatibilityResult,
    JobDefinition as TypedJobDefinition, JobDefinitionId, JobDefinitionSummary,
    JobDefinitionVersion, JobDetail, JobEvent, JobEventPage, JobExecutionEvent, JobId,
    JobInputContract, JobLaunchDraft, JobLaunchDraftId, JobLifecycleEvent, JobLifecycleState,
    JobLogSlice, JobManifest, JobOutputConflictPolicy, JobOutputContract, JobOutputRootSummary,
    JobOutputTarget, JobPhaseProgress, JobProgress, JobProgressTile, JobProjectionEvent,
    JobResources, JobRunProgress, JobStateMachine, JobSubmission, JobSummary, JobTileState,
    MovieRenderJobPayload, OutputTopology, PatchJobLaunchDraftRequest, PinnedDatasetInput,
    PinnedDatasetLocator, PublicationMode, RoleSpec, SamWholeImageJobPayload,
    SequencedJobExecutionEvent, TrainSamDecoderJobPayload,
};
use serde_json::{json, Value};
use tokio::sync::{broadcast, OwnedSemaphorePermit, Semaphore};
use uuid::Uuid;

use crate::batch_backend::{
    executable_artifact, read_backend_handle, BackendHandle, BackendLaunch, BackendState,
    BatchBackend, ComputeBackendId, ComputeBackendRegistry, JobExecutionBackend,
    LocalProcessBackend, SlurmBackend, SlurmBackendConfig,
};
use crate::jobs::review::{SamJobReview, SAM_REVIEW_SCHEMA_VERSION};

pub(crate) type ExternalExecution =
    for<'a> fn(&crate::jobs::execution_contract::RunnerContext<'a>) -> Result<(), String>;

mod artifact_identity;
pub(crate) mod definition_model;
pub(crate) mod definition_registry;
mod legacy_result;
mod lifecycle;
pub(crate) mod model;
mod output_reservation;
mod persistence;
mod publication;
mod store_policy;
mod upload_lease;
use definition_model::{
    ArtifactCallback, ContractCallback, DefinitionRuntime, EmbeddedExecution, EnvironmentCallback,
    JobDefinitionDescriptor, JobExecutionClass, LaunchValidationCallback, ModelArtifactCallback,
    PayloadBindingHints, PayloadBindingsCallback, ResolvePayloadCallback, ResultDecoderCallback,
    SubmissionPolicy, ValidationCallback,
};
use definition_registry::{DefinitionRegistry, RegisteredDefinition};
use lifecycle::{
    append_lifecycle_transition, commit_projection_transition, lost_summary_from_manifest,
    mark_summary_lost, quarantine_corrupt_record, recover_projection_transition,
    recovery_manifest_from_summary,
};
use model::{
    JobOutputRoot, ModelJobConfig, OwnedArtifact, OwnedArtifactInventory, ResolvedJobInput,
};

const TRAIN_SAM_DECODER_DEFINITION: &str = BuiltinJobDefinition::TrainSamDecoder.id();
#[cfg(test)]
pub const CONVERT_OMEZARR_DEFINITION: &str = BuiltinJobDefinition::ConvertOmeZarr.id();
#[cfg(test)]
pub const BEAD_LAYER_DEFINITION: &str = BuiltinJobDefinition::BeadLayerDistance.id();

impl JobDefinitionDescriptor {
    #[cfg(test)]
    pub fn for_kind(kind: BuiltinJobDefinition) -> Self {
        DEFINITION_REGISTRY
            .entry_for_kind(kind)
            .expect("every built-in job definition is registered")
            .descriptor
    }
}

fn no_payload_bindings(_payload: &Value) -> Result<PayloadBindingHints, String> {
    Ok(PayloadBindingHints::default())
}

#[cfg(any(
    feature = "job-measure",
    feature = "job-sam",
    feature = "job-cellpose",
    feature = "job-stardist"
))]
mod measurement_definition;
#[cfg(any(
    feature = "job-measure",
    feature = "job-sam",
    feature = "job-cellpose",
    feature = "job-stardist"
))]
use measurement_definition::decode_labels;

#[cfg(feature = "job-sam")]
mod sam_training_definition;

#[cfg(any(feature = "job-cellpose", feature = "job-stardist"))]
mod model_segmentation_definition;

#[cfg(any(feature = "job-bead", feature = "job-registration"))]
mod bead_registration_definition;

#[cfg(feature = "job-inspect")]
mod inspect_definition;

#[cfg(any(
    feature = "job-collection",
    feature = "job-movie",
    feature = "job-pyramid"
))]
mod collection_movie_pyramid_definition;

#[cfg(feature = "job-convert")]
mod conversion_definition;

fn no_definition_environment(
    _runtime: &DefinitionRuntime<'_>,
    _manifest: &JobManifest,
    _input: &ResolvedJobInput,
    _environment: &mut Vec<(OsString, OsString)>,
) -> Result<(), String> {
    Ok(())
}

fn identity_resolve_payload(
    payload: Value,
    _datasets: &[DatasetCompatibility],
) -> Result<Value, String> {
    Ok(payload)
}

fn default_launch_validation(id: &str, value: Value) -> Result<Value, String> {
    (DEFINITION_REGISTRY.entry(id)?.validate)(value)
}

fn contracts_registered<D: TypedJobDefinition>(
    descriptor: JobDefinitionDescriptor,
) -> Result<(JobInputContract, JobOutputContract, JobBatchMode), String> {
    debug_assert_eq!(descriptor.kind, D::KIND);
    let cardinality = DatasetCardinality::MapEach {
        selection: CountRange {
            minimum: 1,
            maximum: None,
        },
    };
    let input = dataset_input_contract(cardinality, false, false);
    contract_result(
        descriptor,
        input,
        OutputTopology::DerivedOverlayPerInput {
            suggested_suffix: "-analysis".into(),
        },
        PublicationMode::InPlace,
        JobBatchMode::MapEach,
    )
}

fn dataset_input_contract(
    cardinality: DatasetCardinality,
    writable: bool,
    ordered: bool,
) -> JobInputContract {
    JobInputContract::Datasets {
        cardinality,
        requirements: DatasetRequirements {
            allowed_kinds: [DatasetKind::Image, DatasetKind::ImageGroup]
                .into_iter()
                .collect(),
            required_axes: Default::default(),
            forbidden_axes: Default::default(),
            channel_requirement: ChannelRequirement::Any,
            required_features: Vec::new(),
            writable_source: writable,
        },
        roles: if ordered {
            DatasetRoleContract::Ordered {
                first: RoleSpec {
                    role: InputRole("fixed".into()),
                    display_name: "Fixed image".into(),
                },
                remaining: RoleSpec {
                    role: InputRole("moving".into()),
                    display_name: "Moving images".into(),
                },
            }
        } else {
            DatasetRoleContract::Homogeneous {
                role: InputRole("source".into()),
            }
        },
    }
}

fn contract_result(
    descriptor: JobDefinitionDescriptor,
    input: JobInputContract,
    topology: OutputTopology,
    publication: PublicationMode,
    mode: JobBatchMode,
) -> Result<(JobInputContract, JobOutputContract, JobBatchMode), String> {
    Ok((
        input,
        JobOutputContract {
            topology,
            publication,
            allowed_conflicts: vec![
                JobOutputConflictPolicy::Fail,
                JobOutputConflictPolicy::Replace,
            ],
            default_conflict: JobOutputConflictPolicy::Fail,
            cleanup: descriptor.mutation.cleanup,
        },
        mode,
    ))
}

fn artifacts_registered<D: TypedJobDefinition>(
    manifest: &JobManifest,
) -> Result<OwnedArtifactInventory, String> {
    common_owned_artifacts(manifest)
}

fn push_owned(
    manifest: &JobManifest,
    extra: Vec<OwnedArtifact>,
) -> Result<OwnedArtifactInventory, String> {
    let mut inventory = common_owned_artifacts(manifest)?;
    if !matches!(manifest.output, JobOutputTarget::SeparateDataset { .. }) {
        inventory.artifacts.extend(extra);
    }
    Ok(inventory)
}

fn no_model_artifacts(
    _runtime: &DefinitionRuntime<'_>,
    _payload: &Value,
) -> Result<(Option<JobArtifact>, Option<JobArtifact>), String> {
    Ok((None, None))
}

/// Server behavior owned by one typed protocol definition. Adding a built-in job requires one
/// implementation of this trait; registry construction never selects behavior by job kind.
pub(crate) trait ServerJobDefinition: TypedJobDefinition + Sized {
    const DESCRIPTOR: JobDefinitionDescriptor;
    /// Execute the already type-checked durable payload in the external worker. The erased
    /// catalogue callback is always generated from this method and `Self::Payload`, so a
    /// definition cannot be paired with another definition's decoder or implementation.
    fn execute_external(
        context: &crate::jobs::execution_contract::RunnerContext<'_>,
        payload: Self::Payload,
    ) -> Result<(), String>;
    const VALIDATE: ValidationCallback;
    const VALIDATE_LAUNCH: LaunchValidationCallback = default_launch_validation;
    const CONTRACTS: ContractCallback = contracts_registered::<Self>;
    const ARTIFACTS: ArtifactCallback = artifacts_registered::<Self>;
    const DECODE_RESULT: ResultDecoderCallback;
    const ENVIRONMENT: EnvironmentCallback = no_definition_environment;
    const EXECUTE_EMBEDDED: Option<EmbeddedExecution> = None;
    const CATALOG_ADVERTISED: bool = true;
    const RESOLVE_PAYLOAD: ResolvePayloadCallback = identity_resolve_payload;
    const SUBMISSION_POLICY: SubmissionPolicy = SubmissionPolicy::Standard;
    const MODEL_ARTIFACTS: ModelArtifactCallback = no_model_artifacts;
    const PAYLOAD_BINDINGS: PayloadBindingsCallback = no_payload_bindings;
}

macro_rules! descriptor {
    ($kind:ident, $version:expr, $name:expr, $description:expr, $pause:expr,
     $execution:ident, $availability:ident, $resources:ident, $implementation:ident,
     $namespaces:expr, $pins:expr, $publishes:expr, $separate:expr, $suffix:expr,
     $staging:ident, $preview:ident, $retry:expr, $owns_artifacts:expr) => {
        JobDefinitionDescriptor {
            kind: BuiltinJobDefinition::$kind,
            version: $version,
            name: $name,
            description: $description,
            supports_pause: $pause,
            execution: JobExecutionClass::$execution,
            availability: JobAvailability::$availability,
            resources: JobResourcePolicy::$resources,
            implementation: JobImplementationPolicy::$implementation,
            mutation: MutationContract::new($namespaces, PublicationMode::AtomicRename),
            retry_policy: JobRetryPolicy::TerminalFailure,
            pins_catalog_input: $pins,
            publishes_viewer_output: $publishes,
            allows_separate_output: $separate,
            separate_output_suffix: $suffix,
            separate_output_staging: SeparateOutputStaging::$staging,
            preview: JobPreviewPolicy::$preview,
            retry_definition: $retry,
            owns_artifacts_directory: $owns_artifacts,
        }
    };
}

// Definition modules share the descriptor constructor through an explicit parent import.
// Re-exporting the macro keeps the declarative descriptor syntax owned by this catalogue module
// while allowing each concrete definition to live beside its execution/validation callbacks.
pub(crate) use descriptor;

pub(crate) const fn external_execution<D: ServerJobDefinition>() -> Option<ExternalExecution> {
    match D::DESCRIPTOR.execution {
        JobExecutionClass::Embedded => None,
        JobExecutionClass::Batch => Some(execute_definition::<D>),
    }
}

fn execute_definition<D: ServerJobDefinition>(
    context: &crate::jobs::execution_contract::RunnerContext<'_>,
) -> Result<(), String> {
    let payload: D::Payload = serde_json::from_value(context.manifest.payload.clone())
        .map_err(|error| format!("stored {} payload is invalid: {error}", D::KIND.id()))?;
    D::execute_external(context, payload)
}

macro_rules! select_external_execution {
    ($( $(#[$attribute:meta])* $definition:ty),* $(,)?) => {
        |requested_id: &str| {
            let _ = requested_id;
            #[allow(unused_mut)]
            let mut execution = None;
            $(
                $(#[$attribute])*
                if <$definition as TypedJobDefinition>::KIND.id() == requested_id {
                    execution = external_execution::<$definition>();
                }
            )*
            execution
        }
    };
}

pub(crate) fn external_execution_for(id: &str) -> Result<Option<ExternalExecution>, String> {
    DEFINITION_REGISTRY.descriptor(id)?;
    Ok(crate::jobs::definition_catalog::for_each_job_definition!(
        select_external_execution
    )(id))
}

fn typed_definition<D: TypedJobDefinition>(
    descriptor: JobDefinitionDescriptor,
    profile: JobResources,
    artifact: Option<JobArtifact>,
) -> JobDefinitionSummary {
    debug_assert_eq!(D::KIND, descriptor.kind);
    debug_assert_eq!(D::VERSION, descriptor.version);
    JobDefinitionSummary {
        id: D::KIND.id().into(),
        version: D::VERSION,
        name: descriptor.name.into(),
        description: descriptor.description.into(),
        payload_schema: artifact_identity::payload_schema::<D::Payload>(),
        profile,
        supports_pause: descriptor.supports_pause,
        artifact,
    }
}

const fn registered<D: ServerJobDefinition>() -> RegisteredDefinition {
    RegisteredDefinition {
        descriptor: D::DESCRIPTOR,
        summary: typed_definition::<D>,
        validate: D::VALIDATE,
        validate_launch: D::VALIDATE_LAUNCH,
        contracts: D::CONTRACTS,
        artifacts: D::ARTIFACTS,
        decode_result: D::DECODE_RESULT,
        environment: D::ENVIRONMENT,
        execute_embedded: D::EXECUTE_EMBEDDED,
        catalog_advertised: D::CATALOG_ADVERTISED,
        resolve_payload: D::RESOLVE_PAYLOAD,
        submission_policy: D::SUBMISSION_POLICY,
        model_artifacts: D::MODEL_ARTIFACTS,
        payload_bindings: D::PAYLOAD_BINDINGS,
    }
}

macro_rules! registered_definitions {
    ($( $(#[$attribute:meta])* $definition:ty),* $(,)?) => {
        &[$($(#[$attribute])* registered::<$definition>()),*]
    };
}

static REGISTERED_DEFINITIONS: &[RegisteredDefinition] =
    crate::jobs::definition_catalog::for_each_job_definition!(registered_definitions);

pub(crate) static DEFINITION_REGISTRY: DefinitionRegistry = DefinitionRegistry {
    entries: REGISTERED_DEFINITIONS,
};

fn definition_descriptor(id: &str) -> Result<JobDefinitionDescriptor, String> {
    DEFINITION_REGISTRY.descriptor(id)
}

fn validate_definition_registry() -> Result<(), String> {
    DEFINITION_REGISTRY.validate()?;
    let mut installed = 0_usize;
    for descriptor in DEFINITION_REGISTRY.descriptors() {
        installed += 1;
        let id = descriptor.kind.id();
        let catalog = crate::jobs::definition_catalog::definition(id)?;
        if catalog.version != descriptor.version
            || external_execution_for(id)?.is_some()
                != matches!(descriptor.execution, JobExecutionClass::Batch)
        {
            return Err(format!(
                "worker/server dispatch mismatch for job plugin {id}@{}",
                descriptor.version
            ));
        }
    }
    if installed != crate::jobs::definition_catalog::JOB_DEFINITION_CATALOG.len() {
        return Err("installed job plugin registry and worker catalogue differ".into());
    }
    Ok(())
}

mod coordinator;
pub use coordinator::JobCoordinator;

mod dataset_lease_manager;
pub(crate) use dataset_lease_manager::DatasetLeaseGuard;

mod store;
pub use store::JobStore;

#[allow(clippy::too_many_arguments)]
pub(crate) fn open_job_store(
    root: PathBuf,
    maximum_memory_per_node: u64,
    cpus_per_node: u32,
    gpus_per_node: u32,
    gpu_kind: Option<String>,
    wall_time_seconds: u64,
    scratch_bytes: u64,
    local_concurrency: usize,
    local_total_memory: u64,
    local_gpu_capacity: u32,
    sam_checkpoint: Option<PathBuf>,
    sam2_small_checkpoint: Option<PathBuf>,
    sam2_base_plus_checkpoint: Option<PathBuf>,
    sam2_large_checkpoint: Option<PathBuf>,
    sam1_checkpoint: Option<PathBuf>,
    cellpose: Option<ModelJobConfig>,
    stardist: Option<ModelJobConfig>,
    registration_executable: Option<PathBuf>,
    bead_executable: Option<PathBuf>,
    slurm: Option<SlurmBackendConfig>,
    output_roots: Vec<JobOutputRoot>,
) -> Result<JobStore, String> {
    validate_definition_registry()?;
    JobStore::open_with_registry(
        &DEFINITION_REGISTRY,
        root,
        maximum_memory_per_node,
        cpus_per_node,
        gpus_per_node,
        gpu_kind,
        wall_time_seconds,
        scratch_bytes,
        local_concurrency,
        local_total_memory,
        local_gpu_capacity,
        sam_checkpoint,
        sam2_small_checkpoint,
        sam2_base_plus_checkpoint,
        sam2_large_checkpoint,
        sam1_checkpoint,
        cellpose,
        stardist,
        registration_executable,
        bead_executable,
        slurm,
        output_roots,
    )
}

mod job_monitor;
use job_monitor::JobMonitor;

mod artifact_ownership;
use artifact_ownership::add_job_scratch_artifacts;
use artifact_ownership::capability_child_path;
use artifact_ownership::cleanup_model_segmentation_attempt;
use artifact_ownership::cleanup_model_training_attempt;
use artifact_ownership::cleanup_sam_label_attempt;
use artifact_ownership::cleanup_sam_object_table_attempt;
use artifact_ownership::cleanup_separate_output;
use artifact_ownership::clone_dataset_for_output;
use artifact_ownership::common_owned_artifacts;
use artifact_ownership::marker_owned_by_job;
use artifact_ownership::prepare_bead_overlay;
use artifact_ownership::publish_sam_review;
use artifact_ownership::publish_separate_output;
use artifact_ownership::rebase_sam_review;
use artifact_ownership::remove_owned_tree;
use artifact_ownership::stable_output_dataset_name;
use artifact_ownership::validate_output_paths;
use artifact_ownership::verify_attempt_owner;

fn canonical_payload<D: TypedJobDefinition>(value: Value) -> Result<Value, String> {
    let payload = decode_job_payload::<D>(D::KIND.id(), value)?;
    serde_json::to_value(payload).map_err(|error| error.to_string())
}

fn decode_job_payload<D: TypedJobDefinition>(
    definition: &str,
    value: Value,
) -> Result<D::Payload, String> {
    debug_assert_eq!(definition, D::KIND.id());
    serde_json::from_value(value).map_err(|error| format!("invalid {definition} payload: {error}"))
}

fn validate_training_payload<D>(definition: &str, value: Value) -> Result<Value, String>
where
    D: TypedJobDefinition<Payload = TrainSamDecoderJobPayload>,
{
    let payload = decode_job_payload::<D>(definition, value)?;
    let snapshot = payload
        .snapshot
        .as_ref()
        .ok_or("training payload was not hydrated from the server snapshot store")?;
    let safe_component = |value: &str| {
        !value.trim().is_empty()
            && !value.starts_with('.')
            && !value.contains('/')
            && !value.contains('\\')
    };
    if payload.snapshot_id != snapshot.snapshot_id
        || snapshot.schema_version < 3
        || !safe_component(&payload.output_model_id)
        || payload.output_display_name.trim().is_empty()
        || payload.base_model_revision_id.trim().is_empty()
        || !matches!(
            (
                payload.base_model_family.as_deref(),
                payload.base_runtime_id.as_deref()
            ),
            (Some("sam2.1-hiera"), Some("blockflow-sam2-rs-v1"))
                | (Some("sam2.1-hiera-small"), Some("blockflow-sam2-rs-v1"))
                | (Some("sam2.1-hiera-base-plus"), Some("blockflow-sam2-rs-v1"))
                | (Some("sam2.1-hiera-large"), Some("blockflow-sam2-rs-v1"))
                | (Some("sam1-vit"), Some("blockflow-sam1-candle-v1"))
        )
        || payload.epochs == 0
        || payload.epochs > 10_000
        || !payload.learning_rate.is_finite()
        || payload.learning_rate <= 0.0
        || !payload.weight_decay.is_finite()
        || payload.weight_decay < 0.0
        || snapshot.samples.is_empty()
        || snapshot.samples.iter().any(|sample| {
            sample.final_mask.is_none()
                || sample.prompts.is_none()
                || sample.image_rgb_sha256.is_none()
                || sample.class_name.trim().is_empty()
        })
    {
        return Err(format!(
            "invalid {definition} snapshot, model identity, or hyperparameters"
        ));
    }
    snapshot.label_schema.validate()?;
    serde_json::to_value(payload).map_err(|error| error.to_string())
}

fn validate_model_payload(
    definition: &str,
    result_name: &str,
    halo: u32,
    blocks: &[u32],
) -> Result<(), String> {
    let name = result_name.trim();
    if name.is_empty()
        || name.starts_with('.')
        || name.contains('/')
        || name.contains('\\')
        || blocks.is_empty()
        || blocks
            .iter()
            .any(|side| *side < 64 || *side <= halo.saturating_mul(2))
    {
        return Err(format!(
            "invalid {definition} result name, halo, or block sizes"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
