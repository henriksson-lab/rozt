//! Durable job store composition and lifecycle ownership.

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

pub(crate) mod config;
pub(crate) mod owner;
mod resources;
mod store_policy;

use config::JobStoreConfig;
use owner::JobStore;

pub(crate) fn open_job_store(config: JobStoreConfig) -> Result<JobStore, String> {
    validate_definition_registry()?;
    JobStore::open_with_registry(&DEFINITION_REGISTRY, config)
}

#[cfg(test)]
mod tests;
