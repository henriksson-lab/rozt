//! Cohesive resources composed by [`JobStore`](super::JobStore).
//!
//! Keeping these authorities grouped prevents the store itself from becoming a flat service
//! locator while preserving cheap cloning of the composition root.

use crate::batch_backend::ComputeBackendRegistry;
use crate::jobs::{
    admission::leases::DatasetLeaseManager,
    definitions::registry::DefinitionRegistry,
    repository::domain::{
        DatasetChangeHook, DatasetPublication, DatasetVersionValidator, JobOutputRoot,
        ModelJobConfig,
    },
};
use crate::session_store::ScientificSessionProvider;
use newvolim_protocol::{JobArtifact, JobDefinitionSummary, JobResources};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
};
use tokio::sync::{broadcast, Semaphore};

#[derive(Clone)]
pub(in crate::jobs) struct JobDefinitionResources {
    pub(in crate::jobs) registry: &'static DefinitionRegistry,
    pub(in crate::jobs) sam_checkpoint: Option<Arc<PathBuf>>,
    pub(in crate::jobs) sam2_small_checkpoint: Option<Arc<PathBuf>>,
    pub(in crate::jobs) sam2_base_plus_checkpoint: Option<Arc<PathBuf>>,
    pub(in crate::jobs) sam2_large_checkpoint: Option<Arc<PathBuf>>,
    pub(in crate::jobs) sam1_checkpoint: Option<Arc<PathBuf>>,
    pub(in crate::jobs) model_registry_root: Arc<PathBuf>,
    pub(in crate::jobs) cellpose: Option<Arc<ModelJobConfig>>,
    pub(in crate::jobs) stardist: Option<Arc<ModelJobConfig>>,
    pub(in crate::jobs) registration_executable: Option<Arc<PathBuf>>,
    pub(in crate::jobs) bead_executable: Option<Arc<PathBuf>>,
    pub(in crate::jobs) bead_artifact: Option<JobArtifact>,
    pub(in crate::jobs) search_executable: Option<Arc<PathBuf>>,
    pub(in crate::jobs) search_artifact: Option<JobArtifact>,
    pub(in crate::jobs) cache: Arc<OnceLock<Vec<JobDefinitionSummary>>>,
    pub(in crate::jobs) server_artifact: JobArtifact,
}

#[derive(Clone)]
pub(in crate::jobs) struct JobExecutionResources {
    pub(in crate::jobs) profile: JobResources,
    pub(in crate::jobs) backends: ComputeBackendRegistry,
    pub(in crate::jobs) local_slots: Arc<Semaphore>,
    pub(in crate::jobs) local_memory: Arc<Semaphore>,
    pub(in crate::jobs) local_gpus: Arc<Semaphore>,
    pub(in crate::jobs) scientific_sessions: Arc<OnceLock<ScientificSessionProvider>>,
}

#[derive(Clone)]
pub(in crate::jobs) struct JobPublicationResources {
    pub(in crate::jobs) output_roots: Arc<HashMap<String, JobOutputRoot>>,
    pub(in crate::jobs) sender: broadcast::Sender<DatasetPublication>,
    pub(in crate::jobs) dataset_change_hooks: Arc<OnceLock<Vec<DatasetChangeHook>>>,
    pub(in crate::jobs) input_version_validator: Arc<OnceLock<DatasetVersionValidator>>,
    pub(in crate::jobs) output_reservations: Arc<Mutex<HashMap<PathBuf, String>>>,
    pub(in crate::jobs) output_reservation_root: Arc<PathBuf>,
}

#[derive(Clone, Default)]
pub(in crate::jobs) struct JobAdmissionResources {
    pub(in crate::jobs) lock: Arc<Mutex<()>>,
    pub(in crate::jobs) dataset_leases: DatasetLeaseManager,
    pub(in crate::jobs) batch_capacity_claims: Arc<Mutex<HashMap<String, String>>>,
}
