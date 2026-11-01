use std::{
    collections::{HashMap, HashSet, VecDeque},
    ffi::OsString,
    fs::{self, File, OpenOptions},
    future::Future,
    io::{Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
    pin::Pin,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::{SystemTime, UNIX_EPOCH},
};

use fs2::FileExt;
use newvolim_protocol::{
    BuildCollectionJob, BuildCollectionJobPayload, BuildPyramidJob, BuiltinJobDefinition,
    CellposeJob, CellposeJobPayload, ChannelRequirement, CleanupContract, ConvertOmeZarrJob,
    ConvertOmeZarrJobPayload, CountRange, CreateJobLaunchDraftRequest, DatasetAccess,
    DatasetCardinality, DatasetCompatibility, DatasetId, DatasetKind, DatasetRequirements,
    DatasetRoleContract, DatasetVersion, InputRole, InspectDatasetJob, InspectDatasetJobPayload,
    InspectDatasetProcessJob, JobArtifact, JobArtifactKind, JobBatchChild, JobBatchId,
    JobBatchMode, JobBatchState, JobBatchSubmissionResult, JobBatchSummary, JobCleanupStatus,
    JobCompatibilityResult, JobDefinition as TypedJobDefinition, JobDefinitionId,
    JobDefinitionSummary, JobDefinitionVersion, JobDetail, JobEvent, JobEventPage,
    JobExecutionEvent, JobId, JobInputContract, JobLaunchDraft, JobLaunchDraftId,
    JobLifecycleEvent, JobLifecycleState, JobLogSlice, JobManifest, JobOutputConflictPolicy,
    JobOutputContract, JobOutputRootSummary, JobOutputTarget, JobPhaseProgress, JobProgress,
    JobProgressTile, JobProjectionEvent, JobResources, JobResultDocument, JobRunProgress,
    JobStateMachine, JobSubmission, JobSummary, JobTileState, JobViewerLink,
    LegacyTrainSam2DecoderJob, MeasureLabelsJob, MeasureLabelsJobPayload, MovieRenderJobPayload,
    OutputTopology, PatchJobLaunchDraftRequest, PinnedDatasetInput, PinnedDatasetLocator,
    PublicationMode, RegisterMergeJob, RenderMovieJob, RoleSpec, SamWholeImageJob,
    SamWholeImageJobPayload, SequencedJobExecutionEvent, StardistJob, StardistJobPayload,
    TrainSamDecoderJob, TrainSamDecoderJobPayload,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::sync::{
    broadcast, OwnedRwLockReadGuard, OwnedRwLockWriteGuard, OwnedSemaphorePermit, RwLock, Semaphore,
};
use uuid::Uuid;

use crate::batch_backend::{
    executable_artifact, read_backend_handle, BackendHandle, BackendLaunch, BackendState,
    BatchBackend, LocalProcessBackend, SlurmBackend, SlurmBackendConfig,
};
use crate::job_review::{SamJobReview, SAM_REVIEW_SCHEMA_VERSION};

mod lifecycle;
mod publication;
use lifecycle::{
    append_lifecycle_transition, commit_projection_transition, lost_summary_from_manifest,
    mark_summary_lost, quarantine_corrupt_record, recover_projection_transition,
    recovery_manifest_from_summary,
};

const MANIFEST_SCHEMA_VERSION: u32 = 2;
const TRAIN_SAM_DECODER_DEFINITION: &str = BuiltinJobDefinition::TrainSamDecoder.id();
pub const CONVERT_OMEZARR_DEFINITION: &str = BuiltinJobDefinition::ConvertOmeZarr.id();
pub const BEAD_LAYER_DEFINITION: &str = rozt_bead_job::DEFINITION_ID;
pub const BUILD_COLLECTION_DEFINITION: &str = BuiltinJobDefinition::BuildCollection.id();
pub const MOVIE_RENDER_DEFINITION: &str = BuiltinJobDefinition::RenderMovie.id();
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

use crate::job_definition_catalog::{BeadLayerDistanceJob, ExternalExecution};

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

fn sam_payload_bindings(payload: &Value) -> Result<PayloadBindingHints, String> {
    let payload: SamWholeImageJobPayload = serde_json::from_value(payload.clone())
        .map_err(|error| format!("invalid SAM payload: {error}"))?;
    Ok(PayloadBindingHints {
        channel: Some(payload.channel),
        timepoint: Some(payload.timepoint as usize),
        ..Default::default()
    })
}

fn cellpose_payload_bindings(payload: &Value) -> Result<PayloadBindingHints, String> {
    let payload: CellposeJobPayload = serde_json::from_value(payload.clone())
        .map_err(|error| format!("invalid Cellpose payload: {error}"))?;
    Ok(PayloadBindingHints {
        channel: Some(payload.channel),
        timepoint: Some(0),
        ..Default::default()
    })
}

fn stardist_payload_bindings(payload: &Value) -> Result<PayloadBindingHints, String> {
    let payload: StardistJobPayload = serde_json::from_value(payload.clone())
        .map_err(|error| format!("invalid StarDist payload: {error}"))?;
    Ok(PayloadBindingHints {
        channel: Some(payload.channel),
        timepoint: Some(0),
        ..Default::default()
    })
}

fn registration_payload_bindings(payload: &Value) -> Result<PayloadBindingHints, String> {
    let payload: newvolim_protocol::RegisterMergeJobPayload =
        serde_json::from_value(payload.clone())
            .map_err(|error| format!("invalid registration payload: {error}"))?;
    Ok(PayloadBindingHints {
        named_channel: Some(payload.registration_channel),
        ..Default::default()
    })
}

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

fn execute_inspection<'a>(
    store: &'a JobStore,
    id: &'a str,
    input: &'a ResolvedJobInput,
) -> EmbeddedExecutionFuture<'a> {
    Box::pin(store.run_embedded_inspection(id, &input.input_root))
}

fn execute_movie<'a>(
    store: &'a JobStore,
    id: &'a str,
    input: &'a ResolvedJobInput,
) -> EmbeddedExecutionFuture<'a> {
    Box::pin(store.run_embedded_movie(id, input))
}

fn execute_conversion<'a>(
    store: &'a JobStore,
    id: &'a str,
    input: &'a ResolvedJobInput,
) -> EmbeddedExecutionFuture<'a> {
    Box::pin(store.run_embedded_conversion(id, input))
}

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

fn registration_resolve_payload(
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

fn default_launch_validation(id: &str, value: Value) -> Result<Value, String> {
    (DEFINITION_REGISTRY.entry(id)?.validate)(value)
}

fn registration_launch_validation(id: &str, value: Value) -> Result<Value, String> {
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

fn training_launch_validation(id: &str, value: Value) -> Result<Value, String> {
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

fn cellpose_definition_environment(
    store: &JobStore,
    _manifest: &JobManifest,
    input: &ResolvedJobInput,
    environment: &mut Vec<(OsString, OsString)>,
) -> Result<(), String> {
    configured_model_environment(
        CellposeJob::KIND.id(),
        store.cellpose.as_deref(),
        input,
        environment,
    )
}

fn stardist_definition_environment(
    store: &JobStore,
    _manifest: &JobManifest,
    input: &ResolvedJobInput,
    environment: &mut Vec<(OsString, OsString)>,
) -> Result<(), String> {
    configured_model_environment(
        StardistJob::KIND.id(),
        store.stardist.as_deref(),
        input,
        environment,
    )
}

fn bead_definition_environment(
    store: &JobStore,
    _manifest: &JobManifest,
    input: &ResolvedJobInput,
    environment: &mut Vec<(OsString, OsString)>,
) -> Result<(), String> {
    let executable = store
        .bead_executable
        .as_ref()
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

fn registration_definition_environment(
    store: &JobStore,
    _manifest: &JobManifest,
    input: &ResolvedJobInput,
    environment: &mut Vec<(OsString, OsString)>,
) -> Result<(), String> {
    let executable = store
        .registration_executable
        .as_deref()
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

fn collection_definition_environment(
    _store: &JobStore,
    _manifest: &JobManifest,
    input: &ResolvedJobInput,
    environment: &mut Vec<(OsString, OsString)>,
) -> Result<(), String> {
    environment.push((
        "ROZT_ADDITIONAL_INPUT_ROOTS".into(),
        serde_json::to_string(&input.additional_input_roots)
            .map_err(|error| format!("serialize collection inputs: {error}"))?
            .into(),
    ));
    Ok(())
}

fn training_definition_environment(
    store: &JobStore,
    manifest: &JobManifest,
    _input: &ResolvedJobInput,
    environment: &mut Vec<(OsString, OsString)>,
) -> Result<(), String> {
    let Some(source_id) = manifest.retry_of.as_deref() else {
        return Ok(());
    };
    Uuid::parse_str(source_id)
        .map_err(|_| "training retry source is not a valid job ID".to_owned())?;
    let source_directory = store.root.join(source_id);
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

fn registration_contracts(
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
fn collection_contracts(
    d: JobDefinitionDescriptor,
) -> Result<(JobInputContract, JobOutputContract, JobBatchMode), String> {
    contract_result(
        d,
        dataset_input_contract(
            DatasetCardinality::Reduce {
                inputs: CountRange {
                    minimum: 1,
                    maximum: None,
                },
            },
            false,
            false,
        ),
        OutputTopology::Collection,
        PublicationMode::AtomicRename,
        JobBatchMode::Reduce,
    )
}
fn pyramid_contracts(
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
            true,
            false,
        ),
        OutputTopology::MutateInput {
            namespaces: d
                .mutation
                .in_place_namespaces
                .iter()
                .map(|v| (*v).into())
                .collect(),
        },
        PublicationMode::InPlace,
        JobBatchMode::MapEach,
    )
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
fn bead_contracts(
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
fn bead_artifacts(m: &JobManifest) -> Result<OwnedArtifactInventory, String> {
    push_owned(
        m,
        vec![OwnedArtifact::JobDirectory {
            relative_path: "artifacts".into(),
        }],
    )
}
fn sam_artifacts(m: &JobManifest) -> Result<OwnedArtifactInventory, String> {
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
fn training_artifacts(m: &JobManifest) -> Result<OwnedArtifactInventory, String> {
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
fn pyramid_artifacts(m: &JobManifest) -> Result<OwnedArtifactInventory, String> {
    push_owned(m, vec![OwnedArtifact::PyramidLevelsAttempt])
}
fn movie_artifacts(m: &JobManifest) -> Result<OwnedArtifactInventory, String> {
    push_owned(
        m,
        vec![OwnedArtifact::JobDirectory {
            relative_path: "artifacts".into(),
        }],
    )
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
fn cellpose_artifacts(m: &JobManifest) -> Result<OwnedArtifactInventory, String> {
    let p: CellposeJobPayload = serde_json::from_value(m.payload.clone())
        .map_err(|e| format!("stored Cellpose payload is invalid for ownership: {e}"))?;
    push_owned(
        m,
        vec![OwnedArtifact::ModelSegmentationAttempt {
            result_name: p.result_name.trim().into(),
        }],
    )
}
fn stardist_artifacts(m: &JobManifest) -> Result<OwnedArtifactInventory, String> {
    let p: StardistJobPayload = serde_json::from_value(m.payload.clone())
        .map_err(|e| format!("stored StarDist payload is invalid for ownership: {e}"))?;
    push_owned(
        m,
        vec![OwnedArtifact::ModelSegmentationAttempt {
            result_name: p.result_name.trim().into(),
        }],
    )
}

fn no_model_artifacts(
    _store: &JobStore,
    _payload: &Value,
) -> Result<(Option<JobArtifact>, Option<JobArtifact>), String> {
    Ok((None, None))
}

fn sam_model_artifacts(
    store: &JobStore,
    _payload: &Value,
) -> Result<(Option<JobArtifact>, Option<JobArtifact>), String> {
    store
        .sam_checkpoint
        .as_deref()
        .map(|path| model_artifact(path).map(|artifact| (Some(artifact), None)))
        .unwrap_or(Ok((None, None)))
}

fn training_model_artifacts(
    store: &JobStore,
    payload: &Value,
) -> Result<(Option<JobArtifact>, Option<JobArtifact>), String> {
    let family = payload
        .get("baseModelFamily")
        .and_then(Value::as_str)
        .ok_or("training payload has no trusted base model family")?;
    let path = match family {
        "sam1-vit" => store.sam1_checkpoint.as_deref(),
        "sam2.1-hiera" => store.sam_checkpoint.as_deref(),
        "sam2.1-hiera-small" => store.sam2_small_checkpoint.as_deref(),
        "sam2.1-hiera-base-plus" => store.sam2_base_plus_checkpoint.as_deref(),
        "sam2.1-hiera-large" => store.sam2_large_checkpoint.as_deref(),
        _ => None,
    }
    .ok_or_else(|| format!("no checkpoint configured for model family {family}"))?;
    Ok((Some(model_artifact(path)?), None))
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

fn cellpose_model_artifacts(
    store: &JobStore,
    _payload: &Value,
) -> Result<(Option<JobArtifact>, Option<JobArtifact>), String> {
    configured_model_artifacts(store.cellpose.as_deref())
}

fn stardist_model_artifacts(
    store: &JobStore,
    _payload: &Value,
) -> Result<(Option<JobArtifact>, Option<JobArtifact>), String> {
    configured_model_artifacts(store.stardist.as_deref())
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
        context: &crate::job_runner::RunnerContext<'_>,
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

impl ServerJobDefinition for InspectDatasetJob {
    fn execute_external(
        context: &crate::job_runner::RunnerContext<'_>,
        payload: Self::Payload,
    ) -> Result<(), String> {
        crate::job_runner::execute_inspect(context, payload)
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
        context: &crate::job_runner::RunnerContext<'_>,
        payload: Self::Payload,
    ) -> Result<(), String> {
        crate::job_runner::execute_inspect(context, payload)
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
impl ServerJobDefinition for ConvertOmeZarrJob {
    fn execute_external(
        _: &crate::job_runner::RunnerContext<'_>,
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
    const SUBMISSION_POLICY: SubmissionPolicy = SubmissionPolicy::Conversion;
}
impl ServerJobDefinition for MeasureLabelsJob {
    fn execute_external(
        context: &crate::job_runner::RunnerContext<'_>,
        payload: Self::Payload,
    ) -> Result<(), String> {
        crate::job_runner::execute_measure_labels(context, payload)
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
impl ServerJobDefinition for BuildCollectionJob {
    fn execute_external(
        context: &crate::job_runner::RunnerContext<'_>,
        payload: Self::Payload,
    ) -> Result<(), String> {
        crate::job_runner::execute_build_collection(context, payload)
    }
    const DESCRIPTOR: JobDefinitionDescriptor = descriptor!(BuildCollection, 2, "Build cross-dataset analysis", "Materialize selected object tables and compute or import a PCA/UMAP embedding into a portable cross-dataset analysis collection.", true, Batch, Always, Default, None, &[], true, true, true, ".rozt-analysis", Empty, None, None, false);
    const VALIDATE: ValidationCallback = validate_collection;
    const CONTRACTS: ContractCallback = collection_contracts;
    const DECODE_RESULT: ResultDecoderCallback = decode_collection;
    const ENVIRONMENT: EnvironmentCallback = collection_definition_environment;
    const CATALOG_ADVERTISED: bool = false;
    const SUBMISSION_POLICY: SubmissionPolicy = SubmissionPolicy::Collection;
}
impl ServerJobDefinition for RenderMovieJob {
    fn execute_external(
        _: &crate::job_runner::RunnerContext<'_>,
        _: Self::Payload,
    ) -> Result<(), String> {
        Err("movie.render is embedded-only".into())
    }
    const DESCRIPTOR: JobDefinitionDescriptor = descriptor!(
        RenderMovie,
        1,
        "Render movie",
        "Render a frozen movie project and atomically publish its video or frame sequence.",
        false,
        Embedded,
        Always,
        EmbeddedShort,
        None,
        &[],
        true,
        false,
        false,
        ".zarr",
        CloneInput,
        None,
        None,
        false
    );
    const VALIDATE: ValidationCallback = validate_movie;
    const ARTIFACTS: ArtifactCallback = movie_artifacts;
    const DECODE_RESULT: ResultDecoderCallback = decode_movie;
    const EXECUTE_EMBEDDED: Option<EmbeddedExecution> = Some(execute_movie);
    const CATALOG_ADVERTISED: bool = false;
    const SUBMISSION_POLICY: SubmissionPolicy = SubmissionPolicy::Movie;
}
impl ServerJobDefinition for BeadLayerDistanceJob {
    fn execute_external(
        context: &crate::job_runner::RunnerContext<'_>,
        payload: Self::Payload,
    ) -> Result<(), String> {
        crate::job_runner::execute_bead_layer_distance(context, payload)
    }
    const DESCRIPTOR: JobDefinitionDescriptor = descriptor!(BeadLayerDistance, rozt_bead_job::DEFINITION_VERSION, "Bead to epithelium distance", "Fit mucus and epithelium surfaces, detect beads and publish labels, tables and reports into each input image.", true, Batch, BeadExecutable, BeadCpu, Bead, &["labels", "tables", "reports"], true, true, true, ".zarr", BeadOverlay, None, None, true);
    const VALIDATE: ValidationCallback = validate_bead;
    const CONTRACTS: ContractCallback = bead_contracts;
    const ARTIFACTS: ArtifactCallback = bead_artifacts;
    const DECODE_RESULT: ResultDecoderCallback = decode_bead;
    const ENVIRONMENT: EnvironmentCallback = bead_definition_environment;
}
impl ServerJobDefinition for RegisterMergeJob {
    fn execute_external(
        context: &crate::job_runner::RunnerContext<'_>,
        payload: Self::Payload,
    ) -> Result<(), String> {
        crate::job_runner::execute_register_merge(context, payload)
    }
    const DESCRIPTOR: JobDefinitionDescriptor = descriptor!(RegisterMerge, 1, "Register and merge rounds", "Align consecutive datasets on a shared channel, then write their channels into one merged OME-Zarr.", true, Batch, RegistrationExecutable, Default, Registration, &[], true, true, true, ".zarr", Empty, None, None, false);
    const VALIDATE: ValidationCallback = validate_registration;
    const VALIDATE_LAUNCH: LaunchValidationCallback = registration_launch_validation;
    const CONTRACTS: ContractCallback = registration_contracts;
    const DECODE_RESULT: ResultDecoderCallback = decode_registration;
    const ENVIRONMENT: EnvironmentCallback = registration_definition_environment;
    const RESOLVE_PAYLOAD: ResolvePayloadCallback = registration_resolve_payload;
    const SUBMISSION_POLICY: SubmissionPolicy = SubmissionPolicy::Registration;
    const PAYLOAD_BINDINGS: PayloadBindingsCallback = registration_payload_bindings;
}
impl ServerJobDefinition for BuildPyramidJob {
    fn execute_external(
        context: &crate::job_runner::RunnerContext<'_>,
        payload: Self::Payload,
    ) -> Result<(), String> {
        crate::job_runner::execute_build_pyramid(context, payload)
    }
    const DESCRIPTOR: JobDefinitionDescriptor = descriptor!(BuildPyramid, 1, "Build image pyramid", "Append coarser intensity levels with renderable (unsharded, page-sized) chunks to the dataset image; existing levels are not modified.", true, Batch, Always, Default, None, &["image"], true, true, true, ".zarr", CloneInput, None, None, false);
    const VALIDATE: ValidationCallback = validate_pyramid;
    const CONTRACTS: ContractCallback = pyramid_contracts;
    const ARTIFACTS: ArtifactCallback = pyramid_artifacts;
    const DECODE_RESULT: ResultDecoderCallback = decode_pyramid;
}
impl ServerJobDefinition for SamWholeImageJob {
    fn execute_external(
        context: &crate::job_runner::RunnerContext<'_>,
        payload: Self::Payload,
    ) -> Result<(), String> {
        crate::job_runner::execute_sam_whole_image(context, payload)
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
impl ServerJobDefinition for TrainSamDecoderJob {
    fn execute_external(
        context: &crate::job_runner::RunnerContext<'_>,
        payload: Self::Payload,
    ) -> Result<(), String> {
        crate::job_runner::execute_train_sam_decoder(context, payload)
    }
    const DESCRIPTOR: JobDefinitionDescriptor = descriptor!(TrainSamDecoder, 1, "Train SAM mask decoder", "Fine-tune the selected native SAM mask decoder and publish an immutable child model revision.", true, Batch, SamTraining, Default, None, &[], true, true, true, ".zarr", CloneInput, None, None, false);
    const VALIDATE: ValidationCallback = validate_training;
    const VALIDATE_LAUNCH: LaunchValidationCallback = training_launch_validation;
    const ARTIFACTS: ArtifactCallback = training_artifacts;
    const DECODE_RESULT: ResultDecoderCallback = decode_training;
    const ENVIRONMENT: EnvironmentCallback = training_definition_environment;
    const CATALOG_ADVERTISED: bool = false;
    const SUBMISSION_POLICY: SubmissionPolicy = SubmissionPolicy::Training;
    const MODEL_ARTIFACTS: ModelArtifactCallback = training_model_artifacts;
}
impl ServerJobDefinition for LegacyTrainSam2DecoderJob {
    fn execute_external(
        context: &crate::job_runner::RunnerContext<'_>,
        payload: Self::Payload,
    ) -> Result<(), String> {
        crate::job_runner::execute_train_sam_decoder(context, payload)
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
    const SUBMISSION_POLICY: SubmissionPolicy = SubmissionPolicy::Training;
    const MODEL_ARTIFACTS: ModelArtifactCallback = training_model_artifacts;
}
impl ServerJobDefinition for CellposeJob {
    fn execute_external(
        context: &crate::job_runner::RunnerContext<'_>,
        payload: Self::Payload,
    ) -> Result<(), String> {
        crate::job_runner::execute_cellpose(context, payload)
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
impl ServerJobDefinition for StardistJob {
    fn execute_external(
        context: &crate::job_runner::RunnerContext<'_>,
        payload: Self::Payload,
    ) -> Result<(), String> {
        crate::job_runner::execute_stardist(context, payload)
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

pub(crate) const fn external_execution<D: ServerJobDefinition>() -> Option<ExternalExecution> {
    match D::DESCRIPTOR.execution {
        JobExecutionClass::Embedded => None,
        JobExecutionClass::Batch => Some(crate::job_runner::execute_definition::<D>),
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
    ($($definition:ty),* $(,)?) => {
        [$(registered::<$definition>()),*]
    };
}

const REGISTERED_DEFINITIONS: [RegisteredDefinition; 14] =
    crate::job_definition_catalog::for_each_job_definition!(registered_definitions);

#[derive(Clone, Copy, Debug)]
pub struct DefinitionRegistry {
    entries: &'static [RegisteredDefinition],
}

pub static DEFINITION_REGISTRY: DefinitionRegistry = DefinitionRegistry {
    entries: &REGISTERED_DEFINITIONS,
};

impl DefinitionRegistry {
    fn entry(self, id: &str) -> Result<&'static RegisteredDefinition, String> {
        self.entries
            .iter()
            .find(|entry| entry.descriptor.kind.id() == id)
            .ok_or_else(|| format!("unknown job definition {id}"))
    }

    fn entry_for_kind(
        self,
        kind: BuiltinJobDefinition,
    ) -> Result<&'static RegisteredDefinition, String> {
        self.entries
            .iter()
            .find(|entry| entry.descriptor.kind == kind)
            .ok_or_else(|| format!("unregistered job definition {}", kind.id()))
    }

    pub fn descriptor(self, id: &str) -> Result<JobDefinitionDescriptor, String> {
        Ok(self.entry(id)?.descriptor)
    }

    pub fn external_execution(self, id: &str) -> Result<Option<ExternalExecution>, String> {
        Ok(self.entry(id)?.external_execution)
    }

    pub fn catalog_advertised(self, id: &str) -> Result<bool, String> {
        Ok(self.entry(id)?.catalog_advertised)
    }

    pub fn submission_policy(self, id: &str) -> Result<SubmissionPolicy, String> {
        Ok(self.entry(id)?.submission_policy)
    }

    fn model_artifacts(
        self,
        store: &JobStore,
        id: &str,
        payload: &Value,
    ) -> Result<(Option<JobArtifact>, Option<JobArtifact>), String> {
        (self.entry(id)?.model_artifacts)(store, payload)
    }

    pub fn payload_bindings(
        self,
        id: &str,
        payload: &Value,
    ) -> Result<PayloadBindingHints, String> {
        (self.entry(id)?.payload_bindings)(payload)
    }

    pub fn resolve_submission_payload(
        self,
        id: &str,
        payload: Value,
        datasets: &[DatasetCompatibility],
    ) -> Result<Value, String> {
        (self.entry(id)?.resolve_payload)(payload, datasets)
    }

    fn descriptors(self) -> impl Iterator<Item = JobDefinitionDescriptor> {
        self.entries.iter().map(|entry| entry.descriptor)
    }

    fn summary(
        self,
        store: &JobStore,
        descriptor: JobDefinitionDescriptor,
    ) -> JobDefinitionSummary {
        let entry = self
            .entry_for_kind(descriptor.kind)
            .expect("descriptor came from definition registry");
        (entry.summary)(store, descriptor)
    }

    pub fn validate_payload(
        self,
        id: &str,
        version: JobDefinitionVersion,
        value: Value,
    ) -> Result<Value, String> {
        let entry = self.entry(id)?;
        let descriptor = entry.descriptor;
        if descriptor.version != version.0 {
            return Err(format!(
                "job definition version changed from {} to {}",
                version.0, descriptor.version
            ));
        }
        (entry.validate)(value)
    }

    /// Validate the client-owned launch payload. Fields derived from selected inputs (for
    /// example registration channel indices) are resolved by compatibility/admission and are not
    /// required to be forged by the browser.
    pub fn validate_launch_payload(
        self,
        id: &str,
        version: JobDefinitionVersion,
        value: Value,
    ) -> Result<Value, String> {
        let descriptor = self.descriptor(id)?;
        if descriptor.version != version.0 {
            return Err(format!(
                "job definition version changed from {} to {}",
                version.0, descriptor.version
            ));
        }
        (self.entry(id)?.validate_launch)(id, value)
    }

    pub fn contracts(
        self,
        id: &str,
    ) -> Result<(JobInputContract, JobOutputContract, JobBatchMode), String> {
        let entry = self.entry(id)?;
        (entry.contracts)(entry.descriptor)
    }

    fn owned_artifacts(
        self,
        id: &str,
        manifest: &JobManifest,
    ) -> Result<OwnedArtifactInventory, String> {
        (self.entry(id)?.artifacts)(manifest)
    }

    fn decode_result(self, id: &str, value: Value) -> Result<JobResultDocument, String> {
        (self.entry(id)?.decode_result)(value)
    }

    fn append_environment(
        self,
        store: &JobStore,
        manifest: &JobManifest,
        input: &ResolvedJobInput,
        environment: &mut Vec<(OsString, OsString)>,
    ) -> Result<(), String> {
        (self.entry(&manifest.definition_id)?.environment)(store, manifest, input, environment)
    }

    fn embedded_execution(self, id: &str) -> Result<Option<EmbeddedExecution>, String> {
        Ok(self.entry(id)?.execute_embedded)
    }
}

fn definition_descriptor(id: &str) -> Result<JobDefinitionDescriptor, String> {
    DEFINITION_REGISTRY.descriptor(id)
}

pub fn definition_contracts(
    id: &str,
) -> Result<(JobInputContract, JobOutputContract, JobBatchMode), String> {
    DEFINITION_REGISTRY.contracts(id)
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PersistedLaunchDraft {
    owner: String,
    draft: JobLaunchDraft,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PersistedJobBatch {
    owner: String,
    definition_id: String,
    definition_version: u32,
    #[serde(default = "committed_batch_admission")]
    admission: BatchAdmissionState,
    result: JobBatchSubmissionResult,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
enum BatchAdmissionState {
    Preparing,
    Committed,
}

const fn committed_batch_admission() -> BatchAdmissionState {
    BatchAdmissionState::Committed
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

fn decode_inspect(value: Value) -> Result<JobResultDocument, String> {
    Ok(JobResultDocument::DatasetInspection {
        files: legacy_u64(&value, "files").ok_or("inspection result has no files")?,
        bytes: legacy_u64(&value, "bytes").ok_or("inspection result has no bytes")?,
    })
}
fn decode_convert(value: Value) -> Result<JobResultDocument, String> {
    Ok(JobResultDocument::ImageConversion {
        series_written: value
            .get("seriesWritten")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_u64)
            .map(|item| usize::try_from(item).unwrap_or(usize::MAX))
            .collect(),
        input_file: legacy_string(&value, "inputFile").unwrap_or_default(),
    })
}
fn decode_collection(value: Value) -> Result<JobResultDocument, String> {
    Ok(JobResultDocument::AnalysisCollection {
        collection_id: legacy_string(&value, "collectionId").unwrap_or_default(),
        observations: legacy_u64(&value, "observations").unwrap_or(0),
        viewer_links: legacy_viewer_links(&value)?,
    })
}
fn decode_registration(value: Value) -> Result<JobResultDocument, String> {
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
fn decode_pyramid(value: Value) -> Result<JobResultDocument, String> {
    Ok(JobResultDocument::Pyramid {
        added_levels: value
            .get("addedLevels")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_u64)
            .map(|level| usize::try_from(level).unwrap_or(usize::MAX))
            .collect(),
        levels: legacy_u64(&value, "levels").unwrap_or(0),
        image_group: legacy_string(&value, "imageGroup").unwrap_or_default(),
        layout: legacy_string(&value, "layout").unwrap_or_else(|| {
            value
                .get("layout")
                .map(Value::to_string)
                .unwrap_or_default()
        }),
        uncompressed_bytes: legacy_u64(&value, "uncompressedBytes").unwrap_or(0),
    })
}
fn decode_movie(value: Value) -> Result<JobResultDocument, String> {
    Ok(JobResultDocument::Movie {
        movie_project_id: legacy_string(&value, "movieProjectId").unwrap_or_default(),
        movie_project_revision: legacy_u64(&value, "movieProjectRevision").unwrap_or(0),
        frames: legacy_u64(&value, "frames").unwrap_or(0),
        artifact: legacy_string(&value, "artifact").unwrap_or_default(),
        manifest: legacy_string(&value, "manifest").unwrap_or_default(),
        poster: legacy_string(&value, "poster").unwrap_or_default(),
    })
}
fn decode_training(value: Value) -> Result<JobResultDocument, String> {
    Ok(JobResultDocument::ModelTraining {
        model_id: legacy_string(&value, "modelId").unwrap_or_default(),
        revision_id: legacy_string(&value, "revisionId").unwrap_or_default(),
        snapshot_id: legacy_string(&value, "snapshotId").unwrap_or_default(),
        completed: legacy_u64(&value, "completed").unwrap_or(0),
        tasks: legacy_u64(&value, "tasks").unwrap_or(0),
    })
}
fn decode_labels(value: Value) -> Result<JobResultDocument, String> {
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
fn decode_bead(value: Value) -> Result<JobResultDocument, String> {
    Ok(JobResultDocument::BuiltinCompletion {
        definition_id: BuiltinJobDefinition::BeadLayerDistance.id().to_owned(),
        output_dataset: legacy_dataset(&value, "outputDataset"),
        viewer_links: legacy_viewer_links(&value)?,
    })
}

#[derive(Clone)]
pub struct ModelJobConfig {
    pub executable: PathBuf,
    pub model: PathBuf,
    pub weights: Option<PathBuf>,
}

#[derive(Clone, Debug)]
pub struct JobOutputRoot {
    pub id: String,
    pub path: PathBuf,
    pub allow_symlinks: bool,
}

/// Called with a dataset's registry name and root after a job changed that dataset's image in
/// place, before the job is reported as succeeded, so cached sessions never outlive the change.
pub type DatasetChangeHook =
    Arc<dyn Fn(&newvolim_protocol::DatasetId, &Path) -> Result<(), String> + Send + Sync>;

/// Revalidates a durable input publication identity immediately before a queued job executes.
pub type DatasetVersionValidator =
    Arc<dyn Fn(&newvolim_protocol::DatasetId, DatasetVersion) -> Result<(), String> + Send + Sync>;

#[derive(Clone, Default)]
struct DatasetLeaseManager {
    locks: Arc<Mutex<HashMap<DatasetId, Arc<RwLock<()>>>>>,
}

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

impl DatasetLeaseManager {
    async fn acquire_reads(
        &self,
        datasets: impl IntoIterator<Item = DatasetId>,
    ) -> Result<Vec<DatasetLeaseGuard>, String> {
        let mut datasets = datasets.into_iter().collect::<Vec<_>>();
        datasets.sort();
        datasets.dedup();
        let locks = {
            let mut known = self
                .locks
                .lock()
                .map_err(|_| "dataset lease registry lock was poisoned".to_owned())?;
            datasets
                .into_iter()
                .map(|id| known.entry(id).or_default().clone())
                .collect::<Vec<_>>()
        };
        let mut guards = Vec::with_capacity(locks.len());
        for lock in locks {
            guards.push(DatasetLeaseGuard::Read {
                _guard: lock.read_owned().await,
            });
        }
        Ok(guards)
    }

    async fn acquire(
        &self,
        inputs: &[PinnedDatasetInput],
    ) -> Result<Vec<DatasetLeaseGuard>, String> {
        let mut access = inputs
            .iter()
            .map(|input| (input.dataset_id.clone(), input.access.clone()))
            .collect::<Vec<_>>();
        access.sort_by(|left, right| left.0.cmp(&right.0));
        let mut merged = Vec::<(DatasetId, DatasetAccess)>::new();
        for (id, requested) in access {
            if let Some((_, existing)) = merged.last_mut().filter(|(known, _)| *known == id) {
                if matches!(requested, DatasetAccess::Write { .. }) {
                    *existing = requested;
                }
            } else {
                merged.push((id, requested));
            }
        }
        let locks = {
            let mut known = self
                .locks
                .lock()
                .map_err(|_| "dataset lease registry lock was poisoned".to_owned())?;
            merged
                .into_iter()
                .map(|(id, access)| {
                    let lock = known.entry(id).or_default().clone();
                    (lock, access)
                })
                .collect::<Vec<_>>()
        };
        let mut guards = Vec::with_capacity(locks.len());
        for (lock, access) in locks {
            guards.push(match access {
                DatasetAccess::Read => DatasetLeaseGuard::Read {
                    _guard: lock.read_owned().await,
                },
                DatasetAccess::Write { .. } => DatasetLeaseGuard::Write {
                    _guard: lock.write_owned().await,
                },
            });
        }
        Ok(guards)
    }
}

mod store;
pub use store::JobStore;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetPublication {
    pub publication_id: String,
    pub job_id: String,
    pub dataset_name: String,
    pub root: PathBuf,
    #[serde(default)]
    pub conflict_policy: JobOutputConflictPolicy,
}

/// Durable acknowledgement that the catalogue has installed a publication.  This record is
/// deliberately separate from `publication.json`: recovery must be able to distinguish an output
/// which still needs catalogue work from one whose remaining work is only idempotent local
/// finalization.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PublicationFinalization {
    publication: DatasetPublication,
    acknowledged_at_ms: u64,
}

#[derive(Clone)]
struct ConversionJobProgress {
    store: JobStore,
    id: String,
    cancel: Arc<AtomicBool>,
    last_persisted_at_ms: Arc<AtomicU64>,
}

impl img2omezarr::convert::progress::ProgressSink for ConversionJobProgress {
    fn series_started(&self, series: usize, levels: usize, chunks: usize) {
        let _ = self.store.update_progress(
            &self.id,
            "converting",
            0,
            chunks.max(1) as u64,
            &format!("Converting series {series} across {levels} pyramid levels"),
        );
    }

    fn chunk_finished(&self, series: usize, level: usize, done: usize, total: usize) {
        let now = now_ms();
        let last = self.last_persisted_at_ms.load(Ordering::Relaxed);
        if done < total && now.saturating_sub(last) < 250 {
            return;
        }
        if done < total
            && self
                .last_persisted_at_ms
                .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
                .is_err()
        {
            return;
        }
        self.last_persisted_at_ms.store(now, Ordering::Relaxed);
        let _ = self.store.update_progress(
            &self.id,
            "converting",
            done as u64,
            total.max(1) as u64,
            &format!("Series {series}, pyramid level {level}"),
        );
    }

    fn message(&self, message: &str) {
        let current = self
            .store
            .lock()
            .ok()
            .and_then(|jobs| jobs.get(&self.id).map(|job| job.summary.progress.clone()));
        if let Some(progress) = current {
            let _ = self.store.update_progress(
                &self.id,
                &progress.phase,
                progress.completed,
                progress.total,
                message,
            );
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }
}

#[derive(Clone)]
struct StoredJob {
    manifest: JobManifest,
    summary: JobSummary,
    cancel: Arc<AtomicBool>,
    monitor: Arc<Mutex<JobMonitor>>,
}

struct JobMonitor {
    tail: blockflow_progress::Tail,
    fold: blockflow_progress::Fold,
    events: VecDeque<(u64, JobExecutionEvent)>,
    last_heartbeat_at_ms: Option<u64>,
    external_definition: Option<String>,
}

impl JobMonitor {
    fn new(path: PathBuf, definition_id: &str) -> Self {
        Self {
            tail: blockflow_progress::Tail::new(path),
            fold: Default::default(),
            events: Default::default(),
            last_heartbeat_at_ms: None,
            external_definition: BuiltinJobDefinition::from_id(definition_id)
                .is_none()
                .then(|| definition_id.to_owned()),
        }
    }

    fn poll(&mut self) -> Result<(), String> {
        for record in self.tail.poll().map_err(|error| error.to_string())? {
            if let blockflow_progress::Record::Heartbeat(heartbeat) = &record {
                self.last_heartbeat_at_ms = Some(heartbeat.t_unix_ms);
            }
            self.fold.feed(&record);
            if let blockflow_progress::Record::Event(event) = &record {
                let value: Value = record
                    .json()
                    .ok()
                    .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                    .unwrap_or(Value::Null);
                self.events.push_back((
                    event.seq,
                    decode_legacy_execution_event(value, self.external_definition.as_deref()),
                ));
                while self.events.len() > 10_000 {
                    self.events.pop_front();
                }
            }
        }
        Ok(())
    }
}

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

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ResolvedJobInput {
    input_root: PathBuf,
    /// Dataset root containing labels, object tables and annotations for the primary image.
    #[serde(default)]
    feature_root: PathBuf,
    #[serde(default)]
    additional_input_roots: Vec<PathBuf>,
    /// Typed, immutable annotation snapshot used by a movie render.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    movie_annotations: Option<Vec<crate::annotation_store::AnnotationLayer>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    separate_output: Option<ResolvedSeparateOutput>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ResolvedSeparateOutput {
    configured_root_id: String,
    staging_root: PathBuf,
    destination_root: PathBuf,
    backup_root: PathBuf,
    dataset_name: String,
    conflict_policy: JobOutputConflictPolicy,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct OwnedArtifactInventory {
    schema_version: u32,
    job_id: String,
    artifacts: Vec<OwnedArtifact>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FailureCleanupIntent {
    message: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BackendCancellationIntent {
    attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_error: Option<String>,
    updated_at_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DurableClearIntent {
    id: String,
    job_ids: Vec<String>,
    created_at_ms: u64,
    #[serde(default)]
    phase: DurableClearPhase,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
enum DurableClearPhase {
    Prepared,
    #[default]
    Tombstoned,
    Retired,
    Purged,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
enum OwnedArtifact {
    JobFile { relative_path: String },
    JobDirectory { relative_path: String },
    SeparateDatasetAttempt { configured_root_id: String },
    SamLabelAttempt { result_name: String },
    SamObjectTableAttempt { result_name: String },
    ObjectTableAttempt { result_name: String },
    ModelSegmentationAttempt { result_name: String },
    ModelTrainingAttempt { model_id: String },
    PyramidLevelsAttempt,
}

impl OwnedArtifact {
    fn display_name(&self) -> String {
        match self {
            Self::JobFile { relative_path } => format!("job:{relative_path}"),
            Self::JobDirectory { relative_path } => format!("job-directory:{relative_path}"),
            Self::SeparateDatasetAttempt { configured_root_id } => {
                format!("separate-dataset:{configured_root_id}")
            }
            Self::SamLabelAttempt { result_name } => format!("label:{result_name}"),
            Self::SamObjectTableAttempt { result_name } => format!("table:{result_name}"),
            Self::ObjectTableAttempt { result_name } => format!("table:{result_name}"),
            Self::ModelSegmentationAttempt { result_name } => {
                format!("model-segmentation:{result_name}")
            }
            Self::ModelTrainingAttempt { model_id } => format!("trained-model:{model_id}"),
            Self::PyramidLevelsAttempt => "pyramid-levels".into(),
        }
    }
}

fn common_owned_artifacts(manifest: &JobManifest) -> Result<OwnedArtifactInventory, String> {
    let mut artifacts = vec![
        OwnedArtifact::JobFile {
            relative_path: "result.json".into(),
        },
        OwnedArtifact::JobFile {
            relative_path: "launch/terminal.json".into(),
        },
        OwnedArtifact::JobFile {
            relative_path: "launch/terminal.tmp".into(),
        },
        OwnedArtifact::JobFile {
            relative_path: "launch/slurm.sh".into(),
        },
        OwnedArtifact::JobFile {
            relative_path: "launch/model-runtime.json".into(),
        },
        OwnedArtifact::JobFile {
            relative_path: "launch/model-runtime.tmp".into(),
        },
        OwnedArtifact::JobFile {
            relative_path: "result.tmp".into(),
        },
        OwnedArtifact::JobFile {
            relative_path: "review/artifacts.json".into(),
        },
        OwnedArtifact::JobFile {
            relative_path: "review/artifacts.tmp".into(),
        },
    ];
    if let JobOutputTarget::SeparateDataset {
        configured_root_id, ..
    } = &manifest.output
    {
        artifacts.push(OwnedArtifact::SeparateDatasetAttempt {
            configured_root_id: configured_root_id.clone(),
        });
    }
    Ok(OwnedArtifactInventory {
        schema_version: 2,
        job_id: manifest.id.clone(),
        artifacts,
    })
}

fn add_job_scratch_artifacts(inventory: &mut OwnedArtifactInventory) -> bool {
    const PATHS: &[&str] = &[
        "result.json",
        "result.tmp",
        "launch/terminal.json",
        "launch/terminal.tmp",
        "launch/slurm.sh",
        "launch/model-runtime.json",
        "launch/model-runtime.tmp",
        "review/artifacts.json",
        "review/artifacts.tmp",
    ];
    let mut changed = inventory.schema_version < 2;
    inventory.schema_version = 2;
    for path in PATHS {
        let present = inventory.artifacts.iter().any(|artifact| {
            matches!(artifact, OwnedArtifact::JobFile { relative_path } if relative_path == path)
        });
        if !present {
            inventory.artifacts.push(OwnedArtifact::JobFile {
                relative_path: (*path).into(),
            });
            changed = true;
        }
    }
    changed
}

const OUTPUT_OWNER_FILE: &str = ".rozt-job-owner.json";

fn marker_owned_by_job(path: &Path, job_id: &str) -> Result<bool, String> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(format!("read ownership marker {}: {error}", path.display())),
    };
    let marker: Value = serde_json::from_slice(&bytes)
        .map_err(|error| format!("parse ownership marker {}: {error}", path.display()))?;
    Ok(marker.get("jobId").and_then(Value::as_str) == Some(job_id))
}

fn rebase_sam_review(
    review: &SamJobReview,
    old_root: &Path,
    new_root: &Path,
) -> Result<SamJobReview, String> {
    let rebase = |path: &Path| -> Result<PathBuf, String> {
        path.strip_prefix(old_root)
            .map(|relative| new_root.join(relative))
            .map_err(|_| {
                "SAM review path is outside its separate-output staging dataset".to_owned()
            })
    };
    Ok(SamJobReview {
        schema_version: review.schema_version,
        job_id: review.job_id.clone(),
        result_name: review.result_name.clone(),
        label_staging: rebase(&review.label_staging)?,
        label_destination: rebase(&review.label_destination)?,
        label_lock: rebase(&review.label_lock)?,
        table_staging: rebase(&review.table_staging)?,
        table_destination: rebase(&review.table_destination)?,
        object_count: review.object_count,
    })
}

fn publish_sam_review(review: &SamJobReview, root: &Path, job_id: &str) -> Result<(), String> {
    if review.schema_version != SAM_REVIEW_SCHEMA_VERSION || review.job_id != job_id {
        return Err("SAM review record has an unsupported schema or another job owner".into());
    }
    let name = review.result_name.trim();
    if name.is_empty() || name.starts_with('.') || name.contains('/') || name.contains('\\') {
        return Err("SAM review result name is unsafe".into());
    }
    let labels_root = root.join("labels");
    let tables_root = root.join("tables");
    let expected_label_destination = labels_root.join(name);
    let expected_table_destination = tables_root.join(name);
    let expected_lock = labels_root.join(format!(".{name}.rozt.lock"));
    let staging_name = review
        .label_staging
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    let table_staging_name = review
        .table_staging
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    if review.label_staging.parent() != Some(labels_root.as_path())
        || review.table_staging.parent() != Some(tables_root.as_path())
        || review.label_destination != expected_label_destination
        || review.table_destination != expected_table_destination
        || review.label_lock != expected_lock
        || !staging_name.starts_with(&format!(".{name}.rozt-"))
        || !staging_name.ends_with(".partial")
        || table_staging_name != format!(".{name}.rozt-{job_id}.partial")
    {
        return Err("SAM review paths do not match the resolved dataset and result name".into());
    }
    let owned = |directory: &Path| marker_owned_by_job(&directory.join(OUTPUT_OWNER_FILE), job_id);
    let staged = review.label_staging.is_dir() && review.table_staging.is_dir();
    let published = review.label_destination.is_dir() && review.table_destination.is_dir();
    if !published && !marker_owned_by_job(&review.label_lock, job_id)? {
        return Err("SAM review target lock is absent or belongs to another job".into());
    }
    if published {
        if !owned(&review.label_destination)? || !owned(&review.table_destination)? {
            return Err("published SAM review artifacts belong to another job".into());
        }
    } else if staged {
        if !owned(&review.label_staging)? || !owned(&review.table_staging)? {
            return Err("staged SAM review artifacts belong to another job".into());
        }
        if review.label_destination.exists() || review.table_destination.exists() {
            return Err("SAM review destination appeared while the result awaited approval".into());
        }
        fs::rename(&review.label_staging, &review.label_destination)
            .map_err(|error| format!("publish reviewed label: {error}"))?;
        if let Err(error) = fs::rename(&review.table_staging, &review.table_destination) {
            let _ = fs::rename(&review.label_destination, &review.label_staging);
            return Err(format!("publish reviewed object table: {error}"));
        }
    } else {
        return Err("SAM review artifacts are incomplete".into());
    }
    if let Err(error) = blockflow::label_pyramid::refresh_label_registry(&labels_root) {
        if !published {
            let _ = fs::rename(&review.table_destination, &review.table_staging);
            let _ = fs::rename(&review.label_destination, &review.label_staging);
        }
        return Err(format!("refresh reviewed label registry: {error}"));
    }
    if review.label_lock.is_file() {
        fs::remove_file(&review.label_lock)
            .map_err(|error| format!("remove reviewed label target lock: {error}"))?;
    }
    Ok(())
}

fn stable_output_dataset_name(relative_name: &str) -> String {
    let source = relative_name
        .strip_suffix(".ome.zarr")
        .or_else(|| relative_name.strip_suffix(".zarr"))
        .unwrap_or(relative_name);
    let mut name = String::with_capacity(source.len());
    for character in source.chars() {
        if character.is_ascii_alphanumeric() || matches!(character, '_' | '-') {
            name.push(character);
        } else if !name.ends_with('-') {
            name.push('-');
        }
    }
    let name = name.trim_matches('-');
    let name = if name.is_empty() { "dataset" } else { name };
    if name.len() <= 64 {
        return name.to_owned();
    }
    let hash = source.bytes().fold(0xcbf29ce484222325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    });
    format!("{}-{hash:08x}", &name[..47], hash = hash as u32)
}

fn cleanup_model_training_attempt(
    registry_root: &Path,
    model_id: &str,
    job_id: &str,
) -> Result<(), String> {
    let component = Path::new(model_id);
    if component.components().count() != 1
        || !matches!(component.components().next(), Some(Component::Normal(_)))
    {
        return Err("trained-model cleanup has an unsafe model ID".into());
    }
    let staging_root = registry_root.join(".staging");
    if staging_root.is_dir() {
        let staging = crate::filesystem_capability::RetainedDirectory::open(&staging_root)?;
        if capability_child_owned_by_job(&staging, std::ffi::OsStr::new(job_id), job_id)? {
            remove_owned_capability_child(&staging, std::ffi::OsStr::new(job_id), job_id)?;
        }
    }
    let model_root = registry_root.join("models").join(model_id);
    if model_root.is_dir() {
        let models =
            crate::filesystem_capability::RetainedDirectory::open(&registry_root.join("models"))?;
        let model = crate::filesystem_capability::RetainedDirectory::open(&model_root)?;
        for entry in fs::read_dir(&model_root).map_err(|error| error.to_string())? {
            let entry = entry.map_err(|error| error.to_string())?;
            if !entry
                .file_type()
                .map_err(|error| error.to_string())?
                .is_dir()
            {
                continue;
            }
            remove_owned_capability_child(&model, &entry.file_name(), job_id)?;
        }
        if fs::read_dir(&model_root)
            .map_err(|error| error.to_string())?
            .next()
            .is_none()
        {
            models.remove_empty_child_if_same(std::ffi::OsStr::new(model_id), &model)?;
        }
    }
    Ok(())
}

fn prepare_bead_overlay(
    staging: &Path,
    source: &Path,
    job_id: &str,
    input_dataset: &str,
    definition_version: u32,
) -> Result<(), String> {
    verify_attempt_owner(staging, job_id)?;
    write_json_atomic(
        &staging.join("zarr.json"),
        &json!({
            "zarr_format": 3,
            "node_type": "group",
            "attributes": {
                "overlay": {"version": 1, "source": source},
                "rozt": {
                    "derivedOutput": {
                        "version": 1,
                        "baseDatasetId": input_dataset,
                        "definitionId": BEAD_LAYER_DEFINITION,
                        "definitionVersion": definition_version,
                        "jobId": job_id,
                        "generationId": job_id,
                        "state": "complete"
                    }
                }
            }
        }),
    )
}

fn clone_dataset_for_output(
    source: &Path,
    destination: &Path,
    job_id: &str,
    cancelled: impl Fn() -> bool,
) -> Result<(), String> {
    if destination.exists() {
        return Err(format!(
            "separate output staging already exists: {}",
            destination.display()
        ));
    }
    fs::create_dir(destination)
        .map_err(|error| format!("create {}: {error}", destination.display()))?;
    write_json_atomic(
        &destination.join(OUTPUT_OWNER_FILE),
        &json!({"schema":"rozt.job-output-owner/v1","jobId":job_id}),
    )?;
    let mut pending = vec![(source.to_owned(), destination.to_owned())];
    while let Some((from, to)) = pending.pop() {
        if cancelled() {
            return Err("cancelled".into());
        }
        let mut entries = fs::read_dir(&from)
            .map_err(|error| format!("read source dataset {}: {error}", from.display()))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| format!("read source dataset entry: {error}"))?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            if cancelled() {
                return Err("cancelled".into());
            }
            let file_type = entry
                .file_type()
                .map_err(|error| format!("inspect {}: {error}", entry.path().display()))?;
            if from == source && entry.file_name() == OUTPUT_OWNER_FILE {
                continue;
            }
            if file_type.is_symlink() {
                return Err(format!(
                    "source dataset contains unsupported symlink {}",
                    entry.path().display()
                ));
            }
            let target = to.join(entry.file_name());
            if file_type.is_dir() {
                fs::create_dir(&target)
                    .map_err(|error| format!("create {}: {error}", target.display()))?;
                pending.push((entry.path(), target));
            } else if file_type.is_file() {
                let metadata_file = matches!(
                    entry.file_name().to_str(),
                    Some("zarr.json" | ".zattrs" | ".zgroup" | ".zarray" | ".zmetadata")
                );
                if metadata_file || fs::hard_link(entry.path(), &target).is_err() {
                    fs::copy(entry.path(), &target)
                        .map_err(|error| format!("copy {}: {error}", entry.path().display()))?;
                    make_owner_writable(&target)?;
                }
            }
        }
    }
    Ok(())
}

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

fn verify_attempt_owner(root: &Path, job_id: &str) -> Result<(), String> {
    let owner: Value = read_json(&root.join(OUTPUT_OWNER_FILE))?;
    if owner.get("jobId").and_then(Value::as_str) != Some(job_id) {
        return Err(format!(
            "separate output {} is not owned by job {job_id}",
            root.display()
        ));
    }
    Ok(())
}

/// Resolve a browser-chosen descendant beneath a server-configured output capability. By default
/// every existing component must be a real directory. Operators may explicitly allow links for
/// trusted filesystem layouts with `--allow-job-output-symlinks`.
fn validate_output_paths<'a>(
    root: &JobOutputRoot,
    parent: &Path,
    leaves: impl IntoIterator<Item = &'a PathBuf>,
    create_parent: bool,
) -> Result<Option<crate::filesystem_capability::RetainedDirectory>, String> {
    let relative = parent.strip_prefix(&root.path).map_err(|_| {
        format!(
            "job output parent {} escapes configured root {}",
            parent.display(),
            root.path.display()
        )
    })?;
    if root.allow_symlinks {
        if create_parent {
            fs::create_dir_all(parent)
                .map_err(|error| format!("create separate output parent: {error}"))?;
        }
        return Ok(None);
    }
    let capability = crate::filesystem_capability::RetainedDirectory::open(&root.path)?
        .descendant(relative, create_parent)?;
    for leaf in leaves {
        let name = leaf
            .file_name()
            .ok_or_else(|| format!("job output has no child name: {}", leaf.display()))?;
        if capability.child_is_symlink(name)? {
            return Err(format!(
                "job output path is a symbolic link: {}",
                leaf.display()
            ));
        }
    }
    Ok(Some(capability))
}

fn capability_child_path(
    capability: Option<&crate::filesystem_capability::RetainedDirectory>,
    path: &Path,
) -> Result<PathBuf, String> {
    match capability {
        Some(capability) => capability.anchored_child_path(
            path.file_name()
                .ok_or_else(|| format!("output has no child name: {}", path.display()))?,
        ),
        None => Ok(path.to_owned()),
    }
}

fn rename_output_child(
    capability: Option<&crate::filesystem_capability::RetainedDirectory>,
    source: &Path,
    target: &Path,
) -> Result<(), String> {
    if let Some(capability) = capability {
        capability.rename_child_to(
            source
                .file_name()
                .ok_or_else(|| format!("output has no child name: {}", source.display()))?,
            capability,
            target
                .file_name()
                .ok_or_else(|| format!("output has no child name: {}", target.display()))?,
        )
    } else {
        fs::rename(source, target).map_err(|error| error.to_string())
    }
}

fn remove_owned_tree(root: &Path, job_id: &str) -> Result<(), String> {
    if !root.exists() {
        return Ok(());
    }
    verify_attempt_owner(root, job_id)?;
    fs::remove_dir_all(root).map_err(|error| format!("remove {}: {error}", root.display()))
}

fn capability_child_owned_by_job(
    parent: &crate::filesystem_capability::RetainedDirectory,
    name: &std::ffi::OsStr,
    job_id: &str,
) -> Result<bool, String> {
    if !parent.child_exists(name)? {
        return Ok(false);
    }
    let child = parent.descendant(Path::new(name), false)?;
    let marker_name = std::ffi::OsStr::new(OUTPUT_OWNER_FILE);
    if !child.child_exists(marker_name)? {
        return Ok(false);
    }
    let bytes = child.read_child(marker_name)?;
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|error| format!("parse cleanup ownership marker: {error}"))?;
    Ok(value.get("jobId").and_then(Value::as_str) == Some(job_id))
}

/// Claim and recursively delete a direct child using one retained parent/child authority. The
/// ownership marker is read through the child descriptor, then the child is quarantined and
/// inode-checked before any recursive unlink occurs.
fn remove_owned_capability_child(
    parent: &crate::filesystem_capability::RetainedDirectory,
    name: &std::ffi::OsStr,
    job_id: &str,
) -> Result<bool, String> {
    if !capability_child_owned_by_job(parent, name, job_id)? {
        return Ok(false);
    }
    let (quarantine, child) = parent.quarantine_child_directory(name)?;
    child.remove_contents()?;
    parent.remove_empty_child_if_same(&quarantine, &child)?;
    Ok(true)
}

fn remove_capability_child(
    parent: &crate::filesystem_capability::RetainedDirectory,
    name: &std::ffi::OsStr,
) -> Result<bool, String> {
    if !parent.child_exists(name)? {
        return Ok(false);
    }
    let (quarantine, child) = parent.quarantine_child_directory(name)?;
    child.remove_contents()?;
    parent.remove_empty_child_if_same(&quarantine, &child)?;
    Ok(true)
}

fn cleanup_separate_output(
    root: &JobOutputRoot,
    output: &ResolvedSeparateOutput,
    job_id: &str,
) -> Result<(), String> {
    let parent = output
        .destination_root
        .parent()
        .ok_or("separate output has no parent")?;
    let capability = validate_output_paths(
        root,
        parent,
        [
            &output.destination_root,
            &output.staging_root,
            &output.backup_root,
        ],
        false,
    )?;
    let staging = capability_child_path(capability.as_ref(), &output.staging_root)?;
    let destination = capability_child_path(capability.as_ref(), &output.destination_root)?;
    let backup = capability_child_path(capability.as_ref(), &output.backup_root)?;
    if let Some(capability) = capability.as_ref() {
        remove_owned_capability_child(
            capability,
            output
                .staging_root
                .file_name()
                .ok_or("separate output staging has no name")?,
            job_id,
        )?;
        remove_owned_capability_child(
            capability,
            output
                .destination_root
                .file_name()
                .ok_or("separate output destination has no name")?,
            job_id,
        )?;
    } else {
        // Explicitly permitted symlink deployments cannot provide descriptor confinement.
        remove_owned_tree(&staging, job_id)?;
        remove_owned_tree(&destination, job_id)?;
    }
    if backup.exists() {
        if destination.exists() {
            return Err(
                "cannot restore separate-output backup over an existing destination".into(),
            );
        }
        rename_output_child(
            capability.as_ref(),
            &output.backup_root,
            &output.destination_root,
        )
        .map_err(|error| {
            format!(
                "restore replaced output {}: {error}",
                output.destination_root.display()
            )
        })?;
    }
    Ok(())
}

fn publish_separate_output(
    root: &JobOutputRoot,
    output: &ResolvedSeparateOutput,
    job_id: &str,
) -> Result<(), String> {
    let parent = output
        .destination_root
        .parent()
        .ok_or("separate output has no parent")?;
    let capability = validate_output_paths(
        root,
        parent,
        [
            &output.destination_root,
            &output.staging_root,
            &output.backup_root,
        ],
        false,
    )?;
    let destination = capability_child_path(capability.as_ref(), &output.destination_root)?;
    let staging = capability_child_path(capability.as_ref(), &output.staging_root)?;
    let backup = capability_child_path(capability.as_ref(), &output.backup_root)?;
    if destination.exists() {
        if verify_attempt_owner(&destination, job_id).is_ok() {
            return Ok(());
        }
        if output.conflict_policy == JobOutputConflictPolicy::Fail {
            return Err(format!(
                "separate output already exists: {}",
                output.destination_root.display()
            ));
        }
        if backup.exists() {
            return Err(format!(
                "replacement backup already exists: {}",
                output.backup_root.display()
            ));
        }
        rename_output_child(
            capability.as_ref(),
            &output.destination_root,
            &output.backup_root,
        )
        .map_err(|error| {
            format!(
                "stage existing output {} for replacement: {error}",
                output.destination_root.display()
            )
        })?;
    }
    if !staging.exists() {
        if backup.exists() {
            let _ = rename_output_child(
                capability.as_ref(),
                &output.backup_root,
                &output.destination_root,
            );
        }
        return Err("separate output staging disappeared before publication".into());
    }
    verify_attempt_owner(&staging, job_id)?;
    if let Err(error) = rename_output_child(
        capability.as_ref(),
        &output.staging_root,
        &output.destination_root,
    ) {
        if backup.exists() {
            let _ = rename_output_child(
                capability.as_ref(),
                &output.backup_root,
                &output.destination_root,
            );
        }
        return Err(format!(
            "publish separate output {}: {error}",
            output.destination_root.display()
        ));
    }
    Ok(())
}

fn cleanup_sam_label_attempt(
    manifest: &JobManifest,
    input_root: &Path,
    result_name: &str,
    job_id: &str,
) -> Result<Vec<String>, String> {
    let payload: SamWholeImageJobPayload = serde_json::from_value(manifest.payload.clone())
        .map_err(|error| format!("stored SAM payload is invalid during cleanup: {error}"))?;
    if payload.result_name.trim() != result_name {
        return Err("SAM cleanup ownership does not match the immutable payload".into());
    }
    let pyramid = blockflow::ome_zarr::OmeVolumePyramid::open(
        input_root,
        payload.channel as usize,
        payload.timepoint as usize,
    )
    .map_err(|error| format!("open SAM source during cleanup: {error}"))?;
    blockflow::label_publish::cleanup_job_label_attempt(&pyramid, result_name, job_id)
        .map_err(|error| format!("clean cancelled SAM output: {error}"))
}

fn cleanup_sam_object_table_attempt(
    input_root: &Path,
    result_name: &str,
    job_id: &str,
) -> Result<Vec<String>, String> {
    let tables_root = input_root.join("tables");
    if !tables_root.is_dir() {
        return Ok(Vec::new());
    }
    let tables = crate::filesystem_capability::RetainedDirectory::open(&tables_root)?;
    let mut removed = Vec::new();
    let staging_prefix = format!(".{result_name}.rozt-{job_id}");
    for entry in fs::read_dir(&tables_root)
        .map_err(|error| format!("read {}: {error}", tables_root.display()))?
    {
        let entry = entry.map_err(|error| error.to_string())?;
        let file_name = entry.file_name();
        let name = file_name.to_string_lossy().into_owned();
        if name.starts_with(&staging_prefix)
            && name.ends_with(".partial")
            && remove_owned_capability_child(&tables, &file_name, job_id)?
        {
            removed.push(name);
        }
    }
    let destination = tables_root.join(result_name);
    if remove_owned_capability_child(&tables, std::ffi::OsStr::new(result_name), job_id)? {
        removed.push(result_name.into());
    }
    let backup = tables_root.join(format!(".{result_name}.rozt-{job_id}.backup"));
    let backup_name = backup
        .file_name()
        .ok_or("object-table backup has no name")?;
    if tables.child_exists(backup_name)? {
        if tables.child_exists(std::ffi::OsStr::new(result_name))? {
            return Err(format!(
                "cannot restore pre-existing object table because {} is occupied",
                destination.display()
            ));
        }
        tables
            .rename_child_to(backup_name, &tables, std::ffi::OsStr::new(result_name))
            .map_err(|error| {
                format!(
                    "restore pre-existing object table {}: {error}",
                    destination.display()
                )
            })?;
    }
    Ok(removed)
}

fn cleanup_model_segmentation_attempt(
    input_root: &Path,
    result_name: &str,
    job_id: &str,
) -> Result<(), String> {
    let labels_root = input_root.join("labels");
    let tables_root = input_root.join("tables");
    let lock_name = format!(".{result_name}.rozt.lock");
    let lock = labels_root.join(&lock_name);
    let label = labels_root.join(result_name);
    let table = tables_root.join(result_name);
    let work = labels_root.join(format!(".{result_name}-blockflow-work"));
    let marker_owned = |bytes: Vec<u8>| -> Result<bool, String> {
        let value: Value = serde_json::from_slice(&bytes)
            .map_err(|error| format!("parse model cleanup marker: {error}"))?;
        Ok(value.get("jobId").and_then(Value::as_str) == Some(job_id))
    };
    let labels = crate::filesystem_capability::RetainedDirectory::open(&labels_root)?;
    let tables = if tables_root.is_dir() {
        Some(crate::filesystem_capability::RetainedDirectory::open(
            &tables_root,
        )?)
    } else {
        None
    };
    let lock_name = std::ffi::OsStr::new(&lock_name);
    let lock_owned =
        labels.child_exists(lock_name)? && marker_owned(labels.read_child(lock_name)?)?;
    let label_owned =
        capability_child_owned_by_job(&labels, std::ffi::OsStr::new(result_name), job_id)?;
    let table_owned = tables
        .as_ref()
        .map(|tables| {
            capability_child_owned_by_job(tables, std::ffi::OsStr::new(result_name), job_id)
        })
        .transpose()?
        .unwrap_or(false);
    if !lock_owned && !label_owned && !table_owned {
        if label.exists() || table.exists() || work.exists() {
            return Err("model output exists without this attempt's ownership marker".into());
        }
        return Ok(());
    }
    let work_name = work.file_name().ok_or("model work directory has no name")?;
    if lock_owned {
        remove_capability_child(&labels, work_name)?;
    }
    if label_owned {
        remove_owned_capability_child(&labels, std::ffi::OsStr::new(result_name), job_id)?;
    }
    if table_owned {
        remove_owned_capability_child(
            tables.as_ref().ok_or("model table root disappeared")?,
            std::ffi::OsStr::new(result_name),
            job_id,
        )?;
    }
    if lock_owned {
        labels
            .remove_child_file(lock_name)
            .map_err(|error| format!("remove model target lock {}: {error}", lock.display()))?;
    }
    if labels_root.is_dir() {
        blockflow::label_pyramid::refresh_label_registry(&labels_root)
            .map_err(|error| format!("refresh labels after model cleanup: {error}"))?;
    }
    Ok(())
}

fn lifecycle_state_name(state: JobLifecycleState) -> &'static str {
    match state {
        JobLifecycleState::Accepted => "accepted",
        JobLifecycleState::Starting => "starting",
        JobLifecycleState::Running => "running",
        JobLifecycleState::Paused => "paused",
        JobLifecycleState::AwaitingReview => "awaiting review",
        JobLifecycleState::Cancelling => "cancelling",
        JobLifecycleState::Cleaning => "cleaning",
        JobLifecycleState::CleanupFailed => "cleanup failed",
        JobLifecycleState::Cancelled => "cancelled",
        JobLifecycleState::Succeeded => "succeeded",
        JobLifecycleState::Failed => "failed",
        JobLifecycleState::Lost => "lost",
    }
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

fn validate_bead(value: Value) -> Result<Value, String> {
    let value = if value.is_null() { json!({}) } else { value };
    let payload: rozt_bead_job::Payload = serde_json::from_value(value)
        .map_err(|error| format!("invalid bead analysis payload: {error}"))?;
    payload.validate()?;
    serde_json::to_value(payload).map_err(|error| error.to_string())
}
fn validate_inspect(value: Value) -> Result<Value, String> {
    canonical_payload::<InspectDatasetJob>(if value.is_null() { json!({}) } else { value })
}
fn validate_inspect_process(value: Value) -> Result<Value, String> {
    canonical_payload::<InspectDatasetProcessJob>(if value.is_null() { json!({}) } else { value })
}
fn validate_sam(value: Value) -> Result<Value, String> {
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
fn validate_training(value: Value) -> Result<Value, String> {
    validate_training_payload::<TrainSamDecoderJob>(TrainSamDecoderJob::KIND.id(), value)
}
fn validate_legacy_training(value: Value) -> Result<Value, String> {
    validate_training_payload::<LegacyTrainSam2DecoderJob>(
        LegacyTrainSam2DecoderJob::KIND.id(),
        value,
    )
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
fn validate_pyramid(value: Value) -> Result<Value, String> {
    let value = if value.is_null() { json!({}) } else { value };
    let payload = decode_job_payload::<BuildPyramidJob>(BuildPyramidJob::KIND.id(), value)?;
    crate::pyramid_job::validate_payload(&payload)?;
    serde_json::to_value(payload).map_err(|error| error.to_string())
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
fn validate_movie(value: Value) -> Result<Value, String> {
    let payload = decode_job_payload::<RenderMovieJob>(RenderMovieJob::KIND.id(), value)?;
    let project = payload
        .project
        .as_ref()
        .ok_or("movie payload was not hydrated from the server project store")?;
    project.validate().map_err(|error| error.to_string())?;
    if project.id != payload.project_id
        || project.revision != payload.project_revision
        || payload.filename.trim().is_empty()
        || payload.filename.starts_with('.')
        || payload.filename.contains('/')
        || payload.filename.contains('\\')
        || payload.settings.width == 0
        || payload.settings.height == 0
        || payload.settings.width > 8192
        || payload.settings.height > 8192
        || payload.settings.frames_per_second == 0
        || payload.settings.frames_per_second > 240
        || project.default_render.frame_count(project.duration_seconds) > 1_000_000
    {
        return Err("invalid movie project, output name, dimensions, or frame rate".into());
    }
    serde_json::to_value(payload).map_err(|error| error.to_string())
}
fn validate_cellpose(value: Value) -> Result<Value, String> {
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
fn validate_stardist(value: Value) -> Result<Value, String> {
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
fn validate_registration(value: Value) -> Result<Value, String> {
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
fn validate_collection(value: Value) -> Result<Value, String> {
    let definition = BuildCollectionJob::KIND.id();
    let payload = decode_job_payload::<BuildCollectionJob>(definition, value)?;
    validate_collection_payload(definition, payload)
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

fn validate_collection_payload(
    definition: &str,
    payload: BuildCollectionJobPayload,
) -> Result<Value, String> {
    let safe = |value: &str| {
        !value.trim().is_empty()
            && !value.starts_with('.')
            && !value.contains('/')
            && !value.contains('\\')
    };
    let coordinate_names = [
        Some(payload.embedding.x_column.as_str()),
        Some(payload.embedding.y_column.as_str()),
        payload.embedding.z_column.as_deref(),
    ]
    .into_iter()
    .flatten()
    .chain(
        payload
            .embedding
            .additional_columns
            .iter()
            .map(String::as_str),
    )
    .collect::<Vec<_>>();
    let embedding_valid = match &payload.embedding.computation {
        newvolim_protocol::CollectionEmbeddingComputation::ExistingColumns => true,
        newvolim_protocol::CollectionEmbeddingComputation::Pca { feature_columns } => {
            feature_columns.len() >= coordinate_names.len()
                && feature_columns.iter().all(|column| safe(column))
        }
        newvolim_protocol::CollectionEmbeddingComputation::Umap {
            feature_columns,
            n_neighbors,
            min_dist,
            spread,
            epochs,
            pca_dimensions,
            ..
        } => {
            feature_columns.len() >= coordinate_names.len()
                && feature_columns.iter().all(|column| safe(column))
                && *n_neighbors >= 2
                && min_dist.is_finite()
                && spread.is_finite()
                && *min_dist >= 0.0
                && *spread > 0.0
                && *min_dist <= *spread
                && epochs.is_none_or(|epochs| epochs > 0)
                && *pca_dimensions >= coordinate_names.len()
        }
    };
    if !safe(&payload.collection_id.0)
        || payload.display_name.trim().is_empty()
        || payload.sources.is_empty()
        || !(2..=64).contains(&coordinate_names.len())
        || coordinate_names
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len()
            != coordinate_names.len()
        || coordinate_names.iter().any(|name| !safe(name))
        || payload.sources.iter().any(|source| {
            !safe(&source.dataset_id.0)
                || !safe(&source.table_id.0)
                || source.identity_domain.0.trim().is_empty()
                || source
                    .radius_column
                    .as_deref()
                    .is_some_and(|column| !safe(column))
                || source.fallback_radius <= 0.0
                || !source.fallback_radius.is_finite()
                || source
                    .resolved_revision
                    .as_deref()
                    .is_none_or(str::is_empty)
        })
        || !safe(&payload.embedding.id.0)
        || payload.embedding.display_name.trim().is_empty()
        || coordinate_names.iter().any(|name| !safe(name))
        || coordinate_names
            .iter()
            .enumerate()
            .any(|(index, name)| coordinate_names[..index].contains(name))
        || !embedding_valid
    {
        return Err(format!(
            "invalid {definition} identifiers, sources, or embedding"
        ));
    }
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

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

fn persist_summary(root: &Path, summary: &JobSummary) -> Result<(), String> {
    write_json_atomic(&root.join(&summary.id).join("status.json"), summary)
}

fn write_json_atomic(path: &Path, value: &impl Serialize) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("{} has no parent directory", path.display()))?;
    fs::create_dir_all(parent).map_err(|error| format!("create {}: {error}", parent.display()))?;
    let lock_path = path.with_extension(format!(
        "{}lock",
        path.extension()
            .and_then(|extension| extension.to_str())
            .map_or(String::new(), |extension| format!("{extension}."))
    ));
    let lock = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|error| format!("open {}: {error}", lock_path.display()))?;
    lock.lock_exclusive()
        .map_err(|error| format!("lock {}: {error}", lock_path.display()))?;
    static TEMPORARY_ID: AtomicU64 = AtomicU64::new(0);
    let leaf = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("job-state");
    let temporary = parent.join(format!(
        ".{leaf}.{}.{}.tmp",
        std::process::id(),
        TEMPORARY_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let bytes = serde_json::to_vec_pretty(value).map_err(|error| error.to_string())?;
    let mut output = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temporary)
        .map_err(|error| format!("create {}: {error}", temporary.display()))?;
    if let Err(error) = output.write_all(&bytes).and_then(|()| output.sync_all()) {
        let _ = fs::remove_file(&temporary);
        return Err(format!("write and sync {}: {error}", temporary.display()));
    }
    drop(output);
    if let Err(error) = fs::rename(&temporary, path) {
        let _ = fs::remove_file(&temporary);
        return Err(format!("publish {}: {error}", path.display()));
    }
    sync_directory(parent)
}

fn sync_directory(path: &Path) -> Result<(), String> {
    File::open(path)
        .and_then(|directory| directory.sync_all())
        .map_err(|error| format!("sync {}: {error}", path.display()))
}

fn remove_file_durable(path: &Path) -> Result<(), std::io::Error> {
    fs::remove_file(path)?;
    if let Some(parent) = path.parent() {
        File::open(parent)?.sync_all()?;
    }
    Ok(())
}

fn validate_store_id(id: &str) -> Result<(), String> {
    if !id.is_empty()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        Ok(())
    } else {
        Err("invalid durable store id".into())
    }
}

fn append_jsonl(path: &Path, value: &impl Serialize) -> Result<(), String> {
    let mut bytes = serde_json::to_vec(value).map_err(|error| error.to_string())?;
    bytes.push(b'\n');
    let mut file = OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(path)
        .map_err(|error| format!("open {}: {error}", path.display()))?;
    file.lock_exclusive()
        .map_err(|error| format!("lock {}: {error}", path.display()))?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_data())
        .map_err(|error| format!("append and sync {}: {error}", path.display()))
}

fn append_text(path: &Path, text: &str) -> Result<(), String> {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|error| format!("open {}: {error}", path.display()))?;
    file.write_all(text.as_bytes())
        .map_err(|error| format!("append {}: {error}", path.display()))
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, String> {
    let bytes = fs::read(path).map_err(|error| format!("read {}: {error}", path.display()))?;
    serde_json::from_slice(&bytes).map_err(|error| format!("parse {}: {error}", path.display()))
}

fn read_log_slice(path: &Path, offset: u64, maximum: usize) -> Result<JobLogSlice, String> {
    let mut file =
        fs::File::open(path).map_err(|error| format!("open {}: {error}", path.display()))?;
    let length = file.metadata().map_err(|error| error.to_string())?.len();
    let offset = offset.min(length);
    file.seek(SeekFrom::Start(offset))
        .map_err(|error| format!("seek {}: {error}", path.display()))?;
    let mut bytes = Vec::new();
    file.take(maximum as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("read {}: {error}", path.display()))?;
    let next_offset = offset.saturating_add(bytes.len() as u64);
    Ok(JobLogSlice {
        offset,
        next_offset,
        end: next_offset >= length,
        text: String::from_utf8_lossy(&bytes).into_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptor_registry_is_exhaustive_unique_and_versioned() {
        let descriptors = BuiltinJobDefinition::ALL
            .into_iter()
            .map(JobDefinitionDescriptor::for_kind)
            .collect::<Vec<_>>();
        assert_eq!(descriptors.len(), BuiltinJobDefinition::ALL.len());
        let ids = descriptors
            .iter()
            .map(|descriptor| descriptor.kind.id())
            .collect::<std::collections::HashSet<_>>();
        assert_eq!(ids.len(), descriptors.len());
        for descriptor in descriptors {
            assert_eq!(
                BuiltinJobDefinition::from_id(descriptor.kind.id()),
                Some(descriptor.kind)
            );
            assert!(descriptor.version > 0);
            assert!(!descriptor.name.is_empty());
        }
        assert_eq!(
            JobDefinitionDescriptor::for_kind(BuiltinJobDefinition::BeadLayerDistance).version,
            rozt_bead_job::DEFINITION_VERSION
        );
    }

    #[test]
    fn compiled_in_artifact_uses_stable_build_identity_without_binary_io() {
        let first = compiled_in_server_artifact();
        let second = compiled_in_server_artifact();
        assert_eq!(first.kind, JobArtifactKind::CompiledIn);
        assert_eq!(first.identity, second.identity);
        assert_eq!(first.sha256, second.sha256);
        assert!(first.identity.starts_with("newvolim-server@"));
        assert_eq!(first.sha256.len(), 64);
    }

    #[tokio::test]
    async fn dataset_writer_lease_excludes_readers_until_publication_finishes() {
        let leases = DatasetLeaseManager::default();
        let writer = vec![PinnedDatasetInput {
            dataset_id: DatasetId("cells".into()),
            expected_version: DatasetVersion(7).try_into().unwrap(),
            locator: PinnedDatasetLocator::default(),
            source_revision: "publication:7".into(),
            access: DatasetAccess::Write {
                namespaces: vec!["labels".into()],
            },
        }];
        let reader = vec![PinnedDatasetInput {
            dataset_id: DatasetId("cells".into()),
            expected_version: DatasetVersion(7).try_into().unwrap(),
            locator: PinnedDatasetLocator::default(),
            source_revision: "publication:7".into(),
            access: DatasetAccess::Read,
        }];
        let held = leases.acquire(&writer).await.unwrap();
        assert!(tokio::time::timeout(
            std::time::Duration::from_millis(20),
            leases.acquire(&reader)
        )
        .await
        .is_err());
        drop(held);
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(1), leases.acquire(&reader))
                .await
                .unwrap()
                .is_ok()
        );
    }

    #[cfg(unix)]
    fn bead_store_with_validator(
        root: &Path,
        enabled: bool,
        validator: DatasetVersionValidator,
    ) -> JobStore {
        let store = JobStore::open(
            root.join("jobs"),
            128 * 1024 * 1024,
            2,
            1,
            Some("test-gpu".into()),
            3600,
            0,
            1,
            128 * 1024 * 1024,
            1,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            enabled.then(|| PathBuf::from("/bin/sh")),
            None,
            vec![JobOutputRoot {
                id: "derived".into(),
                path: root.to_owned(),
                allow_symlinks: false,
            }],
        )
        .unwrap();
        store.recover(validator, Vec::new()).unwrap();
        store
    }

    #[cfg(unix)]
    fn bead_store(root: &Path, enabled: bool) -> JobStore {
        bead_store_with_validator(root, enabled, Arc::new(|_, _| Ok(())))
    }

    #[cfg(unix)]
    #[test]
    fn stale_output_reservations_are_reaped_and_corruption_is_quarantined() {
        let root = tempfile::tempdir().unwrap();
        let store = bead_store(root.path(), false);
        let destination = root.path().join("derived.ome.zarr");
        let reservation_path =
            durable_reservation_path(&store.output_reservation_root, &destination);
        write_json_atomic(
            &reservation_path,
            &DurableOutputReservation {
                job_id: "orphan".into(),
                destination,
                created_at_ms: 1,
            },
        )
        .unwrap();
        let corrupt = durable_reservation_path(
            &store.output_reservation_root,
            &root.path().join("corrupt-output.ome.zarr"),
        );
        fs::write(&corrupt, b"not json").unwrap();

        assert_eq!(store.reap_stale_output_reservations().unwrap(), 1);
        assert!(!reservation_path.exists());
        assert!(!corrupt.exists());
        assert!(
            fs::read_dir(store.output_reservation_root.join("quarantine"))
                .unwrap()
                .any(|entry| entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .contains(".json.corrupt."))
        );
    }

    #[cfg(unix)]
    #[test]
    fn corrupt_clear_intent_is_quarantined_without_blocking_recovery() {
        let root = tempfile::tempdir().unwrap();
        let store = bead_store(root.path(), false);
        let intents = store.root.join("clear-intents");
        fs::create_dir_all(&intents).unwrap();
        let corrupt = intents.join("broken.json");
        fs::write(&corrupt, b"not-json").unwrap();

        store.recover_clear_intents().unwrap();

        assert!(!corrupt.exists());
        let quarantined = fs::read_dir(&intents)
            .unwrap()
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .collect::<Vec<_>>();
        assert_eq!(quarantined.len(), 1);
        assert!(quarantined[0].starts_with("broken.json.corrupt."));
        store.recover_clear_intents().unwrap();
        let after_second_recovery = fs::read_dir(&intents)
            .unwrap()
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .collect::<Vec<_>>();
        assert_eq!(after_second_recovery, quarantined);
    }

    #[cfg(unix)]
    #[test]
    fn incomplete_batch_recovery_releases_its_durable_output_reservations() {
        let root = tempfile::tempdir().unwrap();
        let store = bead_store(root.path(), false);
        let job_id = "planned-child".to_owned();
        let destination = root.path().join("planned-output.ome.zarr");
        let (reservation, _) =
            create_durable_reservation(&store.output_reservation_root, &destination, &job_id)
                .unwrap();
        let batch_id = "planned-batch";
        let directory = store.root.join("launch-batches");
        fs::create_dir_all(&directory).unwrap();
        write_json_atomic(
            &directory.join(format!("{batch_id}.json")),
            &PersistedJobBatch {
                owner: "guest".into(),
                definition_id: BuiltinJobDefinition::BeadLayerDistance.id().into(),
                definition_version: 1,
                admission: BatchAdmissionState::Preparing,
                result: JobBatchSubmissionResult {
                    batch_id: JobBatchId(batch_id.into()),
                    mode: JobBatchMode::MapEach,
                    jobs: vec![JobBatchChild {
                        job_id: JobId(job_id),
                        input_dataset_id: None,
                    }],
                },
            },
        )
        .unwrap();

        store.recover_incomplete_batch_admissions().unwrap();

        assert!(!reservation.exists());
        assert!(!directory.join(format!("{batch_id}.json")).exists());
    }

    #[cfg(unix)]
    #[test]
    fn bead_definition_requires_configuration_and_captures_cpu_profile_and_executable() {
        let root = tempfile::tempdir().unwrap();
        let disabled = bead_store(root.path(), false);
        assert!(!disabled
            .definitions()
            .iter()
            .any(|d| d.id == BEAD_LAYER_DEFINITION));
        let enabled = bead_store(root.path(), true);
        let definition = enabled
            .definitions()
            .into_iter()
            .find(|d| d.id == BEAD_LAYER_DEFINITION)
            .unwrap();
        assert_eq!(definition.version, rozt_bead_job::DEFINITION_VERSION);
        assert_eq!(definition.profile.cpus_per_node, 2);
        assert_eq!(definition.profile.gpus_per_node, 0);
        assert_eq!(definition.profile.gpu_kind, None);
        assert!(definition.supports_pause);
        assert!(definition.payload_schema["properties"]
            .get("distanceCapUm")
            .is_some());
        let artifact = enabled
            .implementation_artifact_for_definition(JobDefinitionDescriptor::for_kind(
                BuiltinJobDefinition::BeadLayerDistance,
            ))
            .unwrap()
            .unwrap();
        assert_eq!(
            artifact.sha256,
            executable_artifact(&fs::canonicalize("/bin/sh").unwrap())
                .unwrap()
                .sha256
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn submission_requires_a_pinned_input_before_starting_a_job() {
        let root = tempfile::tempdir().unwrap();
        let store = bead_store(root.path(), false);
        let request = JobSubmission {
            definition_id: BuiltinJobDefinition::InspectDataset.id().into(),
            input_dataset: "source".into(),
            input_dataset_version: None,
            payload: json!({}),
            output: JobOutputTarget::default(),
        };
        let error = store
            .submit(
                request,
                root.path().join("source.ome.zarr"),
                root.path().join("source.ome.zarr"),
                vec![],
                vec![],
                None,
                "test".into(),
                None,
            )
            .unwrap_err();
        assert!(error.contains("pinned input dataset version"), "{error}");
        assert!(store.list().unwrap().is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn multi_input_job_does_not_start_when_any_pinned_version_mismatches() {
        let root = tempfile::tempdir().unwrap();
        let validated = Arc::new(Mutex::new(Vec::<DatasetId>::new()));
        let seen = validated.clone();
        let store = bead_store_with_validator(
            root.path(),
            false,
            Arc::new(move |dataset, _| {
                seen.lock().unwrap().push(dataset.clone());
                if dataset.0 == "stale" {
                    Err("publication changed".into())
                } else {
                    Ok(())
                }
            }),
        );
        let primary = root.path().join("primary.ome.zarr");
        let stale = root.path().join("stale.ome.zarr");
        fs::create_dir_all(&primary).unwrap();
        fs::create_dir_all(&stale).unwrap();
        let summary = store
            .submit_deferred(
                JobSubmission {
                    definition_id: BuiltinJobDefinition::InspectDataset.id().into(),
                    input_dataset: DatasetId("primary".into()),
                    input_dataset_version: Some(DatasetVersion(7)),
                    payload: json!({}),
                    output: JobOutputTarget::default(),
                },
                primary.clone(),
                primary,
                vec![stale],
                vec![PinnedDatasetInput {
                    dataset_id: DatasetId("stale".into()),
                    expected_version: DatasetVersion(8).try_into().unwrap(),
                    locator: PinnedDatasetLocator::default(),
                    source_revision: String::new(),
                    access: DatasetAccess::Read,
                }],
                None,
                "test".into(),
                None,
            )
            .unwrap();
        store.launch_deferred(&summary.id).unwrap();

        let failed = tokio::time::timeout(std::time::Duration::from_secs(1), async {
            loop {
                let detail = store.detail(&summary.id).unwrap();
                if detail.summary.state == JobLifecycleState::Failed {
                    break detail;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();

        assert!(failed.summary.progress.message.contains("stale"));
        assert_eq!(
            *validated.lock().unwrap(),
            vec![DatasetId("primary".into()), DatasetId("stale".into())]
        );
        let directory = store.root.join(&summary.id);
        assert!(!directory.join("launch/backend.json").exists());
        assert!(!directory.join("result.json").exists());
    }

    #[cfg(unix)]
    #[test]
    fn launch_drafts_are_durable_revisioned_and_principal_scoped() {
        let root = tempfile::tempdir().unwrap();
        let store = bead_store(root.path(), false);
        let compatibility = JobCompatibilityResult {
            definition_id: "dataset.build-pyramid".into(),
            definition_version: newvolim_protocol::JobDefinitionVersion(1),
            compatible: true,
            datasets: Vec::new(),
            group_issues: Vec::new(),
            compatibility_token: "test-token".into(),
        };
        let created = store
            .create_launch_draft(
                "alice",
                CreateJobLaunchDraftRequest {
                    definition_id: "dataset.build-pyramid".into(),
                    definition_version: newvolim_protocol::JobDefinitionVersion(1),
                    inputs: newvolim_protocol::JobInputSelection::None,
                    source: newvolim_protocol::JobLaunchSource::CatalogSelection,
                    payload: json!({}),
                    output: None,
                },
                compatibility.clone(),
            )
            .unwrap();
        assert_eq!(created.revision, 1);
        assert!(store.launch_draft("bob", &created.id.0).is_err());
        assert!(store
            .patch_launch_draft(
                "alice",
                &created.id.0,
                PatchJobLaunchDraftRequest {
                    expected_revision: 0,
                    inputs: None,
                    payload: None,
                    output: None,
                },
                compatibility.clone(),
            )
            .unwrap_err()
            .contains("revision changed"));
        let patched = store
            .patch_launch_draft(
                "alice",
                &created.id.0,
                PatchJobLaunchDraftRequest {
                    expected_revision: 1,
                    inputs: None,
                    payload: Some(json!({"levels": 3})),
                    output: None,
                },
                compatibility,
            )
            .unwrap();
        assert_eq!(patched.revision, 2);
        drop(store);
        let reopened = bead_store(root.path(), false);
        assert_eq!(
            reopened
                .launch_draft("alice", &created.id.0)
                .unwrap()
                .payload["levels"],
            3
        );
    }

    #[test]
    fn bead_payload_validation_preserves_defaults_and_rejects_invalid_or_unknown_fields() {
        let bead = JobDefinitionDescriptor::for_kind(BuiltinJobDefinition::BeadLayerDistance);
        let value = DEFINITION_REGISTRY
            .validate_payload(
                bead.kind.id(),
                JobDefinitionVersion(bead.version),
                json!({}),
            )
            .unwrap();
        assert_eq!(value["distanceCapUm"], 600.0);
        assert_eq!(value["stainedEpithelium"], false);
        for value in [
            json!({"distanceCapUm":0}),
            json!({"zarr":"/source"}),
            json!({"maxSamples":0}),
        ] {
            assert!(DEFINITION_REGISTRY
                .validate_payload(bead.kind.id(), JobDefinitionVersion(bead.version), value,)
                .is_err());
        }
    }

    #[test]
    fn bead_overlay_links_source_without_copying_or_changing_it() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source.ome.zarr");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("zarr.json"), "source metadata").unwrap();
        let stage = root.path().join("stage.ome.zarr");
        fs::create_dir(&stage).unwrap();
        write_json_atomic(
            &stage.join(OUTPUT_OWNER_FILE),
            &json!({"schema":"rozt.job-output-owner/v1","jobId":"bead-job"}),
        )
        .unwrap();
        assert!(prepare_bead_overlay(&stage, &source, "other-job", "source", 2).is_err());
        prepare_bead_overlay(&stage, &source, "bead-job", "source", 2).unwrap();
        let metadata: Value = read_json(&stage.join("zarr.json")).unwrap();
        assert_eq!(metadata["attributes"]["overlay"]["source"], json!(source));
        assert_eq!(
            metadata["attributes"]["rozt"]["derivedOutput"]["definitionVersion"],
            2
        );
        assert_eq!(
            fs::read_to_string(source.join("zarr.json")).unwrap(),
            "source metadata"
        );
        // Each durable JSON document owns a stable sidecar lock inode. Keeping the inode avoids
        // the split-lock race where another process still holds the unlinked lock while a third
        // writer creates and locks a replacement.
        assert_eq!(fs::read_dir(&stage).unwrap().count(), 4);
    }

    #[test]
    fn cancelled_table_replacement_removes_attempt_and_restores_previous_table() {
        let root = tempfile::tempdir().unwrap();
        let tables = root.path().join("tables");
        let destination = tables.join("measurements");
        let backup = tables.join(".measurements.rozt-job-7.backup");
        fs::create_dir_all(&destination).unwrap();
        fs::write(
            destination.join(".rozt-job-owner.json"),
            br#"{"jobId":"job-7"}"#,
        )
        .unwrap();
        fs::write(destination.join("new"), b"attempt").unwrap();
        fs::create_dir_all(&backup).unwrap();
        fs::write(backup.join("old"), b"previous").unwrap();

        let removed =
            cleanup_sam_object_table_attempt(root.path(), "measurements", "job-7").unwrap();
        assert_eq!(removed, ["measurements"]);
        assert_eq!(fs::read(destination.join("old")).unwrap(), b"previous");
        assert!(!destination.join(".rozt-job-owner.json").exists());
        assert!(!backup.exists());
    }

    #[test]
    fn separate_output_publication_and_cancellation_restore_replaced_dataset() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source.ome.zarr");
        let destination = root.path().join("result.ome.zarr");
        let staging = root.path().join(".result.ome.zarr.rozt-job-9.partial");
        let backup = root.path().join(".result.ome.zarr.rozt-job-9.backup");
        fs::create_dir_all(source.join("0/c/0/0")).unwrap();
        fs::write(source.join("zarr.json"), br#"{"node_type":"group"}"#).unwrap();
        fs::write(source.join("0/c/0/0/0"), b"pixels").unwrap();
        fs::create_dir_all(&destination).unwrap();
        fs::write(destination.join("old"), b"previous").unwrap();

        clone_dataset_for_output(&source, &staging, "job-9", || false).unwrap();
        let output = ResolvedSeparateOutput {
            configured_root_id: "derived".into(),
            staging_root: staging,
            destination_root: destination.clone(),
            backup_root: backup.clone(),
            dataset_name: "result".into(),
            conflict_policy: JobOutputConflictPolicy::Replace,
        };
        let capability = JobOutputRoot {
            id: "derived".into(),
            path: root.path().to_owned(),
            allow_symlinks: false,
        };
        publish_separate_output(&capability, &output, "job-9").unwrap();
        assert_eq!(fs::read(destination.join("0/c/0/0/0")).unwrap(), b"pixels");
        assert!(backup.join("old").is_file());

        cleanup_separate_output(&capability, &output, "job-9").unwrap();
        assert_eq!(fs::read(destination.join("old")).unwrap(), b"previous");
        assert!(!backup.exists());
    }

    #[test]
    fn publication_intent_is_durable_before_catalog_acknowledgement() {
        let root = tempfile::tempdir().unwrap();
        let id = "publication-job";
        let expected = DatasetPublication {
            publication_id: id.into(),
            job_id: id.into(),
            dataset_name: "result".into(),
            root: root.path().join("result.ome.zarr"),
            conflict_policy: JobOutputConflictPolicy::Fail,
        };
        let path = root.path().join("publication.json");
        write_json_atomic(&path, &expected).unwrap();
        let recovered: DatasetPublication = read_json(&path).unwrap();
        assert_eq!(recovered.publication_id, expected.publication_id);
        assert_eq!(recovered.job_id, id);
        assert_eq!(recovered.dataset_name, "result");
        assert_eq!(recovered.root, expected.root);
    }

    fn conversion_request(output_name: &str) -> JobSubmission {
        JobSubmission {
            definition_id: CONVERT_OMEZARR_DEFINITION.into(),
            input_dataset: DatasetId("upload-fixture".into()),
            input_dataset_version: None,
            payload: json!({"uploadId":"fixture", "inputFile":"image.tif"}),
            output: JobOutputTarget::SeparateDataset {
                configured_root_id: "derived".into(),
                relative_name: output_name.into(),
                conflict_policy: JobOutputConflictPolicy::Fail,
            },
        }
    }

    #[test]
    fn failed_batch_reservation_creates_no_children_and_leaves_no_reservations() {
        let root = tempfile::tempdir().unwrap();
        let store = bead_store(root.path(), false);
        let children = vec![
            (
                "batch-child-a".into(),
                conversion_request("same.ome.zarr"),
                root.path().join("upload-a"),
            ),
            (
                "batch-child-b".into(),
                conversion_request("same.ome.zarr"),
                root.path().join("upload-b"),
            ),
        ];

        let error = store.reserve_batch_outputs(&children).unwrap_err();
        assert!(error.contains("same output destination"), "{error}");
        assert!(store.output_reservations.lock().unwrap().is_empty());
        assert!(store.list().unwrap().is_empty());
        assert!(!store.root.join("batch-child-a").exists());
        assert!(!store.root.join("batch-child-b").exists());
    }

    #[test]
    fn incomplete_batch_journal_rolls_back_every_predeclared_child() {
        let root = tempfile::tempdir().unwrap();
        let store = bead_store(root.path(), false);
        let admission = store
            .begin_batch_admission(
                "owner",
                CONVERT_OMEZARR_DEFINITION,
                1,
                JobBatchMode::MapEach,
                vec![
                    ("batch-child-a".into(), Some("a".into())),
                    ("batch-child-b".into(), Some("b".into())),
                ],
            )
            .unwrap();
        for child in &admission.jobs {
            fs::create_dir_all(store.root.join(&child.job_id.0)).unwrap();
        }

        store.recover_incomplete_batch_admissions().unwrap();

        for child in &admission.jobs {
            assert!(!store.root.join(&child.job_id.0).exists());
        }
        assert!(!store
            .root
            .join("launch-batches")
            .join(format!("{}.json", admission.batch_id.0))
            .exists());
        assert!(store.list().unwrap().is_empty());
        assert!(store.output_reservations.lock().unwrap().is_empty());
    }

    #[test]
    fn separate_output_cannot_succeed_until_publication_is_acknowledged() {
        let root = tempfile::tempdir().unwrap();
        let store = bead_store(root.path(), false);
        let job_id = "publication-gated-job";
        let upload_root = root.path().join("upload").join("data");
        fs::create_dir_all(&upload_root).unwrap();
        store
            .claim_batch_capacity("owner", &[job_id.to_owned()])
            .unwrap();
        store
            .submit_deferred_for_batch(
                conversion_request("published.ome.zarr"),
                upload_root.clone(),
                upload_root,
                Vec::new(),
                Vec::new(),
                None,
                "owner".into(),
                None,
                job_id.into(),
            )
            .unwrap();
        store
            .update(job_id, JobEvent::Start, "starting", 0, 1, "Starting")
            .unwrap();
        store
            .update(
                job_id,
                JobEvent::ExecutionStarted,
                "running",
                0,
                1,
                "Running",
            )
            .unwrap();
        let resolved: ResolvedJobInput =
            read_json(&store.root.join(job_id).join("launch/input.json")).unwrap();
        let output = resolved.separate_output.unwrap();
        fs::create_dir_all(&output.staging_root).unwrap();
        write_json_atomic(
            &output.staging_root.join(OUTPUT_OWNER_FILE),
            &json!({"schema":"rozt.job-output-owner/v1", "jobId":job_id}),
        )
        .unwrap();
        write_json_atomic(
            &store.root.join(job_id).join("result.json"),
            &json!({"seriesWritten":[0], "inputFile":"image.tif"}),
        )
        .unwrap();

        store.finish_succeeded_from_result(job_id).unwrap();

        let publishing = store.detail(job_id).unwrap().summary;
        assert_eq!(publishing.state, JobLifecycleState::Running);
        assert_eq!(publishing.progress.phase, "publishing");
        assert!(publishing.finished_at_ms.is_none());
        assert!(store.root.join(job_id).join("publication.json").is_file());
        assert_eq!(store.output_reservations.lock().unwrap().len(), 1);

        store.acknowledge_publication(job_id).unwrap();

        let published = store.detail(job_id).unwrap().summary;
        assert_eq!(published.state, JobLifecycleState::Succeeded);
        assert_eq!(published.progress.phase, "complete");
        assert!(published.finished_at_ms.is_some());
        assert!(!store.root.join(job_id).join("publication.json").exists());
        assert!(store.output_reservations.lock().unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn output_descendants_reject_symlinks_unless_operator_opts_in() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        symlink(outside.path(), root.path().join("linked")).unwrap();
        let parent = root.path().join("linked/results");
        let destination = parent.join("image.ome.zarr");
        let staging = parent.join(".image.ome.zarr.partial");
        let backup = parent.join(".image.ome.zarr.backup");
        let restricted = JobOutputRoot {
            id: "derived".into(),
            path: root.path().to_owned(),
            allow_symlinks: false,
        };
        assert!(validate_output_paths(
            &restricted,
            &parent,
            [&destination, &staging, &backup],
            true,
        )
        .unwrap_err()
        .contains("symbolic link"));
        assert!(!outside.path().join("results").exists());

        let permissive = JobOutputRoot {
            allow_symlinks: true,
            ..restricted
        };
        validate_output_paths(
            &permissive,
            &parent,
            [&destination, &staging, &backup],
            true,
        )
        .unwrap();
        assert!(outside.path().join("results").is_dir());
    }

    #[test]
    fn reviewed_sam_pair_publishes_together_and_refreshes_registry() {
        let root = tempfile::tempdir().unwrap();
        let labels = root.path().join("labels");
        let tables = root.path().join("tables");
        let label_staging = labels.join(".reviewed.rozt-1-0.partial");
        let table_staging = tables.join(".reviewed.rozt-job-11.partial");
        let lock = labels.join(".reviewed.rozt.lock");
        fs::create_dir_all(&label_staging).unwrap();
        fs::create_dir_all(&table_staging).unwrap();
        fs::write(
            label_staging.join(".rozt-job-owner.json"),
            br#"{"jobId":"job-11"}"#,
        )
        .unwrap();
        fs::write(
            table_staging.join(".rozt-job-owner.json"),
            br#"{"jobId":"job-11"}"#,
        )
        .unwrap();
        fs::write(&lock, br#"{"jobId":"job-11"}"#).unwrap();
        fs::write(
            label_staging.join("zarr.json"),
            br#"{"zarr_format":3,"node_type":"group","attributes":{"image-label":{},"ome":{"version":"0.5","multiscales":[]}}}"#,
        )
        .unwrap();
        let review = SamJobReview {
            schema_version: SAM_REVIEW_SCHEMA_VERSION,
            job_id: "job-11".into(),
            result_name: "reviewed".into(),
            label_staging: label_staging.clone(),
            label_destination: labels.join("reviewed"),
            label_lock: lock.clone(),
            table_staging: table_staging.clone(),
            table_destination: tables.join("reviewed"),
            object_count: 1,
        };

        publish_sam_review(&review, root.path(), "job-11").unwrap();

        assert!(labels.join("reviewed").is_dir());
        assert!(tables.join("reviewed").is_dir());
        assert!(!label_staging.exists());
        assert!(!table_staging.exists());
        assert!(!lock.exists());
        let registry: Value = read_json(&labels.join("zarr.json")).unwrap();
        assert_eq!(
            registry.pointer("/attributes/ome/labels/0"),
            Some(&json!("reviewed"))
        );
    }

    #[test]
    fn legacy_result_and_execution_files_decode_at_the_persistence_boundary() {
        let result = decode_legacy_result(
            BuiltinJobDefinition::InspectDataset.id(),
            json!({"files":3,"bytes":17,"provenance":{"old":true}}),
        )
        .unwrap();
        assert_eq!(
            result,
            JobResultDocument::DatasetInspection {
                files: 3,
                bytes: 17
            }
        );
        let plugin_event = decode_legacy_execution_event(
            json!({"schema":"plugin.progress/v3","type":"custom","score":0.8}),
            Some("plugin.example"),
        );
        assert!(matches!(
            plugin_event,
            JobExecutionEvent::ExternalPlugin { opaque }
                if opaque.schema == "plugin.progress/v3"
                    && opaque.payload.get("score").and_then(Value::as_f64) == Some(0.8)
        ));
    }

    #[test]
    fn upload_lease_waiter_cannot_recreate_a_retired_session() {
        let root = tempfile::tempdir().unwrap();
        let session = root.path().join("upload-1");
        let data = session.join("data");
        fs::create_dir_all(&data).unwrap();
        fs::write(
            session.join("manifest.json"),
            br#"{"id":"upload-1","complete":true}"#,
        )
        .unwrap();
        let lock_path = session.join("manifest.lock");
        let deletion_lock = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .unwrap();
        deletion_lock.lock_exclusive().unwrap();

        let waiting_data = data.clone();
        let waiter = std::thread::spawn(move || acquire_upload_lease(&waiting_data, "job-1"));
        std::thread::sleep(std::time::Duration::from_millis(50));
        let retired = root.path().join("retired");
        fs::rename(&session, &retired).unwrap();
        FileExt::unlock(&deletion_lock).unwrap();

        assert!(waiter.join().unwrap().is_err());
        assert!(
            !session.exists(),
            "lease admission recreated the retired path"
        );
    }
}
