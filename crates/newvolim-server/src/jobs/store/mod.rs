//! Durable job store composition and lifecycle ownership.

use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    fs::OpenOptions,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};

use newvolim_protocol::{
    BuiltinJobDefinition, ConvertOmeZarrJobPayload, CreateJobLaunchDraftRequest, DatasetAccess,
    DatasetId, InspectDatasetJobPayload, JobArtifact, JobBatchChild, JobBatchId, JobBatchMode,
    JobBatchState, JobBatchSubmissionResult, JobBatchSummary, JobCleanupStatus,
    JobCompatibilityResult, JobDefinitionId, JobDefinitionSummary, JobDefinitionVersion, JobDetail,
    JobEvent, JobEventPage, JobId, JobLaunchDraft, JobLaunchDraftId, JobLifecycleEvent,
    JobLifecycleState, JobLogSlice, JobManifest, JobOutputConflictPolicy, JobOutputRootSummary,
    JobOutputTarget, JobPhaseProgress, JobProgress, JobProgressTile, JobProjectionEvent,
    JobResources, JobRunProgress, JobStateMachine, JobSubmission, JobSummary, JobTileState,
    MovieRenderJobPayload, PatchJobLaunchDraftRequest, PinnedDatasetInput, PinnedDatasetLocator,
    SamWholeImageJobPayload, SequencedJobExecutionEvent,
};
use serde_json::{json, Value};
use tokio::sync::{broadcast, OwnedSemaphorePermit, Semaphore};
use uuid::Uuid;

use crate::batch_backend::{
    executable_artifact, read_backend_handle, BackendHandle, BackendLaunch, BackendState,
    BatchBackend, ComputeBackendId, ComputeBackendRegistry, JobExecutionBackend,
    LocalProcessBackend, SlurmBackend, SlurmBackendConfig,
};
#[cfg(test)]
use crate::jobs::definitions::{
    model::JobDefinitionDescriptor, BEAD_LAYER_DEFINITION, CONVERT_OMEZARR_DEFINITION,
};
use crate::jobs::{
    definitions::{validate_definition_registry, DEFINITION_REGISTRY},
    review::{SamJobReview, SAM_REVIEW_SCHEMA_VERSION},
};

pub(crate) mod artifact_identity;
pub(crate) mod artifact_ownership;
mod coordinator;
pub(crate) mod dataset_lease_manager;
mod job_monitor;
pub(crate) mod legacy_result;
mod lifecycle;
pub(crate) mod model;
mod output_reservation;
pub(crate) mod persistence;
mod publication;
mod store;
mod store_policy;
mod upload_lease;

use artifact_ownership::{
    add_job_scratch_artifacts, capability_child_path, cleanup_model_segmentation_attempt,
    cleanup_model_training_attempt, cleanup_sam_label_attempt, cleanup_sam_object_table_attempt,
    cleanup_separate_output, clone_dataset_for_output, marker_owned_by_job, prepare_bead_overlay,
    publish_sam_review, publish_separate_output, rebase_sam_review, remove_owned_tree,
    stable_output_dataset_name, validate_output_paths, verify_attempt_owner,
};
use job_monitor::JobMonitor;
use lifecycle::{
    append_lifecycle_transition, commit_projection_transition, lost_summary_from_manifest,
    mark_summary_lost, quarantine_corrupt_record, recover_projection_transition,
    recovery_manifest_from_summary,
};
use model::{JobOutputRoot, ModelJobConfig};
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

#[cfg(test)]
mod tests;
