use crate::{
    AnnotationSnapshot, CanonicalDatasetId, DatasetId, DatasetVersion, JobId, JobLifecycleEvent,
    JobResultDocument, PinnedDatasetVersion, SequencedJobExecutionEvent,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Stable browser/server contract for durable background work. Job-specific payloads remain JSON,
/// but every registered definition deserializes that value into its own strict Rust type before a
/// job is accepted and again before it runs.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobSubmission {
    pub definition_id: String,
    pub input_dataset: DatasetId,
    /// Concrete publication generation pinned by typed batch admission. Zero is retained only for
    /// legacy V1 submissions which predate dataset versioning.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_legacy_optional_dataset_version"
    )]
    pub input_dataset_version: Option<DatasetVersion>,
    #[serde(default)]
    pub payload: serde_json::Value,
    #[serde(default)]
    pub output: JobOutputTarget,
}

/// Versioned payload for the built-in dataset inspection job. Both the server validator and the
/// out-of-process runner deserialize this exact type.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InspectDatasetJobPayload {
    #[serde(default)]
    pub include_hidden: bool,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConvertOmeZarrJobPayload {
    pub upload_id: String,
    pub input_file: String,
    #[serde(default)]
    pub series: Vec<usize>,
    #[serde(default = "default_conversion_chunk")]
    pub chunk_zyx: [usize; 3],
    #[serde(default = "default_conversion_target_size")]
    pub target_min_size: u32,
    #[serde(default)]
    pub compression: ConversionCompression,
    #[serde(default = "default_conversion_compression_level")]
    pub compression_level: i32,
    #[serde(default)]
    pub downsampling: ConversionDownsampling,
}

fn default_conversion_chunk() -> [usize; 3] {
    [32, 64, 64]
}
fn default_conversion_target_size() -> u32 {
    256
}
fn default_conversion_compression_level() -> i32 {
    3
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ConversionCompression {
    #[default]
    Zstd,
    Blosc,
    None,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ConversionDownsampling {
    Nearest,
    #[default]
    Average,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UploadCreateRequest {
    pub files: Vec<UploadFileSpec>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UploadFileSpec {
    pub name: String,
    pub size: u64,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UploadFileStatus {
    pub index: usize,
    pub name: String,
    pub size: u64,
    pub received: u64,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UploadSessionSummary {
    pub id: String,
    pub files: Vec<UploadFileStatus>,
    pub complete: bool,
    pub chunk_size: usize,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MeasureLabelsJobPayload {
    pub label_name: String,
    pub result_name: String,
    #[serde(default)]
    pub channel: u32,
    #[serde(default)]
    pub timepoint: u32,
    #[serde(default)]
    pub replace: bool,
}

/// Register consecutive image rounds on a shared channel and merge their channels into one
/// OME-Zarr. `moving_datasets` contains registry names; the server resolves them to allowed paths.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RegisterMergeJobPayload {
    pub moving_datasets: Vec<String>,
    pub registration_channel: String,
    /// Server-resolved source channel indices in reference + moving-dataset order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_channel_indices: Option<Vec<usize>>,
    #[serde(default = "default_registration_level")]
    pub level: usize,
    #[serde(default = "default_registration_window")]
    pub window: u32,
    #[serde(default = "default_registration_step")]
    pub step: u32,
    #[serde(default = "default_registration_search")]
    pub maximum_shift: u32,
    #[serde(default = "default_registration_grid")]
    pub bspline_grid: u32,
    #[serde(default = "default_registration_lambda")]
    pub bspline_lambda: f64,
    #[serde(default = "default_registration_chunk")]
    pub chunk_size: usize,
}

fn default_registration_level() -> usize {
    6
}
fn default_registration_window() -> u32 {
    512
}
fn default_registration_step() -> u32 {
    512
}
fn default_registration_search() -> u32 {
    64
}
fn default_registration_grid() -> u32 {
    6
}
fn default_registration_lambda() -> f64 {
    0.001
}
fn default_registration_chunk() -> usize {
    512
}

/// Payload of `dataset.build-pyramid`: append coarser intensity levels to the dataset's image
/// group. The storage layout of the new levels is not a payload choice: the job always writes
/// levels the viewer can render (unsharded, page-sized chunks; see the server's `pyramid_job`).
#[derive(Clone, Debug, Default, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BuildPyramidJobPayload {
    #[serde(default)]
    pub method: PyramidDownsampleMethod,
    /// Stop once the largest spatial extent is at most this. `None` lets the job choose the
    /// largest value whose coarsest level still fits a whole-volume 3D overview.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_size: Option<u32>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PyramidDownsampleMethod {
    #[default]
    Mean,
    Max,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamWholeImageJobPayload {
    pub result_name: String,
    #[serde(default)]
    pub channel: u32,
    #[serde(default)]
    pub timepoint: u32,
    #[serde(default = "default_sam_points_per_side")]
    pub points_per_side: u32,
    #[serde(default = "default_sam_points_per_batch")]
    pub points_per_batch: u32,
    #[serde(default = "default_sam_window")]
    pub window_size: u32,
    #[serde(default = "default_sam_overlap")]
    pub overlap: u32,
    #[serde(default)]
    pub minimum_area: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub z_start: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub z_end: Option<u32>,
    #[serde(default = "default_review_before_publish")]
    pub review_before_publish: bool,
}

/// Typed request and durable manifest payload for native SAM decoder fine-tuning. The browser
/// sends only stable IDs and hyperparameters. Before submission the server replaces `snapshot`
/// with trusted snapshot and parent-runtime metadata; JSON schema deliberately hides those
/// internal fields.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrainSamDecoderJobPayload {
    pub snapshot_id: String,
    pub base_model_revision_id: String,
    pub output_model_id: String,
    pub output_display_name: String,
    #[serde(default = "default_training_epochs")]
    pub epochs: u32,
    #[serde(default = "default_training_learning_rate")]
    pub learning_rate: f64,
    #[serde(default = "default_training_weight_decay")]
    pub weight_decay: f64,
    #[serde(default)]
    pub random_seed: u64,
    /// Server-hydrated immutable input. Clients cannot select paths or replace snapshot contents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub snapshot: Option<AnnotationSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub base_model_family: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub base_runtime_id: Option<String>,
}

/// Preferred model-neutral name. The original type name remains a source-compatible alias for
/// stored manifests and older clients; serde field names are unchanged.
pub type TrainSam2DecoderJobPayload = TrainSamDecoderJobPayload;

const fn default_training_epochs() -> u32 {
    5
}

const fn default_training_learning_rate() -> f64 {
    1e-5
}

const fn default_training_weight_decay() -> f64 {
    1e-4
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CellposeJobPayload {
    pub result_name: String,
    #[serde(default)]
    pub channel: u32,
    #[serde(default = "default_model_halo")]
    pub halo: u32,
    #[serde(default = "default_model_blocks")]
    pub blocks: Vec<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diameter: Option<f32>,
    #[serde(default)]
    pub cellprob_threshold: f32,
    #[serde(default = "default_cellpose_flow_threshold")]
    pub flow_threshold: f32,
    #[serde(default = "default_model_min_size")]
    pub minimum_size: u32,
    #[serde(default = "default_cellpose_batch")]
    pub batch_size: u32,
    #[serde(default)]
    pub empty_below: f64,
    #[serde(default)]
    pub replace: bool,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StardistJobPayload {
    pub result_name: String,
    #[serde(default)]
    pub channel: u32,
    #[serde(default = "default_model_halo")]
    pub halo: u32,
    #[serde(default = "default_model_blocks")]
    pub blocks: Vec<u32>,
    #[serde(default)]
    pub low: f32,
    #[serde(default = "default_stardist_high")]
    pub high: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probability_threshold: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nms_threshold: Option<f32>,
    #[serde(default)]
    pub empty_below: f64,
    #[serde(default)]
    pub replace: bool,
}

const fn default_model_halo() -> u32 {
    64
}
fn default_model_blocks() -> Vec<u32> {
    vec![512, 1024, 2048]
}
const fn default_cellpose_flow_threshold() -> f32 {
    0.4
}
const fn default_model_min_size() -> u32 {
    15
}
const fn default_cellpose_batch() -> u32 {
    8
}
const fn default_stardist_high() -> f32 {
    255.0
}

const fn default_sam_points_per_side() -> u32 {
    32
}
const fn default_sam_points_per_batch() -> u32 {
    32
}
const fn default_sam_window() -> u32 {
    1024
}
const fn default_sam_overlap() -> u32 {
    128
}

const fn default_review_before_publish() -> bool {
    true
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum JobOutputTarget {
    InInputDataset {
        #[serde(default, skip_serializing_if = "Option::is_none", alias = "group_name")]
        group_name: Option<String>,
        #[serde(default, alias = "conflict_policy")]
        conflict_policy: JobOutputConflictPolicy,
    },
    SeparateDataset {
        #[serde(alias = "configured_root_id")]
        configured_root_id: String,
        #[serde(alias = "relative_name")]
        relative_name: String,
        #[serde(default, alias = "conflict_policy")]
        conflict_policy: JobOutputConflictPolicy,
    },
}

impl Default for JobOutputTarget {
    fn default() -> Self {
        Self::InInputDataset {
            group_name: None,
            conflict_policy: JobOutputConflictPolicy::Fail,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum JobOutputConflictPolicy {
    #[default]
    Fail,
    Replace,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobOutputRootSummary {
    pub id: String,
    pub display_name: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum JobLifecycleState {
    Accepted,
    Starting,
    Running,
    Paused,
    AwaitingReview,
    Cancelling,
    Cleaning,
    CleanupFailed,
    Cancelled,
    Succeeded,
    Failed,
    Lost,
}

/// An input's scheduler-visible access. Writers are exclusive with every reader and writer of the
/// same dataset; namespaces document the scientific data that will be published.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum DatasetAccess {
    Read,
    Write { namespaces: Vec<String> },
}

/// Durable, execution-ready locations for one pinned input. These are persisted with the pin so a
/// scheduler never has to re-resolve a mutable catalog name after admission.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PinnedDatasetLocator {
    pub image_root: std::path::PathBuf,
    pub feature_root: std::path::PathBuf,
}

/// Complete durable identity of one dataset consumed by a job attempt.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PinnedDatasetInput {
    pub dataset_id: DatasetId,
    pub expected_version: PinnedDatasetVersion,
    /// Empty only while decoding a V1 manifest; recovery hydrates it from `launch/input.json`
    /// before the input reaches the scheduler.
    #[serde(default)]
    pub locator: PinnedDatasetLocator,
    /// Immutable source generation recorded at admission. New jobs use the catalog publication
    /// generation; V1 manifests are upgraded at the persistence boundary.
    #[serde(default)]
    pub source_revision: String,
    pub access: DatasetAccess,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JobEvent {
    Start,
    ExecutionStarted,
    Pause,
    Resume,
    ReviewReady,
    PublicationStarted,
    CancelRequested,
    CleanupStarted,
    FailureCleanupStarted,
    CleanupFailed,
    CleanupRetried,
    Cancelled,
    Succeeded,
    Failed,
    Lost,
    RecoverQueued,
    RecoverPublishing,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobCapabilities {
    pub can_cancel: bool,
    pub can_pause: bool,
    pub can_resume: bool,
    pub can_retry: bool,
    pub can_retry_cleanup: bool,
    pub can_clear: bool,
    pub can_approve_review: bool,
    pub can_reject_review: bool,
}

/// Exhaustive lifecycle reducer. Runtime code must express a state change as an event, so an
/// asynchronous completion cannot silently replace a concurrent cancellation or terminal result.
pub struct JobStateMachine;

impl JobStateMachine {
    pub const fn apply(
        state: JobLifecycleState,
        event: JobEvent,
    ) -> Result<JobLifecycleState, &'static str> {
        use JobEvent as E;
        use JobLifecycleState as S;
        match (state, event) {
            (S::Accepted, E::Start) => Ok(S::Starting),
            (S::Starting, E::ExecutionStarted) => Ok(S::Running),
            (S::Running, E::Pause) => Ok(S::Paused),
            (S::Paused, E::Resume) => Ok(S::Running),
            (S::Starting | S::Running, E::ReviewReady) => Ok(S::AwaitingReview),
            (S::Running | S::AwaitingReview, E::PublicationStarted) => Ok(S::Running),
            (
                S::Accepted | S::Starting | S::Running | S::Paused | S::AwaitingReview,
                E::CancelRequested,
            ) => Ok(S::Cancelling),
            (S::Cancelling, E::CleanupStarted) => Ok(S::Cleaning),
            (S::Accepted | S::Starting | S::Running | S::Paused, E::FailureCleanupStarted) => {
                Ok(S::Cleaning)
            }
            (S::Cleaning, E::CleanupFailed) => Ok(S::CleanupFailed),
            (S::CleanupFailed, E::CleanupRetried) => Ok(S::Cleaning),
            (S::Cleaning, E::Cancelled) => Ok(S::Cancelled),
            (S::Starting | S::Running | S::AwaitingReview, E::Succeeded) => Ok(S::Succeeded),
            (S::Accepted | S::Starting | S::Running | S::Paused | S::Cleaning, E::Failed) => {
                Ok(S::Failed)
            }
            (
                S::Accepted
                | S::Starting
                | S::Running
                | S::Paused
                | S::AwaitingReview
                | S::Cancelling
                | S::Cleaning
                | S::CleanupFailed,
                E::Lost,
            ) => Ok(S::Lost),
            (S::Accepted | S::Starting, E::RecoverQueued) => Ok(S::Accepted),
            (S::Accepted | S::Starting | S::Running | S::AwaitingReview, E::RecoverPublishing) => {
                Ok(S::Running)
            }
            _ => Err("illegal job lifecycle transition"),
        }
    }
}

impl JobLifecycleState {
    pub const fn terminal(self) -> bool {
        matches!(
            self,
            Self::Cancelled | Self::Succeeded | Self::Failed | Self::Lost
        )
    }

    pub const fn capabilities(self, supports_pause: bool) -> JobCapabilities {
        use JobLifecycleState as S;
        JobCapabilities {
            can_cancel: matches!(
                self,
                S::Accepted | S::Starting | S::Running | S::Paused | S::AwaitingReview
            ),
            can_pause: supports_pause && matches!(self, S::Running),
            can_resume: supports_pause && matches!(self, S::Paused),
            can_retry: matches!(self, S::Failed | S::Lost | S::Cancelled),
            can_retry_cleanup: matches!(self, S::CleanupFailed),
            can_clear: matches!(self, S::Cancelled | S::Succeeded | S::Failed | S::Lost),
            can_approve_review: matches!(self, S::AwaitingReview),
            can_reject_review: matches!(self, S::AwaitingReview),
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobResources {
    pub profile_id: String,
    #[serde(default = "default_local_backend")]
    pub backend: String,
    pub cpus_per_node: u32,
    pub maximum_memory_per_node: u64,
    pub gpus_per_node: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_kind: Option<String>,
    #[serde(default)]
    pub wall_time_seconds: u64,
    #[serde(default)]
    pub scratch_bytes: u64,
    #[serde(default)]
    pub local_concurrency: u32,
}

fn default_local_backend() -> String {
    "localProcess".into()
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobDefinitionSummary {
    pub id: String,
    pub version: u32,
    pub name: String,
    pub description: String,
    pub payload_schema: serde_json::Value,
    pub profile: JobResources,
    #[serde(default)]
    pub supports_pause: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact: Option<JobArtifact>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum JobNotificationReason {
    Connected,
    Lifecycle,
    Progress,
    Resync,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobNotification {
    pub revision: u64,
    pub reason: JobNotificationReason,
}

/// Authoritative, revisioned projection of the job list. Consumers apply removals first and then
/// upserts; a newly connected consumer receives every current job as an upsert. Unlike the legacy
/// notification this carries lifecycle state directly, so clients never derive it from logs.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobProjectionEvent {
    pub revision: u64,
    pub upserts: Vec<JobSummary>,
    pub removals: Vec<JobId>,
    /// Dataset-local state changed outside the job list. Carrying it on the already persistent
    /// projection stream gives every connected viewer live invalidation without per-tab polling.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dataset_changes: Vec<DatasetChangeEvent>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetChangeEvent {
    pub dataset_id: CanonicalDatasetId,
    pub kind: DatasetChangeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DatasetChangeKind {
    ObjectReview,
    LabelReview,
    SegmentMap,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobArtifact {
    pub kind: JobArtifactKind,
    pub identity: String,
    pub sha256: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum JobArtifactKind {
    CompiledIn,
    Executable,
    Model,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobProgress {
    pub phase: String,
    pub completed: u64,
    pub total: u64,
    pub message: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobSummary {
    pub id: String,
    pub display_name: String,
    pub definition_id: String,
    pub definition_version: u32,
    pub input_dataset: DatasetId,
    pub output: JobOutputTarget,
    pub backend: String,
    pub state: JobLifecycleState,
    pub submitted_at_ms: u64,
    pub started_at_ms: Option<u64>,
    pub finished_at_ms: Option<u64>,
    #[serde(default)]
    pub last_heartbeat_at_ms: Option<u64>,
    pub submitter: String,
    pub progress: JobProgress,
    pub resources: JobResources,
    pub retry_of: Option<String>,
    pub error: Option<String>,
    /// Actions admitted by the server for this exact durable state and job definition.
    #[serde(default)]
    pub capabilities: JobCapabilities,
}

/// A job-owned label pyramid that may be viewed before atomic publication. The browser receives
/// only logical identity and array geometry; the server keeps its staging filesystem path private.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobLabelPreviewSummary {
    pub job_id: String,
    pub input_dataset: DatasetId,
    pub shape_xyz: [u32; 3],
    pub levels: Vec<[u32; 3]>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobManifest {
    pub schema_version: u32,
    pub id: String,
    pub definition_id: String,
    pub definition_version: u32,
    pub input_dataset: DatasetId,
    /// Durable primary input generation. Missing or zero-valued V1 fields decode as `None`; every
    /// newly admitted built-in job persists a nonzero pin.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_legacy_optional_pinned_version"
    )]
    pub input_dataset_version: Option<PinnedDatasetVersion>,
    /// Every primary and secondary dataset pin, including access intent. Older manifests omit the
    /// list and retain their single-primary compatibility behavior.
    #[serde(default)]
    pub inputs: Vec<PinnedDatasetInput>,
    pub submitted_at_ms: u64,
    pub submitter: String,
    pub backend: String,
    /// Installed compute-backend implementation version. V1 manifests omitted this field;
    /// `None` remains an explicit legacy identity rather than being serialized as a guessed
    /// current version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend_version: Option<u32>,
    pub payload_schema: String,
    pub payload_version: u32,
    pub payload: serde_json::Value,
    pub output: JobOutputTarget,
    pub resources: JobResources,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact: Option<JobArtifact>,
    /// Optional fixed executable/model implementation invoked by the trusted ROZT launcher.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub implementation_artifact: Option<JobArtifact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_artifact: Option<JobArtifact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weights_artifact: Option<JobArtifact>,
    pub retry_of: Option<String>,
}

fn deserialize_legacy_optional_dataset_version<'de, D>(
    deserializer: D,
) -> Result<Option<DatasetVersion>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<DatasetVersion>::deserialize(deserializer)?.filter(|version| version.0 != 0))
}

fn deserialize_legacy_optional_pinned_version<'de, D>(
    deserializer: D,
) -> Result<Option<PinnedDatasetVersion>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let version = Option::<DatasetVersion>::deserialize(deserializer)?;
    version
        .filter(|version| version.0 != 0)
        .map(PinnedDatasetVersion::try_from)
        .transpose()
        .map_err(serde::de::Error::custom)
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobDetail {
    pub summary: JobSummary,
    pub manifest: JobManifest,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<JobResultDocument>,
    #[serde(default)]
    pub lifecycle: Vec<JobLifecycleEvent>,
    pub stdout: String,
    pub stderr: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup: Option<JobCleanupStatus>,
    /// Viewer handoffs emitted by Blockflow or derived from a published output. The URL remains
    /// opaque to Blockflow; ROZT owns and resolves shared-view snapshots.
    #[serde(default)]
    pub viewer_links: Vec<JobViewerLink>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobViewerLink {
    pub label: String,
    pub dataset_id: String,
    /// Cross-dataset analysis workspace opened by this link. Dataset links leave this absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collection_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_view_url: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobCleanupStatus {
    pub owned_artifacts: Vec<String>,
    pub removed_artifacts: Vec<String>,
    pub remaining_artifacts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub updated_at_ms: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum JobTileState {
    Pending,
    Running,
    Computed,
    ShortCircuited,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobProgressTile {
    pub index: [usize; 3],
    pub state: JobTileState,
    pub operations: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobPhaseProgress {
    pub phase: usize,
    pub admitted: u64,
    pub completed: u64,
    pub total: u64,
    pub percent: f64,
    pub tiles: Vec<JobProgressTile>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobRunProgress {
    pub stream_offset: u64,
    pub corrupt_lines: u64,
    pub percent: f64,
    pub elapsed_ms: u64,
    pub eta_ms: Option<u64>,
    pub outcome: Option<String>,
    pub events_dropped: u64,
    pub detail_complete: bool,
    pub phases: Vec<JobPhaseProgress>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobEventPage {
    pub events: Vec<SequencedJobExecutionEvent>,
    pub next_sequence: u64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobLogSlice {
    pub offset: u64,
    pub next_offset: u64,
    pub end: bool,
    pub text: String,
}
