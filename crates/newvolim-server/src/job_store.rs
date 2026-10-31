use std::{
    collections::{HashMap, VecDeque},
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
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
    DatasetCardinality, DatasetId, DatasetKind, DatasetRequirements, DatasetRoleContract,
    DatasetVersion, InputRole, InspectDatasetJob, InspectDatasetJobPayload,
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

const MANIFEST_SCHEMA_VERSION: u32 = 2;
const TRAIN_SAM_DECODER_DEFINITION: &str = BuiltinJobDefinition::TrainSamDecoder.id();
pub const CONVERT_OMEZARR_DEFINITION: &str = BuiltinJobDefinition::ConvertOmeZarr.id();
pub const BEAD_LAYER_DEFINITION: &str = rozt_bead_job::DEFINITION_ID;
pub const BUILD_COLLECTION_DEFINITION: &str = BuiltinJobDefinition::BuildCollection.id();
pub const MOVIE_RENDER_DEFINITION: &str = BuiltinJobDefinition::RenderMovie.id();
const MEMORY_ADMISSION_UNIT: u64 = 1024 * 1024;
const LAUNCH_DRAFT_LIFETIME_MS: u64 = 24 * 60 * 60 * 1_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum JobExecutionClass {
    Embedded,
    Batch,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum EmbeddedHandler {
    InspectDataset,
    ConvertOmeZarr,
    RenderMovie,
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
    embedded_handler: Option<EmbeddedHandler>,
    availability: JobAvailability,
    resources: JobResourcePolicy,
    implementation: JobImplementationPolicy,
    pub mutation: MutationContract,
    pub retry_policy: JobRetryPolicy,
}

impl JobDefinitionDescriptor {
    pub const fn for_kind(kind: BuiltinJobDefinition) -> Self {
        let in_place_namespaces = match kind {
            BuiltinJobDefinition::BuildPyramid => &["image"] as &'static [&'static str],
            BuiltinJobDefinition::BeadLayerDistance => &["labels", "tables", "reports"],
            BuiltinJobDefinition::MeasureLabels => &["tables"],
            BuiltinJobDefinition::SamWholeImage
            | BuiltinJobDefinition::Cellpose
            | BuiltinJobDefinition::Stardist => &["labels", "tables"],
            _ => &[],
        };
        let (version, name, description, supports_pause, execution, availability, resources, implementation) = match kind {
            BuiltinJobDefinition::InspectDataset => (1, "Inspect dataset", "Read the selected dataset tree and report its stored files and bytes.", false, JobExecutionClass::Embedded, JobAvailability::Always, JobResourcePolicy::EmbeddedShort, JobImplementationPolicy::None),
            BuiltinJobDefinition::InspectDatasetProcess => (1, "Inspect dataset (isolated process)", "Run the same typed inspection through the durable process or scheduler backend.", true, JobExecutionClass::Batch, JobAvailability::Always, JobResourcePolicy::Default, JobImplementationPolicy::None),
            BuiltinJobDefinition::ConvertOmeZarr => (1, "Convert uploaded image to OME-Zarr", "Convert a completed raw-image upload into a pyramidal OME-Zarr dataset.", false, JobExecutionClass::Embedded, JobAvailability::Always, JobResourcePolicy::EmbeddedShort, JobImplementationPolicy::None),
            BuiltinJobDefinition::MeasureLabels => (1, "Measure label objects", "Build a native spatial object table from an existing label result.", true, JobExecutionClass::Batch, JobAvailability::Always, JobResourcePolicy::Default, JobImplementationPolicy::None),
            BuiltinJobDefinition::BuildCollection => (2, "Build cross-dataset analysis", "Materialize selected object tables and compute or import a PCA/UMAP embedding into a portable cross-dataset analysis collection.", true, JobExecutionClass::Batch, JobAvailability::Always, JobResourcePolicy::Default, JobImplementationPolicy::None),
            BuiltinJobDefinition::RenderMovie => (1, "Render movie", "Render a frozen movie project and atomically publish its video or frame sequence.", false, JobExecutionClass::Embedded, JobAvailability::Always, JobResourcePolicy::EmbeddedShort, JobImplementationPolicy::None),
            BuiltinJobDefinition::BeadLayerDistance => (rozt_bead_job::DEFINITION_VERSION, "Bead to epithelium distance", "Fit mucus and epithelium surfaces, detect beads and publish labels, tables and reports into each input image.", true, JobExecutionClass::Batch, JobAvailability::BeadExecutable, JobResourcePolicy::BeadCpu, JobImplementationPolicy::Bead),
            BuiltinJobDefinition::RegisterMerge => (1, "Register and merge rounds", "Align consecutive datasets on a shared channel, then write their channels into one merged OME-Zarr.", true, JobExecutionClass::Batch, JobAvailability::RegistrationExecutable, JobResourcePolicy::Default, JobImplementationPolicy::Registration),
            BuiltinJobDefinition::BuildPyramid => (1, "Build image pyramid", "Append coarser intensity levels with renderable (unsharded, page-sized) chunks to the dataset image; existing levels are not modified.", true, JobExecutionClass::Batch, JobAvailability::Always, JobResourcePolicy::Default, JobImplementationPolicy::None),
            BuiltinJobDefinition::SamWholeImage => (1, "SAM whole image", "Run windowed automatic SAM and publish an OME-Zarr label pyramid.", true, JobExecutionClass::Batch, JobAvailability::SamAutomatic, JobResourcePolicy::Default, JobImplementationPolicy::None),
            BuiltinJobDefinition::TrainSamDecoder => (1, "Train SAM mask decoder", "Fine-tune the selected native SAM mask decoder and publish an immutable child model revision.", true, JobExecutionClass::Batch, JobAvailability::SamTraining, JobResourcePolicy::Default, JobImplementationPolicy::None),
            BuiltinJobDefinition::LegacyTrainSam2Decoder => (1, "Legacy SAM2 decoder training", "Legacy persisted definition retained for recovery and retry migration.", true, JobExecutionClass::Batch, JobAvailability::LegacyOnly, JobResourcePolicy::Default, JobImplementationPolicy::None),
            BuiltinJobDefinition::Cellpose => (1, "Cellpose segmentation", "Run the configured Cellpose OME-Zarr executable as a durable batch job.", true, JobExecutionClass::Batch, JobAvailability::Cellpose, JobResourcePolicy::Default, JobImplementationPolicy::Cellpose),
            BuiltinJobDefinition::Stardist => (1, "StarDist segmentation", "Run the configured StarDist OME-Zarr executable as a durable batch job.", true, JobExecutionClass::Batch, JobAvailability::Stardist, JobResourcePolicy::Default, JobImplementationPolicy::Stardist),
        };
        Self {
            kind,
            version,
            name,
            description,
            supports_pause,
            execution,
            embedded_handler: match kind {
                BuiltinJobDefinition::InspectDataset => Some(EmbeddedHandler::InspectDataset),
                BuiltinJobDefinition::ConvertOmeZarr => Some(EmbeddedHandler::ConvertOmeZarr),
                BuiltinJobDefinition::RenderMovie => Some(EmbeddedHandler::RenderMovie),
                _ => None,
            },
            availability,
            resources,
            implementation,
            mutation: MutationContract::new(in_place_namespaces, PublicationMode::AtomicRename),
            retry_policy: JobRetryPolicy::TerminalFailure,
        }
    }

    fn access_for(self, output: &JobOutputTarget) -> DatasetAccess {
        self.mutation.access_for(output)
    }

    fn mutates_input(self, output: &JobOutputTarget) -> bool {
        matches!(self.access_for(output), DatasetAccess::Write { .. })
    }

    fn validate_payload(self, value: Value) -> Result<Value, String> {
        validate_payload_for_kind(self.kind, value)
    }

    fn owned_artifacts(self, manifest: &JobManifest) -> Result<OwnedArtifactInventory, String> {
        owned_artifact_inventory_for_kind(self.kind, manifest)
    }

    fn decode_legacy_result(self, value: Value) -> Result<JobResultDocument, String> {
        decode_legacy_builtin_result(self.kind, value)
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct BeadLayerDistanceJob;

impl TypedJobDefinition for BeadLayerDistanceJob {
    type Payload = rozt_bead_job::Payload;
    const KIND: BuiltinJobDefinition = BuiltinJobDefinition::BeadLayerDistance;
    const VERSION: u32 = rozt_bead_job::DEFINITION_VERSION;
}

fn definition_descriptor(id: &str) -> Result<JobDefinitionDescriptor, String> {
    BuiltinJobDefinition::from_id(id)
        .map(JobDefinitionDescriptor::for_kind)
        .ok_or_else(|| format!("unknown job definition {id}"))
}

pub fn definition_contracts(
    id: &str,
) -> Result<(JobInputContract, JobOutputContract, JobBatchMode), String> {
    let descriptor = definition_descriptor(id)?;
    let reduce = matches!(
        descriptor.kind,
        BuiltinJobDefinition::RegisterMerge | BuiltinJobDefinition::BuildCollection
    );
    let cardinality = if reduce {
        DatasetCardinality::Reduce {
            inputs: CountRange {
                minimum: if descriptor.kind == BuiltinJobDefinition::RegisterMerge {
                    2
                } else {
                    1
                },
                maximum: None,
            },
        }
    } else {
        DatasetCardinality::MapEach {
            selection: CountRange {
                minimum: 1,
                maximum: None,
            },
        }
    };
    let input = if descriptor.kind == BuiltinJobDefinition::ConvertOmeZarr {
        JobInputContract::Uploads {
            cardinality: CountRange {
                minimum: 1,
                maximum: None,
            },
            accepted_media_types: Vec::new(),
            accepted_suffixes: vec![".tif".into(), ".tiff".into(), ".nd2".into(), ".ims".into()],
        }
    } else {
        JobInputContract::Datasets {
            cardinality: cardinality.clone(),
            requirements: DatasetRequirements {
                allowed_kinds: [DatasetKind::Image, DatasetKind::ImageGroup]
                    .into_iter()
                    .collect(),
                required_axes: Default::default(),
                forbidden_axes: Default::default(),
                channel_requirement: ChannelRequirement::Any,
                required_features: Vec::new(),
                writable_source: descriptor.kind == BuiltinJobDefinition::BuildPyramid,
            },
            roles: if descriptor.kind == BuiltinJobDefinition::RegisterMerge {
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
    };
    let (topology, publication, mode) = match descriptor.kind {
        BuiltinJobDefinition::RegisterMerge => (
            OutputTopology::AggregateDataset,
            PublicationMode::AtomicRename,
            JobBatchMode::Reduce,
        ),
        BuiltinJobDefinition::BuildCollection => (
            OutputTopology::Collection,
            PublicationMode::AtomicRename,
            JobBatchMode::Reduce,
        ),
        BuiltinJobDefinition::BuildPyramid => (
            OutputTopology::MutateInput {
                namespaces: descriptor
                    .mutation
                    .in_place_namespaces
                    .iter()
                    .map(|value| (*value).into())
                    .collect(),
            },
            PublicationMode::InPlace,
            JobBatchMode::MapEach,
        ),
        BuiltinJobDefinition::ConvertOmeZarr => (
            OutputTopology::SeparateDatasetPerInput {
                suggested_suffix: ".ome.zarr".into(),
            },
            PublicationMode::AtomicRename,
            JobBatchMode::MapEach,
        ),
        BuiltinJobDefinition::BeadLayerDistance => (
            OutputTopology::MutateInput {
                namespaces: vec![
                    "labels/bjorn-*".into(),
                    "tables/bjorn-*".into(),
                    "bjorn-report".into(),
                ],
            },
            PublicationMode::InPlace,
            JobBatchMode::MapEach,
        ),
        _ => (
            OutputTopology::DerivedOverlayPerInput {
                suggested_suffix: "-analysis".into(),
            },
            PublicationMode::InPlace,
            JobBatchMode::MapEach,
        ),
    };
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
            .is_ok_and(|descriptor| descriptor.kind == BuiltinJobDefinition::RenderMovie)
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
    if let Ok(descriptor) = definition_descriptor(definition_id) {
        return descriptor.decode_legacy_result(value);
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

fn decode_legacy_builtin_result(
    kind: BuiltinJobDefinition,
    value: Value,
) -> Result<JobResultDocument, String> {
    let viewer_links = value
        .get("viewerLinks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|item| serde_json::from_value(item.clone()).map_err(|error| error.to_string()))
        .collect::<Result<Vec<JobViewerLink>, _>>()?;
    let document = match kind {
        BuiltinJobDefinition::InspectDataset | BuiltinJobDefinition::InspectDatasetProcess => {
            JobResultDocument::DatasetInspection {
                files: legacy_u64(&value, "files").ok_or("inspection result has no files")?,
                bytes: legacy_u64(&value, "bytes").ok_or("inspection result has no bytes")?,
            }
        }
        BuiltinJobDefinition::ConvertOmeZarr => JobResultDocument::ImageConversion {
            series_written: value
                .get("seriesWritten")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_u64)
                .map(|item| usize::try_from(item).unwrap_or(usize::MAX))
                .collect(),
            input_file: legacy_string(&value, "inputFile").unwrap_or_default(),
        },
        BuiltinJobDefinition::BuildCollection => JobResultDocument::AnalysisCollection {
            collection_id: legacy_string(&value, "collectionId").unwrap_or_default(),
            observations: legacy_u64(&value, "observations").unwrap_or(0),
            viewer_links,
        },
        BuiltinJobDefinition::RegisterMerge => JobResultDocument::RegisteredMerge {
            reference_dataset: legacy_dataset(&value, "referenceDataset").unwrap_or_default(),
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
        },
        BuiltinJobDefinition::BuildPyramid => JobResultDocument::Pyramid {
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
        },
        BuiltinJobDefinition::RenderMovie => JobResultDocument::Movie {
            movie_project_id: legacy_string(&value, "movieProjectId").unwrap_or_default(),
            movie_project_revision: legacy_u64(&value, "movieProjectRevision").unwrap_or(0),
            frames: legacy_u64(&value, "frames").unwrap_or(0),
            artifact: legacy_string(&value, "artifact").unwrap_or_default(),
            manifest: legacy_string(&value, "manifest").unwrap_or_default(),
            poster: legacy_string(&value, "poster").unwrap_or_default(),
        },
        BuiltinJobDefinition::TrainSamDecoder | BuiltinJobDefinition::LegacyTrainSam2Decoder => {
            JobResultDocument::ModelTraining {
                model_id: legacy_string(&value, "modelId").unwrap_or_default(),
                revision_id: legacy_string(&value, "revisionId").unwrap_or_default(),
                snapshot_id: legacy_string(&value, "snapshotId").unwrap_or_default(),
                completed: legacy_u64(&value, "completed").unwrap_or(0),
                tasks: legacy_u64(&value, "tasks").unwrap_or(0),
            }
        }
        BuiltinJobDefinition::MeasureLabels
        | BuiltinJobDefinition::SamWholeImage
        | BuiltinJobDefinition::Cellpose
        | BuiltinJobDefinition::Stardist => JobResultDocument::LabelObjects {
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
        },
        BuiltinJobDefinition::BeadLayerDistance => JobResultDocument::BuiltinCompletion {
            definition_id: kind.id().to_owned(),
            output_dataset: legacy_dataset(&value, "outputDataset"),
            viewer_links,
        },
    };
    Ok(document)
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
    job_id: String,
    committed: bool,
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
    }
}

#[allow(dead_code)]
enum DatasetLeaseGuard {
    Read(OwnedRwLockReadGuard<()>),
    Write(OwnedRwLockWriteGuard<()>),
}

impl DatasetLeaseManager {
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
                DatasetAccess::Read => DatasetLeaseGuard::Read(lock.read_owned().await),
                DatasetAccess::Write { .. } => DatasetLeaseGuard::Write(lock.write_owned().await),
            });
        }
        Ok(guards)
    }
}

#[derive(Clone)]
pub struct JobStore {
    root: Arc<PathBuf>,
    jobs: Arc<Mutex<HashMap<String, StoredJob>>>,
    launch_state_lock: Arc<Mutex<()>>,
    profile: JobResources,
    backend: Arc<dyn BatchBackend>,
    local_backend: Arc<dyn BatchBackend>,
    local_slots: Arc<Semaphore>,
    local_memory: Arc<Semaphore>,
    local_gpus: Arc<Semaphore>,
    sam_checkpoint: Option<Arc<PathBuf>>,
    sam2_small_checkpoint: Option<Arc<PathBuf>>,
    sam2_base_plus_checkpoint: Option<Arc<PathBuf>>,
    sam2_large_checkpoint: Option<Arc<PathBuf>>,
    sam1_checkpoint: Option<Arc<PathBuf>>,
    model_registry_root: Arc<PathBuf>,
    cellpose: Option<Arc<ModelJobConfig>>,
    stardist: Option<Arc<ModelJobConfig>>,
    registration_executable: Option<Arc<PathBuf>>,
    bead_executable: Option<Arc<PathBuf>>,
    /// Pinned once at server start. Rehashing the large workflow binary while
    /// populating every job menu made compatibility requests scale with the
    /// number of definitions.
    bead_artifact: Option<JobArtifact>,
    definitions_cache: Arc<OnceLock<Vec<JobDefinitionSummary>>>,
    output_roots: Arc<HashMap<String, JobOutputRoot>>,
    server_artifact: JobArtifact,
    notifications: broadcast::Sender<u64>,
    notification_revision: Arc<AtomicU64>,
    projection_events: broadcast::Sender<JobProjectionEvent>,
    projection_snapshot: Arc<Mutex<HashMap<String, JobSummary>>>,
    publications: broadcast::Sender<DatasetPublication>,
    dataset_change_hooks: Arc<OnceLock<Vec<DatasetChangeHook>>>,
    input_version_validator: Arc<OnceLock<DatasetVersionValidator>>,
    dataset_leases: DatasetLeaseManager,
    output_reservations: Arc<Mutex<HashMap<PathBuf, String>>>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetPublication {
    pub publication_id: String,
    pub job_id: String,
    pub dataset_name: String,
    pub root: PathBuf,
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

#[allow(dead_code)]
fn decode_legacy_lifecycle_event(value: Value) -> Result<JobLifecycleEvent, String> {
    let at_ms = value
        .get("atMs")
        .and_then(Value::as_u64)
        .ok_or("legacy lifecycle event has no atMs")?;
    let state_text = value
        .get("state")
        .and_then(Value::as_str)
        .ok_or("legacy lifecycle event has no state")?;
    let state = if state_text == "cleanup_complete" {
        JobLifecycleState::Cleaning
    } else {
        serde_json::from_value(Value::String(state_text.to_owned()))
            .map_err(|error| format!("invalid legacy lifecycle state: {error}"))?
    };
    Ok(JobLifecycleEvent::Transition {
        at_ms,
        state,
        phase: legacy_string(&value, "phase")
            .or_else(|| (state_text == "cleanup_complete").then(|| "cleanupComplete".to_owned())),
        message: legacy_string(&value, "message"),
        actor: legacy_string(&value, "actor"),
    })
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ResolvedJobInput {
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
struct OwnedArtifactInventory {
    schema_version: u32,
    job_id: String,
    artifacts: Vec<OwnedArtifact>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FailureCleanupIntent {
    message: String,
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

impl JobStore {
    fn projected_summary(&self, mut summary: JobSummary) -> JobSummary {
        let supports_pause = definition_descriptor(&summary.definition_id)
            .map(|descriptor| descriptor.supports_pause)
            .unwrap_or(false);
        summary.capabilities = summary.state.capabilities(supports_pause);
        summary
    }

    pub fn open(
        mut root: PathBuf,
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
    ) -> Result<Self, String> {
        if fs::symlink_metadata(&root).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
            return Err(format!(
                "job directory must not be a symlink: {}",
                root.display()
            ));
        }
        fs::create_dir_all(&root)
            .map_err(|error| format!("create job directory {}: {error}", root.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&root, fs::Permissions::from_mode(0o700))
                .map_err(|error| format!("secure job directory {}: {error}", root.display()))?;
        }
        root = fs::canonicalize(&root)
            .map_err(|error| format!("canonicalize job directory {}: {error}", root.display()))?;
        let model_registry_root = root.join("model-registry");
        blockflow::model_registry::ModelRegistry::open(&model_registry_root)
            .map_err(|error| error.to_string())?;
        for (name, config) in [
            ("Cellpose", cellpose.as_ref()),
            ("StarDist", stardist.as_ref()),
        ] {
            if let Some(config) = config {
                if !config.executable.is_file() {
                    return Err(format!(
                        "configured {name} executable is missing: {}",
                        config.executable.display()
                    ));
                }
                if !config.model.exists() {
                    return Err(format!(
                        "configured {name} model is missing: {}",
                        config.model.display()
                    ));
                }
                if config.weights.as_ref().is_some_and(|path| !path.is_file()) {
                    return Err(format!("configured {name} weights are missing"));
                }
            }
        }
        if registration_executable
            .as_ref()
            .is_some_and(|path| !path.is_file())
        {
            return Err("configured registration executable is missing".into());
        }
        let bead_executable = bead_executable
            .map(|path| {
                if !path.is_file() {
                    return Err(format!(
                        "configured bead workflow executable is missing: {}",
                        path.display()
                    ));
                }
                fs::canonicalize(&path).map_err(|error| format!("resolve bead executable: {error}"))
            })
            .transpose()?;
        let bead_artifact = bead_executable
            .as_deref()
            .map(executable_artifact)
            .transpose()?;
        let server_executable =
            std::env::current_exe().map_err(|error| format!("locate ROZT executable: {error}"))?;
        // Compiled-in handlers are trusted as part of this server build. Hashing the complete
        // server (or test harness) here made startup proportional to binary size; external
        // executables remain content-addressed below. A build/version identity is stable and
        // sufficient for the in-process implementation contract.
        let server_artifact = compiled_in_server_artifact();
        let runner = server_executable.with_file_name(if cfg!(windows) {
            "rozt-job-runner.exe"
        } else {
            "rozt-job-runner"
        });
        let local_backend: Arc<dyn BatchBackend> = Arc::new(LocalProcessBackend::new(runner));
        let backend: Arc<dyn BatchBackend> = match slurm {
            Some(config) => Arc::new(SlurmBackend::new(config)),
            None => local_backend.clone(),
        };
        let backend_id = backend.id().to_owned();
        let memory_permits = memory_permits(local_total_memory)?;
        if maximum_memory_per_node > local_total_memory {
            return Err("job memory ceiling exceeds local admission memory".into());
        }
        if gpus_per_node > local_gpu_capacity {
            return Err("job GPU request exceeds local GPU admission capacity".into());
        }
        let mut configured_output_roots = HashMap::new();
        for configured in output_roots {
            if configured.id.is_empty()
                || !configured
                    .id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
            {
                return Err(format!("invalid job output root ID {:?}", configured.id));
            }
            if configured_output_roots
                .insert(configured.id.clone(), configured.clone())
                .is_some()
            {
                return Err(format!("duplicate job output root ID {}", configured.id));
            }
        }
        let (notifications, _) = broadcast::channel(64);
        let (projection_events, _) = broadcast::channel(64);
        let (publications, _) = broadcast::channel(16);
        let store = Self {
            root: Arc::new(root),
            jobs: Arc::new(Mutex::new(HashMap::new())),
            launch_state_lock: Arc::new(Mutex::new(())),
            profile: JobResources {
                profile_id: "local-default".into(),
                backend: backend_id,
                cpus_per_node: cpus_per_node.max(1),
                maximum_memory_per_node,
                gpus_per_node,
                gpu_kind,
                wall_time_seconds,
                scratch_bytes,
                local_concurrency: local_concurrency.max(1).try_into().unwrap_or(u32::MAX),
            },
            backend,
            local_backend,
            local_slots: Arc::new(Semaphore::new(local_concurrency.max(1))),
            local_memory: Arc::new(Semaphore::new(memory_permits as usize)),
            local_gpus: Arc::new(Semaphore::new(local_gpu_capacity as usize)),
            sam_checkpoint: sam_checkpoint.map(Arc::new),
            sam2_small_checkpoint: sam2_small_checkpoint.map(Arc::new),
            sam2_base_plus_checkpoint: sam2_base_plus_checkpoint.map(Arc::new),
            sam2_large_checkpoint: sam2_large_checkpoint.map(Arc::new),
            sam1_checkpoint: sam1_checkpoint.map(Arc::new),
            model_registry_root: Arc::new(model_registry_root),
            cellpose: cellpose.map(Arc::new),
            stardist: stardist.map(Arc::new),
            registration_executable: registration_executable.map(Arc::new),
            bead_executable: bead_executable.map(Arc::new),
            bead_artifact,
            definitions_cache: Default::default(),
            output_roots: Arc::new(configured_output_roots),
            server_artifact,
            notifications,
            notification_revision: Arc::new(AtomicU64::new(0)),
            projection_events,
            projection_snapshot: Default::default(),
            publications,
            dataset_change_hooks: Default::default(),
            input_version_validator: Default::default(),
            dataset_leases: Default::default(),
            output_reservations: Default::default(),
        };
        // Definition artifacts are immutable for the life of the server. Hash
        // configured executables once at startup, never once per menu item or
        // compatibility request.
        let _ = store.definitions();
        Ok(store)
    }

    pub fn output_roots(&self) -> Vec<JobOutputRootSummary> {
        let mut roots = self
            .output_roots
            .keys()
            .map(|id| JobOutputRootSummary {
                id: id.clone(),
                display_name: id.clone(),
            })
            .collect::<Vec<_>>();
        roots.sort_by(|left, right| left.id.cmp(&right.id));
        roots
    }

    /// Persist a principal-scoped launch draft next to durable job state. Drafts deliberately
    /// live outside job directories so recovery never mistakes them for executable work.
    pub fn create_launch_draft(
        &self,
        owner: &str,
        request: CreateJobLaunchDraftRequest,
        compatibility: JobCompatibilityResult,
    ) -> Result<JobLaunchDraft, String> {
        let _guard = self
            .launch_state_lock
            .lock()
            .map_err(|_| "launch state lock was poisoned".to_owned())?;
        let id = JobLaunchDraftId(Uuid::new_v4().to_string());
        let created_at_ms = now_ms();
        let draft = JobLaunchDraft {
            id: id.clone(),
            revision: 1,
            definition_id: request.definition_id,
            definition_version: request.definition_version,
            inputs: request.inputs,
            source: request.source,
            payload: request.payload,
            output: request.output,
            compatibility,
            created_at_ms,
            expires_at_ms: created_at_ms.saturating_add(LAUNCH_DRAFT_LIFETIME_MS),
            submitted_batch_id: None,
        };
        self.write_launch_draft(owner, &draft)?;
        Ok(draft)
    }

    pub fn launch_draft(&self, owner: &str, id: &str) -> Result<JobLaunchDraft, String> {
        let stored = self.read_launch_draft(id)?;
        if stored.owner != owner {
            return Err("launch draft does not exist".into());
        }
        if stored.draft.expires_at_ms < now_ms() {
            return Err("launch draft has expired".into());
        }
        Ok(stored.draft)
    }

    pub fn patch_launch_draft(
        &self,
        owner: &str,
        id: &str,
        patch: PatchJobLaunchDraftRequest,
        compatibility: JobCompatibilityResult,
    ) -> Result<JobLaunchDraft, String> {
        let _guard = self
            .launch_state_lock
            .lock()
            .map_err(|_| "launch state lock was poisoned".to_owned())?;
        let mut draft = self.launch_draft(owner, id)?;
        if draft.revision != patch.expected_revision {
            return Err(format!(
                "launch draft revision changed: expected {}, current {}",
                patch.expected_revision, draft.revision
            ));
        }
        if draft.submitted_batch_id.is_some() {
            return Err("submitted launch drafts are immutable".into());
        }
        if let Some(inputs) = patch.inputs {
            draft.inputs = inputs;
        }
        if let Some(payload) = patch.payload {
            draft.payload = payload;
        }
        if let Some(output) = patch.output {
            draft.output = Some(output);
        }
        draft.compatibility = compatibility;
        draft.revision = draft.revision.saturating_add(1);
        self.write_launch_draft(owner, &draft)?;
        Ok(draft)
    }

    pub fn delete_launch_draft(&self, owner: &str, id: &str) -> Result<(), String> {
        let _guard = self
            .launch_state_lock
            .lock()
            .map_err(|_| "launch state lock was poisoned".to_owned())?;
        let _ = self.launch_draft(owner, id)?;
        let path = self.launch_draft_path(id)?;
        remove_file_durable(&path).map_err(|error| format!("delete launch draft: {error}"))
    }

    pub fn mark_launch_draft_submitted(
        &self,
        owner: &str,
        id: &str,
        revision: u64,
        batch_id: JobBatchId,
    ) -> Result<(), String> {
        let _guard = self
            .launch_state_lock
            .lock()
            .map_err(|_| "launch state lock was poisoned".to_owned())?;
        let mut draft = self.launch_draft(owner, id)?;
        if draft.revision != revision {
            return Err(format!(
                "launch draft revision changed: expected {revision}, current {}",
                draft.revision
            ));
        }
        draft.submitted_batch_id = Some(batch_id);
        draft.revision = draft.revision.saturating_add(1);
        self.write_launch_draft(owner, &draft)
    }

    pub fn save_batch(
        &self,
        owner: &str,
        definition_id: &str,
        definition_version: u32,
        mode: JobBatchMode,
        children: Vec<(String, Option<String>)>,
    ) -> Result<JobBatchSubmissionResult, String> {
        let _guard = self
            .launch_state_lock
            .lock()
            .map_err(|_| "launch state lock was poisoned".to_owned())?;
        let batch_id = JobBatchId(Uuid::new_v4().to_string());
        let result = JobBatchSubmissionResult {
            batch_id: batch_id.clone(),
            mode,
            jobs: children
                .into_iter()
                .map(|(job_id, dataset_id)| JobBatchChild {
                    job_id: JobId(job_id),
                    input_dataset_id: dataset_id.map(newvolim_protocol::DatasetId),
                })
                .collect(),
        };
        let persisted = PersistedJobBatch {
            owner: owner.to_owned(),
            definition_id: definition_id.to_owned(),
            definition_version,
            admission: BatchAdmissionState::Committed,
            result: result.clone(),
        };
        let directory = self.root.join("launch-batches");
        fs::create_dir_all(&directory)
            .map_err(|error| format!("create launch batch directory: {error}"))?;
        write_json_atomic(&directory.join(format!("{}.json", batch_id.0)), &persisted)?;
        Ok(result)
    }

    /// Persist the complete child identity set before creating any child directory. Until commit,
    /// recovery removes every listed directory and launches none, making admission atomic across a
    /// process crash even though the filesystem cannot rename several sibling directories at once.
    pub fn begin_batch_admission(
        &self,
        owner: &str,
        definition_id: &str,
        definition_version: u32,
        mode: JobBatchMode,
        children: Vec<(String, Option<String>)>,
    ) -> Result<JobBatchSubmissionResult, String> {
        let _guard = self
            .launch_state_lock
            .lock()
            .map_err(|_| "launch state lock was poisoned".to_owned())?;
        let batch_id = JobBatchId(Uuid::new_v4().to_string());
        let result = JobBatchSubmissionResult {
            batch_id: batch_id.clone(),
            mode,
            jobs: children
                .into_iter()
                .map(|(job_id, dataset_id)| JobBatchChild {
                    job_id: JobId(job_id),
                    input_dataset_id: dataset_id.map(DatasetId),
                })
                .collect(),
        };
        let persisted = PersistedJobBatch {
            owner: owner.to_owned(),
            definition_id: definition_id.to_owned(),
            definition_version,
            admission: BatchAdmissionState::Preparing,
            result: result.clone(),
        };
        let directory = self.root.join("launch-batches");
        fs::create_dir_all(&directory)
            .map_err(|error| format!("create launch batch directory: {error}"))?;
        write_json_atomic(&directory.join(format!("{}.json", batch_id.0)), &persisted)?;
        Ok(result)
    }

    pub fn commit_batch_admission(
        &self,
        owner: &str,
        batch_id: &str,
    ) -> Result<JobBatchSubmissionResult, String> {
        let _guard = self
            .launch_state_lock
            .lock()
            .map_err(|_| "launch state lock was poisoned".to_owned())?;
        let mut persisted = self.read_batch(batch_id)?;
        if persisted.owner != owner {
            return Err("job batch does not exist".into());
        }
        persisted.admission = BatchAdmissionState::Committed;
        write_json_atomic(
            &self
                .root
                .join("launch-batches")
                .join(format!("{batch_id}.json")),
            &persisted,
        )?;
        Ok(persisted.result)
    }

    pub fn batch(&self, owner: &str, id: &str) -> Result<JobBatchSubmissionResult, String> {
        self.batch_record(owner, id).map(|(_, _, result)| result)
    }

    pub fn discard_batch(&self, owner: &str, id: &str) -> Result<(), String> {
        let _guard = self
            .launch_state_lock
            .lock()
            .map_err(|_| "launch state lock was poisoned".to_owned())?;
        let stored = self.read_batch(id)?;
        if stored.owner != owner {
            return Err("job batch does not exist".into());
        }
        remove_file_durable(&self.root.join("launch-batches").join(format!("{id}.json")))
            .map_err(|error| format!("discard job batch: {error}"))
    }

    pub fn batch_record(
        &self,
        owner: &str,
        id: &str,
    ) -> Result<(String, u32, JobBatchSubmissionResult), String> {
        let stored = self.read_batch(id)?;
        if stored.owner != owner {
            return Err("job batch does not exist".into());
        }
        if stored.admission != BatchAdmissionState::Committed {
            return Err("job batch admission is incomplete".into());
        }
        Ok((
            stored.definition_id,
            stored.definition_version,
            stored.result,
        ))
    }

    /// Fold a batch from the in-memory job projection. This never opens child manifests, logs or
    /// progress streams, so polling a batch is O(children) over cheap lifecycle summaries.
    pub fn batch_summary(&self, owner: &str, id: &str) -> Result<JobBatchSummary, String> {
        let stored = self.read_batch(id)?;
        if stored.owner != owner {
            return Err("job batch does not exist".into());
        }
        if stored.admission != BatchAdmissionState::Committed {
            return Err("job batch admission is incomplete".into());
        }
        let jobs = self.lock()?;
        let mut queued = 0_u32;
        let mut running = 0_u32;
        let mut succeeded = 0_u32;
        let mut failed = 0_u32;
        let mut cancelled = 0_u32;
        let mut cancelling = false;
        for child in &stored.result.jobs {
            let state = jobs
                .get(&child.job_id.0)
                .ok_or_else(|| format!("batch child {} does not exist", child.job_id.0))?
                .summary
                .state;
            match state {
                JobLifecycleState::Accepted => queued += 1,
                JobLifecycleState::Starting
                | JobLifecycleState::Running
                | JobLifecycleState::Paused
                | JobLifecycleState::AwaitingReview
                | JobLifecycleState::Cleaning => running += 1,
                JobLifecycleState::Cancelling => {
                    running += 1;
                    cancelling = true;
                }
                JobLifecycleState::Succeeded => succeeded += 1,
                JobLifecycleState::Cancelled => cancelled += 1,
                JobLifecycleState::Failed
                | JobLifecycleState::Lost
                | JobLifecycleState::CleanupFailed => failed += 1,
            }
        }
        let total = stored.result.jobs.len().try_into().unwrap_or(u32::MAX);
        let state = if cancelling {
            JobBatchState::Cancelling
        } else if succeeded == total {
            JobBatchState::Succeeded
        } else if cancelled == total {
            JobBatchState::Cancelled
        } else if failed == total {
            JobBatchState::Failed
        } else if succeeded + failed + cancelled == total {
            JobBatchState::PartialFailure
        } else if running > 0 {
            JobBatchState::Running
        } else {
            JobBatchState::Accepted
        };
        Ok(JobBatchSummary {
            batch_id: stored.result.batch_id,
            definition_id: JobDefinitionId(stored.definition_id),
            definition_version: JobDefinitionVersion(stored.definition_version),
            mode: stored.result.mode,
            state,
            total,
            queued,
            running,
            succeeded,
            failed,
            cancelled,
        })
    }

    fn read_batch(&self, id: &str) -> Result<PersistedJobBatch, String> {
        validate_store_id(id)?;
        let path = self.root.join("launch-batches").join(format!("{id}.json"));
        let bytes = fs::read(&path).map_err(|_| "job batch does not exist".to_owned())?;
        serde_json::from_slice(&bytes).map_err(|error| format!("decode job batch: {error}"))
    }

    fn write_launch_draft(&self, owner: &str, draft: &JobLaunchDraft) -> Result<(), String> {
        let directory = self.root.join("launch-drafts");
        fs::create_dir_all(&directory)
            .map_err(|error| format!("create launch draft directory: {error}"))?;
        let path = self.launch_draft_path(&draft.id.0)?;
        write_json_atomic(
            &path,
            &PersistedLaunchDraft {
                owner: owner.to_owned(),
                draft: draft.clone(),
            },
        )
    }

    fn read_launch_draft(&self, id: &str) -> Result<PersistedLaunchDraft, String> {
        let path = self.launch_draft_path(id)?;
        let bytes = fs::read(&path).map_err(|_| "launch draft does not exist".to_owned())?;
        serde_json::from_slice(&bytes).map_err(|error| format!("decode launch draft: {error}"))
    }

    fn launch_draft_path(&self, id: &str) -> Result<PathBuf, String> {
        validate_store_id(id)?;
        Ok(self.root.join("launch-drafts").join(format!("{id}.json")))
    }

    pub fn model_registry_root(&self) -> PathBuf {
        self.model_registry_root.as_ref().clone()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<u64> {
        self.notifications.subscribe()
    }

    pub fn subscribe_projection(&self) -> broadcast::Receiver<JobProjectionEvent> {
        self.projection_events.subscribe()
    }

    pub fn job_projection(&self) -> Result<JobProjectionEvent, String> {
        let jobs = self.lock()?;
        let mut upserts = jobs
            .values()
            .map(|job| self.projected_summary(job.summary.clone()))
            .collect::<Vec<_>>();
        drop(jobs);
        upserts.sort_by_key(|job| std::cmp::Reverse(job.submitted_at_ms));
        Ok(JobProjectionEvent {
            revision: self.notification_revision(),
            upserts,
            removals: Vec::new(),
        })
    }

    pub fn subscribe_publications(&self) -> broadcast::Receiver<DatasetPublication> {
        self.publications.subscribe()
    }

    pub fn pending_publications(&self) -> Vec<DatasetPublication> {
        let Ok(jobs) = self.lock() else {
            return Vec::new();
        };
        jobs.keys()
            .filter_map(|id| read_json(&self.root.join(id).join("publication.json")).ok())
            .collect()
    }

    /// The catalog calls this only after the immutable snapshot containing the output is visible.
    pub fn acknowledge_publication(&self, publication_id: &str) -> Result<(), String> {
        validate_store_id(publication_id)?;
        let directory = self.root.join(publication_id);
        let intent: DatasetPublication = read_json(&directory.join("publication.json"))?;
        if intent.publication_id != publication_id || intent.job_id != publication_id {
            return Err("publication acknowledgement identity mismatch".into());
        }
        let resolved: ResolvedJobInput = read_json(&directory.join("launch/input.json"))?;
        let mut jobs = self.lock()?;
        let job = jobs
            .get_mut(publication_id)
            .ok_or("publication job disappeared")?;
        if job.summary.state == JobLifecycleState::Succeeded {
            drop(jobs);
            let _ = remove_file_durable(&directory.join("publication.json"));
            return Ok(());
        }
        if job.summary.progress.phase != "publishing" {
            return Err("job is not awaiting catalog publication".into());
        }
        job.summary.state = JobStateMachine::apply(job.summary.state, JobEvent::Succeeded)
            .map_err(str::to_owned)?;
        job.summary.finished_at_ms = Some(now_ms());
        job.summary.progress = JobProgress {
            phase: "complete".into(),
            completed: 1,
            total: 1,
            message: "Published output is visible in the catalog".into(),
        };
        persist_summary(&self.root, &job.summary)?;
        drop(jobs);
        if let Some(output) = resolved.separate_output {
            if output.backup_root.exists() {
                fs::remove_dir_all(&output.backup_root).map_err(|error| {
                    format!(
                        "remove published output backup {}: {error}",
                        output.backup_root.display()
                    )
                })?;
            }
        }
        append_lifecycle_transition(
            &directory.join("lifecycle.jsonl"),
            JobLifecycleState::Succeeded,
            Some("complete"),
            Some("Published output is visible in the catalog"),
            None,
        )?;
        remove_file_durable(&directory.join("publication.json"))
            .map_err(|error| format!("remove acknowledged publication intent: {error}"))?;
        self.release_output_reservation(publication_id);
        self.notify();
        Ok(())
    }

    fn persist_publication_intent(
        &self,
        id: &str,
        output: &ResolvedSeparateOutput,
    ) -> Result<DatasetPublication, String> {
        let publication = DatasetPublication {
            publication_id: id.to_owned(),
            job_id: id.to_owned(),
            dataset_name: output.dataset_name.clone(),
            root: output.destination_root.clone(),
        };
        write_json_atomic(&self.root.join(id).join("publication.json"), &publication)?;
        Ok(publication)
    }

    fn notify_publication(&self, publication: DatasetPublication) {
        let _ = self.publications.send(publication);
    }

    pub fn notification_revision(&self) -> u64 {
        self.notification_revision.load(Ordering::Acquire)
    }

    pub fn has_active_jobs(&self) -> bool {
        self.lock().is_ok_and(|jobs| {
            jobs.values().any(|job| {
                matches!(
                    job.summary.state,
                    JobLifecycleState::Accepted
                        | JobLifecycleState::Starting
                        | JobLifecycleState::Running
                        | JobLifecycleState::Paused
                        | JobLifecycleState::Cancelling
                        | JobLifecycleState::Cleaning
                )
            })
        })
    }

    fn notify(&self) {
        let revision = self.notification_revision.fetch_add(1, Ordering::AcqRel) + 1;
        let _ = self.notifications.send(revision);
        let Ok(current) = self.lock().map(|jobs| {
            jobs.iter()
                .map(|(id, job)| (id.clone(), self.projected_summary(job.summary.clone())))
                .collect::<HashMap<_, _>>()
        }) else {
            return;
        };
        let Ok(mut previous) = self.projection_snapshot.lock() else {
            return;
        };
        let mut upserts = current
            .iter()
            .filter(|(id, summary)| previous.get(*id) != Some(*summary))
            .map(|(_, summary)| summary.clone())
            .collect::<Vec<_>>();
        upserts.sort_by_key(|summary| std::cmp::Reverse(summary.submitted_at_ms));
        let mut removals = previous
            .keys()
            .filter(|id| !current.contains_key(*id))
            .cloned()
            .map(JobId)
            .collect::<Vec<_>>();
        removals.sort_by(|left, right| left.0.cmp(&right.0));
        *previous = current;
        let _ = self.projection_events.send(JobProjectionEvent {
            revision,
            upserts,
            removals,
        });
    }

    pub fn definitions(&self) -> Vec<JobDefinitionSummary> {
        self.definitions_cache
            .get_or_init(|| self.compute_definitions())
            .clone()
    }

    fn typed_definition<D: TypedJobDefinition>(
        &self,
        descriptor: JobDefinitionDescriptor,
    ) -> JobDefinitionSummary {
        debug_assert_eq!(D::KIND, descriptor.kind);
        debug_assert_eq!(D::VERSION, descriptor.version);
        JobDefinitionSummary {
            id: D::KIND.id().into(),
            version: D::VERSION,
            name: descriptor.name.into(),
            description: descriptor.description.into(),
            payload_schema: payload_schema::<D::Payload>(),
            profile: self.resources_for(descriptor),
            supports_pause: descriptor.supports_pause,
            artifact: self.artifact_for(descriptor).ok(),
        }
    }

    fn compute_definitions(&self) -> Vec<JobDefinitionSummary> {
        BuiltinJobDefinition::ALL
            .into_iter()
            .map(JobDefinitionDescriptor::for_kind)
            .filter(|descriptor| self.definition_available(*descriptor))
            .map(|descriptor| self.definition_summary(descriptor))
            .collect()
    }

    fn definition_available(&self, descriptor: JobDefinitionDescriptor) -> bool {
        match descriptor.availability {
            JobAvailability::Always => true,
            JobAvailability::BeadExecutable => self.bead_executable.is_some(),
            JobAvailability::RegistrationExecutable => self.registration_executable.is_some(),
            JobAvailability::SamAutomatic => self.sam_checkpoint.is_some(),
            JobAvailability::SamTraining => {
                self.sam_checkpoint.is_some()
                    || self.sam2_small_checkpoint.is_some()
                    || self.sam2_base_plus_checkpoint.is_some()
                    || self.sam2_large_checkpoint.is_some()
                    || self.sam1_checkpoint.is_some()
            }
            JobAvailability::Cellpose => self.cellpose.is_some(),
            JobAvailability::Stardist => self.stardist.is_some(),
            JobAvailability::LegacyOnly => false,
        }
    }

    fn definition_summary(&self, descriptor: JobDefinitionDescriptor) -> JobDefinitionSummary {
        match descriptor.kind {
            BuiltinJobDefinition::InspectDataset => {
                self.typed_definition::<InspectDatasetJob>(descriptor)
            }
            BuiltinJobDefinition::InspectDatasetProcess => {
                self.typed_definition::<InspectDatasetProcessJob>(descriptor)
            }
            BuiltinJobDefinition::ConvertOmeZarr => {
                self.typed_definition::<ConvertOmeZarrJob>(descriptor)
            }
            BuiltinJobDefinition::MeasureLabels => {
                self.typed_definition::<MeasureLabelsJob>(descriptor)
            }
            BuiltinJobDefinition::BuildCollection => {
                self.typed_definition::<BuildCollectionJob>(descriptor)
            }
            BuiltinJobDefinition::RenderMovie => {
                self.typed_definition::<RenderMovieJob>(descriptor)
            }
            BuiltinJobDefinition::BeadLayerDistance => {
                self.typed_definition::<BeadLayerDistanceJob>(descriptor)
            }
            BuiltinJobDefinition::RegisterMerge => {
                self.typed_definition::<RegisterMergeJob>(descriptor)
            }
            BuiltinJobDefinition::BuildPyramid => {
                self.typed_definition::<BuildPyramidJob>(descriptor)
            }
            BuiltinJobDefinition::SamWholeImage => {
                self.typed_definition::<SamWholeImageJob>(descriptor)
            }
            BuiltinJobDefinition::TrainSamDecoder => {
                self.typed_definition::<TrainSamDecoderJob>(descriptor)
            }
            BuiltinJobDefinition::LegacyTrainSam2Decoder => {
                self.typed_definition::<LegacyTrainSam2DecoderJob>(descriptor)
            }
            BuiltinJobDefinition::Cellpose => self.typed_definition::<CellposeJob>(descriptor),
            BuiltinJobDefinition::Stardist => self.typed_definition::<StardistJob>(descriptor),
        }
    }

    fn resources_for(&self, descriptor: JobDefinitionDescriptor) -> JobResources {
        let mut resources = self.profile.clone();
        match descriptor.resources {
            JobResourcePolicy::Default => {}
            JobResourcePolicy::EmbeddedShort => {
                resources.backend = "embeddedLocal".into();
                resources.profile_id = "embedded-short".into();
                resources.gpus_per_node = 0;
                resources.gpu_kind = None;
            }
            JobResourcePolicy::BeadCpu => {
                resources.profile_id = "bead-layer-cpu".into();
                resources.gpus_per_node = 0;
                resources.gpu_kind = None;
            }
        }
        resources
    }

    async fn acquire_local_resources(
        &self,
        resources: &JobResources,
    ) -> Result<(OwnedSemaphorePermit, OwnedSemaphorePermit), String> {
        let memory = memory_permits(resources.maximum_memory_per_node)?;
        let memory_permit = self
            .local_memory
            .clone()
            .acquire_many_owned(memory)
            .await
            .map_err(|_| "local memory admission is closed".to_owned())?;
        let gpu_permit = self
            .local_gpus
            .clone()
            .acquire_many_owned(resources.gpus_per_node)
            .await
            .map_err(|_| "local GPU admission is closed".to_owned())?;
        Ok((memory_permit, gpu_permit))
    }

    fn artifact_for(&self, descriptor: JobDefinitionDescriptor) -> Result<JobArtifact, String> {
        match descriptor.execution {
            JobExecutionClass::Embedded => Ok(self.server_artifact.clone()),
            JobExecutionClass::Batch => self.backend.artifact(),
        }
    }

    fn implementation_artifact_for_definition(
        &self,
        descriptor: JobDefinitionDescriptor,
    ) -> Result<Option<JobArtifact>, String> {
        match descriptor.implementation {
            JobImplementationPolicy::Bead => Ok(self.bead_artifact.clone()),
            JobImplementationPolicy::Cellpose => self
                .cellpose
                .as_ref()
                .map(|config| executable_artifact(&config.executable))
                .transpose(),
            JobImplementationPolicy::Stardist => self
                .stardist
                .as_ref()
                .map(|config| executable_artifact(&config.executable))
                .transpose(),
            JobImplementationPolicy::Registration => self
                .registration_executable
                .as_ref()
                .map(|path| executable_artifact(path))
                .transpose(),
            JobImplementationPolicy::None => Ok(None),
        }
    }

    fn model_artifacts_for_definition(
        &self,
        descriptor: JobDefinitionDescriptor,
        payload: &serde_json::Value,
    ) -> Result<(Option<JobArtifact>, Option<JobArtifact>), String> {
        let kind = descriptor.kind;
        if kind == BuiltinJobDefinition::SamWholeImage {
            return self
                .sam_checkpoint
                .as_deref()
                .map(|checkpoint| model_artifact(checkpoint).map(|artifact| (Some(artifact), None)))
                .unwrap_or(Ok((None, None)));
        }
        if matches!(
            kind,
            BuiltinJobDefinition::TrainSamDecoder | BuiltinJobDefinition::LegacyTrainSam2Decoder
        ) {
            let family = payload
                .get("baseModelFamily")
                .and_then(serde_json::Value::as_str)
                .ok_or("training payload has no trusted base model family")?;
            let checkpoint = match family {
                "sam1-vit" => self.sam1_checkpoint.as_deref(),
                "sam2.1-hiera" => self.sam_checkpoint.as_deref(),
                "sam2.1-hiera-small" => self.sam2_small_checkpoint.as_deref(),
                "sam2.1-hiera-base-plus" => self.sam2_base_plus_checkpoint.as_deref(),
                "sam2.1-hiera-large" => self.sam2_large_checkpoint.as_deref(),
                _ => None,
            };
            return checkpoint
                .map(|path| model_artifact(path).map(|artifact| (Some(artifact), None)))
                .unwrap_or_else(|| {
                    Err(format!(
                        "no checkpoint configured for model family {family}"
                    ))
                });
        }
        let config = match kind {
            BuiltinJobDefinition::Cellpose => self.cellpose.as_deref(),
            BuiltinJobDefinition::Stardist => self.stardist.as_deref(),
            _ => None,
        };
        let Some(config) = config else {
            return Ok((None, None));
        };
        Ok((
            Some(model_artifact(&config.model)?),
            config.weights.as_deref().map(model_artifact).transpose()?,
        ))
    }

    fn backend_for_handle(&self, handle: &BackendHandle) -> Result<Arc<dyn BatchBackend>, String> {
        match handle {
            BackendHandle::LocalProcess(_) => Ok(self.local_backend.clone()),
            BackendHandle::Slurm(_) if self.backend.id() == "slurm" => Ok(self.backend.clone()),
            BackendHandle::Slurm(_) => {
                Err("this server restart has no matching SLURM backend configured".into())
            }
        }
    }

    pub fn list(&self) -> Result<Vec<JobSummary>, String> {
        let mut store = self.lock()?;
        let mut jobs = Vec::with_capacity(store.len());
        for job in store.values_mut() {
            if let Ok(mut monitor) = job.monitor.lock() {
                let _ = monitor.poll();
                job.summary.last_heartbeat_at_ms = monitor.last_heartbeat_at_ms;
            }
            jobs.push(self.projected_summary(job.summary.clone()));
        }
        jobs.sort_by_key(|job| std::cmp::Reverse(job.submitted_at_ms));
        Ok(jobs)
    }

    pub fn detail(&self, id: &str) -> Result<JobDetail, String> {
        let job = self
            .lock()?
            .get(id)
            .cloned()
            .ok_or_else(|| "job does not exist".to_owned())?;
        let directory = self.root.join(id);
        let result_path = directory.join("result.json");
        let result = result_path
            .is_file()
            .then(|| {
                read_json(&result_path)
                    .and_then(|value| decode_legacy_result(&job.manifest.definition_id, value))
            })
            .transpose()?;
        let viewer_links = viewer_links(&job.summary, result.as_ref());
        Ok(JobDetail {
            summary: self.projected_summary(job.summary),
            manifest: job.manifest,
            result,
            // Diagnostics have dedicated paged endpoints. Keeping them out of ordinary detail
            // makes selection cheap and ensures collapsed browser panels are genuinely lazy.
            lifecycle: Vec::new(),
            stdout: String::new(),
            stderr: String::new(),
            cleanup: directory
                .join("cleanup/status.json")
                .is_file()
                .then(|| read_json(&directory.join("cleanup/status.json")))
                .transpose()?,
            viewer_links,
        })
    }

    pub fn progress(&self, id: &str) -> Result<Option<JobRunProgress>, String> {
        let monitor = self
            .lock()?
            .get(id)
            .map(|job| job.monitor.clone())
            .ok_or_else(|| "job does not exist".to_owned())?;
        let mut monitor = monitor
            .lock()
            .map_err(|_| "job progress monitor lock was poisoned".to_owned())?;
        monitor.poll()?;
        let offset = monitor.tail.offset();
        let corrupt_lines = monitor.tail.corrupt_lines();
        Ok(monitor.fold.progress().map(|progress| JobRunProgress {
            stream_offset: offset,
            corrupt_lines,
            percent: progress.percent,
            elapsed_ms: progress.elapsed_ms,
            eta_ms: progress.eta_ms,
            outcome: progress.outcome.map(|outcome| format!("{outcome:?}")),
            events_dropped: progress.events_dropped,
            detail_complete: progress.detail_complete,
            phases: progress
                .phases
                .into_iter()
                .map(|phase| JobPhaseProgress {
                    phase: phase.phase,
                    admitted: phase.admitted,
                    completed: phase.done,
                    total: phase.total,
                    percent: phase.percent,
                    tiles: phase
                        .tiles
                        .into_iter()
                        .map(|tile| JobProgressTile {
                            index: tile.index,
                            state: match tile.state {
                                blockflow_progress::TileState::Pending => JobTileState::Pending,
                                blockflow_progress::TileState::Running => JobTileState::Running,
                                blockflow_progress::TileState::Computed => JobTileState::Computed,
                                blockflow_progress::TileState::ShortCircuited => {
                                    JobTileState::ShortCircuited
                                }
                            },
                            operations: tile.ops,
                        })
                        .collect(),
                })
                .collect(),
        }))
    }

    pub fn events(&self, id: &str, since: u64, limit: usize) -> Result<JobEventPage, String> {
        let monitor = self
            .lock()?
            .get(id)
            .map(|job| job.monitor.clone())
            .ok_or_else(|| "job does not exist".to_owned())?;
        let mut monitor = monitor
            .lock()
            .map_err(|_| "job progress monitor lock was poisoned".to_owned())?;
        monitor.poll()?;
        let events = monitor
            .events
            .iter()
            .filter(|(sequence, _)| *sequence >= since)
            .take(limit.clamp(1, 1_000))
            .cloned()
            .collect::<Vec<_>>();
        let next_sequence = events
            .last()
            .map_or(since, |(sequence, _)| sequence.saturating_add(1));
        Ok(JobEventPage {
            events: events
                .into_iter()
                .map(|(sequence, event)| SequencedJobExecutionEvent { sequence, event })
                .collect(),
            next_sequence,
        })
    }

    pub fn log(
        &self,
        id: &str,
        stream: &str,
        offset: u64,
        limit: usize,
    ) -> Result<JobLogSlice, String> {
        if !self.lock()?.contains_key(id) {
            return Err("job does not exist".into());
        }
        let filename = match stream {
            "stdout" => "stdout.log",
            "stderr" => "stderr.log",
            _ => return Err("unknown job log stream".into()),
        };
        read_log_slice(
            &self.root.join(id).join(filename),
            offset,
            limit.clamp(1, 1024 * 1024),
        )
    }

    pub fn artifact_path(&self, id: &str, name: &str) -> Result<PathBuf, String> {
        if !self.lock()?.contains_key(id) {
            return Err("job does not exist".into());
        }
        let relative = Path::new(name);
        if name.is_empty()
            || relative.components().count() != 1
            || !matches!(relative.components().next(), Some(Component::Normal(_)))
        {
            return Err("invalid job artifact name".into());
        }
        let path = self.root.join(id).join("artifacts").join(relative);
        if !path.is_file() {
            return Err("job artifact does not exist".into());
        }
        Ok(path)
    }

    /// Perform the durable store's validation and output admission checks without creating a
    /// job. Batch submission uses this for every child before it admits the first child.
    pub fn preflight_submission(
        &self,
        request: &JobSubmission,
        input_root: &Path,
    ) -> Result<(), String> {
        definition_descriptor(&request.definition_id)?.validate_payload(request.payload.clone())?;
        self.definitions()
            .into_iter()
            .find(|definition| definition.id == request.definition_id)
            .ok_or_else(|| format!("unknown job definition {}", request.definition_id))?;
        self.resolve_separate_output(
            definition_descriptor(&request.definition_id)?,
            &request.output,
            "batch-preflight",
            input_root,
        )?;
        Ok(())
    }

    pub fn submit(
        &self,
        request: JobSubmission,
        input_root: PathBuf,
        feature_root: PathBuf,
        additional_input_roots: Vec<PathBuf>,
        additional_inputs: Vec<PinnedDatasetInput>,
        movie_annotations: Option<Vec<crate::annotation_store::AnnotationLayer>>,
        submitter: String,
        retry_of: Option<String>,
    ) -> Result<JobSummary, String> {
        self.submit_internal(
            request,
            input_root,
            feature_root,
            additional_input_roots,
            additional_inputs,
            movie_annotations,
            submitter,
            retry_of,
            true,
            None,
        )
    }

    pub fn submit_deferred(
        &self,
        request: JobSubmission,
        input_root: PathBuf,
        feature_root: PathBuf,
        additional_input_roots: Vec<PathBuf>,
        additional_inputs: Vec<PinnedDatasetInput>,
        movie_annotations: Option<Vec<crate::annotation_store::AnnotationLayer>>,
        submitter: String,
        retry_of: Option<String>,
    ) -> Result<JobSummary, String> {
        self.submit_internal(
            request,
            input_root,
            feature_root,
            additional_input_roots,
            additional_inputs,
            movie_annotations,
            submitter,
            retry_of,
            false,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn submit_deferred_for_batch(
        &self,
        request: JobSubmission,
        input_root: PathBuf,
        feature_root: PathBuf,
        additional_input_roots: Vec<PathBuf>,
        additional_inputs: Vec<PinnedDatasetInput>,
        movie_annotations: Option<Vec<crate::annotation_store::AnnotationLayer>>,
        submitter: String,
        retry_of: Option<String>,
        reserved_job_id: String,
    ) -> Result<JobSummary, String> {
        validate_store_id(&reserved_job_id)?;
        self.submit_internal(
            request,
            input_root,
            feature_root,
            additional_input_roots,
            additional_inputs,
            movie_annotations,
            submitter,
            retry_of,
            false,
            Some(reserved_job_id),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn submit_internal(
        &self,
        request: JobSubmission,
        input_root: PathBuf,
        feature_root: PathBuf,
        additional_input_roots: Vec<PathBuf>,
        additional_inputs: Vec<PinnedDatasetInput>,
        movie_annotations: Option<Vec<crate::annotation_store::AnnotationLayer>>,
        submitter: String,
        retry_of: Option<String>,
        launch: bool,
        reserved_job_id: Option<String>,
    ) -> Result<JobSummary, String> {
        let descriptor = definition_descriptor(&request.definition_id)?;
        let payload = descriptor.validate_payload(request.payload)?;
        let definition = self
            .definitions()
            .into_iter()
            .find(|definition| definition.id == request.definition_id)
            .ok_or_else(|| format!("unknown job definition {}", request.definition_id))?;
        let monitor_definition = definition.id.clone();
        let id = reserved_job_id.unwrap_or_else(|| Uuid::new_v4().to_string());
        if self.root.join(&id).exists() {
            return Err(format!("job {id} already exists"));
        }
        let additional_input_locations = additional_input_roots.clone();
        let resolved_input = ResolvedJobInput {
            input_root: input_root.clone(),
            feature_root,
            additional_input_roots,
            movie_annotations,
            separate_output: self.resolve_separate_output(
                descriptor,
                &request.output,
                &id,
                &input_root,
            )?,
        };
        let output_reservation =
            self.reserve_output(&id, resolved_input.separate_output.as_ref())?;
        let submitted_at_ms = now_ms();
        let resources = self.resources_for(descriptor);
        let backend = resources.backend.clone();
        let artifact = self.artifact_for(descriptor)?;
        let implementation_artifact = self.implementation_artifact_for_definition(descriptor)?;
        let (model_artifact, weights_artifact) =
            self.model_artifacts_for_definition(descriptor, &payload)?;
        let mut inputs = if descriptor.kind == BuiltinJobDefinition::ConvertOmeZarr {
            Vec::new()
        } else {
            let expected_version = request
                .input_dataset_version
                .ok_or("job submission has no pinned input dataset version")?
                .try_into()
                .map_err(str::to_owned)?;
            vec![PinnedDatasetInput {
                dataset_id: request.input_dataset.clone(),
                expected_version,
                locator: PinnedDatasetLocator {
                    image_root: input_root.clone(),
                    feature_root: resolved_input.feature_root.clone(),
                },
                source_revision: format!("publication:{}", expected_version.get()),
                access: descriptor.access_for(&request.output),
            }]
        };
        inputs.extend(
            additional_inputs
                .into_iter()
                .enumerate()
                .map(|(index, mut input)| {
                    let root = additional_input_locations
                        .get(index)
                        .cloned()
                        .unwrap_or_default();
                    input.locator = PinnedDatasetLocator {
                        image_root: root.clone(),
                        feature_root: root,
                    };
                    input.source_revision = format!("publication:{}", input.expected_version.get());
                    input
                }),
        );
        let manifest = JobManifest {
            schema_version: MANIFEST_SCHEMA_VERSION,
            id: id.clone(),
            definition_id: definition.id.clone(),
            definition_version: definition.version,
            input_dataset: request.input_dataset.clone(),
            input_dataset_version: inputs.first().map(|input| input.expected_version),
            inputs,
            submitted_at_ms,
            submitter: submitter.clone(),
            backend: backend.clone(),
            payload_schema: format!("{}@{}", definition.id, definition.version),
            payload_version: 1,
            payload,
            output: request.output.clone(),
            resources: resources.clone(),
            artifact: Some(artifact),
            implementation_artifact,
            model_artifact,
            weights_artifact,
            retry_of: retry_of.clone(),
        };
        let summary = JobSummary {
            id: id.clone(),
            display_name: format!("{} — {}", definition.name, request.input_dataset),
            definition_id: definition.id,
            definition_version: definition.version,
            input_dataset: request.input_dataset,
            output: request.output,
            backend,
            state: JobLifecycleState::Accepted,
            submitted_at_ms,
            started_at_ms: None,
            finished_at_ms: None,
            last_heartbeat_at_ms: None,
            submitter,
            progress: JobProgress {
                phase: "accepted".into(),
                completed: 0,
                total: 1,
                message: "Waiting to start".into(),
            },
            resources,
            retry_of,
            error: None,
            capabilities: JobLifecycleState::Accepted.capabilities(descriptor.supports_pause),
        };
        if manifest.backend != "embeddedLocal" {
            self.backend.validate(&manifest)?;
        }
        let directory = self.root.join(&id);
        fs::create_dir_all(directory.join("progress"))
            .map_err(|error| format!("create job {}: {error}", directory.display()))?;
        fs::create_dir_all(directory.join("launch"))
            .map_err(|error| format!("create launch directory {}: {error}", directory.display()))?;
        fs::create_dir_all(directory.join("cleanup")).map_err(|error| {
            format!("create cleanup directory {}: {error}", directory.display())
        })?;
        write_json_atomic(&directory.join("launch/input.json"), &resolved_input)?;
        write_json_atomic(&directory.join("manifest.json"), &manifest)?;
        write_json_atomic(
            &directory.join("cleanup/ownership.json"),
            &descriptor.owned_artifacts(&manifest)?,
        )?;
        write_json_atomic(&directory.join("status.json"), &summary)?;
        append_lifecycle_transition(
            &directory.join("lifecycle.jsonl"),
            JobLifecycleState::Accepted,
            None,
            None,
            Some(&manifest.submitter),
        )?;
        fs::write(directory.join("stdout.log"), b"")
            .map_err(|error| format!("create stdout log: {error}"))?;
        fs::write(directory.join("stderr.log"), b"")
            .map_err(|error| format!("create stderr log: {error}"))?;

        let cancel = Arc::new(AtomicBool::new(false));
        self.lock()?.insert(
            id.clone(),
            StoredJob {
                manifest,
                summary: summary.clone(),
                cancel,
                monitor: Arc::new(Mutex::new(JobMonitor::new(
                    directory.join("progress/blockflow.jsonl"),
                    &monitor_definition,
                ))),
            },
        );
        output_reservation.commit();
        if launch {
            let store = self.clone();
            tokio::spawn(async move { store.run_job(id, resolved_input).await });
        }
        self.notify();
        Ok(summary)
    }

    pub fn launch_deferred(&self, id: &str) -> Result<(), String> {
        let input = read_json::<ResolvedJobInput>(&self.root.join(id).join("launch/input.json"))?;
        let state = self
            .lock()?
            .get(id)
            .map(|job| job.summary.state)
            .ok_or("job disappeared")?;
        if state != JobLifecycleState::Accepted {
            return Err("only an accepted job can be launched".into());
        }
        let store = self.clone();
        let id = id.to_owned();
        tokio::spawn(async move { store.run_job(id, input).await });
        Ok(())
    }

    pub fn discard_deferred(&self, ids: &[String]) {
        let mut removed = false;
        if let Ok(mut jobs) = self.lock() {
            for id in ids {
                if jobs
                    .get(id)
                    .is_some_and(|job| job.summary.state == JobLifecycleState::Accepted)
                {
                    jobs.remove(id);
                    let _ = fs::remove_dir_all(self.root.join(id));
                    removed = true;
                    self.release_output_reservation(id);
                }
            }
        }
        if removed {
            let _ = sync_directory(&self.root);
        }
        self.notify();
    }

    fn resolve_separate_output(
        &self,
        descriptor: JobDefinitionDescriptor,
        target: &JobOutputTarget,
        job_id: &str,
        input_root: &Path,
    ) -> Result<Option<ResolvedSeparateOutput>, String> {
        let JobOutputTarget::SeparateDataset {
            configured_root_id,
            relative_name,
            conflict_policy,
        } = target
        else {
            return Ok(None);
        };
        if matches!(
            descriptor.kind,
            BuiltinJobDefinition::InspectDataset
                | BuiltinJobDefinition::InspectDatasetProcess
                | BuiltinJobDefinition::RenderMovie
        ) {
            return Err("dataset inspection does not publish a dataset output".into());
        }
        let configured_root = self.output_roots.get(configured_root_id).ok_or_else(|| {
            format!("job output root {configured_root_id:?} is not configured on this server")
        })?;
        let relative = Path::new(relative_name);
        if relative_name.is_empty()
            || relative.is_absolute()
            || relative
                .components()
                .any(|component| !matches!(component, Component::Normal(_)))
        {
            return Err("separate output name must be a non-empty relative path".into());
        }
        let leaf = relative
            .file_name()
            .and_then(|value| value.to_str())
            .ok_or("separate output name must end in valid UTF-8")?;
        let valid_suffix = if descriptor.kind == BuiltinJobDefinition::BuildCollection {
            leaf.ends_with(".rozt-analysis")
        } else {
            leaf.ends_with(".zarr")
        };
        if !valid_suffix {
            return Err(
                if descriptor.kind == BuiltinJobDefinition::BuildCollection {
                    "analysis output name must end in .rozt-analysis".into()
                } else {
                    "separate output name must end in .zarr or .ome.zarr".into()
                },
            );
        }
        let destination_root = configured_root.path.join(relative);
        if destination_root.starts_with(input_root) || input_root.starts_with(&destination_root) {
            return Err(
                "separate output must not contain or be contained by its input dataset".into(),
            );
        }
        if *conflict_policy == JobOutputConflictPolicy::Fail && destination_root.exists() {
            return Err(format!(
                "separate output already exists: {configured_root_id}/{relative_name}"
            ));
        }
        let parent = destination_root
            .parent()
            .ok_or("separate output has no parent directory")?;
        let staging_root = parent.join(format!(".{leaf}.rozt-{job_id}.partial"));
        let backup_root = parent.join(format!(".{leaf}.rozt-{job_id}.backup"));
        validate_output_paths(
            configured_root,
            parent,
            [&destination_root, &staging_root, &backup_root],
            false,
        )?;
        if staging_root.exists() || backup_root.exists() {
            return Err("separate output staging for this job already exists".into());
        }
        Ok(Some(ResolvedSeparateOutput {
            configured_root_id: configured_root_id.clone(),
            staging_root,
            destination_root,
            backup_root,
            // Dataset discovery names datasets relative to each configured root. Keep job links
            // under that same identity rule so a freshly published output opens immediately.
            dataset_name: stable_output_dataset_name(relative_name),
            conflict_policy: *conflict_policy,
        }))
    }

    fn reserve_output(
        &self,
        job_id: &str,
        output: Option<&ResolvedSeparateOutput>,
    ) -> Result<OutputReservationGuard, String> {
        let path = output.map(|output| output.destination_root.clone());
        let mut already_reserved = false;
        if let Some(path) = &path {
            let mut reservations = self
                .output_reservations
                .lock()
                .map_err(|_| "output reservation lock was poisoned".to_owned())?;
            if let Some(owner) = reservations.get(path) {
                if owner != job_id {
                    return Err(format!(
                        "output {} is already reserved by job {owner}",
                        path.display()
                    ));
                }
                already_reserved = true;
            } else {
                reservations.insert(path.clone(), job_id.to_owned());
            }
        }
        Ok(OutputReservationGuard {
            reservations: self.output_reservations.clone(),
            path,
            job_id: job_id.to_owned(),
            committed: already_reserved,
        })
    }

    /// Resolve and reserve every separate output under one mutex before any child is persisted.
    /// A later child cannot observe a partially reserved batch.
    pub fn reserve_batch_outputs(
        &self,
        children: &[(String, JobSubmission, PathBuf)],
    ) -> Result<(), String> {
        let mut planned = Vec::new();
        for (job_id, request, input_root) in children {
            let descriptor = definition_descriptor(&request.definition_id)?;
            if let Some(output) =
                self.resolve_separate_output(descriptor, &request.output, job_id, input_root)?
            {
                planned.push((output.destination_root, job_id.clone()));
            }
        }
        planned.sort_by(|left, right| left.0.cmp(&right.0));
        if planned.windows(2).any(|pair| pair[0].0 == pair[1].0) {
            return Err("two batch children resolve to the same output destination".into());
        }
        let mut reservations = self
            .output_reservations
            .lock()
            .map_err(|_| "output reservation lock was poisoned".to_owned())?;
        for (path, _) in &planned {
            if let Some(owner) = reservations.get(path) {
                return Err(format!(
                    "output {} is already reserved by job {owner}",
                    path.display()
                ));
            }
        }
        reservations.extend(planned);
        Ok(())
    }

    pub fn release_batch_output_reservations(&self, ids: &[String]) {
        if let Ok(mut reservations) = self.output_reservations.lock() {
            reservations.retain(|_, owner| !ids.contains(owner));
        }
    }

    fn release_output_reservation(&self, id: &str) {
        if let Ok(mut reservations) = self.output_reservations.lock() {
            reservations.retain(|_, owner| owner != id);
        }
    }

    pub fn cancel(&self, id: &str) -> Result<JobSummary, String> {
        let (summary, prepared_review) = {
            let mut jobs = self.lock()?;
            let job = jobs
                .get_mut(id)
                .ok_or_else(|| "job does not exist".to_owned())?;
            if matches!(
                job.summary.state,
                JobLifecycleState::Cancelling | JobLifecycleState::Cleaning
            ) {
                return Ok(job.summary.clone());
            }
            if job.summary.state == JobLifecycleState::Cancelled {
                return Ok(job.summary.clone());
            }
            if job.summary.state == JobLifecycleState::CleanupFailed {
                return Err("cleanup failed; use Retry cleanup".into());
            }
            if job.summary.state.terminal() {
                return Err(format!(
                    "job is already {}; cancellation cannot replace its terminal outcome",
                    lifecycle_state_name(job.summary.state)
                ));
            }
            let prepared_review = job.summary.state == JobLifecycleState::AwaitingReview;
            job.cancel.store(true, Ordering::Release);
            job.summary.state =
                JobStateMachine::apply(job.summary.state, JobEvent::CancelRequested)
                    .map_err(str::to_owned)?;
            job.summary.progress.phase = "cancelling".into();
            job.summary.progress.message = "Cancellation requested".into();
            persist_summary(&self.root, &job.summary)?;
            (job.summary.clone(), prepared_review)
        };
        if !prepared_review {
            let handle_path = self.root.join(id).join("launch/backend.json");
            if let Ok(handle) = read_backend_handle(&handle_path) {
                if let Err(error) = self
                    .backend_for_handle(&handle)
                    .and_then(|backend| backend.cancel(&handle))
                {
                    // Cancellation intent is already durable. Keep it authoritative and let the
                    // runner/recovery path retry or clean up when the backend exits.
                    append_text(
                        &self.root.join(id).join("stderr.log"),
                        &format!("backend cancellation will be retried: {error}\n"),
                    )?;
                }
            }
        }
        append_lifecycle_transition(
            &self.root.join(id).join("lifecycle.jsonl"),
            JobLifecycleState::Cancelling,
            None,
            Some("Cancellation requested"),
            None,
        )?;
        self.notify();
        if prepared_review {
            self.complete_cancellation(id)?;
            self.lock()?
                .get(id)
                .map(|job| job.summary.clone())
                .ok_or_else(|| "job disappeared".into())
        } else {
            Ok(summary)
        }
    }

    pub fn pause(&self, id: &str) -> Result<JobSummary, String> {
        {
            let jobs = self.lock()?;
            let job = jobs
                .get(id)
                .ok_or_else(|| "job does not exist".to_owned())?;
            if job.summary.state != JobLifecycleState::Running {
                return Err("only a running job can be paused".into());
            }
            if job.manifest.backend == "embeddedLocal" {
                return Err("this job definition does not support pause".into());
            }
        }
        let handle = read_backend_handle(&self.root.join(id).join("launch/backend.json"))?;
        self.backend_for_handle(&handle)?.pause(&handle)?;
        let summary = {
            let mut jobs = self.lock()?;
            let job = jobs
                .get_mut(id)
                .ok_or_else(|| "job does not exist".to_owned())?;
            if job.summary.state != JobLifecycleState::Running {
                let _ = self.backend_for_handle(&handle)?.resume(&handle);
                return Err("job state changed while it was being paused".into());
            }
            job.summary.state = JobStateMachine::apply(job.summary.state, JobEvent::Pause)
                .map_err(str::to_owned)?;
            job.summary.progress.phase = "paused".into();
            job.summary.progress.message =
                "Execution paused; reserved memory and devices are retained".into();
            persist_summary(&self.root, &job.summary)?;
            job.summary.clone()
        };
        append_lifecycle_transition(
            &self.root.join(id).join("lifecycle.jsonl"),
            JobLifecycleState::Paused,
            None,
            Some("Execution paused"),
            None,
        )?;
        self.notify();
        Ok(summary)
    }

    pub fn resume(&self, id: &str) -> Result<JobSummary, String> {
        {
            let jobs = self.lock()?;
            let job = jobs
                .get(id)
                .ok_or_else(|| "job does not exist".to_owned())?;
            if job.summary.state != JobLifecycleState::Paused {
                return Err("only a paused job can be resumed".into());
            }
        }
        let handle = read_backend_handle(&self.root.join(id).join("launch/backend.json"))?;
        self.backend_for_handle(&handle)?.resume(&handle)?;
        let summary = {
            let mut jobs = self.lock()?;
            let job = jobs
                .get_mut(id)
                .ok_or_else(|| "job does not exist".to_owned())?;
            if job.summary.state != JobLifecycleState::Paused {
                return Err("job state changed while it was being resumed".into());
            }
            job.summary.state = JobStateMachine::apply(job.summary.state, JobEvent::Resume)
                .map_err(str::to_owned)?;
            job.summary.progress.phase = "running".into();
            job.summary.progress.message = "Execution resumed".into();
            persist_summary(&self.root, &job.summary)?;
            job.summary.clone()
        };
        append_lifecycle_transition(
            &self.root.join(id).join("lifecycle.jsonl"),
            JobLifecycleState::Running,
            None,
            Some("Execution resumed"),
            None,
        )?;
        self.notify();
        Ok(summary)
    }

    pub fn approve_review(&self, id: &str) -> Result<JobSummary, String> {
        let directory = self.root.join(id);
        let resolved: ResolvedJobInput = read_json(&directory.join("launch/input.json"))?;
        let mut review: SamJobReview = read_json(&directory.join("review/artifacts.json"))?;
        let result_path = directory.join("result.json");
        let mut result: Value = read_json(&result_path)?;
        let working_root = if let Some(output) = &resolved.separate_output {
            if output.staging_root.is_dir() {
                output.staging_root.clone()
            } else if output.destination_root.is_dir() {
                review =
                    rebase_sam_review(&review, &output.staging_root, &output.destination_root)?;
                output.destination_root.clone()
            } else {
                output.staging_root.clone()
            }
        } else {
            resolved.input_root.clone()
        };
        let mut jobs = self.lock()?;
        let job = jobs
            .get_mut(id)
            .ok_or_else(|| "job does not exist".to_owned())?;
        if job.summary.state != JobLifecycleState::AwaitingReview {
            return Err("only a result awaiting review can be approved".into());
        }
        publish_sam_review(&review, &working_root, id)?;
        if let Some(output) = &resolved.separate_output {
            publish_separate_output(self.output_root_for(output)?, output, id)?;
            let object = result
                .as_object_mut()
                .ok_or("job result must be a JSON object")?;
            object.insert(
                "outputDataset".into(),
                Value::String(output.dataset_name.clone()),
            );
            object.insert(
                "outputRootId".into(),
                Value::String(output.configured_root_id.clone()),
            );
        }
        let object = result
            .as_object_mut()
            .ok_or("job result must be a JSON object")?;
        object.insert("reviewRequired".into(), Value::Bool(false));
        object.insert("reviewedAtMs".into(), Value::from(now_ms()));
        write_json_atomic(&result_path, &result)?;
        let awaiting_publication = resolved.separate_output.is_some();
        let publication = resolved
            .separate_output
            .as_ref()
            .map(|output| self.persist_publication_intent(id, output))
            .transpose()?;
        if awaiting_publication {
            job.summary.state =
                JobStateMachine::apply(job.summary.state, JobEvent::PublicationStarted)
                    .map_err(str::to_owned)?;
        } else {
            job.summary.state = JobStateMachine::apply(job.summary.state, JobEvent::Succeeded)
                .map_err(str::to_owned)?;
        }
        job.summary.finished_at_ms = (!awaiting_publication).then(now_ms);
        job.summary.progress = JobProgress {
            phase: if awaiting_publication {
                "publishing"
            } else {
                "complete"
            }
            .into(),
            completed: if awaiting_publication { 0 } else { 1 },
            total: 1,
            message: if awaiting_publication {
                "Reviewed output is ready; publishing it to the dataset catalog".into()
            } else {
                "Reviewed result published".into()
            },
        };
        persist_summary(&self.root, &job.summary)?;
        let summary = job.summary.clone();
        drop(jobs);
        if resolved.separate_output.is_none() {
            let hooks = self.dataset_change_hooks.get().cloned().unwrap_or_default();
            for hook in hooks {
                hook(&summary.input_dataset, &resolved.input_root)?;
            }
        }
        if let Some(publication) = publication {
            self.notify_publication(publication);
        }
        let (lifecycle_state, lifecycle_phase, lifecycle_message) = if awaiting_publication {
            (
                JobLifecycleState::Running,
                "publishing",
                "Reviewed output is ready; publishing it to the dataset catalog",
            )
        } else {
            (
                JobLifecycleState::Succeeded,
                "complete",
                "Reviewed result published",
            )
        };
        append_lifecycle_transition(
            &directory.join("lifecycle.jsonl"),
            lifecycle_state,
            Some(lifecycle_phase),
            Some(lifecycle_message),
            None,
        )?;
        self.notify();
        Ok(summary)
    }

    /// Resolve a running or review-pending job's hidden label without exposing its filesystem path.
    pub fn review_label_staging(&self, id: &str) -> Result<(PathBuf, String), String> {
        let (input_dataset, state, result_name) = {
            let jobs = self.lock()?;
            let job = jobs
                .get(id)
                .ok_or_else(|| "job does not exist".to_owned())?;
            if !matches!(
                job.summary.state,
                JobLifecycleState::Starting
                    | JobLifecycleState::Running
                    | JobLifecycleState::Paused
                    | JobLifecycleState::AwaitingReview
            ) {
                return Err(
                    "only a running, paused, or review-pending result can be previewed".into(),
                );
            }
            if definition_descriptor(&job.manifest.definition_id)?.kind
                != BuiltinJobDefinition::SamWholeImage
            {
                return Err("this job does not produce a SAM label preview".into());
            }
            let payload: SamWholeImageJobPayload =
                serde_json::from_value(job.manifest.payload.clone()).map_err(|error| {
                    format!("stored SAM payload is invalid for preview: {error}")
                })?;
            (
                job.summary.input_dataset.clone(),
                job.summary.state,
                payload.result_name.trim().to_owned(),
            )
        };
        let directory = self.root.join(id);
        let resolved: ResolvedJobInput = read_json(&directory.join("launch/input.json"))?;
        let working_root = resolved
            .separate_output
            .as_ref()
            .map_or(resolved.input_root.as_path(), |output| {
                output.staging_root.as_path()
            });
        let expected_parent = working_root.join("labels");
        let staging = if state == JobLifecycleState::AwaitingReview {
            let review: SamJobReview = read_json(&directory.join("review/artifacts.json"))?;
            if review.schema_version != SAM_REVIEW_SCHEMA_VERSION
                || review.job_id != id
                || review.result_name != result_name
                || review.label_staging.parent() != Some(expected_parent.as_path())
            {
                return Err("SAM review record does not match this job and output".into());
            }
            review.label_staging
        } else {
            let prefix = format!(".{result_name}.rozt-");
            let mut candidates = fs::read_dir(&expected_parent)
                .map_err(|error| format!("read live SAM staging directory: {error}"))?
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| {
                    path.is_dir()
                        && path
                            .file_name()
                            .and_then(|name| name.to_str())
                            .is_some_and(|name| {
                                name.starts_with(&prefix) && name.ends_with(".partial")
                            })
                })
                .filter(|path| {
                    marker_owned_by_job(&path.join(OUTPUT_OWNER_FILE), id).unwrap_or(false)
                });
            let staging = candidates
                .next()
                .ok_or("the SAM job has not created preview data yet")?;
            if candidates.next().is_some() {
                return Err("the SAM job has more than one owned preview staging directory".into());
            }
            staging
        };
        if !staging.is_dir() || !marker_owned_by_job(&staging.join(OUTPUT_OWNER_FILE), id)? {
            return Err("SAM preview staging is absent or not owned by this job".into());
        }
        Ok((staging, input_dataset.0))
    }

    pub fn reject_review(&self, id: &str) -> Result<JobSummary, String> {
        if self
            .lock()?
            .get(id)
            .ok_or_else(|| "job does not exist".to_owned())?
            .summary
            .state
            != JobLifecycleState::AwaitingReview
        {
            return Err("only a result awaiting review can be rejected".into());
        }
        self.cancel(id)
    }

    pub fn retry_cleanup(&self, id: &str) -> Result<JobSummary, String> {
        read_json::<ResolvedJobInput>(&self.root.join(id).join("launch/input.json"))
            .map_err(|error| format!("cancelled job input is unavailable: {error}"))?;
        {
            let jobs = self.lock()?;
            let job = jobs
                .get(id)
                .ok_or_else(|| "job does not exist".to_owned())?;
            if job.summary.state != JobLifecycleState::CleanupFailed {
                return Err("cleanup can only be retried for a cleanup-failed job".into());
            }
        }
        let failure_marker = self.root.join(id).join("cleanup/failure.json");
        if failure_marker.is_file() {
            self.resume_failed_cleanup(id)?;
        } else {
            self.complete_cancellation(id)?;
        }
        self.lock()?
            .get(id)
            .map(|job| job.summary.clone())
            .ok_or_else(|| "job disappeared".into())
    }

    /// Resume cleanup of an unsuccessful attempt after either an explicit retry or a crash while
    /// cleanup was already in progress. The durable failure marker disambiguates this path from
    /// cancellation cleanup; recovery must not require a transient CleanupFailed transition.
    fn resume_failed_cleanup(&self, id: &str) -> Result<(), String> {
        let failure_marker = self.root.join(id).join("cleanup/failure.json");
        let failure: FailureCleanupIntent = read_json(&failure_marker)?;
        let state = self
            .lock()?
            .get(id)
            .ok_or_else(|| "job does not exist".to_owned())?
            .summary
            .state;
        match state {
            JobLifecycleState::CleanupFailed => self.update(
                id,
                JobEvent::CleanupRetried,
                "cleaning",
                0,
                1,
                "Retrying cleanup of the failed attempt",
            )?,
            JobLifecycleState::Cleaning => {}
            _ => return Err("failed-attempt cleanup is not pending".into()),
        }
        match self.cleanup_cancelled_outputs(id) {
            Ok(()) => {
                let _ = fs::remove_file(failure_marker);
                self.finish_failed(id, failure.message)?;
                self.release_output_reservation(id);
            }
            Err(error) => self.finish_cleanup_failed(id, &error)?,
        }
        Ok(())
    }

    pub fn retry_request(
        &self,
        id: &str,
    ) -> Result<(JobSubmission, String, Vec<PinnedDatasetInput>), String> {
        let jobs = self.lock()?;
        let job = jobs
            .get(id)
            .ok_or_else(|| "job does not exist".to_owned())?;
        if !job.summary.state.terminal() {
            return Err("only a terminal job can be retried".into());
        }
        if definition_descriptor(&job.manifest.definition_id)?.retry_policy == JobRetryPolicy::Never
        {
            return Err("this job definition does not support retries".into());
        }
        let additional_inputs = job
            .manifest
            .inputs
            .iter()
            .filter(|input| input.dataset_id != job.manifest.input_dataset)
            .cloned()
            .collect();
        Ok((
            JobSubmission {
                definition_id: if definition_descriptor(&job.manifest.definition_id)?.kind
                    == BuiltinJobDefinition::LegacyTrainSam2Decoder
                {
                    TRAIN_SAM_DECODER_DEFINITION.into()
                } else {
                    job.manifest.definition_id.clone()
                },
                input_dataset: job.manifest.input_dataset.clone(),
                input_dataset_version: job.manifest.input_dataset_version.map(DatasetVersion::from),
                payload: job.manifest.payload.clone(),
                output: job.manifest.output.clone(),
            },
            job.summary.submitter.clone(),
            additional_inputs,
        ))
    }

    pub fn clear(&self, id: &str) -> Result<(), String> {
        {
            let jobs = self.lock()?;
            let job = jobs
                .get(id)
                .ok_or_else(|| "job does not exist".to_owned())?;
            if !job.summary.state.terminal() {
                return Err("only a terminal job can be cleared".into());
            }
        }
        fs::remove_dir_all(self.root.join(id)).map_err(|error| format!("clear job: {error}"))?;
        self.lock()?.remove(id);
        self.notify();
        Ok(())
    }

    /// Retire every terminal job as one logical change. Job directories are atomically moved
    /// aside, so the request does not wait for recursive deletion of potentially large logs and
    /// staging trees. The caller owns the returned paths and may remove them in the background.
    /// The returned details contain only the fields needed for the durable audit tombstone;
    /// reading logs and lifecycle history here made bulk clearing proportional to all retained
    /// diagnostic output.
    pub fn clear_completed(&self) -> Result<(Vec<JobDetail>, Vec<PathBuf>), String> {
        let candidates = self
            .lock()?
            .values()
            .filter(|job| job.summary.state.terminal())
            .cloned()
            .collect::<Vec<_>>();
        if candidates.is_empty() {
            return Ok((Vec::new(), Vec::new()));
        }

        let retired_root = self.root.join(".cleared");
        fs::create_dir_all(&retired_root)
            .map_err(|error| format!("create retired job directory: {error}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&retired_root, fs::Permissions::from_mode(0o700))
                .map_err(|error| format!("secure retired job directory: {error}"))?;
        }

        let mut cleared = Vec::with_capacity(candidates.len());
        let mut retired = Vec::with_capacity(candidates.len());
        for job in candidates {
            let id = job.summary.id.clone();
            let directory = self.root.join(&id);
            let result_path = directory.join("result.json");
            let result = result_path
                .is_file()
                .then(|| {
                    read_json(&result_path)
                        .and_then(|value| decode_legacy_result(&job.manifest.definition_id, value))
                })
                .transpose()?;
            let retired_directory = retired_root.join(&id);
            if let Err(error) = fs::rename(&directory, &retired_directory) {
                for (original, staged) in retired.iter().rev() {
                    let _ = fs::rename(staged, original);
                }
                return Err(format!("retire job {id}: {error}"));
            }
            retired.push((directory, retired_directory));
            cleared.push(JobDetail {
                summary: job.summary,
                manifest: job.manifest,
                result,
                lifecycle: Vec::new(),
                stdout: String::new(),
                stderr: String::new(),
                cleanup: None,
                viewer_links: Vec::new(),
            });
        }

        {
            let mut jobs = self.lock()?;
            for detail in &cleared {
                jobs.remove(&detail.summary.id);
            }
        }
        self.notify();
        Ok((
            cleared,
            retired.into_iter().map(|(_, staged)| staged).collect(),
        ))
    }

    async fn run_job(&self, id: String, input: ResolvedJobInput) {
        let manifest = self
            .lock()
            .ok()
            .and_then(|jobs| jobs.get(&id).map(|job| job.manifest.clone()));
        let Some(manifest) = manifest else { return };
        let mut pinned_inputs = if manifest.inputs.is_empty() {
            match manifest.input_dataset_version {
                Some(expected_version) => vec![PinnedDatasetInput {
                    dataset_id: manifest.input_dataset.clone(),
                    expected_version,
                    locator: PinnedDatasetLocator {
                        image_root: input.input_root.clone(),
                        feature_root: input.feature_root.clone(),
                    },
                    source_revision: format!("publication:{}", expected_version.get()),
                    access: DatasetAccess::Read,
                }],
                None if BuiltinJobDefinition::from_id(&manifest.definition_id)
                    == Some(BuiltinJobDefinition::ConvertOmeZarr) =>
                {
                    Vec::new()
                }
                None => {
                    let _ = self.complete_failed_attempt(
                        &id,
                        "legacy unpinned job cannot execute; retry it to capture current dataset inputs"
                            .into(),
                    );
                    return;
                }
            }
        } else {
            manifest.inputs.clone()
        };
        // V1 manifests stored roots in launch/input.json. Hydrate that legacy representation once
        // at the persistence boundary; newly admitted manifests already own every locator.
        let mut upgraded_legacy_pins = manifest.inputs.is_empty();
        for (index, pinned) in pinned_inputs.iter_mut().enumerate() {
            if pinned.locator.image_root.as_os_str().is_empty() {
                upgraded_legacy_pins = true;
                let image_root = if index == 0 {
                    input.input_root.clone()
                } else {
                    input
                        .additional_input_roots
                        .get(index - 1)
                        .cloned()
                        .unwrap_or_default()
                };
                pinned.locator = PinnedDatasetLocator {
                    image_root: image_root.clone(),
                    feature_root: if index == 0 {
                        input.feature_root.clone()
                    } else {
                        image_root
                    },
                };
            }
            if pinned.source_revision.is_empty() {
                upgraded_legacy_pins = true;
                pinned.source_revision = format!("publication:{}", pinned.expected_version.get());
            }
        }
        if upgraded_legacy_pins {
            let upgraded_manifest = {
                let mut jobs = match self.lock() {
                    Ok(jobs) => jobs,
                    Err(message) => {
                        let _ = self.complete_failed_attempt(&id, message);
                        return;
                    }
                };
                let Some(job) = jobs.get_mut(&id) else { return };
                job.manifest.inputs = pinned_inputs.clone();
                job.manifest.clone()
            };
            if let Err(message) = write_json_atomic(
                &self.root.join(&id).join("manifest.json"),
                &upgraded_manifest,
            ) {
                let _ = self.complete_failed_attempt(
                    &id,
                    format!("persist upgraded input pins: {message}"),
                );
                return;
            }
        }
        // Stable-order leases close the validation/use race and avoid deadlocks for multi-input
        // jobs. Guards deliberately live until execution and publication have finished.
        let _dataset_leases = match self.dataset_leases.acquire(&pinned_inputs).await {
            Ok(guards) => guards,
            Err(message) => {
                let _ = self.complete_failed_attempt(&id, message);
                return;
            }
        };
        let validator = self
            .input_version_validator
            .get()
            .cloned()
            .ok_or_else(|| "dataset version validator is not configured".to_owned());
        for input in &pinned_inputs {
            if input.locator.image_root.as_os_str().is_empty() {
                let _ = self.complete_failed_attempt(
                    &id,
                    format!("input dataset {} has no durable locator", input.dataset_id),
                );
                return;
            }
            let expected_revision = format!("publication:{}", input.expected_version.get());
            if input.source_revision != expected_revision {
                let _ = self.complete_failed_attempt(
                    &id,
                    format!(
                        "input dataset {} source revision {:?} does not match pinned publication {}",
                        input.dataset_id, input.source_revision, input.expected_version.get()
                    ),
                );
                return;
            }
            let validation = validator.clone().and_then(|validator| {
                validator(&input.dataset_id, input.expected_version.into()).map_err(|message| {
                    format!(
                        "input dataset {} changed before execution (expected publication {}): {message}",
                        input.dataset_id.0, input.expected_version.get()
                    )
                })
            });
            if let Err(message) = validation {
                let _ = self.complete_failed_attempt(&id, message);
                return;
            }
        }
        let backend = self
            .lock()
            .ok()
            .and_then(|jobs| jobs.get(&id).map(|job| job.manifest.backend.clone()));
        let result = match backend.as_deref() {
            Some("embeddedLocal") => {
                let definition = self
                    .lock()
                    .ok()
                    .and_then(|jobs| jobs.get(&id).map(|job| job.manifest.definition_id.clone()));
                match definition
                    .as_deref()
                    .and_then(|id| definition_descriptor(id).ok())
                    .and_then(|descriptor| descriptor.embedded_handler)
                {
                    Some(EmbeddedHandler::InspectDataset) => {
                        self.run_embedded_inspection(&id, &input.input_root).await
                    }
                    Some(EmbeddedHandler::RenderMovie) => {
                        self.run_embedded_movie(&id, &input).await
                    }
                    Some(EmbeddedHandler::ConvertOmeZarr) => {
                        self.run_embedded_conversion(&id, &input).await
                    }
                    None if definition.is_some() => Err("job has no embedded handler".into()),
                    None => Err("job disappeared".into()),
                }
            }
            Some("localProcess") | Some("slurm") => self.run_external_backend(&id, &input).await,
            Some(backend) => Err(format!("configured backend {backend} is unavailable")),
            None => Err("job disappeared".into()),
        };
        if let Err(message) = result {
            let cancelling = message == "cancelled" || self.cancel_requested(&id).unwrap_or(false);
            if cancelling {
                let _ = self.complete_cancellation(&id);
            } else {
                let _ = self.complete_failed_attempt(&id, message);
            }
        }
    }

    async fn run_embedded_inspection(&self, id: &str, input_root: &Path) -> Result<(), String> {
        self.check_cancelled(id)?;
        self.update(
            id,
            JobEvent::Start,
            "admission",
            0,
            1,
            "Waiting for an embedded execution slot",
        )?;
        let _permit = self
            .local_slots
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| "embedded execution admission is closed".to_owned())?;
        self.check_cancelled(id)?;
        let job = self.lock()?.get(id).cloned().ok_or("job disappeared")?;
        let _resource_permits = self
            .acquire_local_resources(&job.manifest.resources)
            .await?;
        self.check_cancelled(id)?;
        let payload: InspectDatasetJobPayload =
            serde_json::from_value(job.manifest.payload.clone())
                .map_err(|error| format!("stored dataset.inspect payload is invalid: {error}"))?;
        let directory = self.root.join(id);
        write_json_atomic(
            &directory.join("launch/intent.json"),
            &json!({"atMs":now_ms(),"backend":"embeddedLocal"}),
        )?;
        self.update(
            id,
            JobEvent::ExecutionStarted,
            "running",
            0,
            1,
            "Embedded job is running",
        )?;
        let progress_path = directory.join("progress/blockflow.jsonl");
        let input_root = input_root.to_owned();
        let cancel = job.cancel.clone();
        let maximum_memory_per_node = job.manifest.resources.maximum_memory_per_node;
        let manifest = job.manifest;
        let execution = tokio::task::spawn_blocking(move || {
            let cancelled = || cancel.load(Ordering::Acquire);
            crate::inspect_job::run(
                crate::inspect_job::JobContext {
                    job_dir: &directory,
                    progress_path: &progress_path,
                    manifest: &manifest,
                    input_root: &input_root,
                    maximum_memory_per_node,
                    cancelled: &cancelled,
                },
                payload,
            )
            .map(|scan| (scan, directory, input_root))
        })
        .await
        .map_err(|error| format!("embedded job stopped: {error}"))?;
        let (scan, directory, input_root) = match execution {
            Ok(result) => result,
            Err(message) if message == "cancelled" => return Err(message),
            Err(message) => return Err(message),
        };
        if self.cancel_requested(id)? {
            return Err("cancelled".into());
        }
        append_text(
            &directory.join("stdout.log"),
            &format!(
                "dataset={}\nfiles={}\nbytes={}\nmaximum_memory_per_node={}\n",
                input_root.display(),
                scan.files,
                scan.bytes,
                maximum_memory_per_node
            ),
        )?;
        self.finish_succeeded_from_result(id)
    }

    async fn run_embedded_movie(&self, id: &str, input: &ResolvedJobInput) -> Result<(), String> {
        self.check_cancelled(id)?;
        self.update(
            id,
            JobEvent::Start,
            "admission",
            0,
            1,
            "Waiting for a movie rendering slot",
        )?;
        let _permit = self
            .local_slots
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| "embedded execution admission is closed".to_owned())?;
        self.check_cancelled(id)?;
        let job = self.lock()?.get(id).cloned().ok_or("job disappeared")?;
        let _resource_permits = self
            .acquire_local_resources(&job.manifest.resources)
            .await?;
        let payload: MovieRenderJobPayload =
            serde_json::from_value(job.manifest.payload.clone())
                .map_err(|error| format!("stored movie.render payload is invalid: {error}"))?;
        let directory = self.root.join(id);
        write_json_atomic(
            &directory.join("launch/intent.json"),
            &json!({"atMs":now_ms(),"backend":"embeddedLocal"}),
        )?;
        let total = payload.settings.frame_count(
            payload
                .project
                .as_ref()
                .map_or(0.0, |project| project.duration_seconds),
        );
        self.update(
            id,
            JobEvent::ExecutionStarted,
            "rendering",
            0,
            total,
            "Rendering movie frames",
        )?;
        let worker_store = self.clone();
        let worker_id = id.to_owned();
        let input_root = input.input_root.clone();
        let feature_root = if input.feature_root.as_os_str().is_empty() {
            input.input_root.clone()
        } else {
            input.feature_root.clone()
        };
        let additional_input_roots = input.additional_input_roots.clone();
        let movie_annotations = input.movie_annotations.clone().unwrap_or_default();
        let cancel = job.cancel.clone();
        tokio::task::spawn_blocking(move || {
            let progress_store = worker_store.clone();
            let progress_id = worker_id.clone();
            crate::movie_job::run(
                crate::movie_job::MovieJobContext {
                    job_id: &worker_id,
                    job_dir: &directory,
                    input_root: &input_root,
                    feature_root: &feature_root,
                    additional_input_roots: &additional_input_roots,
                    annotations: &movie_annotations,
                    cancel,
                    progress: &move |phase, completed, total, message| {
                        progress_store.update_progress(
                            &progress_id,
                            phase,
                            completed,
                            total,
                            message,
                        )
                    },
                },
                payload,
            )
        })
        .await
        .map_err(|error| format!("movie rendering stopped: {error}"))??;
        self.check_cancelled(id)?;
        self.finish_succeeded_from_result(id)
    }

    async fn run_embedded_conversion(
        &self,
        id: &str,
        input: &ResolvedJobInput,
    ) -> Result<(), String> {
        self.check_cancelled(id)?;
        self.update(
            id,
            JobEvent::Start,
            "admission",
            0,
            1,
            "Waiting for a conversion slot",
        )?;
        let _slot = self
            .local_slots
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| "embedded execution admission is closed".to_owned())?;
        let job = self.lock()?.get(id).cloned().ok_or("job disappeared")?;
        let _resources = self
            .acquire_local_resources(&job.manifest.resources)
            .await?;
        self.check_cancelled(id)?;
        let payload: ConvertOmeZarrJobPayload =
            serde_json::from_value(job.manifest.payload.clone())
                .map_err(|error| format!("stored conversion payload is invalid: {error}"))?;
        let staging_root = self.prepare_execution_root(id, input)?;
        let conversion_root = staging_root.join(".conversion-data");
        let source = input.input_root.join(&payload.input_file);
        if !source.is_file() {
            return Err(format!(
                "uploaded input file does not exist: {}",
                source.display()
            ));
        }
        self.update(
            id,
            JobEvent::ExecutionStarted,
            "converting",
            0,
            1,
            "Reading image metadata",
        )?;
        let worker_store = self.clone();
        let worker_id = id.to_owned();
        let cancel = job.cancel.clone();
        let maximum_workers =
            usize::try_from(job.manifest.resources.cpus_per_node.max(1)).unwrap_or(1);
        let report = tokio::task::spawn_blocking(move || {
            use img2omezarr::convert::config::{
                CompressionCodec, CompressionSettings, ConversionSettings, ConvertJob,
                Downsampling, NgffVersion, OutputTarget, ResolutionPolicy, SeriesSelection,
            };
            let compression = match payload.compression {
                newvolim_protocol::ConversionCompression::Zstd => CompressionCodec::Zstd,
                newvolim_protocol::ConversionCompression::Blosc => CompressionCodec::Blosc,
                newvolim_protocol::ConversionCompression::None => CompressionCodec::None,
            };
            let downsampling = match payload.downsampling {
                newvolim_protocol::ConversionDownsampling::Nearest => Downsampling::Nearest,
                newvolim_protocol::ConversionDownsampling::Average => Downsampling::Average,
            };
            let settings = ConversionSettings {
                ngff_version: NgffVersion::V05,
                series: if payload.series.is_empty() {
                    SeriesSelection::All
                } else {
                    SeriesSelection::Indices(payload.series.clone())
                },
                tile_width: payload.chunk_zyx[2],
                tile_height: payload.chunk_zyx[1],
                chunk_depth: payload.chunk_zyx[0],
                resolution_policy: ResolutionPolicy::TargetMinSize(payload.target_min_size),
                downsampling,
                compression: CompressionSettings {
                    codec: compression,
                    level: Some(payload.compression_level),
                },
                overwrite: false,
                write_omero_metadata: true,
                write_ome_xml: true,
                max_workers: maximum_workers,
                positions: Default::default(),
            };
            let progress = ConversionJobProgress {
                store: worker_store,
                id: worker_id,
                cancel,
                last_persisted_at_ms: Arc::new(AtomicU64::new(0)),
            };
            img2omezarr::convert::convert_many(
                vec![ConvertJob {
                    input: source,
                    output: OutputTarget::Local(conversion_root),
                }],
                settings,
                progress,
            )
            .map_err(|error| error.to_string())
        })
        .await
        .map_err(|error| format!("image conversion stopped: {error}"))??;
        self.check_cancelled(id)?;
        let converted = staging_root.join(".conversion-data");
        for entry in
            fs::read_dir(&converted).map_err(|error| format!("read converted output: {error}"))?
        {
            let entry = entry.map_err(|error| format!("read converted output entry: {error}"))?;
            fs::rename(entry.path(), staging_root.join(entry.file_name()))
                .map_err(|error| format!("finalize converted output: {error}"))?;
        }
        fs::remove_dir(&converted).map_err(|error| format!("finalize conversion: {error}"))?;
        write_json_atomic(
            &self.root.join(id).join("result.json"),
            &json!({
                "seriesWritten": report.first().map(|report| report.series_written.clone()).unwrap_or_default(),
                "inputFile": payload.input_file,
            }),
        )?;
        self.finish_succeeded_from_result(id)
    }

    async fn run_external_backend(&self, id: &str, input: &ResolvedJobInput) -> Result<(), String> {
        self.check_cancelled(id)?;
        self.update(
            id,
            JobEvent::Start,
            "admission",
            0,
            1,
            "Waiting for a batch submission slot",
        )?;
        let manifest = self
            .lock()?
            .get(id)
            .map(|job| job.manifest.clone())
            .ok_or("job disappeared")?;
        let descriptor = definition_descriptor(&manifest.definition_id)?;
        let definition_kind = descriptor.kind;
        let execution_backend = match manifest.backend.as_str() {
            "localProcess" => self.local_backend.clone(),
            "slurm" if self.backend.id() == "slurm" => self.backend.clone(),
            backend => return Err(format!("configured backend {backend} is unavailable")),
        };
        execution_backend.validate(&manifest)?;
        let resources = manifest.resources.clone();
        let _local_admission = if execution_backend.id() == "localProcess" {
            let slot = self
                .local_slots
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| "local process admission is closed".to_owned())?;
            let resources = self.acquire_local_resources(&resources).await?;
            Some((slot, resources))
        } else {
            None
        };
        self.check_cancelled(id)?;
        let preparation_store = self.clone();
        let preparation_id = id.to_owned();
        let preparation_input = input.clone();
        let execution_root = tokio::task::spawn_blocking(move || {
            preparation_store.prepare_execution_root(&preparation_id, &preparation_input)
        })
        .await
        .map_err(|error| format!("separate output preparation stopped: {error}"))??;
        self.check_cancelled(id)?;
        let directory = self.root.join(id);
        let manifest_path = directory.join("manifest.json");
        let progress_path = directory.join("progress/blockflow.jsonl");
        let mut environment: Vec<(OsString, OsString)> = vec![
            ("ROZT_JOB_ID".into(), manifest.id.clone().into()),
            (
                "ROZT_MAX_MEMORY_PER_NODE_BYTES".into(),
                resources.maximum_memory_per_node.to_string().into(),
            ),
            (
                "ROZT_COMPUTE_PROFILE_ID".into(),
                resources.profile_id.clone().into(),
            ),
            (
                "ROZT_CPUS_PER_NODE".into(),
                resources.cpus_per_node.to_string().into(),
            ),
            (
                "ROZT_GPUS_PER_NODE".into(),
                resources.gpus_per_node.to_string().into(),
            ),
            (
                "ROZT_WALL_TIME_SECONDS".into(),
                resources.wall_time_seconds.to_string().into(),
            ),
            (
                "ROZT_SCRATCH_BYTES".into(),
                resources.scratch_bytes.to_string().into(),
            ),
        ];
        if let Some(checkpoint) = &self.sam_checkpoint {
            environment.push((
                "ROZT_SAM_CHECKPOINT".into(),
                checkpoint.as_ref().as_os_str().to_owned(),
            ));
        }
        for (name, checkpoint) in [
            ("ROZT_SAM2_SMALL_CHECKPOINT", &self.sam2_small_checkpoint),
            (
                "ROZT_SAM2_BASE_PLUS_CHECKPOINT",
                &self.sam2_base_plus_checkpoint,
            ),
            ("ROZT_SAM2_LARGE_CHECKPOINT", &self.sam2_large_checkpoint),
        ] {
            if let Some(checkpoint) = checkpoint {
                environment.push((name.into(), checkpoint.as_ref().as_os_str().to_owned()));
            }
        }
        if let Some(checkpoint) = &self.sam1_checkpoint {
            environment.push((
                "ROZT_SAM1_CHECKPOINT".into(),
                checkpoint.as_ref().as_os_str().to_owned(),
            ));
        }
        environment.push((
            "ROZT_MODEL_REGISTRY".into(),
            self.model_registry_root.as_os_str().to_owned(),
        ));
        if matches!(
            definition_kind,
            BuiltinJobDefinition::TrainSamDecoder | BuiltinJobDefinition::LegacyTrainSam2Decoder
        ) {
            if let Some(source_id) = manifest.retry_of.as_deref() {
                Uuid::parse_str(source_id)
                    .map_err(|_| "training retry source is not a valid job ID".to_owned())?;
                let source_directory = self.root.join(source_id);
                let source_manifest: JobManifest =
                    read_json(&source_directory.join("manifest.json"))?;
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
            }
        }
        let model_config = match definition_kind {
            BuiltinJobDefinition::Cellpose => self.cellpose.as_deref(),
            BuiltinJobDefinition::Stardist => self.stardist.as_deref(),
            _ => None,
        };
        if let Some(config) = model_config {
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
        }
        if definition_kind == BuiltinJobDefinition::BeadLayerDistance {
            let executable = self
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
        }
        if definition_kind == BuiltinJobDefinition::RegisterMerge {
            let executable = self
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
        }
        if definition_kind == BuiltinJobDefinition::BuildCollection {
            environment.push((
                "ROZT_ADDITIONAL_INPUT_ROOTS".into(),
                serde_json::to_string(&input.additional_input_roots)
                    .map_err(|error| format!("serialize collection inputs: {error}"))?
                    .into(),
            ));
        }
        if let Some(gpu_kind) = &resources.gpu_kind {
            environment.push(("ROZT_GPU_KIND".into(), gpu_kind.clone().into()));
        }
        write_json_atomic(
            &directory.join("launch/intent.json"),
            &json!({"atMs": now_ms(), "backend": execution_backend.id()}),
        )?;
        let mut launched = execution_backend.submit(BackendLaunch {
            manifest_path,
            input_root: execution_root,
            progress_path,
            stdout_path: directory.join("stdout.log"),
            stderr_path: directory.join("stderr.log"),
            environment,
        })?;
        write_json_atomic(&directory.join("launch/backend.json"), &launched.handle)?;
        let running_message = if execution_backend.id() == "slurm" {
            "SLURM job is queued or running"
        } else {
            "Local process is running"
        };
        if let Err(error) = self.update(
            id,
            JobEvent::ExecutionStarted,
            "running",
            0,
            1,
            running_message,
        ) {
            if error != "cancelled" {
                return Err(error);
            }
            let cancel_error = execution_backend.cancel(&launched.handle).err();
            let exit = launched.wait().await?;
            if let Some(error) = cancel_error {
                append_text(
                    &directory.join("stderr.log"),
                    &format!(
                        "backend cancellation request failed, but termination was observed as {}: {error}\n",
                        exit.description
                    ),
                )?;
            }
            return Err("cancelled".into());
        }
        let exit = launched.wait().await?;
        if self.cancel_requested(id)? {
            return Err("cancelled".into());
        }
        if !exit.success {
            return Err(format!("backend runner exited with {}", exit.description));
        }
        self.finish_succeeded_from_result(id)
    }

    fn prepare_execution_root(
        &self,
        id: &str,
        input: &ResolvedJobInput,
    ) -> Result<PathBuf, String> {
        let Some(output) = &input.separate_output else {
            return Ok(input.input_root.clone());
        };
        if output.staging_root.exists() {
            verify_attempt_owner(&output.staging_root, id)?;
            return Ok(output.staging_root.clone());
        }
        if output.conflict_policy == JobOutputConflictPolicy::Fail
            && output.destination_root.exists()
        {
            return Err(format!(
                "separate output appeared after submission: {}",
                output.destination_root.display()
            ));
        }
        let parent = output
            .staging_root
            .parent()
            .ok_or("separate output staging has no parent")?;
        let configured_root = self
            .output_roots
            .get(&output.configured_root_id)
            .ok_or("separate output root is no longer configured")?;
        validate_output_paths(
            configured_root,
            parent,
            [
                &output.destination_root,
                &output.staging_root,
                &output.backup_root,
            ],
            true,
        )?;
        let manifest = self
            .lock()?
            .get(id)
            .map(|job| job.manifest.clone())
            .ok_or("job disappeared while preparing output")?;
        let definition = definition_descriptor(&manifest.definition_id)?.kind;
        if matches!(
            definition,
            BuiltinJobDefinition::RegisterMerge
                | BuiltinJobDefinition::BuildCollection
                | BuiltinJobDefinition::ConvertOmeZarr
                | BuiltinJobDefinition::BeadLayerDistance
        ) {
            fs::create_dir(&output.staging_root)
                .map_err(|error| format!("create {}: {error}", output.staging_root.display()))?;
            write_json_atomic(
                &output.staging_root.join(OUTPUT_OWNER_FILE),
                &json!({"schema":"rozt.job-output-owner/v1","jobId":id}),
            )?;
            if definition == BuiltinJobDefinition::BeadLayerDistance {
                prepare_bead_overlay(
                    &output.staging_root,
                    &input.input_root,
                    &manifest.id,
                    manifest.input_dataset.as_str(),
                    manifest.definition_version,
                )?;
            }
            return Ok(output.staging_root.clone());
        }
        if let Err(error) =
            clone_dataset_for_output(&input.input_root, &output.staging_root, id, || {
                self.cancel_requested(id).unwrap_or(true)
            })
        {
            let _ = remove_owned_tree(&output.staging_root, id);
            return Err(error);
        }
        Ok(output.staging_root.clone())
    }

    fn output_root_for(&self, output: &ResolvedSeparateOutput) -> Result<&JobOutputRoot, String> {
        self.output_roots
            .get(&output.configured_root_id)
            .ok_or_else(|| {
                format!(
                    "separate output root {:?} is no longer configured",
                    output.configured_root_id
                )
            })
    }

    fn check_cancelled(&self, id: &str) -> Result<(), String> {
        let cancelled = self.cancel_requested(id)?;
        if cancelled {
            Err("cancelled".into())
        } else {
            Ok(())
        }
    }

    fn cancel_requested(&self, id: &str) -> Result<bool, String> {
        Ok(self
            .lock()?
            .get(id)
            .ok_or("job disappeared")?
            .cancel
            .load(Ordering::Acquire))
    }

    fn finish_succeeded_from_result(&self, id: &str) -> Result<(), String> {
        let result_path = self.root.join(id).join("result.json");
        let mut result: Value = read_json(&result_path)?;
        let resolved: ResolvedJobInput = read_json(&self.root.join(id).join("launch/input.json"))?;
        let message = match (result.get("files"), result.get("bytes")) {
            (Some(files), Some(bytes)) => format!("{files} files, {bytes} bytes"),
            _ => match result.get("addedLevels").and_then(Value::as_array) {
                Some(added) if added.is_empty() => {
                    "The image already has a renderable pyramid; nothing was added".into()
                }
                Some(added) => format!(
                    "Added {} pyramid level{} ({} levels in total)",
                    added.len(),
                    if added.len() == 1 { "" } else { "s" },
                    result.get("levels").and_then(Value::as_u64).unwrap_or(0)
                ),
                None => "Job completed".into(),
            },
        };
        let changed_in_place = resolved.separate_output.is_none()
            && self.lock()?.get(id).is_some_and(|job| {
                definition_descriptor(&job.manifest.definition_id)
                    .is_ok_and(|definition| definition.mutates_input(&job.manifest.output))
            });
        let review_required = result
            .get("reviewRequired")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if changed_in_place && !review_required {
            // Evict cached sessions before anyone can observe the success and reload.
            let dataset = self
                .lock()?
                .get(id)
                .map(|job| job.manifest.input_dataset.clone())
                .unwrap_or_default();
            let hooks = self.dataset_change_hooks.get().cloned().unwrap_or_default();
            for hook in hooks {
                hook(&dataset, &resolved.input_root)?;
            }
        }
        let mut jobs = self.lock()?;
        let job = jobs.get_mut(id).ok_or("job disappeared")?;
        if job.cancel.load(Ordering::Acquire)
            || matches!(
                job.summary.state,
                JobLifecycleState::Cancelling
                    | JobLifecycleState::Cleaning
                    | JobLifecycleState::CleanupFailed
            )
        {
            return Err("cancelled".into());
        }
        if review_required {
            job.summary.state = JobStateMachine::apply(job.summary.state, JobEvent::ReviewReady)
                .map_err(str::to_owned)?;
            job.summary.finished_at_ms = None;
            job.summary.progress = JobProgress {
                phase: "review".into(),
                completed: 1,
                total: 1,
                message: "Result is ready for review before publication".into(),
            };
            persist_summary(&self.root, &job.summary)?;
            drop(jobs);
            append_lifecycle_transition(
                &self.root.join(id).join("lifecycle.jsonl"),
                JobLifecycleState::AwaitingReview,
                Some("review"),
                Some("Result is ready for review before publication"),
                None,
            )?;
            self.notify();
            return Ok(());
        }
        if let Some(output) = &resolved.separate_output {
            publish_separate_output(self.output_root_for(output)?, output, id)?;
            let object = result
                .as_object_mut()
                .ok_or("job result must be a JSON object")?;
            object.insert(
                "outputDataset".into(),
                Value::String(output.dataset_name.clone()),
            );
            object.insert(
                "outputRootId".into(),
                Value::String(output.configured_root_id.clone()),
            );
            if let Err(error) = write_json_atomic(&result_path, &result) {
                let _ = cleanup_separate_output(self.output_root_for(output)?, output, id);
                return Err(error);
            }
        }
        let awaiting_publication = resolved.separate_output.is_some();
        let publication = resolved
            .separate_output
            .as_ref()
            .map(|output| self.persist_publication_intent(id, output))
            .transpose()?;
        if awaiting_publication {
            job.summary.state =
                JobStateMachine::apply(job.summary.state, JobEvent::PublicationStarted)
                    .map_err(str::to_owned)?;
        } else {
            job.summary.state = JobStateMachine::apply(job.summary.state, JobEvent::Succeeded)
                .map_err(str::to_owned)?;
        }
        job.summary.finished_at_ms = (!awaiting_publication).then(now_ms);
        job.summary.progress = JobProgress {
            phase: if awaiting_publication {
                "publishing"
            } else {
                "complete"
            }
            .into(),
            completed: if awaiting_publication { 0 } else { 1 },
            total: 1,
            message: if awaiting_publication {
                "Output is ready; publishing it to the dataset catalog".into()
            } else {
                message.clone()
            },
        };
        if let Err(error) = persist_summary(&self.root, &job.summary) {
            if let Some(output) = &resolved.separate_output {
                let _ = cleanup_separate_output(self.output_root_for(output)?, output, id);
            }
            return Err(error);
        }
        drop(jobs);
        if let Some(publication) = publication {
            append_lifecycle_transition(
                &self.root.join(id).join("lifecycle.jsonl"),
                JobLifecycleState::Running,
                Some("publishing"),
                Some("Output is ready; publishing it to the dataset catalog"),
                None,
            )?;
            self.notify_publication(publication);
        } else {
            append_lifecycle_transition(
                &self.root.join(id).join("lifecycle.jsonl"),
                JobLifecycleState::Succeeded,
                Some("complete"),
                Some(&message),
                None,
            )?;
        }
        self.notify();
        Ok(())
    }

    fn finish_cancelled(&self, id: &str) -> Result<(), String> {
        self.update(id, JobEvent::Cancelled, "cancelled", 0, 1, "Cancelled")?;
        self.release_output_reservation(id);
        Ok(())
    }

    fn complete_cancellation(&self, id: &str) -> Result<(), String> {
        let state = self
            .lock()?
            .get(id)
            .ok_or_else(|| "job does not exist".to_owned())?
            .summary
            .state;
        if state != JobLifecycleState::Cleaning {
            let cleanup_event = if state == JobLifecycleState::CleanupFailed {
                JobEvent::CleanupRetried
            } else {
                JobEvent::CleanupStarted
            };
            self.update(
                id,
                cleanup_event,
                "cleaning",
                0,
                1,
                "Removing output created by this job attempt",
            )?;
        }
        match self.cleanup_cancelled_outputs(id) {
            Ok(()) => self.finish_cancelled(id),
            Err(error) => {
                self.finish_cleanup_failed(id, &error)?;
                Ok(())
            }
        }
    }

    fn finish_cleanup_failed(&self, id: &str, message: &str) -> Result<(), String> {
        let directory = self.root.join(id);
        let status_path = directory.join("cleanup/status.json");
        if !status_path.is_file() {
            let owned_artifacts =
                read_json::<OwnedArtifactInventory>(&directory.join("cleanup/ownership.json"))
                    .map(|inventory| {
                        inventory
                            .artifacts
                            .iter()
                            .map(OwnedArtifact::display_name)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
            write_json_atomic(
                &status_path,
                &JobCleanupStatus {
                    remaining_artifacts: owned_artifacts.clone(),
                    owned_artifacts,
                    removed_artifacts: Vec::new(),
                    error: Some(message.into()),
                    updated_at_ms: now_ms(),
                },
            )?;
        }
        append_text(
            &directory.join("stderr.log"),
            &format!("cleanup failed: {message}\n"),
        )?;
        let mut jobs = self.lock()?;
        let job = jobs.get_mut(id).ok_or("job disappeared")?;
        job.summary.state = JobStateMachine::apply(job.summary.state, JobEvent::CleanupFailed)
            .map_err(str::to_owned)?;
        job.summary.finished_at_ms = None;
        job.summary.error = Some(message.into());
        job.summary.progress = JobProgress {
            phase: "cleanupFailed".into(),
            completed: 0,
            total: 1,
            message: message.into(),
        };
        persist_summary(&self.root, &job.summary)?;
        drop(jobs);
        append_lifecycle_transition(
            &self.root.join(id).join("lifecycle.jsonl"),
            JobLifecycleState::CleanupFailed,
            Some("cleanupFailed"),
            Some(&message),
            None,
        )?;
        self.notify();
        Ok(())
    }

    fn cleanup_cancelled_outputs(&self, id: &str) -> Result<(), String> {
        let manifest = self
            .lock()?
            .get(id)
            .map(|job| job.manifest.clone())
            .ok_or("job disappeared")?;
        let descriptor = definition_descriptor(&manifest.definition_id)?;
        let directory = self.root.join(id);
        let resolved: ResolvedJobInput = read_json(&directory.join("launch/input.json"))?;
        let cleanup_root =
            resolved
                .separate_output
                .as_ref()
                .map_or(resolved.input_root.as_path(), |output| {
                    if output.destination_root.exists() {
                        output.destination_root.as_path()
                    } else {
                        output.staging_root.as_path()
                    }
                });
        let ownership_path = directory.join("cleanup/ownership.json");
        let mut inventory = match read_json::<OwnedArtifactInventory>(&ownership_path) {
            Ok(inventory) => inventory,
            Err(_) => {
                let inventory = descriptor.owned_artifacts(&manifest)?;
                fs::create_dir_all(directory.join("cleanup"))
                    .map_err(|error| format!("create cleanup directory: {error}"))?;
                write_json_atomic(&ownership_path, &inventory)?;
                inventory
            }
        };
        if inventory.job_id != id {
            return Err("cleanup ownership record belongs to another job".into());
        }
        // Job-local launch scratch is safe to add when reading an older inventory: these paths
        // are beneath this immutable job ID and can never refer to source data. Keeping the
        // migration here makes cancellation cleanup complete after a server upgrade too.
        if add_job_scratch_artifacts(&mut inventory) {
            write_json_atomic(&ownership_path, &inventory)?;
        }
        let owned = inventory
            .artifacts
            .iter()
            .map(OwnedArtifact::display_name)
            .collect::<Vec<_>>();
        let mut removed = Vec::new();
        for (index, artifact) in inventory.artifacts.iter().enumerate() {
            let result = match artifact {
                OwnedArtifact::JobFile { relative_path }
                    if matches!(
                        relative_path.as_str(),
                        "result.json"
                            | "launch/terminal.json"
                            | "launch/terminal.tmp"
                            | "launch/slurm.sh"
                            | "launch/model-runtime.json"
                            | "launch/model-runtime.tmp"
                            | "review/artifacts.json"
                            | "review/artifacts.tmp"
                            | "result.tmp"
                    ) =>
                {
                    let path = directory.join(relative_path);
                    match fs::remove_file(&path) {
                        Ok(()) => Ok(()),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                        Err(error) => Err(format!("remove {}: {error}", path.display())),
                    }
                }
                OwnedArtifact::JobFile { relative_path } => Err(format!(
                    "cleanup ownership record contains unsupported job path {relative_path}"
                )),
                OwnedArtifact::JobDirectory { relative_path }
                    if relative_path == "training"
                        || (relative_path == "artifacts"
                            && descriptor.kind == BuiltinJobDefinition::BeadLayerDistance) =>
                {
                    let path = directory.join(relative_path);
                    match fs::remove_dir_all(&path) {
                        Ok(()) => Ok(()),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                        Err(error) => Err(format!("remove {}: {error}", path.display())),
                    }
                }
                OwnedArtifact::JobDirectory { relative_path } => Err(format!(
                    "cleanup ownership record contains unsupported job directory {relative_path}"
                )),
                OwnedArtifact::SeparateDatasetAttempt { configured_root_id } => resolved
                    .separate_output
                    .as_ref()
                    .filter(|output| output.configured_root_id == *configured_root_id)
                    .ok_or_else(|| {
                        "separate-output cleanup ownership does not match resolved paths".into()
                    })
                    .and_then(|output| {
                        cleanup_separate_output(self.output_root_for(output)?, output, id)
                    }),
                OwnedArtifact::SamLabelAttempt { result_name } => {
                    cleanup_sam_label_attempt(&manifest, cleanup_root, result_name, id).map(|_| ())
                }
                OwnedArtifact::SamObjectTableAttempt { result_name } => {
                    cleanup_sam_object_table_attempt(cleanup_root, result_name, id).map(|_| ())
                }
                OwnedArtifact::ObjectTableAttempt { result_name } => {
                    cleanup_sam_object_table_attempt(cleanup_root, result_name, id).map(|_| ())
                }
                OwnedArtifact::ModelSegmentationAttempt { result_name } => {
                    cleanup_model_segmentation_attempt(cleanup_root, result_name, id)
                }
                OwnedArtifact::ModelTrainingAttempt { model_id } => {
                    cleanup_model_training_attempt(&self.model_registry_root, model_id, id)
                }
                // Unlisted level directories and the lock of an in-place pyramid build, as
                // recorded in the job's own `launch/pyramid-attempt.json`.
                OwnedArtifact::PyramidLevelsAttempt => {
                    crate::pyramid_job::cleanup_attempt(&directory, cleanup_root, id)
                }
            };
            if let Err(error) = result {
                let status = JobCleanupStatus {
                    owned_artifacts: owned,
                    removed_artifacts: removed,
                    remaining_artifacts: inventory.artifacts[index..]
                        .iter()
                        .map(OwnedArtifact::display_name)
                        .collect(),
                    error: Some(error.clone()),
                    updated_at_ms: now_ms(),
                };
                write_json_atomic(&directory.join("cleanup/status.json"), &status)?;
                return Err(error);
            }
            removed.push(artifact.display_name());
        }
        write_json_atomic(
            &directory.join("cleanup/status.json"),
            &JobCleanupStatus {
                owned_artifacts: owned,
                removed_artifacts: removed.clone(),
                remaining_artifacts: Vec::new(),
                error: None,
                updated_at_ms: now_ms(),
            },
        )?;
        append_lifecycle_transition(
            &directory.join("lifecycle.jsonl"),
            JobLifecycleState::Cleaning,
            Some("cleanupComplete"),
            Some(&format!("Removed {} owned artifacts", removed.len())),
            None,
        )
    }

    fn complete_failed_attempt(&self, id: &str, message: String) -> Result<(), String> {
        let marker = self.root.join(id).join("cleanup/failure.json");
        write_json_atomic(
            &marker,
            &FailureCleanupIntent {
                message: message.clone(),
            },
        )?;
        self.update(
            id,
            JobEvent::FailureCleanupStarted,
            "cleaning",
            0,
            1,
            "Removing output from the failed attempt",
        )?;
        match self.cleanup_cancelled_outputs(id) {
            Ok(()) => {
                let _ = fs::remove_file(marker);
                self.finish_failed(id, message)?;
                self.release_output_reservation(id);
            }
            Err(cleanup) => {
                self.finish_cleanup_failed(
                    id,
                    &format!("job failed: {message}; cleanup failed: {cleanup}"),
                )?;
            }
        }
        Ok(())
    }

    fn finish_failed(&self, id: &str, message: String) -> Result<(), String> {
        if message == "cancelled" {
            return Ok(());
        }
        let directory = self.root.join(id);
        append_text(&directory.join("stderr.log"), &(message.clone() + "\n"))?;
        let mut jobs = self.lock()?;
        let job = jobs.get_mut(id).ok_or("job disappeared")?;
        job.summary.state =
            JobStateMachine::apply(job.summary.state, JobEvent::Failed).map_err(str::to_owned)?;
        job.summary.finished_at_ms = Some(now_ms());
        job.summary.error = Some(message.clone());
        job.summary.progress.phase = "failed".into();
        job.summary.progress.message = message.clone();
        persist_summary(&self.root, &job.summary)?;
        drop(jobs);
        append_lifecycle_transition(
            &directory.join("lifecycle.jsonl"),
            JobLifecycleState::Failed,
            Some("failed"),
            Some(&message),
            None,
        )?;
        self.notify();
        Ok(())
    }

    fn update(
        &self,
        id: &str,
        event: JobEvent,
        phase: &str,
        completed: u64,
        total: u64,
        message: &str,
    ) -> Result<(), String> {
        let mut jobs = self.lock()?;
        let job = jobs.get_mut(id).ok_or("job disappeared")?;
        if matches!(event, JobEvent::Start | JobEvent::ExecutionStarted)
            && job.cancel.load(Ordering::Acquire)
        {
            return Err("cancelled".into());
        }
        let state = JobStateMachine::apply(job.summary.state, event).map_err(|message| {
            format!(
                "{message}: {:?} cannot apply {:?}",
                job.summary.state, event
            )
        })?;
        job.summary.state = state;
        if matches!(
            state,
            JobLifecycleState::Starting | JobLifecycleState::Running
        ) && job.summary.started_at_ms.is_none()
        {
            job.summary.started_at_ms = Some(now_ms());
        }
        if state.terminal() {
            job.summary.finished_at_ms = Some(now_ms());
        }
        if !matches!(
            state,
            JobLifecycleState::Failed | JobLifecycleState::Lost | JobLifecycleState::CleanupFailed
        ) {
            job.summary.error = None;
        }
        job.summary.progress = JobProgress {
            phase: phase.into(),
            completed,
            total,
            message: message.into(),
        };
        persist_summary(&self.root, &job.summary)?;
        append_lifecycle_transition(
            &self.root.join(id).join("lifecycle.jsonl"),
            state,
            Some(phase),
            Some(message),
            None,
        )?;
        drop(jobs);
        self.notify();
        Ok(())
    }

    /// Persist frequently changing progress without turning each sample into a lifecycle event.
    /// Lifecycle entries describe state/phase transitions; progress is the latest snapshot.
    fn update_progress(
        &self,
        id: &str,
        phase: &str,
        completed: u64,
        total: u64,
        message: &str,
    ) -> Result<(), String> {
        let mut jobs = self.lock()?;
        let job = jobs.get_mut(id).ok_or("job disappeared")?;
        if job.cancel.load(Ordering::Acquire) {
            return Err("cancelled".into());
        }
        job.summary.progress = JobProgress {
            phase: phase.into(),
            completed,
            total,
            message: message.into(),
        };
        persist_summary(&self.root, &job.summary)?;
        drop(jobs);
        self.notify();
        Ok(())
    }

    /// Load durable jobs and only then restart/reconcile work. Callers must install dataset-change
    /// hooks and the input-version validator before invoking this method.
    pub fn recover(
        &self,
        validator: DatasetVersionValidator,
        dataset_change_hooks: Vec<DatasetChangeHook>,
    ) -> Result<(), String> {
        self.input_version_validator
            .set(validator)
            .map_err(|_| "job input validator was already installed".to_owned())?;
        self.dataset_change_hooks
            .set(dataset_change_hooks)
            .map_err(|_| "job dataset-change hooks were already installed".to_owned())?;
        self.recover_incomplete_batch_admissions()?;
        let entries = fs::read_dir(self.root.as_ref())
            .map_err(|error| format!("read job root {}: {error}", self.root.display()))?;
        let mut jobs = self.lock()?;
        let mut reconcile = Vec::new();
        let mut restart = Vec::new();
        let mut recover_cancelled = Vec::new();
        let mut recover_succeeded = Vec::new();
        for entry in entries.flatten().filter(|entry| entry.path().is_dir()) {
            let directory = entry.path();
            let manifest = match read_json::<JobManifest>(&directory.join("manifest.json")) {
                Ok(value) => value,
                Err(_) => continue,
            };
            let mut summary = match read_json::<JobSummary>(&directory.join("status.json")) {
                Ok(value) => value,
                Err(_) => continue,
            };
            if !summary.state.terminal() {
                if directory.join("publication.json").is_file() {
                    summary.state =
                        JobStateMachine::apply(summary.state, JobEvent::RecoverPublishing)
                            .map_err(str::to_owned)?;
                    summary.finished_at_ms = None;
                    summary.progress.phase = "publishing".into();
                    summary.progress.message =
                        "Recovered output awaiting catalog publication".into();
                    persist_summary(&self.root, &summary)?;
                } else if summary.state == JobLifecycleState::AwaitingReview {
                    if !directory.join("review/artifacts.json").is_file()
                        || !directory.join("result.json").is_file()
                    {
                        mark_summary_lost(
                            &self.root,
                            &mut summary,
                            "Prepared review artifacts are unavailable after restart",
                        )?;
                    }
                } else if matches!(
                    summary.state,
                    JobLifecycleState::Cleaning | JobLifecycleState::CleanupFailed
                ) {
                    match read_json::<ResolvedJobInput>(&directory.join("launch/input.json")) {
                        Ok(_) => recover_cancelled.push(summary.id.clone()),
                        Err(error) => mark_summary_lost(
                            &self.root,
                            &mut summary,
                            &format!("Cleanup input is unavailable after restart: {error}"),
                        )?,
                    }
                } else {
                    let handle = read_backend_handle(&directory.join("launch/backend.json"));
                    let terminal = read_json::<Value>(&directory.join("launch/terminal.json"));
                    if terminal
                        .as_ref()
                        .ok()
                        .and_then(|value| value.get("outcome"))
                        .and_then(Value::as_str)
                        .is_some_and(|outcome| outcome == "succeeded" || outcome == "review")
                        && summary.state != JobLifecycleState::Cancelling
                    {
                        recover_succeeded.push(summary.id.clone());
                    } else if let Ok(handle) = handle {
                        match self
                            .backend_for_handle(&handle)
                            .and_then(|backend| backend.reconcile(&handle))
                        {
                            Ok(BackendState::Running) => {
                                summary.progress.message =
                                    "Reattached to running backend job".into();
                                persist_summary(&self.root, &summary)?;
                                reconcile.push((summary.id.clone(), handle));
                            }
                            Ok(BackendState::Exited)
                                if summary.state == JobLifecycleState::Cancelling =>
                            {
                                if handle.input_root().is_some()
                                    || directory.join("launch/input.json").is_file()
                                {
                                    recover_cancelled.push(summary.id.clone());
                                } else {
                                    mark_summary_lost(
                                        &self.root,
                                        &mut summary,
                                        "Cancelled backend ended but its output location is unavailable",
                                    )?;
                                }
                            }
                            Ok(BackendState::Exited) => {
                                mark_summary_lost(
                                    &self.root,
                                    &mut summary,
                                    "Backend job ended without durable terminal evidence",
                                )?;
                            }
                            Err(error) => mark_summary_lost(
                                &self.root,
                                &mut summary,
                                &format!("Backend reconciliation failed: {error}"),
                            )?,
                        }
                    } else if manifest.backend == "embeddedLocal"
                        && summary.state == JobLifecycleState::Cancelling
                    {
                        match read_json::<ResolvedJobInput>(&directory.join("launch/input.json")) {
                            Ok(_) => recover_cancelled.push(summary.id.clone()),
                            Err(error) => mark_summary_lost(
                                &self.root,
                                &mut summary,
                                &format!("Cancelled embedded job input is unavailable: {error}"),
                            )?,
                        }
                    } else if !directory.join("launch/intent.json").exists()
                        && summary.state == JobLifecycleState::Cancelling
                    {
                        match read_json::<ResolvedJobInput>(&directory.join("launch/input.json")) {
                            Ok(_) => recover_cancelled.push(summary.id.clone()),
                            Err(error) => mark_summary_lost(
                                &self.root,
                                &mut summary,
                                &format!("Cancelled queued job input is unavailable: {error}"),
                            )?,
                        }
                    } else if !directory.join("launch/intent.json").exists()
                        && matches!(
                            summary.state,
                            JobLifecycleState::Accepted | JobLifecycleState::Starting
                        )
                    {
                        match read_json::<ResolvedJobInput>(&directory.join("launch/input.json")) {
                            Ok(input) => {
                                summary.state =
                                    JobStateMachine::apply(summary.state, JobEvent::RecoverQueued)
                                        .map_err(str::to_owned)?;
                                summary.started_at_ms = None;
                                summary.progress.phase = "accepted".into();
                                summary.progress.message = "Recovered queued job".into();
                                persist_summary(&self.root, &summary)?;
                                append_lifecycle_transition(
                                    &directory.join("lifecycle.jsonl"),
                                    JobLifecycleState::Accepted,
                                    Some("accepted"),
                                    Some("Recovered queued job"),
                                    None,
                                )?;
                                restart.push((summary.id.clone(), input));
                            }
                            Err(error) => mark_summary_lost(
                                &self.root,
                                &mut summary,
                                &format!("Queued job input is unavailable after restart: {error}"),
                            )?,
                        }
                    } else {
                        mark_summary_lost(
                            &self.root,
                            &mut summary,
                            "Local process handle is missing after restart",
                        )?;
                    }
                }
            }
            let cancelled = matches!(
                summary.state,
                JobLifecycleState::Cancelling
                    | JobLifecycleState::Cleaning
                    | JobLifecycleState::CleanupFailed
            );
            let monitor_definition = manifest.definition_id.clone();
            jobs.insert(
                summary.id.clone(),
                StoredJob {
                    manifest,
                    summary,
                    cancel: Arc::new(AtomicBool::new(cancelled)),
                    monitor: Arc::new(Mutex::new(JobMonitor::new(
                        directory.join("progress/blockflow.jsonl"),
                        &monitor_definition,
                    ))),
                },
            );
        }
        drop(jobs);
        // Reservations are durable through the resolved launch input. Reconstruct them before
        // restarting any queued or reattached work so a new submission cannot claim the same
        // destination during recovery.
        if let Ok(jobs) = self.lock() {
            if let Ok(mut reservations) = self.output_reservations.lock() {
                for (id, _job) in jobs.iter().filter(|(_, job)| !job.summary.state.terminal()) {
                    if let Ok(input) =
                        read_json::<ResolvedJobInput>(&self.root.join(id).join("launch/input.json"))
                    {
                        if let Some(output) = input.separate_output {
                            reservations.insert(output.destination_root, id.clone());
                        }
                    }
                }
            }
        }
        for (id, handle) in reconcile {
            let store = self.clone();
            tokio::spawn(async move { store.reconcile_backend(id, handle).await });
        }
        for (id, input) in restart {
            let store = self.clone();
            tokio::spawn(async move { store.run_job(id, input).await });
        }
        for id in recover_cancelled {
            if self.root.join(&id).join("cleanup/failure.json").is_file() {
                let _ = self.resume_failed_cleanup(&id);
            } else {
                let _ = self.complete_cancellation(&id);
            }
        }
        for id in recover_succeeded {
            let _ = self.finish_succeeded_from_result(&id);
        }
        self.notify();
        Ok(())
    }

    fn recover_incomplete_batch_admissions(&self) -> Result<(), String> {
        let directory = self.root.join("launch-batches");
        let Ok(entries) = fs::read_dir(&directory) else {
            return Ok(());
        };
        for entry in entries.flatten().filter(|entry| {
            entry.path().extension().and_then(|value| value.to_str()) == Some("json")
        }) {
            let path = entry.path();
            let persisted = read_json::<PersistedJobBatch>(&path)?;
            if persisted.admission == BatchAdmissionState::Committed {
                continue;
            }
            for child in &persisted.result.jobs {
                let child_directory = self.root.join(&child.job_id.0);
                if child_directory.is_dir() {
                    fs::remove_dir_all(&child_directory).map_err(|error| {
                        format!(
                            "rollback incomplete batch child {}: {error}",
                            child_directory.display()
                        )
                    })?;
                }
            }
            remove_file_durable(&path)
                .map_err(|error| format!("remove incomplete batch {}: {error}", path.display()))?;
        }
        sync_directory(&directory)?;
        sync_directory(&self.root)
    }

    async fn reconcile_backend(&self, id: String, handle: BackendHandle) {
        let backend = match self.backend_for_handle(&handle) {
            Ok(backend) => backend,
            Err(error) => {
                let _ = self.finish_lost(&id, &error);
                return;
            }
        };
        while backend.poll(&handle).ok() == Some(BackendState::Running) {
            tokio::time::sleep(std::time::Duration::from_millis(750)).await;
        }
        let terminal = read_json::<Value>(&self.root.join(&id).join("launch/terminal.json"));
        let cancelling = self
            .lock()
            .ok()
            .and_then(|jobs| {
                jobs.get(&id).map(|job| {
                    matches!(
                        job.summary.state,
                        JobLifecycleState::Cancelling
                            | JobLifecycleState::Cleaning
                            | JobLifecycleState::CleanupFailed
                    )
                })
            })
            .unwrap_or(false);
        let result = if !cancelling
            && terminal
                .as_ref()
                .ok()
                .and_then(|value| value.get("outcome"))
                .and_then(Value::as_str)
                .is_some_and(|outcome| outcome == "succeeded" || outcome == "review")
        {
            self.finish_succeeded_from_result(&id)
        } else {
            if cancelling {
                self.complete_cancellation(&id)
            } else {
                self.finish_lost(
                    &id,
                    "Reattached local process ended without terminal evidence",
                )
            }
        };
        if let Err(error) = result {
            let _ = append_text(&self.root.join(&id).join("stderr.log"), &(error + "\n"));
        }
    }

    fn finish_lost(&self, id: &str, message: &str) -> Result<(), String> {
        let mut jobs = self.lock()?;
        let summary = &mut jobs.get_mut(id).ok_or("job disappeared")?.summary;
        mark_summary_lost(&self.root, summary, message)?;
        drop(jobs);
        self.notify();
        Ok(())
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, HashMap<String, StoredJob>>, String> {
        self.jobs
            .lock()
            .map_err(|_| "job store lock was poisoned".into())
    }
}

fn owned_artifact_inventory_for_kind(
    definition: BuiltinJobDefinition,
    manifest: &JobManifest,
) -> Result<OwnedArtifactInventory, String> {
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
    if definition == BuiltinJobDefinition::BeadLayerDistance {
        artifacts.push(OwnedArtifact::JobDirectory {
            relative_path: "artifacts".into(),
        });
    }
    if let JobOutputTarget::SeparateDataset {
        configured_root_id, ..
    } = &manifest.output
    {
        artifacts.push(OwnedArtifact::SeparateDatasetAttempt {
            configured_root_id: configured_root_id.clone(),
        });
    } else {
        match definition {
            BuiltinJobDefinition::SamWholeImage => {
                let payload: SamWholeImageJobPayload =
                    serde_json::from_value(manifest.payload.clone()).map_err(|error| {
                        format!("stored SAM payload is invalid for ownership: {error}")
                    })?;
                artifacts.push(OwnedArtifact::SamLabelAttempt {
                    result_name: payload.result_name.trim().into(),
                });
                artifacts.push(OwnedArtifact::SamObjectTableAttempt {
                    result_name: payload.result_name.trim().into(),
                });
            }
            BuiltinJobDefinition::TrainSamDecoder
            | BuiltinJobDefinition::LegacyTrainSam2Decoder => {
                let payload: TrainSamDecoderJobPayload =
                    serde_json::from_value(manifest.payload.clone()).map_err(|error| {
                        format!("stored training payload is invalid for ownership: {error}")
                    })?;
                artifacts.push(OwnedArtifact::ModelTrainingAttempt {
                    model_id: payload.output_model_id,
                });
                artifacts.push(OwnedArtifact::JobDirectory {
                    relative_path: "training".into(),
                });
            }
            BuiltinJobDefinition::BuildPyramid => {
                artifacts.push(OwnedArtifact::PyramidLevelsAttempt)
            }
            BuiltinJobDefinition::RenderMovie => artifacts.push(OwnedArtifact::JobDirectory {
                relative_path: "artifacts".into(),
            }),
            BuiltinJobDefinition::MeasureLabels => {
                let payload: MeasureLabelsJobPayload =
                    serde_json::from_value(manifest.payload.clone()).map_err(|error| {
                        format!("stored measurement payload is invalid: {error}")
                    })?;
                artifacts.push(OwnedArtifact::ObjectTableAttempt {
                    result_name: payload.result_name.trim().into(),
                });
            }
            BuiltinJobDefinition::Cellpose | BuiltinJobDefinition::Stardist => {
                let result_name = match definition {
                    BuiltinJobDefinition::Cellpose => {
                        serde_json::from_value::<CellposeJobPayload>(manifest.payload.clone())
                            .map(|payload| payload.result_name)
                            .map_err(|error| {
                                format!("stored Cellpose payload is invalid for ownership: {error}")
                            })?
                    }
                    BuiltinJobDefinition::Stardist => {
                        serde_json::from_value::<StardistJobPayload>(manifest.payload.clone())
                            .map(|payload| payload.result_name)
                            .map_err(|error| {
                                format!("stored StarDist payload is invalid for ownership: {error}")
                            })?
                    }
                    _ => unreachable!(),
                };
                artifacts.push(OwnedArtifact::ModelSegmentationAttempt {
                    result_name: result_name.trim().into(),
                });
            }
            _ => {}
        }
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
    let staging = registry_root.join(".staging").join(job_id);
    if staging.exists() {
        fs::remove_dir_all(&staging)
            .map_err(|error| format!("remove model staging {}: {error}", staging.display()))?;
    }
    let model_root = registry_root.join("models").join(model_id);
    if model_root.is_dir() {
        for entry in fs::read_dir(&model_root).map_err(|error| error.to_string())? {
            let entry = entry.map_err(|error| error.to_string())?;
            if !entry
                .file_type()
                .map_err(|error| error.to_string())?
                .is_dir()
            {
                continue;
            }
            let marker = entry.path().join(".rozt-job-owner.json");
            let owned = fs::read(&marker)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .and_then(|value| {
                    value
                        .get("jobId")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .is_some_and(|owner| owner == job_id);
            if owned {
                fs::remove_dir_all(entry.path()).map_err(|error| {
                    format!(
                        "remove trained model revision {}: {error}",
                        entry.path().display()
                    )
                })?;
            }
        }
        if fs::read_dir(&model_root)
            .map_err(|error| error.to_string())?
            .next()
            .is_none()
        {
            fs::remove_dir(&model_root).map_err(|error| error.to_string())?;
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
) -> Result<(), String> {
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
        return Ok(());
    }

    let mut current = root.path.clone();
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return Err("job output path contains a non-normal component".into());
        };
        current.push(name);
        match fs::symlink_metadata(&current) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() {
                    return Err(format!(
                        "job output path traverses symbolic link {}; start with --allow-job-output-symlinks only for a trusted layout",
                        current.display()
                    ));
                }
                if !metadata.is_dir() {
                    return Err(format!(
                        "job output parent component is not a directory: {}",
                        current.display()
                    ));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && create_parent => {
                fs::create_dir(&current).map_err(|error| {
                    format!("create output directory {}: {error}", current.display())
                })?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => {
                return Err(format!(
                    "inspect output directory {}: {error}",
                    current.display()
                ));
            }
        }
    }
    for leaf in leaves {
        if let Ok(metadata) = fs::symlink_metadata(leaf) {
            if metadata.file_type().is_symlink() {
                return Err(format!(
                    "job output path is a symbolic link: {}",
                    leaf.display()
                ));
            }
        }
    }
    Ok(())
}

fn remove_owned_tree(root: &Path, job_id: &str) -> Result<(), String> {
    if !root.exists() {
        return Ok(());
    }
    verify_attempt_owner(root, job_id)?;
    fs::remove_dir_all(root).map_err(|error| format!("remove {}: {error}", root.display()))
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
    validate_output_paths(
        root,
        parent,
        [
            &output.destination_root,
            &output.staging_root,
            &output.backup_root,
        ],
        false,
    )?;
    remove_owned_tree(&output.staging_root, job_id)?;
    remove_owned_tree(&output.destination_root, job_id)?;
    if output.backup_root.exists() {
        if output.destination_root.exists() {
            return Err(
                "cannot restore separate-output backup over an existing destination".into(),
            );
        }
        fs::rename(&output.backup_root, &output.destination_root).map_err(|error| {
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
    validate_output_paths(
        root,
        parent,
        [
            &output.destination_root,
            &output.staging_root,
            &output.backup_root,
        ],
        false,
    )?;
    if output.destination_root.exists() {
        if verify_attempt_owner(&output.destination_root, job_id).is_ok() {
            return Ok(());
        }
        if output.conflict_policy == JobOutputConflictPolicy::Fail {
            return Err(format!(
                "separate output already exists: {}",
                output.destination_root.display()
            ));
        }
        if output.backup_root.exists() {
            return Err(format!(
                "replacement backup already exists: {}",
                output.backup_root.display()
            ));
        }
        fs::rename(&output.destination_root, &output.backup_root).map_err(|error| {
            format!(
                "stage existing output {} for replacement: {error}",
                output.destination_root.display()
            )
        })?;
    }
    if !output.staging_root.exists() {
        if output.backup_root.exists() {
            let _ = fs::rename(&output.backup_root, &output.destination_root);
        }
        return Err("separate output staging disappeared before publication".into());
    }
    verify_attempt_owner(&output.staging_root, job_id)?;
    if let Err(error) = fs::rename(&output.staging_root, &output.destination_root) {
        if output.backup_root.exists() {
            let _ = fs::rename(&output.backup_root, &output.destination_root);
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
    let owned = |directory: &Path| -> Result<bool, String> {
        let marker = directory.join(".rozt-job-owner.json");
        let bytes = match fs::read(&marker) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(format!("read {}: {error}", marker.display())),
        };
        let value: Value = serde_json::from_slice(&bytes)
            .map_err(|error| format!("parse {}: {error}", marker.display()))?;
        Ok(value.get("jobId").and_then(Value::as_str) == Some(job_id))
    };
    let mut removed = Vec::new();
    let staging_prefix = format!(".{result_name}.rozt-{job_id}");
    for entry in fs::read_dir(&tables_root)
        .map_err(|error| format!("read {}: {error}", tables_root.display()))?
    {
        let entry = entry.map_err(|error| error.to_string())?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(&staging_prefix)
            && name.ends_with(".partial")
            && entry.path().is_dir()
            && owned(&entry.path())?
        {
            fs::remove_dir_all(entry.path())
                .map_err(|error| format!("remove object-table staging {name}: {error}"))?;
            removed.push(name);
        }
    }
    let destination = tables_root.join(result_name);
    if destination.is_dir() && owned(&destination)? {
        fs::remove_dir_all(&destination)
            .map_err(|error| format!("remove object table {}: {error}", destination.display()))?;
        removed.push(result_name.into());
    }
    let backup = tables_root.join(format!(".{result_name}.rozt-{job_id}.backup"));
    if backup.is_dir() {
        if destination.exists() {
            return Err(format!(
                "cannot restore pre-existing object table because {} is occupied",
                destination.display()
            ));
        }
        fs::rename(&backup, &destination).map_err(|error| {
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
    let lock = labels_root.join(format!(".{result_name}.rozt.lock"));
    let label = labels_root.join(result_name);
    let table = tables_root.join(result_name);
    let work = labels_root.join(format!(".{result_name}-blockflow-work"));
    let marker_owned = |path: &Path| -> Result<bool, String> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(format!("read {}: {error}", path.display())),
        };
        let value: Value = serde_json::from_slice(&bytes)
            .map_err(|error| format!("parse {}: {error}", path.display()))?;
        Ok(value.get("jobId").and_then(Value::as_str) == Some(job_id))
    };
    let lock_owned = marker_owned(&lock)?;
    let label_owned = marker_owned(&label.join(".rozt-job-owner.json"))?;
    let table_owned = marker_owned(&table.join(".rozt-job-owner.json"))?;
    if !lock_owned && !label_owned && !table_owned {
        if label.exists() || table.exists() || work.exists() {
            return Err("model output exists without this attempt's ownership marker".into());
        }
        return Ok(());
    }
    for path in [&work, &label, &table] {
        if path.is_dir() {
            fs::remove_dir_all(path).map_err(|error| {
                format!("remove cancelled model output {}: {error}", path.display())
            })?;
        }
    }
    if lock_owned && lock.is_file() {
        fs::remove_file(&lock)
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

fn validate_payload_for_kind(kind: BuiltinJobDefinition, value: Value) -> Result<Value, String> {
    let definition = kind.id();
    match kind {
        BuiltinJobDefinition::BeadLayerDistance => {
            let value = if value.is_null() { json!({}) } else { value };
            let payload: rozt_bead_job::Payload = serde_json::from_value(value)
                .map_err(|error| format!("invalid bead analysis payload: {error}"))?;
            payload.validate()?;
            serde_json::to_value(payload).map_err(|error| error.to_string())
        }
        BuiltinJobDefinition::InspectDataset => {
            let value = if value.is_null() { json!({}) } else { value };
            let payload = decode_job_payload::<InspectDatasetJob>(definition, value)?;
            serde_json::to_value(payload).map_err(|error| error.to_string())
        }
        BuiltinJobDefinition::InspectDatasetProcess => {
            let value = if value.is_null() { json!({}) } else { value };
            let payload = decode_job_payload::<InspectDatasetProcessJob>(definition, value)?;
            serde_json::to_value(payload).map_err(|error| error.to_string())
        }
        BuiltinJobDefinition::SamWholeImage => {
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
        BuiltinJobDefinition::TrainSamDecoder => {
            validate_training_payload::<TrainSamDecoderJob>(definition, value)
        }
        BuiltinJobDefinition::LegacyTrainSam2Decoder => {
            validate_training_payload::<LegacyTrainSam2DecoderJob>(definition, value)
        }
        BuiltinJobDefinition::MeasureLabels => {
            let payload = decode_job_payload::<MeasureLabelsJob>(definition, value)?;
            let safe_name = |name: &str| {
                let name = name.trim();
                !name.is_empty()
                    && !name.starts_with('.')
                    && !name.contains('/')
                    && !name.contains('\\')
            };
            if !safe_name(&payload.label_name) || !safe_name(&payload.result_name) {
                return Err("label and result names must each be one safe path component".into());
            }
            serde_json::to_value(payload).map_err(|error| error.to_string())
        }
        BuiltinJobDefinition::BuildPyramid => {
            let value = if value.is_null() { json!({}) } else { value };
            let payload = decode_job_payload::<BuildPyramidJob>(definition, value)?;
            crate::pyramid_job::validate_payload(&payload)?;
            serde_json::to_value(payload).map_err(|error| error.to_string())
        }
        BuiltinJobDefinition::ConvertOmeZarr => {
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
        BuiltinJobDefinition::RenderMovie => {
            let payload = decode_job_payload::<RenderMovieJob>(definition, value)?;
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
        BuiltinJobDefinition::Cellpose => {
            let payload = decode_job_payload::<CellposeJob>(definition, value)?;
            validate_model_payload(
                definition,
                &payload.result_name,
                payload.halo,
                &payload.blocks,
            )?;
            if payload.batch_size == 0
                || payload.replace
                || payload
                    .diameter
                    .is_some_and(|value| !value.is_finite() || value <= 0.0)
                || !payload.cellprob_threshold.is_finite()
                || !payload.flow_threshold.is_finite()
                || !payload.empty_below.is_finite()
            {
                return Err(format!("invalid {definition} model parameters"));
            }
            serde_json::to_value(payload).map_err(|error| error.to_string())
        }
        BuiltinJobDefinition::Stardist => {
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
                || probability
                    .is_some_and(|value| !value.is_finite() || !(0.0..=1.0).contains(&value))
                || nms.is_some_and(|value| !value.is_finite() || !(0.0..=1.0).contains(&value))
                || !payload.empty_below.is_finite()
            {
                return Err(format!("invalid {definition} model parameters"));
            }
            serde_json::to_value(payload).map_err(|error| error.to_string())
        }
        BuiltinJobDefinition::RegisterMerge => {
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
                    .is_none_or(|indices| indices.len() != payload.moving_datasets.len() + 1)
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
        BuiltinJobDefinition::BuildCollection => {
            let payload = decode_job_payload::<BuildCollectionJob>(definition, value)?;
            validate_collection_payload(definition, payload)
        }
    }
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

fn mark_summary_lost(root: &Path, summary: &mut JobSummary, message: &str) -> Result<(), String> {
    summary.state = JobStateMachine::apply(summary.state, JobEvent::Lost).map_err(str::to_owned)?;
    summary.finished_at_ms = Some(now_ms());
    summary.error = Some(message.into());
    summary.progress.phase = "lost".into();
    summary.progress.message = message.into();
    persist_summary(root, summary)?;
    append_lifecycle_transition(
        &root.join(&summary.id).join("lifecycle.jsonl"),
        JobLifecycleState::Lost,
        Some("lost"),
        Some(message),
        None,
    )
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

fn append_lifecycle_transition(
    path: &Path,
    state: JobLifecycleState,
    phase: Option<&str>,
    message: Option<&str>,
    actor: Option<&str>,
) -> Result<(), String> {
    append_jsonl(
        path,
        &JobLifecycleEvent::Transition {
            at_ms: now_ms(),
            state,
            phase: phase.map(str::to_owned),
            message: message.map(str::to_owned),
            actor: actor.map(str::to_owned),
        },
    )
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
        let value = bead.validate_payload(json!({})).unwrap();
        assert_eq!(value["distanceCapUm"], 600.0);
        assert_eq!(value["stainedEpithelium"], false);
        for value in [
            json!({"distanceCapUm":0}),
            json!({"zarr":"/source"}),
            json!({"maxSamples":0}),
        ] {
            assert!(bead.validate_payload(value).is_err());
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
        store
            .submit_deferred_for_batch(
                conversion_request("published.ome.zarr"),
                root.path().join("upload"),
                root.path().join("upload"),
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
    fn legacy_result_and_lifecycle_files_decode_at_the_persistence_boundary() {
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
        let lifecycle = decode_legacy_lifecycle_event(
            json!({"atMs":9,"state":"cleanup_complete","removed":["scratch"]}),
        )
        .unwrap();
        assert_eq!(
            lifecycle,
            JobLifecycleEvent::Transition {
                at_ms: 9,
                state: JobLifecycleState::Cleaning,
                phase: Some("cleanupComplete".into()),
                message: None,
                actor: None,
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
}
