use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    fs::{self, OpenOptions},
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, Mutex, OnceLock},
};

use fs2::FileExt;
use newvolim_protocol::{
    BuiltinJobDefinition, ChannelRequirement, CleanupContract, ConvertOmeZarrJobPayload,
    CountRange, CreateJobLaunchDraftRequest, DatasetAccess, DatasetCardinality,
    DatasetCompatibility, DatasetId, DatasetKind, DatasetRequirements, DatasetRoleContract,
    InputRole, InspectDatasetJobPayload, JobArtifact, JobArtifactKind, JobBatchChild, JobBatchId,
    JobBatchMode, JobBatchState, JobBatchSubmissionResult, JobBatchSummary, JobCleanupStatus,
    JobCompatibilityResult, JobDefinition as TypedJobDefinition, JobDefinitionId,
    JobDefinitionSummary, JobDefinitionVersion, JobDetail, JobEvent, JobEventPage,
    JobExecutionEvent, JobId, JobInputContract, JobLaunchDraft, JobLaunchDraftId,
    JobLifecycleEvent, JobLifecycleState, JobLogSlice, JobManifest, JobOutputConflictPolicy,
    JobOutputContract, JobOutputRootSummary, JobOutputTarget, JobPhaseProgress, JobProgress,
    JobProgressTile, JobProjectionEvent, JobResources, JobResultDocument, JobRunProgress,
    JobStateMachine, JobSubmission, JobSummary, JobTileState, JobViewerLink, MovieRenderJobPayload,
    OutputTopology, PatchJobLaunchDraftRequest, PinnedDatasetInput, PinnedDatasetLocator,
    PublicationMode, RoleSpec, SamWholeImageJobPayload, SequencedJobExecutionEvent,
    TrainSamDecoderJobPayload,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::sync::{
    broadcast, OwnedRwLockReadGuard, OwnedRwLockWriteGuard, OwnedSemaphorePermit, Semaphore,
};
use uuid::Uuid;

use crate::batch_backend::{
    executable_artifact, read_backend_handle, BackendHandle, BackendLaunch, BackendState,
    BatchBackend, ComputeBackendId, ComputeBackendRegistry, JobExecutionBackend,
    LocalProcessBackend, SlurmBackend, SlurmBackendConfig,
};
use crate::jobs::review::{SamJobReview, SAM_REVIEW_SCHEMA_VERSION};

mod lifecycle;
pub(crate) mod model;
mod persistence;
mod publication;
use lifecycle::{
    append_lifecycle_transition, commit_projection_transition, lost_summary_from_manifest,
    mark_summary_lost, quarantine_corrupt_record, recover_projection_transition,
    recovery_manifest_from_summary,
};
use model::{OwnedArtifact, OwnedArtifactInventory, ResolvedJobInput};
use persistence::{now_ms, read_json, remove_file_durable, sync_directory, write_json_atomic};

const MANIFEST_SCHEMA_VERSION: u32 = 2;
const TRAIN_SAM_DECODER_DEFINITION: &str = BuiltinJobDefinition::TrainSamDecoder.id();
#[cfg(test)]
pub const CONVERT_OMEZARR_DEFINITION: &str = BuiltinJobDefinition::ConvertOmeZarr.id();
pub const BEAD_LAYER_DEFINITION: &str = BuiltinJobDefinition::BeadLayerDistance.id();
const MEMORY_ADMISSION_UNIT: u64 = 1024 * 1024;
const LAUNCH_DRAFT_LIFETIME_MS: u64 = 24 * 60 * 60 * 1_000;
const OUTPUT_RESERVATION_ORPHAN_GRACE_MS: u64 = 24 * 60 * 60 * 1_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum JobExecutionClass {
    Embedded,
    Batch,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum JobAvailability {
    Always,
    BeadExecutable,
    RegistrationExecutable,
    SamAutomatic,
    SamTraining,
    Cellpose,
    Stardist,
    LegacyOnly,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum JobResourcePolicy {
    Default,
    EmbeddedShort,
    BeadCpu,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum JobImplementationPolicy {
    None,
    Bead,
    Registration,
    Cellpose,
    Stardist,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JobRetryPolicy {
    Never,
    TerminalFailure,
}

/// The one definition-owned declaration of scientific mutation and publication behavior. Runtime
/// invalidation, leases, output contracts and cleanup all derive from this value rather than from
/// independent job-id lists.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MutationContract {
    pub in_place_namespaces: &'static [&'static str],
    pub separate_output_publication: PublicationMode,
    pub cleanup: CleanupContract,
}

impl MutationContract {
    const fn new(
        in_place_namespaces: &'static [&'static str],
        separate_output_publication: PublicationMode,
    ) -> Self {
        Self {
            in_place_namespaces,
            separate_output_publication,
            cleanup: CleanupContract::UnpublishedOwnedOutputs,
        }
    }

    fn access_for(self, output: &JobOutputTarget) -> DatasetAccess {
        if matches!(output, JobOutputTarget::InInputDataset { .. })
            && !self.in_place_namespaces.is_empty()
        {
            DatasetAccess::Write {
                namespaces: self
                    .in_place_namespaces
                    .iter()
                    .map(|namespace| (*namespace).to_owned())
                    .collect(),
            }
        } else {
            DatasetAccess::Read
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct JobDefinitionDescriptor {
    pub kind: BuiltinJobDefinition,
    pub version: u32,
    pub name: &'static str,
    pub description: &'static str,
    pub supports_pause: bool,
    execution: JobExecutionClass,
    availability: JobAvailability,
    resources: JobResourcePolicy,
    implementation: JobImplementationPolicy,
    pub mutation: MutationContract,
    pub retry_policy: JobRetryPolicy,
    pub pins_catalog_input: bool,
    pub publishes_viewer_output: bool,
    pub allows_separate_output: bool,
    pub separate_output_suffix: &'static str,
    pub separate_output_staging: SeparateOutputStaging,
    pub preview: JobPreviewPolicy,
    pub retry_definition: Option<&'static str>,
    pub owns_artifacts_directory: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SeparateOutputStaging {
    CloneInput,
    Empty,
    BeadOverlay,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JobPreviewPolicy {
    None,
    SamLabel,
}

impl JobDefinitionDescriptor {
    #[cfg(test)]
    pub fn for_kind(kind: BuiltinJobDefinition) -> Self {
        DEFINITION_REGISTRY
            .entry_for_kind(kind)
            .expect("every built-in job definition is registered")
            .descriptor
    }

    fn access_for(self, output: &JobOutputTarget) -> DatasetAccess {
        self.mutation.access_for(output)
    }

    fn mutates_input(self, output: &JobOutputTarget) -> bool {
        matches!(self.access_for(output), DatasetAccess::Write { .. })
    }
}

use crate::jobs::definition_catalog::ExternalExecution;

#[derive(Clone, Copy, Debug)]
struct RegisteredDefinition {
    descriptor: JobDefinitionDescriptor,
    summary: fn(&JobStore, JobDefinitionDescriptor) -> JobDefinitionSummary,
    validate: fn(Value) -> Result<Value, String>,
    validate_launch: fn(&str, Value) -> Result<Value, String>,
    contracts: fn(
        JobDefinitionDescriptor,
    ) -> Result<(JobInputContract, JobOutputContract, JobBatchMode), String>,
    artifacts: fn(&JobManifest) -> Result<OwnedArtifactInventory, String>,
    decode_result: fn(Value) -> Result<JobResultDocument, String>,
    environment: fn(
        &JobStore,
        &JobManifest,
        &ResolvedJobInput,
        &mut Vec<(OsString, OsString)>,
    ) -> Result<(), String>,
    execute_embedded: Option<EmbeddedExecution>,
    external_execution: Option<ExternalExecution>,
    catalog_advertised: bool,
    resolve_payload: fn(Value, &[DatasetCompatibility]) -> Result<Value, String>,
    submission_policy: SubmissionPolicy,
    model_artifacts:
        fn(&JobStore, &Value) -> Result<(Option<JobArtifact>, Option<JobArtifact>), String>,
    payload_bindings: fn(&Value) -> Result<PayloadBindingHints, String>,
}

#[derive(Clone, Debug, Default)]
pub struct PayloadBindingHints {
    pub channel: Option<u32>,
    pub timepoint: Option<usize>,
    pub label: Option<String>,
    pub named_channel: Option<String>,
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SubmissionPolicy {
    Standard,
    Movie,
    Training,
    Collection,
    Conversion,
    Registration,
}

type EmbeddedExecutionFuture<'a> = Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>>;
type EmbeddedExecution =
    for<'a> fn(&'a JobStore, &'a str, &'a ResolvedJobInput) -> EmbeddedExecutionFuture<'a>;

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
    _store: &JobStore,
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
    _store: &JobStore,
    _payload: &Value,
) -> Result<(Option<JobArtifact>, Option<JobArtifact>), String> {
    Ok((None, None))
}

type ValidationCallback = fn(Value) -> Result<Value, String>;
type LaunchValidationCallback = fn(&str, Value) -> Result<Value, String>;
type ContractCallback = fn(
    JobDefinitionDescriptor,
) -> Result<(JobInputContract, JobOutputContract, JobBatchMode), String>;
type ArtifactCallback = fn(&JobManifest) -> Result<OwnedArtifactInventory, String>;
type ResultDecoderCallback = fn(Value) -> Result<JobResultDocument, String>;
type EnvironmentCallback = fn(
    &JobStore,
    &JobManifest,
    &ResolvedJobInput,
    &mut Vec<(OsString, OsString)>,
) -> Result<(), String>;
type ResolvePayloadCallback = fn(Value, &[DatasetCompatibility]) -> Result<Value, String>;
type ModelArtifactCallback =
    fn(&JobStore, &Value) -> Result<(Option<JobArtifact>, Option<JobArtifact>), String>;
type PayloadBindingsCallback = fn(&Value) -> Result<PayloadBindingHints, String>;

/// Server behavior owned by one typed protocol definition. Adding a built-in job requires one
/// implementation of this trait; registry construction never selects behavior by job kind.
pub(crate) trait ServerJobDefinition: TypedJobDefinition + Sized {
    const DESCRIPTOR: JobDefinitionDescriptor;
    /// Execute the already type-checked durable payload in the external worker. The erased
    /// catalogue callback is always generated from this method and `Self::Payload`, so a
    /// definition cannot be paired with another definition's decoder or implementation.
    fn execute_external(
        context: &crate::jobs::runner::RunnerContext<'_>,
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
        JobExecutionClass::Batch => Some(crate::jobs::runner::execute_definition::<D>),
    }
}

const fn registered<D: ServerJobDefinition>() -> RegisteredDefinition {
    RegisteredDefinition {
        descriptor: D::DESCRIPTOR,
        summary: JobStore::typed_definition::<D>,
        validate: D::VALIDATE,
        validate_launch: D::VALIDATE_LAUNCH,
        contracts: D::CONTRACTS,
        artifacts: D::ARTIFACTS,
        decode_result: D::DECODE_RESULT,
        environment: D::ENVIRONMENT,
        execute_embedded: D::EXECUTE_EMBEDDED,
        external_execution: external_execution::<D>(),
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

mod definition_registry;
pub use definition_registry::DefinitionRegistry;
mod coordinator;
pub use coordinator::JobCoordinator;

pub static DEFINITION_REGISTRY: DefinitionRegistry = DefinitionRegistry {
    entries: REGISTERED_DEFINITIONS,
};

fn definition_descriptor(id: &str) -> Result<JobDefinitionDescriptor, String> {
    DEFINITION_REGISTRY.descriptor(id)
}

fn viewer_links(summary: &JobSummary, result: Option<&JobResultDocument>) -> Vec<JobViewerLink> {
    let emitted = result
        .map(JobResultDocument::viewer_links)
        .unwrap_or_default();
    if !emitted.is_empty() {
        return emitted.to_vec();
    }
    if summary.state != JobLifecycleState::Succeeded
        || definition_descriptor(&summary.definition_id)
            .is_ok_and(|descriptor| !descriptor.publishes_viewer_output)
    {
        return Vec::new();
    }
    let dataset_id = result
        .and_then(JobResultDocument::output_dataset)
        .map(DatasetId::as_str)
        .unwrap_or(summary.input_dataset.as_str())
        .to_owned();
    vec![JobViewerLink {
        label: "Open output in ROZT".into(),
        dataset_id,
        collection_id: None,
        shared_view_url: None,
    }]
}

fn legacy_string(value: &Value, field: &str) -> Option<String> {
    value.get(field).and_then(Value::as_str).map(str::to_owned)
}

fn legacy_u64(value: &Value, field: &str) -> Option<u64> {
    value.get(field).and_then(Value::as_u64)
}

fn legacy_dataset(value: &Value, field: &str) -> Option<DatasetId> {
    legacy_string(value, field).map(DatasetId)
}

/// Explicit V1 persistence adapter. Built-in result files may contain historical provenance and
/// runtime diagnostics, but only their typed scientific result crosses the API boundary.
fn decode_legacy_result(definition_id: &str, value: Value) -> Result<JobResultDocument, String> {
    if DEFINITION_REGISTRY.descriptor(definition_id).is_ok() {
        return DEFINITION_REGISTRY.decode_result(definition_id, value);
    }
    Ok(JobResultDocument::ExternalPlugin {
        definition_id: definition_id.to_owned(),
        opaque: newvolim_protocol::OpaquePluginPayload {
            schema: legacy_string(&value, "schema")
                .unwrap_or_else(|| "legacy.external-result/v1".into()),
            payload: value,
        },
    })
}

fn legacy_viewer_links(value: &Value) -> Result<Vec<JobViewerLink>, String> {
    value
        .get("viewerLinks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|item| serde_json::from_value(item.clone()).map_err(|error| error.to_string()))
        .collect()
}

mod dataset_lease_manager;
use dataset_lease_manager::DatasetLeaseManager;

struct OutputReservationGuard {
    reservations: Arc<Mutex<HashMap<PathBuf, String>>>,
    path: Option<PathBuf>,
    reservation_file: Option<PathBuf>,
    job_id: String,
    committed: bool,
}

struct UploadLeaseGuard {
    path: PathBuf,
    committed: bool,
}

impl UploadLeaseGuard {
    fn commit(mut self) {
        self.committed = true;
    }
}

impl Drop for UploadLeaseGuard {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn acquire_upload_lease(input_root: &Path, job_id: &str) -> Result<UploadLeaseGuard, String> {
    if input_root.file_name().and_then(|name| name.to_str()) != Some("data") {
        return Err("conversion upload root is not an upload session data directory".into());
    }
    let session = input_root
        .parent()
        .ok_or("conversion upload root has no session directory")?;
    let lock = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(session.join("manifest.lock"))
        .map_err(|error| format!("open upload session lock: {error}"))?;
    lock.lock_exclusive()
        .map_err(|error| format!("lock upload session for job admission: {error}"))?;
    // The lock file lives inside the directory that upload deletion atomically renames. A waiter
    // may have opened the old inode before deletion acquired the lock, then wake after the whole
    // session was retired. Revalidate the namespace while holding the lock before creating a
    // lease, otherwise admission would recreate an empty session path after deletion committed.
    let manifest_path = session.join("manifest.json");
    let manifest = fs::symlink_metadata(session)
        .ok()
        .filter(|metadata| metadata.file_type().is_dir())
        .and_then(|_| fs::read(&manifest_path).ok())
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    if manifest
        .as_ref()
        .and_then(|manifest| manifest.get("complete"))
        .and_then(Value::as_bool)
        != Some(true)
        || manifest
            .as_ref()
            .and_then(|manifest| manifest.get("id"))
            .and_then(Value::as_str)
            != session.file_name().and_then(|name| name.to_str())
        || !input_root.is_dir()
    {
        return Err("upload session was deleted or changed before job admission".into());
    }
    let leases = session.join("leases");
    fs::create_dir_all(&leases).map_err(|error| format!("create upload leases: {error}"))?;
    let path = leases.join(format!("{job_id}.json"));
    let lease = serde_json::json!({"jobId": job_id, "createdAtMs": now_ms()});
    write_json_atomic(&path, &lease)?;
    sync_directory(&leases)?;
    Ok(UploadLeaseGuard {
        path,
        committed: false,
    })
}

fn release_upload_lease(input_root: &Path, job_id: &str) {
    let Some(session) = input_root.parent() else {
        return;
    };
    let path = session.join("leases").join(format!("{job_id}.json"));
    if path.is_file() {
        if let Err(error) = remove_file_durable(&path) {
            eprintln!(
                "could not release durable upload lease {}: {error}; startup reconciliation will retry",
                path.display()
            );
        }
    }
}

impl OutputReservationGuard {
    fn commit(mut self) {
        self.committed = true;
    }
}

impl Drop for OutputReservationGuard {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        if let (Some(path), Ok(mut reservations)) = (&self.path, self.reservations.lock()) {
            if reservations.get(path) == Some(&self.job_id) {
                reservations.remove(path);
            }
        }
        if let Some(file) = &self.reservation_file {
            let _ = fs::remove_file(file);
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DurableOutputReservation {
    job_id: String,
    destination: PathBuf,
    #[serde(default)]
    created_at_ms: u64,
}

fn durable_reservation_path(root: &Path, destination: &Path) -> PathBuf {
    let mut digest = Sha256::new();
    digest.update(destination.as_os_str().as_encoded_bytes());
    root.join(format!("{:x}.json", digest.finalize()))
}

fn create_durable_reservation(
    root: &Path,
    destination: &Path,
    job_id: &str,
) -> Result<(PathBuf, bool), String> {
    fs::create_dir_all(root)
        .map_err(|error| format!("create output reservation directory: {error}"))?;
    let path = durable_reservation_path(root, destination);
    let document = DurableOutputReservation {
        job_id: job_id.to_owned(),
        destination: destination.to_owned(),
        created_at_ms: now_ms(),
    };
    match OpenOptions::new().create_new(true).write(true).open(&path) {
        Ok(mut file) => {
            if let Err(error) = serde_json::to_writer(&mut file, &document)
                .map_err(|error| error.to_string())
                .and_then(|()| file.sync_all().map_err(|error| error.to_string()))
            {
                drop(file);
                let _ = fs::remove_file(&path);
                return Err(error);
            }
            Ok((path, false))
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let current: DurableOutputReservation = read_json(&path)?;
            if current.job_id == job_id && current.destination == destination {
                Ok((path, true))
            } else {
                Err(format!(
                    "output {} is already reserved by job {}",
                    destination.display(),
                    current.job_id
                ))
            }
        }
        Err(error) => Err(format!("reserve output {}: {error}", destination.display())),
    }
}

pub(crate) enum DatasetLeaseGuard {
    Read { _guard: OwnedRwLockReadGuard<()> },
    Write { _guard: OwnedRwLockWriteGuard<()> },
}

mod store;
pub use store::JobStore;

#[cfg(feature = "job-convert")]
mod conversion_job_progress;
#[cfg(feature = "job-convert")]
use conversion_job_progress::ConversionJobProgress;

mod job_monitor;
use job_monitor::JobMonitor;

fn legacy_event_index(value: &Value) -> Option<[u64; 3]> {
    let values = value.get("index")?.as_array()?;
    (values.len() == 3)
        .then(|| std::array::from_fn(|axis| values[axis].as_u64().unwrap_or_default()))
}

fn decode_legacy_execution_event(
    value: Value,
    external_definition: Option<&str>,
) -> JobExecutionEvent {
    if let Some(definition_id) = external_definition {
        let schema = value
            .get("schema")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| format!("legacy.{definition_id}.event/v1"));
        return JobExecutionEvent::ExternalPlugin {
            opaque: newvolim_protocol::OpaquePluginPayload {
                schema,
                payload: value,
            },
        };
    }
    let event_type = value
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_owned();
    let phase = value.get("phase").and_then(Value::as_u64);
    let index = legacy_event_index(&value);
    match (event_type.as_str(), phase, index) {
        ("task_admitted", Some(phase), Some(index)) => {
            JobExecutionEvent::TaskAdmitted { phase, index }
        }
        ("task_completed", Some(phase), Some(index)) => {
            JobExecutionEvent::TaskCompleted { phase, index }
        }
        ("block_written", Some(phase), Some(index)) => {
            JobExecutionEvent::BlockWritten { phase, index }
        }
        _ => JobExecutionEvent::BuiltinEvent {
            event_type,
            phase,
            index,
        },
    }
}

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

const OUTPUT_OWNER_FILE: &str = ".rozt-job-owner.json";

fn make_owner_writable(path: &Path) -> Result<(), String> {
    let mut permissions = fs::metadata(path)
        .map_err(|error| format!("inspect copied metadata {}: {error}", path.display()))?
        .permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        permissions.set_mode(permissions.mode() | 0o200);
    }
    #[cfg(not(unix))]
    permissions.set_readonly(false);
    fs::set_permissions(path, permissions)
        .map_err(|error| format!("make copied metadata writable {}: {error}", path.display()))
}

fn memory_permits(bytes: u64) -> Result<u32, String> {
    bytes
        .max(1)
        .div_ceil(MEMORY_ADMISSION_UNIT)
        .try_into()
        .map_err(|_| "local memory admission exceeds the semaphore capacity".into())
}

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

fn payload_schema<T: schemars::JsonSchema>() -> Value {
    serde_json::to_value(schemars::schema_for!(T)).unwrap_or_else(|error| {
        json!({
            "type":"object",
            "schemaGenerationError":error.to_string()
        })
    })
}

fn model_artifact(path: &Path) -> Result<JobArtifact, String> {
    fn entries(root: &Path, at: &Path, output: &mut Vec<PathBuf>) -> Result<(), String> {
        for entry in fs::read_dir(at).map_err(|error| format!("read {}: {error}", at.display()))? {
            let entry = entry.map_err(|error| error.to_string())?;
            let path = entry.path();
            if entry
                .file_type()
                .map_err(|error| error.to_string())?
                .is_dir()
            {
                entries(root, &path, output)?;
            } else if path.is_file() {
                output.push(path.strip_prefix(root).unwrap_or(&path).to_path_buf());
            }
        }
        Ok(())
    }
    let mut digest = Sha256::new();
    if path.is_file() {
        digest.update(fs::read(path).map_err(|error| format!("read {}: {error}", path.display()))?);
    } else if path.is_dir() {
        let mut files = Vec::new();
        entries(path, path, &mut files)?;
        files.sort();
        for relative in files {
            digest.update(relative.to_string_lossy().as_bytes());
            digest.update([0]);
            digest
                .update(fs::read(path.join(&relative)).map_err(|error| {
                    format!("read {}: {error}", path.join(&relative).display())
                })?);
        }
    } else {
        return Err(format!("model artifact is missing: {}", path.display()));
    }
    Ok(JobArtifact {
        kind: JobArtifactKind::Model,
        identity: path.display().to_string(),
        sha256: format!("{:x}", digest.finalize()),
    })
}

fn compiled_in_server_artifact() -> JobArtifact {
    let build_id = option_env!("ROZT_BUILD_ID").unwrap_or(env!("CARGO_PKG_VERSION"));
    let identity = format!("newvolim-server@{build_id}");
    let mut digest = Sha256::new();
    digest.update(identity.as_bytes());
    JobArtifact {
        kind: JobArtifactKind::CompiledIn,
        identity,
        sha256: format!("{:x}", digest.finalize()),
    }
}

#[cfg(test)]
mod tests;
