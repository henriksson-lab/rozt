//! Durable job store composition and lifecycle ownership.

use std::path::PathBuf;
#[cfg(test)]
use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    fs::OpenOptions,
    path::Path,
    sync::{Arc, Mutex, OnceLock},
};

#[cfg(test)]
use newvolim_protocol::{
    BuiltinJobDefinition, ConvertOmeZarrJobPayload, CreateJobLaunchDraftRequest, DatasetId,
    InspectDatasetJobPayload, JobArtifact, JobBatchId, JobBatchMode, JobBatchSubmissionResult,
    JobBatchSummary, JobCleanupStatus, JobCompatibilityResult, JobDefinitionSummary,
    JobDefinitionVersion, JobDetail, JobEvent, JobEventPage, JobLaunchDraft, JobLifecycleState,
    JobLogSlice, JobManifest, JobOutputConflictPolicy, JobOutputRootSummary, JobOutputTarget,
    JobProgress, JobProjectionEvent, JobResources, JobRunProgress, JobStateMachine, JobSubmission,
    JobSummary, MovieRenderJobPayload, PatchJobLaunchDraftRequest, PinnedDatasetInput,
    PinnedDatasetLocator, SamWholeImageJobPayload,
};
#[cfg(test)]
use serde_json::{json, Value};
#[cfg(test)]
use tokio::sync::{broadcast, OwnedSemaphorePermit, Semaphore};
#[cfg(test)]
use uuid::Uuid;

use crate::batch_backend::SlurmBackendConfig;
#[cfg(test)]
use crate::batch_backend::{
    executable_artifact, read_backend_handle, BackendHandle, BackendLaunch, BackendState,
    BatchBackend, ComputeBackendId, ComputeBackendRegistry, JobExecutionBackend,
    LocalProcessBackend, SlurmBackend,
};
#[cfg(test)]
use crate::jobs::definitions::{
    model::JobDefinitionDescriptor, BEAD_LAYER_DEFINITION, CONVERT_OMEZARR_DEFINITION,
};
use crate::jobs::definitions::{validate_definition_registry, DEFINITION_REGISTRY};
#[cfg(test)]
use crate::jobs::review::{SamJobReview, SAM_REVIEW_SCHEMA_VERSION};

pub(crate) mod owner;
mod resources;
mod store_policy;

use crate::jobs::repository::domain::{JobOutputRoot, ModelJobConfig};
use owner::JobStore;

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
