//! Shared wire contracts used by both the ROZT server and browser.
//!
//! Query types live here so Rust checks both ends of a request. All public query contracts reject
//! unknown fields: a spelling mismatch must become a visible HTTP 400 rather than silently
//! disabling a filter.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NoParameters {}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApiProblem {
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_revision: Option<u64>,
}

impl ApiProblem {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            details: None,
            current_revision: None,
        }
    }
}

/// Explicit versioned scalar codec for typed values carried by legacy GET query strings.
/// Body-based endpoints serialize `T` directly; this adapter prevents consumers from treating
/// nested JSON as an unvalidated string contract.
#[derive(Clone, Debug, PartialEq)]
pub struct QueryValueV1<T>(pub T);

impl<T: Serialize> QueryValueV1<T> {
    pub fn encode(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(&self.0).map(|json| format!("json-v1:{json}"))
    }
}

impl<T: Serialize> Serialize for QueryValueV1<T> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.encode()
            .map_err(serde::ser::Error::custom)?
            .serialize(serializer)
    }
}

impl<'de, T: serde::de::DeserializeOwned> Deserialize<'de> for QueryValueV1<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let encoded = String::deserialize(deserializer)?;
        let json = encoded
            .strip_prefix("json-v1:")
            .ok_or_else(|| serde::de::Error::custom("expected json-v1 query value"))?;
        serde_json::from_str(json)
            .map(Self)
            .map_err(serde::de::Error::custom)
    }
}

mod annotation_contract;
mod catalog;
mod collection;
mod feature_contract;
mod image_metadata;
mod job_definition;
mod job_launch;
mod job_result;
mod movie;
mod placement;
mod render_wire;
mod scientific_wire;
mod trace_graph;
mod view;
pub use trace_graph::*;

pub use annotation_contract::*;
pub use blockflow_label_edit::ConflictPolicy as LabelPaintConflictPolicy;
pub use catalog::*;
pub use collection::*;
pub use feature_contract::*;
pub use image_metadata::*;
pub use job_definition::*;
pub use job_launch::*;
pub use job_result::*;
pub use movie::*;
pub use placement::*;
pub use render_wire::*;
pub use scientific_wire::*;
pub use view::*;

/// Browser-safe directory paths beneath one configured catalog source. Components are used
/// instead of slash-delimited strings so server and browser cannot disagree about escaping.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CatalogDirectoryList {
    pub source_id: String,
    pub directories: Vec<Vec<String>>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CatalogCreateDirectoryRequest {
    pub source_id: String,
    #[serde(default)]
    pub parent: Vec<String>,
    pub name: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CatalogMoveDatasetsRequest {
    pub source_id: String,
    pub datasets: Vec<String>,
    #[serde(default)]
    pub destination: Vec<String>,
}

/// Why a client is requesting a volume frame. Interactive requests produce one bounded preview;
/// settled requests let the server own progressive convergence and push a final frame unless a
/// newer camera supersedes them.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum VolumeRenderIntent {
    Interactive,
    #[default]
    Settled,
    /// A matching interactive preview is already visible. Refine without transporting another
    /// preview, then push only the full-resolution final frame.
    Final,
}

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

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
}

/// Opaque server-issued identity for one browser view session. Clients only echo this value;
/// server-side issuance and registration make independently invented scopes invalid.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct ViewSessionId(String);

impl ViewSessionId {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn from_server_token(token: String) -> Result<Self, &'static str> {
        if token.len() == 36
            && token
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
        {
            Ok(Self(token))
        } else {
            Err("invalid server view-session token")
        }
    }
}

impl TryFrom<String> for ViewSessionId {
    type Error = &'static str;

    fn try_from(token: String) -> Result<Self, Self::Error> {
        Self::from_server_token(token)
    }
}

impl From<ViewSessionId> for String {
    fn from(id: ViewSessionId) -> Self {
        id.0
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AuthSession {
    pub required: bool,
    pub authenticated: bool,
    pub username: Option<String>,
    /// The account may view and adjust its display, but not change data or run jobs.
    #[serde(default)]
    pub readonly: bool,
    /// The login page may offer passwordless guest access (`POST /v1/auth/guest`).
    #[serde(default)]
    pub guest_available: bool,
    /// Login is required but the account database has no enabled account, so nobody can sign
    /// in until an administrator adds one with the `users` commands.
    #[serde(default)]
    pub no_accounts: bool,
    pub view_session: ViewSessionId,
    pub render_client: RenderClientId,
}

/// What an operation in the server's access policy does. Every API route is one listed
/// operation; a route missing from the policy is refused.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AccessClass {
    /// No session needed: health and signing in.
    Public,
    /// Viewing data, results and job status.
    Read,
    /// Display state (contrast, visibility, render settings, extra layers); no data changes.
    View,
    /// Changing data: annotations, review, SAM, segmentations, dataset rescans.
    Write,
    /// Submitting and controlling jobs.
    Jobs,
}

impl AccessClass {
    /// Whether an account with this read-only flag may perform the operation.
    pub const fn permits(self, readonly: bool) -> bool {
        match self {
            Self::Public | Self::Read | Self::View => true,
            Self::Write | Self::Jobs => !readonly,
        }
    }
}

/// One entry of `GET /v1/auth/policy`.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OperationPolicy {
    pub name: String,
    pub method: String,
    pub path: String,
    pub access: AccessClass,
    /// Every permitted call is written to the audit log.
    pub audited: bool,
    /// Whether the requesting account may perform it.
    pub allowed: bool,
}

/// What a segmentation model revision can produce. A revision may expose more than one task.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SegmentationTaskKind {
    InteractiveBinaryInstance,
    AutomaticInstance,
    SemanticSegmentation,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SegmentationPromptCapability {
    PositivePoints,
    NegativePoints,
    Boxes,
    DenseMask,
    PriorLogits,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SegmentationDimensionality {
    TwoD,
    NativeThreeD,
    OrderedSequence,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ModelTrainingScope {
    MaskDecoder,
    SemanticHead,
    InstanceDecoder,
    Adapter,
    FullModel,
}

/// Meaning of annotation classes embedded in a trained model bundle.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ModelClassRole {
    /// The model emits one output class per schema entry.
    ModelOutput,
    /// A class-agnostic model used the class only for sampling and reported metrics.
    SamplingMetadata,
    /// A separate classification head predicts the class after instance segmentation.
    ClassifierTarget,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnnotationClassDefinition {
    /// Stable within a schema lineage. Zero is reserved for background.
    pub class_id: u32,
    /// User supplied display name. This is stored with annotation and model revisions.
    pub name: String,
    pub color_rgba: [u8; 4],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_class_id: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ontology_term: Option<String>,
    #[serde(default)]
    pub disabled: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnnotationClassSchema {
    pub schema_id: String,
    pub revision_id: String,
    pub name: String,
    pub classes: Vec<AnnotationClassDefinition>,
}

impl AnnotationClassSchema {
    /// Validate identities and user-facing names before a schema reaches storage or a model job.
    pub fn validate(&self) -> Result<(), String> {
        if self.schema_id.trim().is_empty()
            || self.revision_id.trim().is_empty()
            || self.name.trim().is_empty()
        {
            return Err("annotation class schema identity and name are required".into());
        }
        let mut ids = std::collections::HashSet::new();
        let mut names = std::collections::HashSet::new();
        for class in &self.classes {
            let name = class.name.trim();
            if class.class_id == 0 || name.is_empty() {
                return Err("annotation classes need a nonzero ID and user-supplied name".into());
            }
            if !ids.insert(class.class_id) || !names.insert(name.to_lowercase()) {
                return Err("annotation class IDs and names must be unique".into());
            }
        }
        if self.classes.iter().any(|class| {
            class
                .parent_class_id
                .is_some_and(|parent| parent == class.class_id || !ids.contains(&parent))
        }) {
            return Err("annotation class parent refers to an unknown or identical class".into());
        }
        Ok(())
    }
}

/// Browser-safe catalog entry. Paths and executable arguments remain server-side.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SegmentationModelRevision {
    pub model_id: String,
    pub revision_id: String,
    pub display_name: String,
    pub family: String,
    pub runtime_id: String,
    pub tasks: Vec<SegmentationTaskKind>,
    pub prompts: Vec<SegmentationPromptCapability>,
    pub dimensionality: Vec<SegmentationDimensionality>,
    /// Orthogonal planes accepted for interactive crops and prompts.
    #[serde(default = "all_orthogonal_planes")]
    pub interactive_planes: Vec<OrthogonalPlane>,
    pub training_scopes: Vec<ModelTrainingScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_schema: Option<AnnotationClassSchema>,
    #[serde(default)]
    pub pretrained: bool,
    #[serde(default)]
    pub archived: bool,
    /// Mutable deployment names currently resolving to this immutable revision.
    #[serde(default)]
    pub deployment_aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evaluation: Option<ModelEvaluationSummary>,
}

fn all_orthogonal_planes() -> Vec<OrthogonalPlane> {
    vec![
        OrthogonalPlane::Xy,
        OrthogonalPlane::Xz,
        OrthogonalPlane::Yz,
    ]
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelEvaluationClass {
    pub class_id: u32,
    pub object_count: u64,
    pub mean_dice: f64,
    pub mean_iou: f64,
    pub boundary_f_score: f64,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelEvaluationSummary {
    pub snapshot_id: String,
    pub split: String,
    pub candidate: Vec<ModelEvaluationClass>,
    pub parent: Vec<ModelEvaluationClass>,
    pub median_latency_micros: u64,
    pub parent_median_latency_micros: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qualitative_preview: Option<ModelQualitativePreview>,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelQualitativePreview {
    pub sample_id: String,
    pub target_url: String,
    pub parent_url: String,
    pub candidate_url: String,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelArchiveRequest {
    pub archived: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelAliasRequest {
    pub alias: String,
    pub revision_id: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AnnotationDataSplit {
    Train,
    Validation,
    Test,
}

/// Select one already accepted, corrected object for an immutable training snapshot.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnnotationSnapshotSelection {
    pub work_area_id: String,
    pub result_name: String,
    pub label_id: u64,
    pub split: AnnotationDataSplit,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnnotationSnapshotCreate {
    pub name: String,
    pub label_schema: AnnotationClassSchema,
    pub selections: Vec<AnnotationSnapshotSelection>,
    pub split_seed: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection_query: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnnotationSnapshotSample {
    pub sample_id: String,
    pub work_area_id: String,
    pub result_name: String,
    pub result_revision_id: String,
    pub object_id: u64,
    pub class_id: u32,
    /// Exact user-facing type name from `AnnotationSnapshot::label_schema` at snapshot creation.
    /// Consumers must reject a mismatch instead of treating the numeric ID as sufficient.
    pub class_name: String,
    pub final_mask_sha256: String,
    /// Digest of the exact RGB crop produced by the frozen image recipe. Absent only in legacy
    /// snapshots; native training recomputes and verifies it before using the sample.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_rgb_sha256: Option<String>,
    /// Exact accepted mask used as the native training target. Its canonical digest must equal
    /// `final_mask_sha256`; this is the corrected mask, not the original model proposal. Absent
    /// only in legacy schema-v1 snapshots, which native training rejects.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_mask: Option<SamRleMask>,
    /// Prompts that produced the proposal before the saved user corrections were applied. Absent
    /// only in legacy schema-v1 snapshots.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompts: Option<SamPromptSet>,
    pub split: AnnotationDataSplit,
    pub bounds_xyz: [u64; 6],
    pub timepoint: u32,
    pub image_recipe: SamWorkAreaImageRecipe,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_revision_id: Option<String>,
    pub prompt_revision: u64,
    pub correction_revision: u64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnnotationSnapshot {
    pub schema_version: u32,
    pub snapshot_id: String,
    pub name: String,
    pub dataset: String,
    pub dataset_revision_id: String,
    /// Complete user-named annotation type schema frozen for training and copied to child models.
    pub label_schema: AnnotationClassSchema,
    pub samples: Vec<AnnotationSnapshotSample>,
    pub split_seed: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection_query: Option<String>,
    pub created_by: String,
    pub created_at_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnnotationSnapshotSummary {
    pub snapshot_id: String,
    pub name: String,
    pub dataset: String,
    pub schema_revision_id: String,
    pub sample_count: u64,
    pub annotation_type_names: Vec<String>,
    pub created_at_ms: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SamMaskMode {
    Add,
    Subtract,
    Erase,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SamMaskShape {
    #[default]
    Brush,
    Polygon,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamPointPrompt {
    pub xy: [f64; 2],
    pub positive: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamBoxPrompt {
    pub min_xy: [f64; 2],
    pub max_xy: [f64; 2],
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamMaskStroke {
    pub mode: SamMaskMode,
    #[serde(default)]
    pub shape: SamMaskShape,
    pub radius_level_zero: f64,
    pub points: Vec<[f64; 2]>,
}

pub const SAM_MASK_TILE_SIDE: u32 = 256;
pub const SAM_MASK_PATCH_CONTENT_TYPE: &str = "application/vnd.rozt.sam-mask-patch.v1";
const SAM_MASK_PATCH_MAGIC: &[u8; 4] = b"RSM1";
const MAX_SAM_MASK_PATCH_TILES: usize = 256;
pub const MAX_SAM_MASK_PATCH_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamMaskSessionCreate {
    pub z: u32,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamMaskSessionState {
    pub id: String,
    pub revision: u64,
    pub z: u32,
    pub tile_size: u32,
    pub tile_count: u32,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamMaskSessionRef {
    pub id: String,
    pub revision: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamMaskTileDescriptor {
    pub tile_x: u32,
    pub tile_y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamMaskPatchHeader {
    pub expected_revision: u64,
    pub z: u32,
    pub tile_size: u32,
    pub tiles: Vec<SamMaskTileDescriptor>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SamMaskTilePlanes {
    pub foreground: Vec<u8>,
    pub background: Vec<u8>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SamMaskPatch {
    pub header: SamMaskPatchHeader,
    pub planes: Vec<SamMaskTilePlanes>,
}

pub fn encode_sam_mask_patch(patch: &SamMaskPatch) -> Result<Vec<u8>, String> {
    validate_sam_mask_patch(patch)?;
    let header = serde_json::to_vec(&patch.header).map_err(|error| error.to_string())?;
    let header_len =
        u32::try_from(header.len()).map_err(|_| "SAM mask patch header is too large")?;
    let payload_len = patch
        .planes
        .iter()
        .try_fold(0usize, |total, planes| {
            total
                .checked_add(planes.foreground.len())?
                .checked_add(planes.background.len())
        })
        .ok_or("SAM mask patch length overflows")?;
    let capacity = 8usize
        .checked_add(header.len())
        .and_then(|size| size.checked_add(payload_len))
        .ok_or("SAM mask patch length overflows")?;
    if capacity > MAX_SAM_MASK_PATCH_BYTES {
        return Err("SAM mask patch exceeds the service limit".into());
    }
    let mut encoded = Vec::with_capacity(capacity);
    encoded.extend_from_slice(SAM_MASK_PATCH_MAGIC);
    encoded.extend_from_slice(&header_len.to_le_bytes());
    encoded.extend_from_slice(&header);
    for planes in &patch.planes {
        encoded.extend_from_slice(&planes.foreground);
        encoded.extend_from_slice(&planes.background);
    }
    Ok(encoded)
}

pub fn decode_sam_mask_patch(encoded: &[u8]) -> Result<SamMaskPatch, String> {
    if encoded.len() < 8 || &encoded[..4] != SAM_MASK_PATCH_MAGIC {
        return Err("SAM mask patch has the wrong magic".into());
    }
    if encoded.len() > MAX_SAM_MASK_PATCH_BYTES {
        return Err("SAM mask patch exceeds the service limit".into());
    }
    let header_len = u32::from_le_bytes(encoded[4..8].try_into().unwrap()) as usize;
    let payload_start = 8usize
        .checked_add(header_len)
        .filter(|offset| *offset <= encoded.len())
        .ok_or("SAM mask patch header is truncated")?;
    let header: SamMaskPatchHeader = serde_json::from_slice(&encoded[8..payload_start])
        .map_err(|error| format!("invalid SAM mask patch header: {error}"))?;
    let mut offset = payload_start;
    let mut planes = Vec::with_capacity(header.tiles.len());
    for tile in &header.tiles {
        let bytes = sam_mask_plane_bytes(tile)?;
        let end = offset
            .checked_add(bytes.saturating_mul(2))
            .filter(|end| *end <= encoded.len())
            .ok_or("SAM mask tile planes are truncated")?;
        planes.push(SamMaskTilePlanes {
            foreground: encoded[offset..offset + bytes].to_vec(),
            background: encoded[offset + bytes..end].to_vec(),
        });
        offset = end;
    }
    if offset != encoded.len() {
        return Err("SAM mask patch has trailing bytes".into());
    }
    let patch = SamMaskPatch { header, planes };
    validate_sam_mask_patch(&patch)?;
    Ok(patch)
}

fn validate_sam_mask_patch(patch: &SamMaskPatch) -> Result<(), String> {
    if patch.header.tile_size != SAM_MASK_TILE_SIDE {
        return Err(format!("SAM mask tile size must be {SAM_MASK_TILE_SIDE}"));
    }
    if patch.header.tiles.is_empty()
        || patch.header.tiles.len() > MAX_SAM_MASK_PATCH_TILES
        || patch.header.tiles.len() != patch.planes.len()
    {
        return Err("SAM mask patch has an invalid tile count".into());
    }
    let mut coordinates = std::collections::HashSet::new();
    for (tile, planes) in patch.header.tiles.iter().zip(&patch.planes) {
        if tile.width == 0
            || tile.height == 0
            || tile.width > SAM_MASK_TILE_SIDE
            || tile.height > SAM_MASK_TILE_SIDE
            || !coordinates.insert((tile.tile_x, tile.tile_y))
        {
            return Err("SAM mask patch has an invalid or duplicate tile".into());
        }
        let bytes = sam_mask_plane_bytes(tile)?;
        if planes.foreground.len() != bytes || planes.background.len() != bytes {
            return Err("SAM mask tile plane has the wrong length".into());
        }
        if planes
            .foreground
            .iter()
            .zip(&planes.background)
            .any(|(foreground, background)| foreground & background != 0)
        {
            return Err("SAM mask foreground and background overlap".into());
        }
        let used = (u64::from(tile.width) * u64::from(tile.height)) as usize;
        let padding = bytes.saturating_mul(8).saturating_sub(used);
        if padding > 0 {
            let valid = 0xff_u8 >> padding;
            if planes
                .foreground
                .last()
                .is_some_and(|byte| byte & !valid != 0)
                || planes
                    .background
                    .last()
                    .is_some_and(|byte| byte & !valid != 0)
            {
                return Err("SAM mask tile has nonzero padding bits".into());
            }
        }
    }
    Ok(())
}

fn sam_mask_plane_bytes(tile: &SamMaskTileDescriptor) -> Result<usize, String> {
    u64::from(tile.width)
        .checked_mul(u64::from(tile.height))
        .and_then(|bits| bits.checked_add(7))
        .map(|bits| bits / 8)
        .and_then(|bytes| usize::try_from(bytes).ok())
        .ok_or_else(|| "SAM mask tile dimensions overflow".into())
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamPromptSet {
    pub revision: u64,
    pub z: u32,
    pub points: Vec<SamPointPrompt>,
    pub boxes: Vec<SamBoxPrompt>,
    pub mask_strokes: Vec<SamMaskStroke>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mask_session: Option<SamMaskSessionRef>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamWorkAreaChannel {
    pub layer_id: u64,
    pub source_index: usize,
    pub enabled: bool,
    pub color_srgb: [u8; 3],
    pub window: [f64; 2],
    pub opacity: f32,
    #[serde(default)]
    pub inverted: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamWorkAreaImageRecipe {
    pub revision: u64,
    pub channels: Vec<SamWorkAreaChannel>,
}

/// A canonical spatial axis. Array indices throughout ROZT remain XYZ ordered.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Axis3 {
    X,
    Y,
    Z,
}

/// A three-vector whose storage order is explicitly X, Y, Z.
///
/// The transparent representation keeps existing JSON arrays wire-compatible while Rust code can
/// no longer pass a ZYX vector to an XYZ boundary accidentally.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct Xyz<T>(pub [T; 3]);

/// Immutable identity of source pixels. Every chunk request must carry this complete value;
/// omitting a revision or timepoint would make its meaning depend on mutable session state.
#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SourceIdentity {
    pub dataset_id: CanonicalDatasetId,
    pub publication: PinnedDatasetVersion,
    pub source_revision: String,
    pub layer_instance: String,
    pub timepoint: u32,
}

/// One layer and the exact immutable source publication the client planned to render.
/// Keeping the layer ID beside the source identity makes ordered multi-image scenes auditable
/// without relying on a mutable session's current layer ordering.
#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LayerSourceAuthority {
    pub layer_id: u64,
    pub source: SourceIdentity,
}

/// Immutable authority for dataset-local feature content such as a raw label pyramid.
#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LabelContentAuthority {
    pub dataset_id: CanonicalDatasetId,
    pub publication: PinnedDatasetVersion,
    pub source_revision: String,
    pub label: String,
    pub content_revision: String,
}

impl SourceIdentity {
    /// Unambiguous local cache/debug key. The HTTP wire remains the typed object above.
    pub fn cache_key(&self) -> String {
        format!(
            "{}\0{}\0{}\0{}\0{}",
            self.dataset_id.as_str(),
            self.publication.get(),
            self.source_revision,
            self.layer_instance,
            self.timepoint
        )
    }
}

/// A three-vector whose storage order is explicitly Z, Y, X, as used by array/storage APIs.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct Zyx<T>(pub [T; 3]);

impl<T> Xyz<T> {
    pub const fn new(x: T, y: T, z: T) -> Self {
        Self([x, y, z])
    }

    pub fn from_fn(mut value: impl FnMut(Axis3) -> T) -> Self {
        Self([value(Axis3::X), value(Axis3::Y), value(Axis3::Z)])
    }

    pub fn into_array(self) -> [T; 3] {
        self.0
    }
}

impl<T> Zyx<T> {
    pub const fn new(z: T, y: T, x: T) -> Self {
        Self([z, y, x])
    }

    pub fn into_array(self) -> [T; 3] {
        self.0
    }
}

impl<T> From<[T; 3]> for Xyz<T> {
    fn from(value: [T; 3]) -> Self {
        Self(value)
    }
}

impl<T> From<Xyz<T>> for [T; 3] {
    fn from(value: Xyz<T>) -> Self {
        value.0
    }
}

impl<T> From<[T; 3]> for Zyx<T> {
    fn from(value: [T; 3]) -> Self {
        Self(value)
    }
}

impl<T> From<Zyx<T>> for [T; 3] {
    fn from(value: Zyx<T>) -> Self {
        value.0
    }
}

impl<T> std::ops::Index<Axis3> for Xyz<T> {
    type Output = T;

    fn index(&self, axis: Axis3) -> &Self::Output {
        &self.0[axis.index()]
    }
}

impl<T> std::ops::IndexMut<Axis3> for Xyz<T> {
    fn index_mut(&mut self, axis: Axis3) -> &mut Self::Output {
        &mut self.0[axis.index()]
    }
}

impl<T> std::ops::Index<Axis3> for Zyx<T> {
    type Output = T;

    fn index(&self, axis: Axis3) -> &Self::Output {
        &self.0[2 - axis.index()]
    }
}

impl<T> std::ops::IndexMut<Axis3> for Zyx<T> {
    fn index_mut(&mut self, axis: Axis3) -> &mut Self::Output {
        &mut self.0[2 - axis.index()]
    }
}

impl<T> From<Xyz<T>> for Zyx<T> {
    fn from(value: Xyz<T>) -> Self {
        let [x, y, z] = value.0;
        Self([z, y, x])
    }
}

impl<T> From<Zyx<T>> for Xyz<T> {
    fn from(value: Zyx<T>) -> Self {
        let [z, y, x] = value.0;
        Self([x, y, z])
    }
}

/// An explicitly named coordinate system for a stored landmark.  The first landmark delivery
/// writes level-zero voxel-centre coordinates; the tagged space prevents a future physical or
/// workspace coordinate from being mistaken for the same numbers.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LandmarkCoordinateSystem {
    pub id: String,
    pub dataset_id: String,
    pub source_revision: String,
    pub axes: Vec<Axis3>,
    pub units: Vec<Option<String>>,
    pub space: LandmarkCoordinateSpace,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum LandmarkCoordinateSpace {
    LevelZeroVoxelCenter,
    Physical,
}

/// Exact landmark coordinates.  Dimensionality is part of the wire contract rather than being
/// inferred from a missing Z value.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "dimensions", rename_all = "camelCase", deny_unknown_fields)]
pub enum LandmarkPosition {
    D2 { coordinates: [f64; 2] },
    D3 { coordinates: [f64; 3] },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LandmarkData {
    /// Stable inside its dataset/layer.  Cross-image references also carry both container IDs.
    pub landmark_id: String,
    pub coordinate_system: LandmarkCoordinateSystem,
    pub position: LandmarkPosition,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landmark_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f64>,
    #[serde(default = "landmark_enabled")]
    pub enabled: bool,
}

const fn landmark_enabled() -> bool {
    true
}

/// Typed semantic extension on a compatibility annotation geometry.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    content = "data",
    rename_all = "camelCase",
    deny_unknown_fields
)]
pub enum AnnotationSemantic {
    Landmark(LandmarkData),
    /// A connected or disconnected vessel/neuron trace, with explicit topology.
    Graph(TraceGraphData),
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AnnotationLayerKind {
    #[default]
    Annotation,
    Landmark,
}

/// Create either an ordinary annotation layer or a typed landmark layer.  This request lives in
/// the shared protocol crate so the browser and server cannot independently choose different
/// serde field spellings for the landmark coordinate system.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnnotationLayerCreateRequest {
    pub name: String,
    #[serde(default)]
    pub kind: AnnotationLayerKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coordinate_system: Option<LandmarkCoordinateSystem>,
}

/// One exact isosurface pick.  Camera, extent and pixel form one immutable request so a reply
/// cannot be applied to a newer pointer/camera interaction accidentally.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LandmarkSurfacePickRequest {
    pub request_id: String,
    pub width: u32,
    pub height: u32,
    pub pixel: [u32; 2],
    pub orientation: [f32; 4],
    pub zoom: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus_xyz: Option<[f32; 3]>,
    pub targets: Vec<LandmarkSurfaceTarget>,
}

/// One isosurface currently displayed by the client and eligible for a landmark hit.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LandmarkSurfaceTarget {
    pub layer_id: u64,
    pub channel: usize,
    pub isosurface_value: f32,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LandmarkSurfacePickResponse {
    pub request_id: String,
    pub physical_xyz: [f64; 3],
    pub voxel_xyz: [f64; 3],
    pub layer_id: u64,
    pub channel: usize,
    pub isosurface_value: f32,
}

impl Axis3 {
    pub const fn index(self) -> usize {
        match self {
            Self::X => 0,
            Self::Y => 1,
            Self::Z => 2,
        }
    }
}

/// One of the three axis-aligned slice planes.
///
/// This is shared by rendering, labels, annotations, profiles, and segmentation. Features that
/// support fewer planes declare that as a capability rather than defining another plane enum.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    Deserialize,
    Eq,
    Hash,
    JsonSchema,
    Ord,
    PartialEq,
    PartialOrd,
    Serialize,
)]
#[serde(rename_all = "camelCase")]
pub enum OrthogonalPlane {
    #[default]
    Xy,
    Xz,
    Yz,
}

impl OrthogonalPlane {
    /// Horizontal, vertical, and cut axes in XYZ order.
    pub const fn axes(self) -> (usize, usize, usize) {
        match self {
            Self::Xy => (0, 1, 2),
            Self::Xz => (0, 2, 1),
            Self::Yz => (1, 2, 0),
        }
    }

    pub const fn frame(self) -> PlaneFrame {
        match self {
            Self::Xy => PlaneFrame::new(self, Axis3::X, Axis3::Y, Axis3::Z),
            Self::Xz => PlaneFrame::new(self, Axis3::X, Axis3::Z, Axis3::Y),
            Self::Yz => PlaneFrame::new(self, Axis3::Y, Axis3::Z, Axis3::X),
        }
    }

    pub const fn index(self) -> usize {
        match self {
            Self::Xy => 0,
            Self::Xz => 1,
            Self::Yz => 2,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Xy => "XY",
            Self::Xz => "XZ",
            Self::Yz => "YZ",
        }
    }

    pub const fn route_token(self) -> &'static str {
        match self {
            Self::Xy => "xy",
            Self::Xz => "xz",
            Self::Yz => "yz",
        }
    }

    pub const fn from_route_token(value: &str) -> Option<Self> {
        match value.as_bytes() {
            b"xy" => Some(Self::Xy),
            b"xz" => Some(Self::Xz),
            b"yz" => Some(Self::Yz),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(transparent)]
pub struct RenderStreamId(pub u64);

impl RenderStreamId {
    /// The single volume pane owned by one server-qualified dataset workspace.
    pub const VOLUME: Self = Self(0);

    pub const fn is_default(value: &Self) -> bool {
        value.0 == 0
    }

    /// Stable identity for one pane within a workspace.
    pub const fn pane(pane: u8) -> Self {
        Self(pane as u64 + 1)
    }

    pub const fn workspace_pane(workspace_token: u64, pane: u8) -> Self {
        Self((workspace_token << 9) | pane as u64 + 1)
    }

    pub const fn workspace_volume(workspace_token: u64) -> Self {
        Self((workspace_token << 9) | 0x1ff)
    }

    pub const fn analysis_pane(pane: u8) -> Self {
        Self((1_u64 << 63) | pane as u64 + 1)
    }

    /// `workspace_volume` is also the typed retirement marker for the complete workspace stream
    /// namespace. Individual pane IDs never need to be enumerated by lifecycle code.
    pub const fn workspace_retirement_token(self) -> Option<u64> {
        if self.0 & (1_u64 << 63) == 0 && self.0 & 0x1ff == 0x1ff {
            Some(self.0 >> 9)
        } else {
            None
        }
    }

    pub const fn belongs_to_workspace(self, workspace_token: u64) -> bool {
        self.0 & (1_u64 << 63) == 0 && self.0 >> 9 == workspace_token
    }
}

/// Server-issued identity for one browser document. A view-session cookie is intentionally shared
/// by tabs, so it cannot by itself own scheduler streams.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct RenderClientId(std::num::NonZeroU64);

impl RenderClientId {
    pub const fn new(value: std::num::NonZeroU64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RenderStreamRetireQuery {
    pub render_client: RenderClientId,
    pub render_stream: RenderStreamId,
    /// Retire scheduler history no newer than this activation generation. Omission is reserved
    /// for final pane destruction where the stream ID will not be reused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub through_generation: Option<u64>,
}

/// One immutable source-plane request shared by browser and server. Unknown fields are rejected:
/// cache identity fields may never be lost through a permissive JSON spelling mismatch.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SourcePlaneChunksRequest {
    /// Monotonic generation within this browser view's plane stream. The server may stop a
    /// waiting older batch before decode when a newer generation has already arrived.
    pub batch_generation: u64,
    pub render_client: RenderClientId,
    /// Pane/controller whose generations may supersede one another.
    pub render_stream: RenderStreamId,
    pub layer_id: u64,
    pub source: SourceIdentity,
    pub level: u32,
    pub source_index: u32,
    pub plane: OrthogonalPlane,
    pub cut: u32,
    pub chunks: Vec<Xyz<u32>>,
}

/// Immutable full-source chunk request used by the browser residency renderer.  This lives next
/// to the plane request so the server and WASM client cannot independently change its JSON field
/// spelling or optional identity semantics.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SceneChunksRequest {
    /// Monotonic generation within this browser view's volume stream.
    pub batch_generation: u64,
    pub render_client: RenderClientId,
    /// Volume controller whose generations may supersede one another.
    pub render_stream: RenderStreamId,
    pub layer_id: u64,
    pub source: SourceIdentity,
    pub level: u32,
    pub source_index: u32,
    pub chunks: Vec<Xyz<u32>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum SourceChunkScalar {
    U8 = 1,
    U16 = 2,
    U32 = 3,
    F32 = 4,
}

impl SourceChunkScalar {
    pub const fn bytes(self) -> usize {
        match self {
            Self::U8 => 1,
            Self::U16 => 2,
            Self::U32 | Self::F32 => 4,
        }
    }
}

impl TryFrom<u8> for SourceChunkScalar {
    type Error = String;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::U8),
            2 => Ok(Self::U16),
            3 => Ok(Self::U32),
            4 => Ok(Self::F32),
            _ => Err(format!("source chunk reply has unknown scalar tag {value}")),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum SourceChunkValues {
    U8(Vec<u8>),
    U16(Vec<u16>),
    U32(Vec<u32>),
    F32(Vec<f32>),
}

impl SourceChunkValues {
    pub fn len(&self) -> usize {
        match self {
            Self::U8(values) => values.len(),
            Self::U16(values) => values.len(),
            Self::U32(values) => values.len(),
            Self::F32(values) => values.len(),
        }
    }

    pub fn byte_len(&self) -> usize {
        match self {
            Self::U8(values) => values.len(),
            Self::U16(values) => values.len() * 2,
            Self::U32(values) => values.len() * 4,
            Self::F32(values) => values.len() * 4,
        }
    }
}

pub fn encode_source_chunks_binary(
    scalar: SourceChunkScalar,
    chunks: &[Vec<u8>],
) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"RZC1");
    bytes.extend_from_slice(&[scalar as u8, 0, 0, 0]);
    bytes.extend_from_slice(
        &u32::try_from(chunks.len())
            .map_err(|_| "too many source chunks for the wire")?
            .to_le_bytes(),
    );
    for chunk in chunks {
        if !chunk.len().is_multiple_of(scalar.bytes()) {
            return Err(format!(
                "source chunk has {} incomplete bytes for {scalar:?}",
                chunk.len()
            ));
        }
        let elements = u32::try_from(chunk.len() / scalar.bytes())
            .map_err(|_| "source chunk is too large for the wire")?;
        bytes.extend_from_slice(&elements.to_le_bytes());
        bytes.extend_from_slice(chunk);
    }
    Ok(bytes)
}

pub fn decode_source_chunks_binary(
    bytes: &[u8],
    expected: usize,
) -> Result<Vec<SourceChunkValues>, String> {
    if bytes.len() < 12 || &bytes[..4] != b"RZC1" {
        return Err("source chunk reply has no RZC1 header".into());
    }
    if bytes[5..8] != [0, 0, 0] {
        return Err("source chunk reply uses unsupported header flags".into());
    }
    let scalar = SourceChunkScalar::try_from(bytes[4])?;
    let count = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
    if count != expected {
        return Err(format!(
            "source chunk reply has {count} chunks, expected {expected}"
        ));
    }
    let mut at = 12;
    let mut chunks = Vec::with_capacity(count);
    for _ in 0..count {
        let count_bytes = bytes
            .get(at..at + 4)
            .ok_or("source chunk reply ended before an element count")?;
        let elements = u32::from_le_bytes(count_bytes.try_into().unwrap()) as usize;
        at += 4;
        let byte_count = elements
            .checked_mul(scalar.bytes())
            .ok_or("source chunk element count overflows")?;
        let body = bytes
            .get(at..at + byte_count)
            .ok_or("source chunk reply ended inside a chunk")?;
        let values = match scalar {
            SourceChunkScalar::U8 => SourceChunkValues::U8(body.to_vec()),
            SourceChunkScalar::U16 => SourceChunkValues::U16(
                body.chunks_exact(2)
                    .map(|value| u16::from_le_bytes([value[0], value[1]]))
                    .collect(),
            ),
            SourceChunkScalar::U32 => SourceChunkValues::U32(
                body.chunks_exact(4)
                    .map(|value| u32::from_le_bytes(value.try_into().unwrap()))
                    .collect(),
            ),
            SourceChunkScalar::F32 => SourceChunkValues::F32(
                body.chunks_exact(4)
                    .map(|value| f32::from_le_bytes(value.try_into().unwrap()))
                    .collect(),
            ),
        };
        chunks.push(values);
        at += byte_count;
    }
    if at != bytes.len() {
        return Err("source chunk reply has trailing bytes".into());
    }
    Ok(chunks)
}

/// Derived coordinate frame for an orthogonal plane. It is never serialized: the plane is the
/// single source of truth and this descriptor centralizes every axis permutation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PlaneFrame {
    pub plane: OrthogonalPlane,
    pub horizontal: Axis3,
    pub vertical: Axis3,
    pub cut: Axis3,
}

impl PlaneFrame {
    const fn new(plane: OrthogonalPlane, horizontal: Axis3, vertical: Axis3, cut: Axis3) -> Self {
        Self {
            plane,
            horizontal,
            vertical,
            cut,
        }
    }

    pub const fn axis_indices(self) -> (usize, usize, usize) {
        (
            self.horizontal.index(),
            self.vertical.index(),
            self.cut.index(),
        )
    }

    pub fn plane_to_xyz<T: Copy>(self, uv: [T; 2], cut: T) -> [T; 3] {
        self.plane_to_xyz_typed(uv, cut).into_array()
    }

    pub fn plane_to_xyz_typed<T: Copy>(self, uv: [T; 2], cut: T) -> Xyz<T> {
        let mut xyz = Xyz([cut; 3]);
        xyz[self.horizontal] = uv[0];
        xyz[self.vertical] = uv[1];
        xyz
    }

    pub fn xyz_to_plane<T: Copy>(self, xyz: [T; 3]) -> ([T; 2], T) {
        self.xyz_to_plane_typed(Xyz(xyz))
    }

    pub fn xyz_to_plane_typed<T: Copy>(self, xyz: Xyz<T>) -> ([T; 2], T) {
        ([xyz[self.horizontal], xyz[self.vertical]], xyz[self.cut])
    }

    pub fn plane_values<T: Copy>(self, xyz: [T; 3]) -> [T; 2] {
        [xyz[self.horizontal.index()], xyz[self.vertical.index()]]
    }
}

/// Compatibility name for stored SAM contracts. New code should use `OrthogonalPlane`.
pub type SamPlane = OrthogonalPlane;

/// How the immutable target of a label paint transaction is chosen. A client resolves
/// `PickAtStart` before showing a preview; the server resolves it again from the exact stored ID.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", tag = "kind", deny_unknown_fields)]
pub enum LabelPaintTarget {
    PickAtStart,
    Background,
    Entity { entity: ngff_label_map::EntityKey },
}

/// One brush drag. Coordinates and diameter are level-zero voxels in `plane`.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LabelPaintRequest {
    pub expected_revision: u64,
    pub plane: OrthogonalPlane,
    pub cut: u32,
    pub timepoint: u32,
    pub sample_xyz: [u32; 3],
    pub target: LabelPaintTarget,
    pub diameter_level_zero: f64,
    pub points: Vec<[f64; 2]>,
    #[serde(default)]
    pub conflict_policy: LabelPaintConflictPolicy,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LabelPaintResponse {
    pub revision: u64,
    /// Zero means the frozen background/erase target.
    pub target_id: u64,
    pub changed: u64,
    pub dirty_min_xyz: [u32; 3],
    /// Exclusive maximum.
    pub dirty_max_xyz: [u32; 3],
    pub dirty_tiles: Vec<[u32; 2]>,
}

/// A fixed value for each orthogonal plane. This prevents a pane index or an array ordering from
/// becoming a second, implicit plane contract.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PerPlane<T> {
    pub xy: T,
    pub xz: T,
    pub yz: T,
}

impl<T> PerPlane<T> {
    pub fn get(&self, plane: OrthogonalPlane) -> &T {
        match plane {
            OrthogonalPlane::Xy => &self.xy,
            OrthogonalPlane::Xz => &self.xz,
            OrthogonalPlane::Yz => &self.yz,
        }
    }

    pub fn get_mut(&mut self, plane: OrthogonalPlane) -> &mut T {
        match plane {
            OrthogonalPlane::Xy => &mut self.xy,
            OrthogonalPlane::Xz => &mut self.xz,
            OrthogonalPlane::Yz => &mut self.yz,
        }
    }

    pub fn from_fn(mut value: impl FnMut(OrthogonalPlane) -> T) -> Self {
        Self {
            xy: value(OrthogonalPlane::Xy),
            xz: value(OrthogonalPlane::Xz),
            yz: value(OrthogonalPlane::Yz),
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = (OrthogonalPlane, &T)> {
        [
            (OrthogonalPlane::Xy, &self.xy),
            (OrthogonalPlane::Xz, &self.xz),
            (OrthogonalPlane::Yz, &self.yz),
        ]
        .into_iter()
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamWorkAreaCreate {
    pub name: String,
    pub timepoint: u32,
    #[serde(default)]
    pub plane: OrthogonalPlane,
    /// Index on the plane's cut axis. Named `z` for backward compatibility with stored XY areas.
    pub z: u32,
    /// Half-open level-zero pixel bounds `[x0, y0, x1, y1]`.
    pub bounds: [u32; 4],
    pub image_recipe: SamWorkAreaImageRecipe,
    /// Immutable inference revision pinned when this area is created.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_revision_id: Option<String>,
    /// Snapshot of the user-named annotation types available in this area.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_schema: Option<AnnotationClassSchema>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_class_id: Option<u32>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamWorkAreaUpdate {
    pub expected_revision: u64,
    pub name: String,
    pub image_recipe: SamWorkAreaImageRecipe,
    pub prompts: SamPromptSet,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_revision_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_schema: Option<AnnotationClassSchema>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_class_id: Option<u32>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamWorkAreaPreviewState {
    pub prompt_revision: u64,
    pub image_recipe_revision: u64,
    pub predictor: String,
    pub selected_candidate: u32,
    /// Model quality estimate for the selected proposal. Older work areas omit this value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_score: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_revision_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamWorkAreaPublishedResult {
    pub result_name: String,
    pub label_id: u64,
    pub foreground_voxels: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_revision_id: Option<String>,
    /// The complete class definition is retained even if a later schema revision renames it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotation_class: Option<AnnotationClassDefinition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_schema_revision_id: Option<String>,
    #[serde(default)]
    pub prompt_revision: u64,
    #[serde(default)]
    pub correction_revision: u64,
    #[serde(default)]
    pub added_pixels: u64,
    #[serde(default)]
    pub removed_pixels: u64,
    /// Model quality estimate before manual correction, used for deterministic review queues.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_score: Option<f32>,
    /// Digest of the canonical final binary mask, including its coordinate transform.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub final_mask_sha256: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamWorkArea {
    pub id: String,
    pub revision: u64,
    pub name: String,
    pub timepoint: u32,
    #[serde(default)]
    pub plane: OrthogonalPlane,
    pub z: u32,
    /// Half-open level-zero pixel bounds `[x0, y0, x1, y1]`.
    pub bounds: [u32; 4],
    pub image_recipe: SamWorkAreaImageRecipe,
    pub prompts: SamPromptSet,
    pub mask: SamMaskSessionState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_revision_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_schema: Option<AnnotationClassSchema>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_class_id: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<SamWorkAreaPreviewState>,
    #[serde(default)]
    pub published_results: Vec<SamWorkAreaPublishedResult>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamPreviewRequest {
    pub prompts: SamPromptSet,
    #[serde(default)]
    pub plane: OrthogonalPlane,
    pub image_recipe_revision: u64,
    /// Immutable catalog revision. Omitted only for the deterministic development predictor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_revision_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_area_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamMaskCandidate {
    pub candidate: u32,
    pub score: f32,
    /// Row-major binary mask encoded as alternating background/foreground run lengths, starting
    /// with background. Coordinates are mapped by `origin_xy + pixel * extent_xy / size`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mask: Option<SamRleMask>,
    /// Closed level-zero XY boundary. The production predictor may use a compact binary mask
    /// transport; this boundary keeps the deterministic development predictor inspectable.
    pub boundary: Vec<[f64; 2]>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamRleMask {
    pub width: u32,
    pub height: u32,
    pub origin_xy: [f64; 2],
    pub extent_xy: [f64; 2],
    pub runs: Vec<u32>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamPreviewResponse {
    pub prompt_revision: u64,
    pub image_recipe_revision: u64,
    pub candidates: Vec<SamMaskCandidate>,
    pub selected_candidate: u32,
    pub predictor: String,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SamPropagationDirection {
    Forward,
    Reverse,
    #[default]
    Both,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SamPropagationState {
    Queued,
    Encoding,
    Propagating,
    Ready,
    Publishing,
    Published,
    Cancelling,
    Cancelled,
    Failed,
}

impl SamPropagationState {
    pub const fn terminal(self) -> bool {
        matches!(
            self,
            Self::Ready | Self::Published | Self::Cancelled | Self::Failed
        )
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamPropagationRequest {
    pub prompts: SamPromptSet,
    pub image_recipe_revision: u64,
    pub z_start: u32,
    pub z_end: u32,
    #[serde(default)]
    pub direction: SamPropagationDirection,
    #[serde(default = "default_sam_object_id")]
    pub object_id: u32,
}

const fn default_sam_object_id() -> u32 {
    1
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamPropagationCorrection {
    pub expected_revision: u64,
    pub prompts: SamPromptSet,
    #[serde(default)]
    pub direction: SamPropagationDirection,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamPropagationCommitRequest {
    pub expected_revision: u64,
    pub result_name: String,
    #[serde(default = "default_sam_label_id")]
    pub label_id: u64,
}

const fn default_sam_label_id() -> u64 {
    1
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamPropagationStatus {
    pub id: String,
    pub dataset: String,
    pub revision: u64,
    pub prompt_revision: u64,
    pub seed_z: u32,
    pub z_start: u32,
    pub z_end: u32,
    pub direction: SamPropagationDirection,
    pub state: SamPropagationState,
    pub completed: u32,
    pub total: u32,
    pub available_z: Vec<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Versioned binary SAM preview envelope: typed JSON metadata followed by bit-packed masks.
/// Keeping this codec in the shared protocol crate prevents the server and browser from growing
/// independent byte layouts.
pub const SAM_PREVIEW_BINARY_CONTENT_TYPE: &str = "application/vnd.rozt.sam-preview.v1";
const SAM_PREVIEW_BINARY_MAGIC: &[u8; 8] = b"RZTSAM01";
const MAX_SAM_PREVIEW_CANDIDATES: usize = 16;
const MAX_SAM_PREVIEW_PIXELS: usize = 4096 * 4096;
const MAX_SAM_PREVIEW_JSON_BYTES: usize = 1024 * 1024;

pub fn encode_sam_preview_binary(response: &SamPreviewResponse) -> Result<Vec<u8>, String> {
    if response.candidates.len() > MAX_SAM_PREVIEW_CANDIDATES {
        return Err("SAM preview has too many candidates".into());
    }
    let mut metadata = response.clone();
    let masks = metadata
        .candidates
        .iter_mut()
        .filter_map(|candidate| {
            candidate
                .mask
                .take()
                .map(|mask| (candidate.candidate, mask))
        })
        .collect::<Vec<_>>();
    let json = serde_json::to_vec(&metadata).map_err(|error| error.to_string())?;
    if json.len() > MAX_SAM_PREVIEW_JSON_BYTES {
        return Err("SAM preview metadata is too large".into());
    }
    let mut output = Vec::with_capacity(json.len() + 16);
    output.extend_from_slice(SAM_PREVIEW_BINARY_MAGIC);
    output.extend_from_slice(&(json.len() as u32).to_le_bytes());
    output.extend_from_slice(&(masks.len() as u32).to_le_bytes());
    output.extend_from_slice(&json);
    for (candidate, mask) in masks {
        let pixels = sam_mask_pixels(&mask)?;
        let packed_len = pixels.div_ceil(8);
        output.extend_from_slice(&candidate.to_le_bytes());
        output.extend_from_slice(&mask.width.to_le_bytes());
        output.extend_from_slice(&mask.height.to_le_bytes());
        for value in mask.origin_xy.into_iter().chain(mask.extent_xy) {
            output.extend_from_slice(&value.to_le_bytes());
        }
        output.extend_from_slice(&(packed_len as u32).to_le_bytes());
        let payload_start = output.len();
        output.resize(payload_start + packed_len, 0);
        let mut index = 0usize;
        let mut foreground = false;
        for length in mask.runs {
            let end = index + length as usize;
            if foreground {
                for pixel in index..end {
                    output[payload_start + pixel / 8] |= 1 << (pixel % 8);
                }
            }
            foreground = !foreground;
            index = end;
        }
    }
    Ok(output)
}

pub fn decode_sam_preview_binary(bytes: &[u8]) -> Result<SamPreviewResponse, String> {
    let mut cursor = 0usize;
    let magic = take_bytes(bytes, &mut cursor, SAM_PREVIEW_BINARY_MAGIC.len())?;
    if magic != SAM_PREVIEW_BINARY_MAGIC {
        return Err("SAM preview has an unknown binary format".into());
    }
    let json_len = take_u32(bytes, &mut cursor)? as usize;
    let mask_count = take_u32(bytes, &mut cursor)? as usize;
    if json_len > MAX_SAM_PREVIEW_JSON_BYTES || mask_count > MAX_SAM_PREVIEW_CANDIDATES {
        return Err("SAM preview exceeds protocol limits".into());
    }
    let json = take_bytes(bytes, &mut cursor, json_len)?;
    let mut response: SamPreviewResponse =
        serde_json::from_slice(json).map_err(|error| format!("invalid SAM metadata: {error}"))?;
    if response.candidates.len() > MAX_SAM_PREVIEW_CANDIDATES {
        return Err("SAM preview has too many candidates".into());
    }
    for _ in 0..mask_count {
        let candidate_id = take_u32(bytes, &mut cursor)?;
        let width = take_u32(bytes, &mut cursor)?;
        let height = take_u32(bytes, &mut cursor)?;
        let origin_xy = [take_f64(bytes, &mut cursor)?, take_f64(bytes, &mut cursor)?];
        let extent_xy = [take_f64(bytes, &mut cursor)?, take_f64(bytes, &mut cursor)?];
        let pixels = (width as usize)
            .checked_mul(height as usize)
            .filter(|pixels| *pixels <= MAX_SAM_PREVIEW_PIXELS)
            .ok_or_else(|| "SAM mask dimensions exceed protocol limits".to_owned())?;
        let packed_len = take_u32(bytes, &mut cursor)? as usize;
        if packed_len != pixels.div_ceil(8) {
            return Err("SAM mask payload has the wrong length".into());
        }
        let packed = take_bytes(bytes, &mut cursor, packed_len)?;
        if pixels % 8 != 0 && packed.last().is_some_and(|last| *last >> (pixels % 8) != 0) {
            return Err("SAM mask has set padding bits".into());
        }
        let candidate = response
            .candidates
            .iter_mut()
            .find(|candidate| candidate.candidate == candidate_id)
            .ok_or_else(|| "SAM mask refers to an unknown candidate".to_owned())?;
        if candidate.mask.is_some() {
            return Err("SAM preview repeats a candidate mask".into());
        }
        let mut runs = Vec::new();
        let mut foreground = false;
        let mut length = 0u32;
        for pixel in 0..pixels {
            let next = packed[pixel / 8] & (1 << (pixel % 8)) != 0;
            if next == foreground {
                length += 1;
            } else {
                runs.push(length);
                length = 1;
                foreground = next;
            }
        }
        runs.push(length);
        candidate.mask = Some(SamRleMask {
            width,
            height,
            origin_xy,
            extent_xy,
            runs,
        });
    }
    if cursor != bytes.len() {
        return Err("SAM preview has trailing binary data".into());
    }
    Ok(response)
}

fn sam_mask_pixels(mask: &SamRleMask) -> Result<usize, String> {
    let pixels = (mask.width as usize)
        .checked_mul(mask.height as usize)
        .filter(|pixels| *pixels <= MAX_SAM_PREVIEW_PIXELS)
        .ok_or_else(|| "SAM mask dimensions exceed protocol limits".to_owned())?;
    let encoded = mask
        .runs
        .iter()
        .try_fold(0usize, |total, length| total.checked_add(*length as usize));
    if encoded != Some(pixels) {
        return Err("SAM run lengths do not match mask dimensions".into());
    }
    Ok(pixels)
}

fn take_bytes<'a>(bytes: &'a [u8], cursor: &mut usize, length: usize) -> Result<&'a [u8], String> {
    let end = cursor
        .checked_add(length)
        .filter(|end| *end <= bytes.len())
        .ok_or_else(|| "SAM preview is truncated".to_owned())?;
    let value = &bytes[*cursor..end];
    *cursor = end;
    Ok(value)
}

fn take_u32(bytes: &[u8], cursor: &mut usize) -> Result<u32, String> {
    Ok(u32::from_le_bytes(
        take_bytes(bytes, cursor, 4)?.try_into().unwrap(),
    ))
}

fn take_f64(bytes: &[u8], cursor: &mut usize) -> Result<f64, String> {
    Ok(f64::from_le_bytes(
        take_bytes(bytes, cursor, 8)?.try_into().unwrap(),
    ))
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SamAcceptMode {
    #[default]
    NewResult,
    Add,
    Replace,
    Subtract,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamAcceptRequest {
    pub preview: SamPreviewRequest,
    pub candidate: u32,
    pub result_name: String,
    /// Ordered direct edits composed over the selected model proposal. These do not change the
    /// model prompt and are applied authoritatively before publication.
    #[serde(default)]
    pub corrections: Vec<SamMaskStroke>,
    /// User-named semantic type assigned to the accepted instance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotation_class: Option<AnnotationClassDefinition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_schema_revision_id: Option<String>,
    #[serde(default)]
    pub mode: SamAcceptMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_id: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamAcceptResponse {
    pub result_name: String,
    pub label_id: u64,
    pub foreground_voxels: u64,
}

pub const DEFAULT_OBJECT_LIMIT: usize = 100_000;

const fn default_object_limit() -> usize {
    DEFAULT_OBJECT_LIMIT
}

const fn default_label_opacity() -> f32 {
    0.65
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ObjectsQuery {
    pub x0: f64,
    pub x1: f64,
    pub y0: f64,
    pub y1: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub z0: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub z1: Option<f64>,
    #[serde(default = "default_object_limit")]
    pub max: usize,
    #[serde(default)]
    pub toggled_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<QueryValueV1<GateDefinition>>,
    /// Include every measurement column in every returned point. Plane overlays normally need
    /// only position/identity; gate highlighting opts in while its editor is open.
    #[serde(default)]
    pub include_values: bool,
    /// Timepoint: a timed table returns only that timepoint's objects.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t: Option<u32>,
}

/// Domain-aware durable review mutation shared by browser and server. Numeric `ids` are the
/// compatibility adapter; new callers send `entities`.
#[derive(Clone, Copy, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ReviewOperation {
    Include,
    Exclude,
    Delete,
    Restore,
    Undo,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReviewMutation {
    pub expected_revision: u64,
    #[serde(default)]
    pub ids: Vec<u64>,
    #[serde(default)]
    #[schemars(with = "Vec<serde_json::Value>")]
    pub entities: Vec<ngff_label_map::EntityKey>,
    pub operation: ReviewOperation,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrackingEditRequest {
    pub expected_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transaction_id: Option<String>,
    #[schemars(with = "serde_json::Value")]
    pub operation: ngff_label_map::TrackingEditOperation,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackingEditResponse {
    pub revision: u64,
    pub edit: ngff_label_map::TrackingEdit,
}

/// A sparse, user-defined property attached to a track or a complete lineage. Keeping the
/// value typed avoids turning later filtering into string parsing while still permitting new
/// classifications without a schema migration.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    content = "value",
    rename_all = "camelCase",
    deny_unknown_fields
)]
pub enum LineagePropertyValue {
    Boolean(bool),
    Category(String),
    Number(f64),
    Text(String),
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DaughterOutcome {
    Present,
    Absent,
    Uncertain,
    NotAssessable,
}

/// Derived from the outcomes of every daughter of a division. It is stored in responses, never
/// accepted as input, so the summary cannot disagree with the individual daughter calls.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DivisionOutcome {
    Both,
    One,
    Neither,
    Uncertain,
    Unreviewed,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DaughterOutcomeSuggestion {
    pub outcome: DaughterOutcome,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f32>,
}

impl Default for DivisionOutcome {
    fn default() -> Self {
        Self::Unreviewed
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DivisionAnnotation {
    pub parent_track_id: u64,
    #[serde(default)]
    pub daughters: std::collections::BTreeMap<u64, DaughterOutcome>,
    #[serde(default)]
    pub suggestions: std::collections::BTreeMap<u64, DaughterOutcomeSuggestion>,
    pub outcome: DivisionOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_outcome: Option<DivisionOutcome>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LineageAnnotationSnapshot {
    pub revision: u64,
    #[serde(default)]
    pub tracks:
        std::collections::BTreeMap<u64, std::collections::BTreeMap<String, LineagePropertyValue>>,
    #[serde(default)]
    pub divisions: std::collections::BTreeMap<u64, DivisionAnnotation>,
    #[serde(default)]
    pub lineages:
        std::collections::BTreeMap<u64, std::collections::BTreeMap<String, LineagePropertyValue>>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(
    tag = "scope",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum LineagePropertyTarget {
    Track { track_id: u64 },
    Lineage { lineage_id: u64 },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(
    tag = "operation",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum LineageAnnotationOperation {
    SetProperty {
        target: LineagePropertyTarget,
        key: String,
        value: LineagePropertyValue,
    },
    RemoveProperty {
        target: LineagePropertyTarget,
        key: String,
    },
    SetDaughterOutcome {
        parent_track_id: u64,
        daughter_track_id: u64,
        outcome: DaughterOutcome,
    },
    ClearDaughterOutcome {
        parent_track_id: u64,
        daughter_track_id: u64,
    },
    SetDaughterSuggestion {
        parent_track_id: u64,
        daughter_track_id: u64,
        suggestion: DaughterOutcomeSuggestion,
    },
    ClearDaughterSuggestion {
        parent_track_id: u64,
        daughter_track_id: u64,
    },
    ClearDivision {
        parent_track_id: u64,
    },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LineageAnnotationMutation {
    pub expected_revision: u64,
    pub change: LineageAnnotationOperation,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LabelTileQuery {
    /// Explicit browser cache generation. The renderer does not otherwise consume it.
    #[serde(default)]
    pub v: u64,
    /// Immutable source identity carried by raw-ID tile URLs. The tile reader does not consume
    /// it; keeping it in the typed query prevents a replaced dataset from sharing an HTTP/cache
    /// key with older bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_revision: Option<String>,
    /// Feature/edit generation for the same cache-key purpose.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_revision: Option<u64>,
    /// Exact label publication expected by raw-ID tile consumers. Legacy styled preview routes do
    /// not require it; the raw scientific-content route does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_authority: Option<QueryValueV1<LabelContentAuthority>>,
    #[serde(default)]
    pub outline: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected: Option<u64>,
    /// Typed entity selection carried through the explicit legacy-query codec.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_entity: Option<QueryValueV1<ngff_label_map::EntityKey>>,
    #[serde(default = "default_label_opacity")]
    pub opacity: f32,
    #[serde(default)]
    pub z: u32,
    /// Timepoint of a label with a `t` axis; ignored by one without.
    #[serde(default)]
    pub t: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub objects: Option<String>,
    #[serde(default)]
    pub toggled_only: bool,
    /// Explicit cache identity for the durable review state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_revision: Option<u64>,
    /// Explicit cache identity for the label's fragment -> segment map.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub segment_map_revision: Option<u64>,
    /// Identity domain used to color the displayed label IDs, for example tracks or lineages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_domain: Option<ngff_label_map::DomainId>,
    /// Typed generation for the complete stored-to-color path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_generation: Option<QueryValueV1<ngff_label_map::Generation>>,
    /// Also draw the boundaries between fragments of one segment (a label with a segment map),
    /// lighter than segment boundaries.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fragments: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<QueryValueV1<GateDefinition>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub highlight_gate: Option<QueryValueV1<GateDefinition>>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ObjectOverlayRequest {
    pub name: String,
    pub color: [u8; 3],
    #[serde(default = "default_opacity")]
    pub opacity: f32,
    pub bounds: [f64; 6],
    #[serde(default)]
    pub toggled_only: bool,
    /// Restrict this 3D overlay to one table identity. This is a typed identity filter rather
    /// than a synthetic numeric gate, so it also works when the identity column is textual on
    /// disk and was normalized by the object-table loader.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<GateDefinition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_by: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_range: Option<[f64; 2]>,
    /// Numeric column holding each object's voxel count: the 3D marker becomes a sphere of
    /// that physical volume (radius ∝ ∛count) instead of a constant-size disc.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_by: Option<usize>,
    /// On-screen marker radius in frame pixels (the minimum radius with `size_by`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radius_pixels: Option<f32>,
    /// Timepoint: a timed table contributes only that timepoint's markers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t: Option<u32>,
    /// Colour `color_by` as categories (an id hashed to a colour, exactly as label layers hash
    /// their ids) rather than on a continuous ramp over `color_range`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub categorical: bool,
    /// Draw the track trails of a tracking detections table in 3D around `t`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trails: Option<TrailOverlay>,
}

/// One identity within a batched selected-label volume.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SelectedLabel3dSelection {
    pub id: u64,
    /// Typed selection. When absent, `id` is in the layer's display domain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<serde_json::Value>")]
    pub entity: Option<ngff_label_map::EntityKey>,
    /// Explicit colour. `None` uses the label layer's categorical colour for this identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<[u8; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<serde_json::Value>")]
    pub identity_generation: Option<ngff_label_map::Generation>,
}

/// Selected integer labels rendered as one categorical 3D mask volume. All selections from one
/// label layer are deliberately batched: the server scans the label pyramid once and the renderer
/// traverses one volume per ray, independently of how many identities the batch contains.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SelectedLabel3dRequest {
    pub name: String,
    /// Render every nonzero identity in the layer. `selections` may additionally carry a
    /// highlighted subset as a second request for the same layer.
    #[serde(default)]
    pub all: bool,
    #[serde(deserialize_with = "crate::render_wire::deserialize_scene_selections")]
    pub selections: Vec<SelectedLabel3dSelection>,
    /// Identity domain whose label colour should be used when `color` is absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub color_domain: Option<ngff_label_map::DomainId>,
    /// Apply directional lighting from the label surface normal.
    #[serde(default)]
    pub shaded: bool,
    /// Alpha applied to this mask volume after categorical colours have been resolved.
    #[serde(default = "default_opacity")]
    pub opacity: f32,
    /// Keep only boundary voxels from the selected mask. The image volume remains visible.
    #[serde(default)]
    pub surface_only: bool,
    /// Do not classify a mask voxel as surface merely because it touches the volume extent.
    #[serde(default)]
    pub exclude_volume_boundary: bool,
    #[serde(default)]
    pub t: u32,
    /// Makes marker caches follow edits to the fragment -> segment map.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub segment_map_revision: Option<u64>,
}

/// Versioned query contract for the legacy binary 3D marker endpoint. Complex values use
/// [`QueryValueV1`] so a query decoder produces the domain types directly; callers and handlers
/// never exchange unvalidated JSON strings inside a URL.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ObjectMarkersQuery {
    #[serde(rename = "render", default, skip_serializing_if = "Option::is_none")]
    pub render: Option<String>,
    pub overlays: QueryValueV1<Vec<ObjectOverlayRequest>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<QueryValueV1<Vec<SelectedLabel3dRequest>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<usize>,
    /// Client cache generation; the server intentionally does not interpret it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub v: Option<u64>,
}

fn default_opacity() -> f32 {
    1.0
}

/// Track trails drawn with an object overlay's 3D markers: each track in its categorical
/// colour, fading with distance from the shown timepoint.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrailOverlay {
    /// Timepoints behind and ahead of the overlay's `t`.
    pub back: u32,
    pub forward: u32,
    /// Move every trail point into the shown timepoint's stage position.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub drift: bool,
    /// Line width in frame pixels.
    pub width_pixels: f32,
    /// Most tracks drawn; above it a deterministic hash of the track ID picks a subset.
    pub max_tracks: u32,
    /// Only these tracks (over the whole window), instead of every track present at `t`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::render_wire::deserialize_optional_scene_selections"
    )]
    pub only: Option<Vec<u64>>,
    /// Every track in view at any time in the window, instead of those present at `t`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub any_time: bool,
}

/// Default number of 3D object markers drawn per frame across all overlays; above it, a
/// deterministic hash of each object's identity selects an unbiased subset.
pub const DEFAULT_3D_OBJECT_BUDGET: usize = 250_000;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn job_state_machine_rejects_racing_terminal_and_cancellation_events() {
        assert_eq!(
            JobStateMachine::apply(JobLifecycleState::Accepted, JobEvent::Start),
            Ok(JobLifecycleState::Starting)
        );
        assert_eq!(
            JobStateMachine::apply(JobLifecycleState::Starting, JobEvent::CancelRequested),
            Ok(JobLifecycleState::Cancelling)
        );
        assert!(JobStateMachine::apply(JobLifecycleState::Cancelling, JobEvent::Failed).is_err());
        assert!(
            JobStateMachine::apply(JobLifecycleState::Succeeded, JobEvent::CancelRequested)
                .is_err()
        );
        assert_eq!(
            JobStateMachine::apply(JobLifecycleState::CleanupFailed, JobEvent::CleanupRetried),
            Ok(JobLifecycleState::Cleaning)
        );
    }

    #[test]
    fn job_capabilities_are_derived_from_authoritative_state() {
        let running = JobLifecycleState::Running.capabilities(true);
        assert!(running.can_cancel && running.can_pause);
        assert!(!running.can_retry && !running.can_clear);
        let failed = JobLifecycleState::Failed.capabilities(true);
        assert!(failed.can_retry && failed.can_clear);
        assert!(!failed.can_cancel);
        assert!(
            JobLifecycleState::CleanupFailed
                .capabilities(true)
                .can_retry_cleanup
        );
    }

    #[test]
    fn legacy_job_manifests_default_to_unpinned_single_input() {
        let manifest: JobManifest = serde_json::from_value(serde_json::json!({
            "schemaVersion": 1,
            "id": "legacy-job",
            "definitionId": "dataset.inspect",
            "definitionVersion": 1,
            "inputDataset": "cells",
            "inputDatasetVersion": 0,
            "submittedAtMs": 1,
            "submitter": "guest",
            "backend": "embeddedLocal",
            "payloadSchema": "dataset.inspect@1",
            "payloadVersion": 1,
            "payload": {},
            "output": { "kind": "inInputDataset" },
            "resources": {
                "profileId": "local",
                "backend": "embeddedLocal",
                "cpusPerNode": 1,
                "maximumMemoryPerNode": 1024,
                "gpusPerNode": 0,
                "wallTimeSeconds": 0,
                "scratchBytes": 0,
                "localConcurrency": 1
            },
            "retryOf": null
        }))
        .unwrap();
        assert_eq!(manifest.input_dataset_version, None);
        assert!(manifest.inputs.is_empty());
        assert_eq!(manifest.backend_version, None);

        let mut current = serde_json::to_value(&manifest).unwrap();
        current["backendVersion"] = serde_json::json!(1);
        let current: JobManifest = serde_json::from_value(current).unwrap();
        assert_eq!(current.backend_version, Some(1));
    }

    #[test]
    fn job_projection_event_is_strict_revisioned_and_camel_case() {
        let value = serde_json::to_value(JobProjectionEvent {
            revision: 12,
            upserts: Vec::new(),
            removals: vec![JobId("removed-job".into())],
            dataset_changes: Vec::new(),
        })
        .unwrap();
        assert_eq!(value["revision"], 12);
        assert_eq!(value["removals"][0], "removed-job");
        let mut invalid = value;
        invalid["unexpected"] = serde_json::Value::Bool(true);
        assert!(serde_json::from_value::<JobProjectionEvent>(invalid).is_err());
    }

    #[test]
    fn landmark_contract_is_typed_strict_and_camel_case() {
        let coordinate_system = LandmarkCoordinateSystem {
            id: "dataset:cells:level-zero-voxel-centres".into(),
            dataset_id: "cells".into(),
            source_revision: "rev-7".into(),
            axes: vec![Axis3::X, Axis3::Y, Axis3::Z],
            units: vec![None, None, None],
            space: LandmarkCoordinateSpace::LevelZeroVoxelCenter,
        };
        let semantic = AnnotationSemantic::Landmark(LandmarkData {
            landmark_id: "landmark-23".into(),
            coordinate_system,
            position: LandmarkPosition::D3 {
                coordinates: [1.25, 2.5, 3.75],
            },
            landmark_type: Some("bifurcation".into()),
            description: None,
            confidence: Some(0.8),
            enabled: true,
        });
        let wire = serde_json::to_value(&semantic).unwrap();
        assert_eq!(wire["kind"], "landmark");
        assert_eq!(wire["data"]["landmarkId"], "landmark-23");
        assert_eq!(wire["data"]["position"]["dimensions"], "d3");
        assert_eq!(
            serde_json::from_value::<AnnotationSemantic>(wire).unwrap(),
            semantic
        );

        let create = AnnotationLayerCreateRequest {
            name: "vessels".into(),
            kind: AnnotationLayerKind::Landmark,
            coordinate_system: match &semantic {
                AnnotationSemantic::Landmark(landmark) => Some(landmark.coordinate_system.clone()),
                AnnotationSemantic::Graph(graph) => Some(graph.coordinate_system.clone()),
            },
        };
        let create_wire = serde_json::to_value(&create).unwrap();
        assert!(create_wire.get("coordinateSystem").is_some());
        assert!(create_wire.get("coordinate_system").is_none());
        assert_eq!(
            serde_json::from_value::<AnnotationLayerCreateRequest>(create_wire).unwrap(),
            create
        );

        let pick = LandmarkSurfacePickRequest {
            request_id: "pick-1".into(),
            width: 640,
            height: 480,
            pixel: [123, 234],
            orientation: [0.0, 0.0, 0.0, 1.0],
            zoom: 2.0,
            focus_xyz: Some([1.0, 2.0, 3.0]),
            targets: vec![LandmarkSurfaceTarget {
                layer_id: 4,
                channel: 2,
                isosurface_value: 127.5,
            }],
        };
        let pick_wire = serde_json::to_value(&pick).unwrap();
        assert_eq!(pick_wire["requestId"], "pick-1");
        assert_eq!(pick_wire["targets"][0]["isosurfaceValue"], 127.5);
        assert_eq!(
            serde_json::from_value::<LandmarkSurfacePickRequest>(pick_wire).unwrap(),
            pick
        );
        assert!(
            serde_json::from_value::<LandmarkSurfacePickRequest>(serde_json::json!({
                "requestId": "pick-1",
                "width": 640,
                "height": 480,
                "pixel": [123, 234],
                "orientation": [0, 0, 0, 1],
                "zoom": 2,
                "layerId": 4,
                "channel": 2,
                "isosurfaceValue": 127.5,
                "unknown": true
            }))
            .is_err()
        );
    }

    #[test]
    fn object_query_has_one_strict_camel_case_wire_contract() {
        let query = ObjectsQuery {
            x0: 1.0,
            x1: 2.0,
            y0: 3.0,
            y1: 4.0,
            z0: None,
            z1: None,
            max: 50,
            toggled_only: true,
            gate: None,
            include_values: false,
            t: Some(4),
        };
        let wire = serde_urlencoded::to_string(&query).unwrap();
        assert!(wire.contains("toggledOnly=true"));
        assert!(wire.contains("t=4"));
        assert!(!wire.contains("toggled_only"));
        assert_eq!(
            serde_urlencoded::from_str::<ObjectsQuery>(&wire).unwrap(),
            query
        );
        assert!(serde_urlencoded::from_str::<ObjectsQuery>(
            "x0=1&x1=2&y0=3&y1=4&toggled_only=true"
        )
        .is_err());
    }

    #[test]
    fn object_overlay_has_one_strict_camel_case_wire_contract() {
        let overlay = ObjectOverlayRequest {
            name: "detections".into(),
            color: [1, 2, 3],
            opacity: 0.5,
            bounds: [0.0, 10.0, 0.0, 20.0, 0.0, 30.0],
            toggled_only: true,
            selected_id: Some(42),
            gate: Some(GateDefinition { all: Vec::new() }),
            color_by: Some(4),
            color_range: Some([2.0, 8.0]),
            size_by: Some(5),
            radius_pixels: Some(3.5),
            t: Some(2),
            categorical: true,
            trails: Some(TrailOverlay {
                back: 5,
                forward: 1,
                drift: true,
                width_pixels: 2.0,
                max_tracks: 300,
                only: Some(vec![7]),
                any_time: false,
            }),
        };
        let wire = serde_json::to_value(&overlay).unwrap();
        assert_eq!(wire["trails"]["widthPixels"], 2.0);
        assert_eq!(wire["trails"]["maxTracks"], 300);
        assert_eq!(wire["t"], 2);
        assert_eq!(wire["categorical"], true);
        assert_eq!(wire["sizeBy"], 5);
        assert_eq!(wire["radiusPixels"], 3.5);
        assert_eq!(wire["selectedId"], 42);
        assert_eq!(wire["opacity"], 0.5);
        assert_eq!(wire["toggledOnly"], true);
        assert_eq!(wire["colorBy"], 4);
        assert_eq!(wire["colorRange"], serde_json::json!([2.0, 8.0]));
        assert_eq!(
            serde_json::from_value::<ObjectOverlayRequest>(wire).unwrap(),
            overlay
        );
        assert!(
            serde_json::from_value::<ObjectOverlayRequest>(serde_json::json!({
                "name": "detections",
                "color": [1, 2, 3],
                "bounds": [0, 10, 0, 20, 0, 30],
                "toggled_only": true
            }))
            .is_err()
        );
    }

    #[test]
    fn label_cache_fields_are_declared_contract_members() {
        let query = LabelTileQuery {
            content_authority: None,
            v: 9,
            source_revision: Some("source-r3".into()),
            label_revision: Some(11),
            outline: true,
            selected: None,
            selected_entity: None,
            opacity: 0.5,
            z: 3,
            t: 6,
            table: None,
            column: None,
            min: None,
            max: None,
            objects: Some("cells".into()),
            toggled_only: true,
            review_revision: Some(7),
            segment_map_revision: Some(4),
            color_domain: Some(ngff_label_map::DomainId::new("cells.tracks").unwrap()),
            identity_generation: Some(QueryValueV1(ngff_label_map::Generation(Vec::new()))),
            fragments: true,
            gate: None,
            highlight_gate: None,
        };
        let wire = serde_urlencoded::to_string(&query).unwrap();
        assert!(wire.contains("reviewRevision=7"));
        assert!(wire.contains("sourceRevision=source-r3"));
        assert!(wire.contains("labelRevision=11"));
        assert!(wire.contains("segmentMapRevision=4"));
        assert!(wire.contains("colorDomain=cells.tracks"));
        assert!(wire.contains("fragments=true"));
        assert_eq!(
            serde_urlencoded::from_str::<LabelTileQuery>(&wire).unwrap(),
            query
        );
    }

    #[test]
    fn identity_mutations_are_one_shared_strict_camel_case_contract() {
        let entity = ngff_label_map::EntityKey {
            domain: ngff_label_map::DomainId::new("cells.detections").unwrap(),
            id: ngff_label_map::ScopedId::at_time(3, 42),
        };
        let review = ReviewMutation {
            expected_revision: 7,
            ids: Vec::new(),
            entities: vec![entity.clone()],
            operation: ReviewOperation::Exclude,
        };
        let wire = serde_json::to_value(&review).unwrap();
        assert_eq!(wire["expectedRevision"], 7);
        assert_eq!(wire["entities"][0]["timepoint"], 3);
        assert!(serde_json::from_value::<ReviewMutation>(serde_json::json!({
            "expected_revision": 7,
            "entities": [entity],
            "operation": "exclude"
        }))
        .is_err());

        let edit = TrackingEditRequest {
            expected_revision: 2,
            transaction_id: Some("tx-1".into()),
            operation: ngff_label_map::TrackingEditOperation::Unlink {
                from: ngff_label_map::ScopedId::at_time(0, 1),
                to: ngff_label_map::ScopedId::at_time(1, 2),
            },
        };
        let wire = serde_json::to_value(&edit).unwrap();
        assert_eq!(wire["expectedRevision"], 2);
        assert_eq!(wire["transactionId"], "tx-1");
        assert_eq!(wire["operation"]["op"], "unlink");
    }

    #[test]
    fn lineage_annotation_contract_is_typed_and_strict() {
        let mutation = LineageAnnotationMutation {
            expected_revision: 4,
            change: LineageAnnotationOperation::SetDaughterOutcome {
                parent_track_id: 10,
                daughter_track_id: 11,
                outcome: DaughterOutcome::NotAssessable,
            },
        };
        let wire = serde_json::to_value(&mutation).unwrap();
        assert_eq!(wire["expectedRevision"], 4);
        assert_eq!(wire["change"]["operation"], "setDaughterOutcome");
        assert_eq!(wire["change"]["parentTrackId"], 10);
        assert_eq!(wire["change"]["outcome"], "notAssessable");
        assert_eq!(
            serde_json::from_value::<LineageAnnotationMutation>(wire).unwrap(),
            mutation
        );
        assert!(
            serde_json::from_value::<LineageAnnotationMutation>(serde_json::json!({
                "expected_revision": 4,
                "change": {
                    "operation": "setDaughterOutcome",
                    "parentTrackId": 10,
                    "daughterTrackId": 11,
                    "outcome": "present"
                }
            }))
            .is_err()
        );
    }

    #[test]
    fn catalog_filesystem_contract_uses_components_and_strict_camel_case() {
        let request = CatalogMoveDatasetsRequest {
            source_id: "teresa".into(),
            datasets: vec!["image-a".into(), "image-b".into()],
            destination: vec!["project".into(), "day-1".into()],
        };
        let wire = serde_json::to_value(&request).unwrap();
        assert_eq!(wire["sourceId"], "teresa");
        assert_eq!(wire["destination"][1], "day-1");
        assert_eq!(
            serde_json::from_value::<CatalogMoveDatasetsRequest>(wire).unwrap(),
            request
        );
        assert!(
            serde_json::from_value::<CatalogMoveDatasetsRequest>(serde_json::json!({
                "source_id": "teresa",
                "datasets": ["image-a"],
                "destination": []
            }))
            .is_err()
        );
    }

    #[test]
    fn job_output_variant_fields_use_camel_case_and_read_old_manifests() {
        let output = JobOutputTarget::SeparateDataset {
            configured_root_id: "results".into(),
            relative_name: "run-1.ome.zarr".into(),
            conflict_policy: JobOutputConflictPolicy::Replace,
        };
        let wire = serde_json::to_value(&output).unwrap();
        assert_eq!(wire["configuredRootId"], "results");
        assert_eq!(wire["relativeName"], "run-1.ome.zarr");
        assert_eq!(wire["conflictPolicy"], "replace");
        assert!(wire.get("conflict_policy").is_none());
        assert_eq!(
            serde_json::from_value::<JobOutputTarget>(wire).unwrap(),
            output
        );
        assert_eq!(
            serde_json::from_value::<JobOutputTarget>(serde_json::json!({
                "kind": "separateDataset",
                "configured_root_id": "results",
                "relative_name": "run-1.ome.zarr",
                "conflict_policy": "replace"
            }))
            .unwrap(),
            output
        );
    }

    #[test]
    fn derived_job_schemas_use_the_same_camel_case_names_as_serde() {
        let cases = [
            (
                serde_json::to_value(schemars::schema_for!(MeasureLabelsJobPayload)).unwrap(),
                "labelName",
                "label_name",
            ),
            (
                serde_json::to_value(schemars::schema_for!(SamWholeImageJobPayload)).unwrap(),
                "pointsPerSide",
                "points_per_side",
            ),
            (
                serde_json::to_value(schemars::schema_for!(CellposeJobPayload)).unwrap(),
                "cellprobThreshold",
                "cellprob_threshold",
            ),
            (
                serde_json::to_value(schemars::schema_for!(StardistJobPayload)).unwrap(),
                "probabilityThreshold",
                "probability_threshold",
            ),
            (
                serde_json::to_value(schemars::schema_for!(BuildPyramidJobPayload)).unwrap(),
                "targetSize",
                "target_size",
            ),
        ];
        for (schema, camel, snake) in cases {
            let properties = schema["properties"].as_object().unwrap();
            assert!(properties.contains_key(camel), "missing {camel}: {schema}");
            assert!(
                !properties.contains_key(snake),
                "unexpected {snake}: {schema}"
            );
            assert_eq!(schema["additionalProperties"], false);
        }
    }

    #[test]
    fn sam_mask_patch_round_trips_tri_state_tiles_and_rejects_overlap() {
        let mut patch = SamMaskPatch {
            header: SamMaskPatchHeader {
                expected_revision: 4,
                z: 7,
                tile_size: SAM_MASK_TILE_SIDE,
                tiles: vec![SamMaskTileDescriptor {
                    tile_x: 2,
                    tile_y: 3,
                    width: 3,
                    height: 2,
                }],
            },
            planes: vec![SamMaskTilePlanes {
                foreground: vec![0b00_0001],
                background: vec![0b00_0110],
            }],
        };
        let encoded = encode_sam_mask_patch(&patch).unwrap();
        assert_eq!(decode_sam_mask_patch(&encoded).unwrap(), patch);

        patch.planes[0].background[0] |= 1;
        assert!(encode_sam_mask_patch(&patch)
            .unwrap_err()
            .contains("overlap"));
    }

    #[test]
    fn sam_accept_preserves_label_ids_above_javascript_integer_precision() {
        let label_id = 9_007_199_254_740_993_u64;
        let request = SamAcceptRequest {
            preview: SamPreviewRequest {
                plane: OrthogonalPlane::Xy,
                prompts: SamPromptSet {
                    revision: 1,
                    z: 0,
                    points: Vec::new(),
                    boxes: Vec::new(),
                    mask_strokes: Vec::new(),
                    mask_session: None,
                },
                image_recipe_revision: 2,
                model_revision_id: None,
                work_area_id: None,
            },
            candidate: 0,
            result_name: "large-ids".into(),
            corrections: Vec::new(),
            annotation_class: None,
            label_schema_revision_id: None,
            mode: SamAcceptMode::Replace,
            label_id: Some(label_id),
        };
        let request_wire = serde_json::to_string(&request).unwrap();
        assert!(request_wire.contains("9007199254740993"));
        assert_eq!(
            serde_json::from_str::<SamAcceptRequest>(&request_wire).unwrap(),
            request
        );

        let response = SamAcceptResponse {
            result_name: "large-ids".into(),
            label_id,
            foreground_voxels: 4,
        };
        let response_wire = serde_json::to_string(&response).unwrap();
        assert!(response_wire.contains("9007199254740993"));
        assert_eq!(
            serde_json::from_str::<SamAcceptResponse>(&response_wire).unwrap(),
            response
        );
    }

    #[test]
    fn sam_preview_binary_round_trips_bit_packed_masks() {
        let response = SamPreviewResponse {
            prompt_revision: 8,
            image_recipe_revision: 13,
            candidates: vec![SamMaskCandidate {
                candidate: 2,
                score: 0.75,
                mask: Some(SamRleMask {
                    width: 5,
                    height: 2,
                    origin_xy: [10.0, 20.0],
                    extent_xy: [5.0, 2.0],
                    runs: vec![1, 3, 2, 2, 2],
                }),
                boundary: Vec::new(),
            }],
            selected_candidate: 2,
            predictor: "test".into(),
        };
        let encoded = encode_sam_preview_binary(&response).unwrap();
        assert!(encoded.len() < serde_json::to_vec(&response).unwrap().len());
        assert_eq!(decode_sam_preview_binary(&encoded).unwrap(), response);

        let mut trailing = encoded;
        trailing.push(0);
        assert!(decode_sam_preview_binary(&trailing).is_err());
    }

    #[test]
    fn annotation_types_require_user_names_and_stable_unique_ids() {
        let mut schema = AnnotationClassSchema {
            schema_id: "cell-types".into(),
            revision_id: "r1".into(),
            name: "Cell types".into(),
            classes: vec![AnnotationClassDefinition {
                class_id: 1,
                name: "T cell".into(),
                color_rgba: [0, 255, 0, 255],
                parent_class_id: None,
                description: None,
                ontology_term: None,
                disabled: false,
            }],
        };
        assert!(schema.validate().is_ok());
        schema.classes[0].name = "  ".into();
        assert!(schema
            .validate()
            .unwrap_err()
            .contains("user-supplied name"));
    }

    #[test]
    fn orthogonal_plane_frames_round_trip_axis_permutations() {
        let typed = Xyz::new(13_u32, 9, 5);
        let xyz = typed.into_array();
        let zyx: Zyx<_> = typed.into();
        assert_eq!(zyx.into_array(), [5, 9, 13]);
        assert_eq!(Xyz::from(zyx), typed);
        assert_eq!(
            serde_json::to_value(typed).unwrap(),
            serde_json::json!([13, 9, 5])
        );
        for plane in [
            OrthogonalPlane::Xy,
            OrthogonalPlane::Xz,
            OrthogonalPlane::Yz,
        ] {
            let frame = plane.frame();
            let (uv, cut) = frame.xyz_to_plane(xyz);
            assert_eq!(frame.plane_to_xyz(uv, cut), xyz);
            let (typed_uv, typed_cut) = frame.xyz_to_plane_typed(typed);
            assert_eq!(frame.plane_to_xyz_typed(typed_uv, typed_cut), typed);
            let (horizontal, vertical, cut_axis) = frame.axis_indices();
            assert_ne!(horizontal, vertical);
            assert_ne!(horizontal, cut_axis);
            assert_ne!(vertical, cut_axis);
            assert_eq!(plane.index(), 2 - cut_axis);
        }
    }

    #[test]
    fn source_plane_chunks_share_a_strict_request_and_binary_contract() {
        let request = SourcePlaneChunksRequest {
            render_client: RenderClientId::new(std::num::NonZeroU64::MIN),
            batch_generation: 3,
            render_stream: RenderStreamId::pane(2),
            layer_id: 7,
            source: SourceIdentity {
                dataset_id: CanonicalDatasetId::new("ds_cells".into()).unwrap(),
                publication: PinnedDatasetVersion::new(
                    std::num::NonZeroU64::new(1).expect("test publication is nonzero"),
                ),
                source_revision: "immutable".into(),
                layer_instance: "primary".into(),
                timepoint: 3,
            },
            level: 2,
            source_index: 1,
            plane: OrthogonalPlane::Xz,
            cut: 11,
            chunks: vec![Xyz::new(2, 0, 1)],
        };
        let value = serde_json::to_value(&request).unwrap();
        assert_eq!(value["source"]["sourceRevision"], "immutable");
        assert_eq!(value["plane"], "xz");
        assert_eq!(
            serde_json::from_value::<SourcePlaneChunksRequest>(value.clone()).unwrap(),
            request
        );
        let mut misspelled = value.as_object().unwrap().clone();
        let cut = misspelled.remove("cut").unwrap();
        misspelled.insert("sourceCut".into(), cut);
        assert!(serde_json::from_value::<SourcePlaneChunksRequest>(misspelled.into()).is_err());

        let chunks = vec![
            [7_u16, 500]
                .into_iter()
                .flat_map(u16::to_le_bytes)
                .collect(),
            9_u16.to_le_bytes().to_vec(),
        ];
        let bytes = encode_source_chunks_binary(SourceChunkScalar::U16, &chunks).unwrap();
        assert_eq!(
            decode_source_chunks_binary(&bytes, 2).unwrap(),
            vec![
                SourceChunkValues::U16(vec![7, 500]),
                SourceChunkValues::U16(vec![9])
            ]
        );
        assert!(decode_source_chunks_binary(&bytes, 1).is_err());
        assert!(decode_source_chunks_binary(&bytes[..bytes.len() - 1], 2).is_err());
    }

    #[test]
    fn label_paint_wire_contract_is_strict_and_camel_case() {
        let request = LabelPaintRequest {
            expected_revision: 7,
            plane: OrthogonalPlane::Xz,
            cut: 11,
            timepoint: 3,
            sample_xyz: [2, 11, 5],
            target: LabelPaintTarget::PickAtStart,
            diameter_level_zero: 9.5,
            points: vec![[2.25, 5.75]],
            conflict_policy: LabelPaintConflictPolicy::PreserveExisting,
        };
        let value = serde_json::to_value(&request).unwrap();
        assert_eq!(value["expectedRevision"], 7);
        assert_eq!(value["diameterLevelZero"], 9.5);
        assert_eq!(value["conflictPolicy"], "preserveExisting");
        assert_eq!(value["target"]["kind"], "pickAtStart");
        assert_eq!(
            serde_json::from_value::<LabelPaintRequest>(value).unwrap(),
            request
        );
        assert!(
            serde_json::from_value::<LabelPaintRequest>(serde_json::json!({
                "expectedRevision": 7, "plane": "xz", "cut": 11, "timepoint": 3,
                "sampleXyz": [2,11,5], "target": {"kind":"pickAtStart"},
                "diameterLevelZero": 9.5, "points": [[2.25,5.75]],
                "conflictPolicy": "preserveExisting", "toggledOnly": true
            }))
            .is_err()
        );
    }
}
