use super::resources::{
    JobAdmissionResources, JobDefinitionResources, JobExecutionResources, JobPublicationResources,
};
use super::store_policy::memory_permits;
#[cfg(feature = "backend-local")]
use crate::batch_backend::LocalProcessBackend;
#[cfg(feature = "backend-slurm")]
use crate::batch_backend::SlurmBackend;
use crate::batch_backend::{
    executable_artifact, BatchBackend, ComputeBackendId, ComputeBackendRegistry, SlurmBackendConfig,
};
use crate::jobs::admission::leases::DatasetLeaseGuard;
use crate::jobs::definitions::model::{
    DefinitionRuntime, JobAvailability, JobDefinitionDescriptor, JobExecutionClass,
    JobImplementationPolicy, JobResourcePolicy,
};
use crate::jobs::definitions::registry::DefinitionRegistry;
use crate::jobs::repository::{
    artifact_identity::compiled_in_server_artifact,
    domain::{JobOutputRoot, ModelJobConfig},
    owner::{JobRepository, RepositoryDefinitionAuthority},
    persistence::{now_ms, read_json, write_json_atomic},
};
use newvolim_protocol::{
    DatasetId, JobArtifact, JobDefinitionSummary, JobOutputRootSummary, JobProjectionEvent,
    JobResources,
};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::sync::{broadcast, OwnedSemaphorePermit, Semaphore};

#[derive(Clone)]
pub struct JobStore {
    pub(in crate::jobs) repository: JobRepository,
    pub(in crate::jobs) definitions: JobDefinitionResources,
    pub(in crate::jobs) execution: JobExecutionResources,
    pub(in crate::jobs) publication: JobPublicationResources,
    pub(in crate::jobs) admission_resources: JobAdmissionResources,
}

impl JobStore {
    pub(crate) fn root(&self) -> &Path {
        self.repository.root()
    }

    /// Viewer/source reads participate in the same dataset lease graph as batch jobs. The owned
    /// guards are intentionally transferable into render jobs and HTTP bodies so publication
    /// cannot mutate an input while an admitted reader still consumes it.
    pub(crate) async fn acquire_dataset_reads(
        &self,
        datasets: impl IntoIterator<Item = DatasetId>,
    ) -> Result<Vec<DatasetLeaseGuard>, String> {
        self.admission_resources
            .dataset_leases
            .acquire_reads(datasets)
            .await
    }
    pub const MAX_BATCH_JOBS: usize =
        crate::jobs::admission::scheduler::JobAdmissionScheduler::MAX_BATCH_JOBS;

    pub(crate) fn admission(&self) -> crate::jobs::admission::scheduler::JobAdmissionScheduler {
        crate::jobs::admission::scheduler::JobAdmissionScheduler::new(
            crate::jobs::admission::store_port::AdmissionStorePort::new(self.clone()),
        )
    }

    pub(crate) fn application(
        &self,
    ) -> crate::jobs::application::store_service::JobApplicationStore {
        crate::jobs::application::store_service::JobApplicationStore::new(self.clone())
    }

    pub(crate) fn batches(&self) -> crate::jobs::application::batch_store::JobBatchStore {
        crate::jobs::application::batch_store::JobBatchStore::new(self.repository.clone())
    }

    pub(crate) fn open_with_registry(
        definition_registry: &'static DefinitionRegistry,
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
        let advertised_backend = if slurm.is_some() {
            ComputeBackendId::SLURM
        } else {
            ComputeBackendId::LOCAL_PROCESS
        };
        let mut installed_backends: Vec<Arc<dyn BatchBackend>> = Vec::new();
        #[cfg(feature = "backend-local")]
        installed_backends.push(Arc::new(LocalProcessBackend::new(runner)));
        #[cfg(not(feature = "backend-local"))]
        let _ = runner;
        #[cfg(feature = "backend-slurm")]
        if let Some(config) = slurm {
            installed_backends.push(Arc::new(SlurmBackend::new(config)));
        }
        #[cfg(not(feature = "backend-slurm"))]
        let _ = slurm;
        let backends = ComputeBackendRegistry::new(installed_backends, advertised_backend)?;
        let backend_id = backends.advertised().id().to_owned();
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
        let (projection_events, _) = broadcast::channel(64);
        let (publications, _) = broadcast::channel(16);
        let output_reservation_root = root.join("output-reservations");
        fs::create_dir_all(&output_reservation_root)
            .map_err(|error| format!("create output reservation directory: {error}"))?;
        let revision_path = root.join("projection-revision.json");
        let projection_revision = if revision_path.exists() {
            read_json::<u64>(&revision_path).map_err(|error| {
                format!(
                    "job projection revision is corrupt; refusing a non-monotonic restart: {error}"
                )
            })?
        } else {
            // A wall-clock seed is monotonic across ordinary state-directory recreation and is
            // deliberately much larger than the old counter sequence. Persist it before serving
            // any projection so a crash cannot make the next process start at zero.
            let revision = now_ms().max(1);
            write_json_atomic(&revision_path, &revision)?;
            revision
        };
        let store = Self {
            repository: JobRepository::new(
                RepositoryDefinitionAuthority::new(definition_registry),
                root,
                projection_revision,
                projection_events,
            ),
            definitions: JobDefinitionResources {
                registry: definition_registry,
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
                cache: Default::default(),
                server_artifact,
            },
            execution: JobExecutionResources {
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
                backends,
                local_slots: Arc::new(Semaphore::new(local_concurrency.max(1))),
                local_memory: Arc::new(Semaphore::new(memory_permits as usize)),
                local_gpus: Arc::new(Semaphore::new(local_gpu_capacity as usize)),
            },
            publication: JobPublicationResources {
                output_roots: Arc::new(configured_output_roots),
                sender: publications,
                dataset_change_hooks: Default::default(),
                input_version_validator: Default::default(),
                output_reservations: Default::default(),
                output_reservation_root: Arc::new(output_reservation_root),
            },
            admission_resources: JobAdmissionResources::default(),
        };
        // Definition artifacts are immutable for the life of the server. Hash
        // configured executables once at startup, never once per menu item or
        // compatibility request.
        let _ = store.definitions();
        Ok(store)
    }

    pub fn output_roots(&self) -> Vec<JobOutputRootSummary> {
        let mut roots = self
            .publication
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

    pub fn model_registry_root(&self) -> PathBuf {
        self.definitions.model_registry_root.as_ref().clone()
    }

    pub fn subscribe_projection(&self) -> broadcast::Receiver<JobProjectionEvent> {
        self.repository.subscribe_projection()
    }

    pub fn job_projection(&self) -> Result<JobProjectionEvent, String> {
        self.repository.job_projection()
    }

    pub(crate) fn notify(&self) {
        self.repository.notify()
    }

    pub fn publish_dataset_change(&self, change: newvolim_protocol::DatasetChangeEvent) {
        self.repository.publish_dataset_change(change)
    }

    pub fn definitions(&self) -> Vec<JobDefinitionSummary> {
        self.definitions
            .cache
            .get_or_init(|| self.compute_definitions())
            .clone()
    }

    pub(crate) fn definition_runtime(&self) -> DefinitionRuntime<'_> {
        DefinitionRuntime {
            job_root: self.repository.root(),
            sam_checkpoint: self
                .definitions
                .sam_checkpoint
                .as_deref()
                .map(PathBuf::as_path),
            sam2_small_checkpoint: self
                .definitions
                .sam2_small_checkpoint
                .as_deref()
                .map(PathBuf::as_path),
            sam2_base_plus_checkpoint: self
                .definitions
                .sam2_base_plus_checkpoint
                .as_deref()
                .map(PathBuf::as_path),
            sam2_large_checkpoint: self
                .definitions
                .sam2_large_checkpoint
                .as_deref()
                .map(PathBuf::as_path),
            sam1_checkpoint: self
                .definitions
                .sam1_checkpoint
                .as_deref()
                .map(PathBuf::as_path),
            cellpose: self.definitions.cellpose.as_deref(),
            stardist: self.definitions.stardist.as_deref(),
            registration_executable: self
                .definitions
                .registration_executable
                .as_deref()
                .map(PathBuf::as_path),
            bead_executable: self
                .definitions
                .bead_executable
                .as_deref()
                .map(PathBuf::as_path),
        }
    }

    pub(crate) fn compute_definitions(&self) -> Vec<JobDefinitionSummary> {
        self.definitions
            .registry
            .descriptors()
            .filter(|descriptor| self.definition_available(*descriptor))
            .map(|descriptor| {
                self.definitions.registry.summary(
                    descriptor,
                    self.resources_for(descriptor),
                    self.artifact_for(descriptor).ok(),
                )
            })
            .collect()
    }

    pub(crate) fn definition_available(&self, descriptor: JobDefinitionDescriptor) -> bool {
        match descriptor.availability {
            JobAvailability::Always => true,
            JobAvailability::BeadExecutable => self.definitions.bead_executable.is_some(),
            JobAvailability::RegistrationExecutable => {
                self.definitions.registration_executable.is_some()
            }
            JobAvailability::SamAutomatic => self.definitions.sam_checkpoint.is_some(),
            JobAvailability::SamTraining => {
                self.definitions.sam_checkpoint.is_some()
                    || self.definitions.sam2_small_checkpoint.is_some()
                    || self.definitions.sam2_base_plus_checkpoint.is_some()
                    || self.definitions.sam2_large_checkpoint.is_some()
                    || self.definitions.sam1_checkpoint.is_some()
            }
            JobAvailability::Cellpose => self.definitions.cellpose.is_some(),
            JobAvailability::Stardist => self.definitions.stardist.is_some(),
            JobAvailability::LegacyOnly => false,
        }
    }

    pub(crate) fn resources_for(&self, descriptor: JobDefinitionDescriptor) -> JobResources {
        let mut resources = self.execution.profile.clone();
        match descriptor.resources {
            JobResourcePolicy::Default => {}
            JobResourcePolicy::EmbeddedShort => {
                resources.backend = ComputeBackendId::EMBEDDED_LOCAL.as_str().into();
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

    pub(crate) async fn acquire_local_resources(
        &self,
        resources: &JobResources,
    ) -> Result<(OwnedSemaphorePermit, OwnedSemaphorePermit), String> {
        let memory = memory_permits(resources.maximum_memory_per_node)?;
        let memory_permit = self
            .execution
            .local_memory
            .clone()
            .acquire_many_owned(memory)
            .await
            .map_err(|_| "local memory admission is closed".to_owned())?;
        let gpu_permit = self
            .execution
            .local_gpus
            .clone()
            .acquire_many_owned(resources.gpus_per_node)
            .await
            .map_err(|_| "local GPU admission is closed".to_owned())?;
        Ok((memory_permit, gpu_permit))
    }

    pub(crate) fn artifact_for(
        &self,
        descriptor: JobDefinitionDescriptor,
    ) -> Result<JobArtifact, String> {
        match descriptor.execution {
            JobExecutionClass::Embedded => Ok(self.definitions.server_artifact.clone()),
            JobExecutionClass::Batch => self.execution.backends.advertised().artifact(),
        }
    }

    pub(crate) fn implementation_artifact_for_definition(
        &self,
        descriptor: JobDefinitionDescriptor,
    ) -> Result<Option<JobArtifact>, String> {
        match descriptor.implementation {
            JobImplementationPolicy::Bead => Ok(self.definitions.bead_artifact.clone()),
            JobImplementationPolicy::Cellpose => self
                .definitions
                .cellpose
                .as_ref()
                .map(|config| executable_artifact(&config.executable))
                .transpose(),
            JobImplementationPolicy::Stardist => self
                .definitions
                .stardist
                .as_ref()
                .map(|config| executable_artifact(&config.executable))
                .transpose(),
            JobImplementationPolicy::Registration => self
                .definitions
                .registration_executable
                .as_ref()
                .map(|path| executable_artifact(path))
                .transpose(),
            JobImplementationPolicy::None => Ok(None),
        }
    }

    pub(crate) fn model_artifacts_for_definition(
        &self,
        descriptor: JobDefinitionDescriptor,
        payload: &serde_json::Value,
    ) -> Result<(Option<JobArtifact>, Option<JobArtifact>), String> {
        self.definitions.registry.model_artifacts(
            &self.definition_runtime(),
            descriptor.kind.id(),
            payload,
        )
    }
}
