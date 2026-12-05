use crate::{
    batch_backend::SlurmBackendConfig,
    jobs::repository::domain::{JobOutputRoot, ModelJobConfig},
};
use std::path::PathBuf;

pub(crate) struct JobComputeProfile {
    pub maximum_memory_per_node: u64,
    pub cpus_per_node: u32,
    pub gpus_per_node: u32,
    pub gpu_kind: Option<String>,
    pub wall_time_seconds: u64,
    pub scratch_bytes: u64,
    pub local_concurrency: usize,
    pub local_total_memory: u64,
    pub local_gpu_capacity: u32,
    pub slurm: Option<SlurmBackendConfig>,
}

pub(crate) struct SegmentationModels {
    pub sam_checkpoint: Option<PathBuf>,
    pub sam2_small_checkpoint: Option<PathBuf>,
    pub sam2_base_plus_checkpoint: Option<PathBuf>,
    pub sam2_large_checkpoint: Option<PathBuf>,
    pub sam1_checkpoint: Option<PathBuf>,
    pub cellpose: Option<ModelJobConfig>,
    pub stardist: Option<ModelJobConfig>,
}

pub(crate) struct WorkflowExecutables {
    pub registration: Option<PathBuf>,
    pub bead: Option<PathBuf>,
    /// Executable of the generic external search job.
    pub search: Option<PathBuf>,
    /// The local-process job runner. `None` selects `rozt-job-runner` beside the server binary.
    pub runner: Option<PathBuf>,
}

pub(crate) struct JobStoreConfig {
    pub root: PathBuf,
    pub compute: JobComputeProfile,
    pub models: SegmentationModels,
    pub workflows: WorkflowExecutables,
    pub output_roots: Vec<JobOutputRoot>,
}
