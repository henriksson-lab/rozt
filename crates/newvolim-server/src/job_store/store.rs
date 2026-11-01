use super::lifecycle_state_name;
use super::{
    acquire_upload_lease, add_job_scratch_artifacts, append_lifecycle_transition, append_text,
    broadcast, capability_child_path, cleanup_model_segmentation_attempt,
    cleanup_model_training_attempt, cleanup_sam_label_attempt, cleanup_sam_object_table_attempt,
    cleanup_separate_output, clone_dataset_for_output, commit_projection_transition,
    compiled_in_server_artifact, create_durable_reservation, decode_legacy_result,
    definition_descriptor, durable_reservation_path, executable_artifact, json,
    lost_summary_from_manifest, mark_summary_lost, marker_owned_by_job, memory_permits, now_ms,
    payload_schema, prepare_bead_overlay, publish_sam_review, publish_separate_output,
    quarantine_corrupt_record, read_backend_handle, read_json, read_log_slice, rebase_sam_review,
    recover_projection_transition, recovery_manifest_from_summary, release_upload_lease,
    remove_file_durable, remove_owned_tree, stable_output_dataset_name, sync_directory,
    validate_output_paths, validate_store_id, verify_attempt_owner, viewer_links,
    write_json_atomic, Arc, AtomicBool, AtomicU64, BackendCancellationIntent, BackendHandle,
    BackendLaunch, BackendState, BatchAdmissionState, BatchBackend, BuiltinJobDefinition,
    ConversionJobProgress, ConvertOmeZarrJobPayload, CreateJobLaunchDraftRequest,
    DatasetChangeHook, DatasetId, DatasetLeaseManager, DatasetPublication, DatasetVersion,
    DatasetVersionValidator, DurableClearIntent, DurableClearPhase, DurableOutputReservation,
    FailureCleanupIntent, File, HashMap, HashSet, InspectDatasetJobPayload, JobArtifact,
    JobAvailability, JobBatchChild, JobBatchId, JobBatchMode, JobBatchState,
    JobBatchSubmissionResult, JobBatchSummary, JobCleanupStatus, JobCompatibilityResult,
    JobDefinitionDescriptor, JobDefinitionId, JobDefinitionSummary, JobDefinitionVersion,
    JobDetail, JobEvent, JobEventPage, JobExecutionClass, JobId, JobImplementationPolicy,
    JobLaunchDraft, JobLaunchDraftId, JobLifecycleState, JobLogSlice, JobManifest, JobMonitor,
    JobOutputConflictPolicy, JobOutputRoot, JobOutputRootSummary, JobOutputTarget,
    JobPhaseProgress, JobPreviewPolicy, JobProgress, JobProgressTile, JobProjectionEvent,
    JobResourcePolicy, JobResources, JobRetryPolicy, JobRunProgress, JobStateMachine,
    JobSubmission, JobSummary, JobTileState, LocalProcessBackend, ModelJobConfig,
    MovieRenderJobPayload, Mutex, OnceLock, OpenOptions, Ordering, OsString,
    OutputReservationGuard, OwnedArtifact, OwnedArtifactInventory, OwnedSemaphorePermit,
    PatchJobLaunchDraftRequest, Path, PathBuf, PersistedJobBatch, PersistedLaunchDraft,
    PinnedDatasetInput, PinnedDatasetLocator, ResolvedJobInput, ResolvedSeparateOutput,
    SamJobReview, SamWholeImageJobPayload, Semaphore, SeparateOutputStaging,
    SequencedJobExecutionEvent, SlurmBackend, SlurmBackendConfig, StoredJob, TypedJobDefinition,
    Uuid, Value, DEFINITION_REGISTRY, LAUNCH_DRAFT_LIFETIME_MS, MANIFEST_SCHEMA_VERSION,
    OUTPUT_OWNER_FILE, OUTPUT_RESERVATION_ORPHAN_GRACE_MS, SAM_REVIEW_SCHEMA_VERSION,
};
use fs2::FileExt;
use newvolim_protocol::DatasetAccess;
use std::{fs, path::Component};

fn canonical_reservation_record(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let bytes = name.as_bytes();
    bytes.len() == 69 && bytes.ends_with(b".json") && bytes[..64].iter().all(u8::is_ascii_hexdigit)
}

fn quarantine_output_reservation(root: &Path, path: &Path) -> Result<(), String> {
    let quarantine = root.join("quarantine");
    fs::create_dir_all(&quarantine)
        .map_err(|error| format!("create output reservation quarantine: {error}"))?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("record.json");
    let target = quarantine.join(format!("{name}.corrupt.{}", now_ms()));
    fs::rename(path, &target)
        .map_err(|error| format!("quarantine output reservation {}: {error}", path.display()))?;
    sync_directory(root)?;
    sync_directory(&quarantine)?;
    Ok(())
}

#[derive(Clone)]
pub struct JobStore {
    pub(super) root: Arc<PathBuf>,
    pub(super) jobs: Arc<Mutex<HashMap<String, StoredJob>>>,
    pub(super) launch_state_lock: Arc<Mutex<()>>,
    pub(super) admission_lock: Arc<Mutex<()>>,
    pub(super) profile: JobResources,
    pub(super) backend: Arc<dyn BatchBackend>,
    pub(super) local_backend: Arc<dyn BatchBackend>,
    pub(super) local_slots: Arc<Semaphore>,
    pub(super) local_memory: Arc<Semaphore>,
    pub(super) local_gpus: Arc<Semaphore>,
    pub(super) sam_checkpoint: Option<Arc<PathBuf>>,
    pub(super) sam2_small_checkpoint: Option<Arc<PathBuf>>,
    pub(super) sam2_base_plus_checkpoint: Option<Arc<PathBuf>>,
    pub(super) sam2_large_checkpoint: Option<Arc<PathBuf>>,
    pub(super) sam1_checkpoint: Option<Arc<PathBuf>>,
    pub(super) model_registry_root: Arc<PathBuf>,
    pub(super) cellpose: Option<Arc<ModelJobConfig>>,
    pub(super) stardist: Option<Arc<ModelJobConfig>>,
    pub(super) registration_executable: Option<Arc<PathBuf>>,
    pub(super) bead_executable: Option<Arc<PathBuf>>,
    /// Pinned once at server start. Rehashing the large workflow binary while
    /// populating every job menu made compatibility requests scale with the
    /// number of definitions.
    pub(super) bead_artifact: Option<JobArtifact>,
    pub(super) definitions_cache: Arc<OnceLock<Vec<JobDefinitionSummary>>>,
    pub(super) output_roots: Arc<HashMap<String, JobOutputRoot>>,
    pub(super) server_artifact: JobArtifact,
    pub(super) notification_revision: Arc<AtomicU64>,
    pub(super) notification_lock: Arc<Mutex<()>>,
    pub(super) projection_events: broadcast::Sender<JobProjectionEvent>,
    pub(super) projection_snapshot: Arc<Mutex<HashMap<String, JobSummary>>>,
    pub(super) publications: broadcast::Sender<DatasetPublication>,
    pub(super) dataset_change_hooks: Arc<OnceLock<Vec<DatasetChangeHook>>>,
    pub(super) input_version_validator: Arc<OnceLock<DatasetVersionValidator>>,
    pub(super) dataset_leases: DatasetLeaseManager,
    pub(super) output_reservations: Arc<Mutex<HashMap<PathBuf, String>>>,
    pub(super) output_reservation_root: Arc<PathBuf>,
    batch_capacity_claims: Arc<Mutex<HashMap<String, String>>>,
}

#[derive(Clone)]
enum TerminalProjection {
    Succeeded,
    Cancelled,
    Lost(String),
}

impl JobStore {
    const MAX_ACTIVE_JOBS_PER_SUBMITTER: usize = 64;
    const MAX_ACTIVE_JOBS_GLOBAL: usize = 1024;

    /// Viewer/source reads participate in the same dataset lease graph as batch jobs. The owned
    /// guards are intentionally transferable into render jobs and HTTP bodies so publication
    /// cannot mutate an input while an admitted reader still consumes it.
    pub(crate) async fn acquire_dataset_reads(
        &self,
        datasets: impl IntoIterator<Item = DatasetId>,
    ) -> Result<Vec<super::DatasetLeaseGuard>, String> {
        self.dataset_leases.acquire_reads(datasets).await
    }
    pub const MAX_BATCH_JOBS: usize = 64;

    /// Hold this guard across every launch-draft or batch read/modify/write transaction. The
    /// in-process mutex provides cheap thread exclusion; the file lock extends the same critical
    /// section to other ROZT processes sharing this job-state root.
    fn durable_launch_state_lock(&self) -> Result<File, String> {
        let path = self.root.join("launch-state.lock");
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .map_err(|error| format!("open {}: {error}", path.display()))?;
        file.lock_exclusive()
            .map_err(|error| format!("lock {}: {error}", path.display()))?;
        Ok(file)
    }

    pub(super) fn projected_summary(&self, mut summary: JobSummary) -> JobSummary {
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
            root: Arc::new(root),
            jobs: Arc::new(Mutex::new(HashMap::new())),
            launch_state_lock: Arc::new(Mutex::new(())),
            admission_lock: Arc::new(Mutex::new(())),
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
            notification_revision: Arc::new(AtomicU64::new(projection_revision)),
            notification_lock: Default::default(),
            projection_events,
            projection_snapshot: Default::default(),
            publications,
            dataset_change_hooks: Default::default(),
            input_version_validator: Default::default(),
            dataset_leases: Default::default(),
            output_reservations: Default::default(),
            output_reservation_root: Arc::new(output_reservation_root),
            batch_capacity_claims: Default::default(),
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
        let _durable_guard = self.durable_launch_state_lock()?;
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
        let _durable_guard = self.durable_launch_state_lock()?;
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
        let _durable_guard = self.durable_launch_state_lock()?;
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
        let _durable_guard = self.durable_launch_state_lock()?;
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
        let _durable_guard = self.durable_launch_state_lock()?;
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
        let _durable_guard = self.durable_launch_state_lock()?;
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
        let _durable_guard = self.durable_launch_state_lock()?;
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
        let _durable_guard = self.durable_launch_state_lock()?;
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

    pub(super) fn read_batch(&self, id: &str) -> Result<PersistedJobBatch, String> {
        validate_store_id(id)?;
        let path = self.root.join("launch-batches").join(format!("{id}.json"));
        let bytes = fs::read(&path).map_err(|_| "job batch does not exist".to_owned())?;
        serde_json::from_slice(&bytes).map_err(|error| format!("decode job batch: {error}"))
    }

    pub(super) fn write_launch_draft(
        &self,
        owner: &str,
        draft: &JobLaunchDraft,
    ) -> Result<(), String> {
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

    pub(super) fn read_launch_draft(&self, id: &str) -> Result<PersistedLaunchDraft, String> {
        let path = self.launch_draft_path(id)?;
        let bytes = fs::read(&path).map_err(|_| "launch draft does not exist".to_owned())?;
        serde_json::from_slice(&bytes).map_err(|error| format!("decode launch draft: {error}"))
    }

    pub(super) fn launch_draft_path(&self, id: &str) -> Result<PathBuf, String> {
        validate_store_id(id)?;
        Ok(self.root.join("launch-drafts").join(format!("{id}.json")))
    }

    pub fn model_registry_root(&self) -> PathBuf {
        self.model_registry_root.as_ref().clone()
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
            dataset_changes: Vec::new(),
        })
    }

    pub fn notification_revision(&self) -> u64 {
        self.notification_revision.load(Ordering::Acquire)
    }

    pub(super) fn notify(&self) {
        let Ok(_notification_guard) = self.notification_lock.lock() else {
            return;
        };
        let revision = self.notification_revision.fetch_add(1, Ordering::AcqRel) + 1;
        if write_json_atomic(&self.root.join("projection-revision.json"), &revision).is_err() {
            // Never publish a revision which recovery cannot continue monotonically.
            self.notification_revision.fetch_sub(1, Ordering::AcqRel);
            return;
        }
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
            dataset_changes: Vec::new(),
        });
    }

    pub fn publish_dataset_change(&self, change: newvolim_protocol::DatasetChangeEvent) {
        let Ok(_notification_guard) = self.notification_lock.lock() else {
            return;
        };
        let revision = self.notification_revision.fetch_add(1, Ordering::AcqRel) + 1;
        if write_json_atomic(&self.root.join("projection-revision.json"), &revision).is_err() {
            self.notification_revision.fetch_sub(1, Ordering::AcqRel);
            return;
        }
        let _ = self.projection_events.send(JobProjectionEvent {
            revision,
            upserts: Vec::new(),
            removals: Vec::new(),
            dataset_changes: vec![change],
        });
    }

    pub fn definitions(&self) -> Vec<JobDefinitionSummary> {
        self.definitions_cache
            .get_or_init(|| self.compute_definitions())
            .clone()
    }

    pub(super) fn typed_definition<D: TypedJobDefinition>(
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

    pub(super) fn compute_definitions(&self) -> Vec<JobDefinitionSummary> {
        DEFINITION_REGISTRY
            .descriptors()
            .filter(|descriptor| self.definition_available(*descriptor))
            .map(|descriptor| DEFINITION_REGISTRY.summary(self, descriptor))
            .collect()
    }

    pub(super) fn definition_available(&self, descriptor: JobDefinitionDescriptor) -> bool {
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

    pub(super) fn resources_for(&self, descriptor: JobDefinitionDescriptor) -> JobResources {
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

    pub(super) async fn acquire_local_resources(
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

    pub(super) fn artifact_for(
        &self,
        descriptor: JobDefinitionDescriptor,
    ) -> Result<JobArtifact, String> {
        match descriptor.execution {
            JobExecutionClass::Embedded => Ok(self.server_artifact.clone()),
            JobExecutionClass::Batch => self.backend.artifact(),
        }
    }

    pub(super) fn implementation_artifact_for_definition(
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

    pub(super) fn model_artifacts_for_definition(
        &self,
        descriptor: JobDefinitionDescriptor,
        payload: &serde_json::Value,
    ) -> Result<(Option<JobArtifact>, Option<JobArtifact>), String> {
        DEFINITION_REGISTRY.model_artifacts(self, descriptor.kind.id(), payload)
    }

    pub(super) fn backend_for_handle(
        &self,
        handle: &BackendHandle,
    ) -> Result<Arc<dyn BatchBackend>, String> {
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
            let mut summary = job.summary.clone();
            if let Ok(mut monitor) = job.monitor.lock() {
                let _ = monitor.poll();
                summary.last_heartbeat_at_ms = monitor.last_heartbeat_at_ms;
            }
            jobs.push(self.projected_summary(summary));
        }
        jobs.sort_by_key(|job| std::cmp::Reverse(job.submitted_at_ms));
        Ok(jobs)
    }

    pub fn active_job_ids(&self) -> Result<HashSet<String>, String> {
        Ok(self
            .lock()?
            .iter()
            .filter(|(_, job)| !job.summary.state.terminal())
            .map(|(id, _)| id.clone())
            .collect())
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
        DEFINITION_REGISTRY.validate_payload(
            &request.definition_id,
            JobDefinitionVersion(definition_descriptor(&request.definition_id)?.version),
            request.payload.clone(),
        )?;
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
    pub(super) fn submit_internal(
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
        let _admission = self
            .admission_lock
            .lock()
            .map_err(|_| "job admission lock was poisoned".to_owned())?;
        if let Some(id) = reserved_job_id.as_deref() {
            let claimed = self
                .batch_capacity_claims
                .lock()
                .map_err(|_| "batch capacity claim lock was poisoned".to_owned())?
                .remove(id);
            if claimed.as_deref() != Some(submitter.as_str()) {
                return Err("batch child has no matching capacity claim".into());
            }
        } else {
            self.admit_job_capacity(&submitter)?;
        }
        let descriptor = definition_descriptor(&request.definition_id)?;
        let payload = DEFINITION_REGISTRY.validate_payload(
            &request.definition_id,
            JobDefinitionVersion(descriptor.version),
            request.payload,
        )?;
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
        let upload_lease = (descriptor.kind == BuiltinJobDefinition::ConvertOmeZarr)
            .then(|| acquire_upload_lease(&input_root, &id))
            .transpose()?;
        let submitted_at_ms = now_ms();
        let resources = self.resources_for(descriptor);
        let backend = resources.backend.clone();
        let artifact = self.artifact_for(descriptor)?;
        let implementation_artifact = self.implementation_artifact_for_definition(descriptor)?;
        let (model_artifact, weights_artifact) =
            self.model_artifacts_for_definition(descriptor, &payload)?;
        let mut inputs = if !descriptor.pins_catalog_input {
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
            &DEFINITION_REGISTRY.owned_artifacts(&request.definition_id, &manifest)?,
        )?;
        commit_projection_transition(&self.root, &summary, None, None, Some(&manifest.submitter))?;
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
        if let Some(lease) = upload_lease {
            lease.commit();
        }
        if launch {
            let store = self.clone();
            tokio::spawn(async move { store.run_job(id, resolved_input).await });
        }
        self.notify();
        Ok(summary)
    }

    /// Bound the number of accepted/running tasks before any output reservation, upload lease or
    /// task is created. This turns task count into an admitted resource rather than relying on the
    /// executor to absorb an unbounded queue of semaphore waiters.
    fn admit_job_capacity(&self, submitter: &str) -> Result<(), String> {
        let jobs = self.lock()?;
        let active = jobs
            .values()
            .filter(|job| !job.summary.state.terminal())
            .collect::<Vec<_>>();
        let claims = self
            .batch_capacity_claims
            .lock()
            .map_err(|_| "batch capacity claim lock was poisoned".to_owned())?;
        if active.len().saturating_add(claims.len()) >= Self::MAX_ACTIVE_JOBS_GLOBAL {
            return Err("server active-job capacity is full".into());
        }
        if active
            .iter()
            .filter(|job| job.summary.submitter == submitter)
            .count()
            .saturating_add(
                claims
                    .values()
                    .filter(|owner| owner.as_str() == submitter)
                    .count(),
            )
            >= Self::MAX_ACTIVE_JOBS_PER_SUBMITTER
        {
            return Err("active-job limit reached for this user".into());
        }
        Ok(())
    }

    /// Reserve every active-job slot before a batch allocates output records or job directories.
    pub fn claim_batch_capacity(&self, submitter: &str, ids: &[String]) -> Result<(), String> {
        if ids.is_empty() || ids.len() > Self::MAX_BATCH_JOBS {
            return Err(format!(
                "a batch must contain 1 to {} jobs",
                Self::MAX_BATCH_JOBS
            ));
        }
        let _admission = self
            .admission_lock
            .lock()
            .map_err(|_| "job admission lock was poisoned".to_owned())?;
        let jobs = self.lock()?;
        let active_global = jobs
            .values()
            .filter(|job| !job.summary.state.terminal())
            .count();
        let active_owner = jobs
            .values()
            .filter(|job| !job.summary.state.terminal() && job.summary.submitter == submitter)
            .count();
        let mut claims = self
            .batch_capacity_claims
            .lock()
            .map_err(|_| "batch capacity claim lock was poisoned".to_owned())?;
        let claimed_owner = claims
            .values()
            .filter(|owner| owner.as_str() == submitter)
            .count();
        if active_global
            .saturating_add(claims.len())
            .saturating_add(ids.len())
            > Self::MAX_ACTIVE_JOBS_GLOBAL
            || active_owner
                .saturating_add(claimed_owner)
                .saturating_add(ids.len())
                > Self::MAX_ACTIVE_JOBS_PER_SUBMITTER
        {
            return Err("batch exceeds remaining active-job capacity".into());
        }
        if ids.iter().any(|id| claims.contains_key(id)) {
            return Err("batch capacity claim already exists".into());
        }
        claims.extend(ids.iter().cloned().map(|id| (id, submitter.to_owned())));
        Ok(())
    }

    pub fn release_batch_capacity(&self, ids: &[String]) {
        if let Ok(mut claims) = self.batch_capacity_claims.lock() {
            for id in ids {
                claims.remove(id);
            }
        }
    }

    pub fn launch_deferred(&self, id: &str) -> Result<(), String> {
        let input = read_json::<ResolvedJobInput>(&self.root.join(id).join("launch/input.json"))?;
        // Claim launch durably before creating a task. Repeated launch requests observe Starting
        // and are idempotent; no second runner can later clean artifacts owned by the first.
        let claimed = self.commit_summary_change(
            id,
            Some("starting"),
            Some("Claimed for launch"),
            None,
            |job, next| match next.state {
                JobLifecycleState::Starting => Ok(false),
                JobLifecycleState::Accepted => {
                    if job.cancel.load(Ordering::Acquire) {
                        return Err("cancelled".into());
                    }
                    next.state = JobStateMachine::apply(next.state, JobEvent::Start)
                        .map_err(str::to_owned)?;
                    next.started_at_ms = Some(now_ms());
                    next.progress = JobProgress {
                        phase: "starting".into(),
                        completed: 0,
                        total: 1,
                        message: "Claimed for launch".into(),
                    };
                    Ok(true)
                }
                _ => Err("only an accepted job can be launched".into()),
            },
        )?;
        if !claimed {
            return Ok(());
        }
        let store = self.clone();
        let id = id.to_owned();
        tokio::spawn(async move { store.run_job(id, input).await });
        Ok(())
    }

    /// Reconcile every child after the batch commit point. Launch failure belongs to the durable
    /// child state; it must never be reflected to the caller as if batch admission had rolled back.
    pub fn dispatch_committed_batch(&self, ids: &[String]) {
        for id in ids {
            if let Err(message) = self.launch_deferred(id) {
                let _ = self.complete_failed_attempt(
                    id,
                    format!("committed batch child could not be launched: {message}"),
                );
            }
        }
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
                    if let Ok(input) =
                        read_json::<ResolvedJobInput>(&self.root.join(id).join("launch/input.json"))
                    {
                        release_upload_lease(&input.input_root, id);
                    }
                    let _ = fs::remove_dir_all(self.root.join(id));
                    removed = true;
                    let _ = self.release_output_reservation(id);
                }
            }
        }
        if removed {
            let _ = sync_directory(&self.root);
        }
        self.notify();
    }

    pub(super) fn resolve_separate_output(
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
        if !descriptor.allows_separate_output {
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
        let valid_suffix = leaf.ends_with(descriptor.separate_output_suffix);
        if !valid_suffix {
            return Err(format!(
                "separate output name must end in {}",
                descriptor.separate_output_suffix
            ));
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
        let capability = validate_output_paths(
            configured_root,
            parent,
            [&destination_root, &staging_root, &backup_root],
            false,
        )?;
        let occupied = match capability.as_ref() {
            Some(capability) => {
                capability.child_exists(
                    staging_root
                        .file_name()
                        .ok_or("separate output staging has no child name")?,
                )? || capability.child_exists(
                    backup_root
                        .file_name()
                        .ok_or("separate output backup has no child name")?,
                )?
            }
            None => staging_root.exists() || backup_root.exists(),
        };
        if occupied {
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

    pub(super) fn reserve_output(
        &self,
        job_id: &str,
        output: Option<&ResolvedSeparateOutput>,
    ) -> Result<OutputReservationGuard, String> {
        let path = output.map(|output| output.destination_root.clone());
        let mut already_reserved = false;
        let mut reservation_file = None;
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
                let (file, existing) =
                    create_durable_reservation(&self.output_reservation_root, path, job_id)?;
                reservation_file = Some(file);
                already_reserved = existing;
                reservations.insert(path.clone(), job_id.to_owned());
            }
        }
        Ok(OutputReservationGuard {
            reservations: self.output_reservations.clone(),
            path,
            reservation_file,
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
        let mut created_files = Vec::new();
        for (path, job_id) in &planned {
            match create_durable_reservation(&self.output_reservation_root, path, job_id) {
                Ok((file, false)) => created_files.push(file),
                Ok((_, true)) => {}
                Err(message) => {
                    for file in created_files {
                        let _ = fs::remove_file(file);
                    }
                    return Err(message);
                }
            }
        }
        reservations.extend(planned);
        Ok(())
    }

    pub fn release_batch_output_reservations(&self, ids: &[String]) -> Result<(), String> {
        let owners = ids.iter().map(String::as_str).collect::<HashSet<_>>();
        self.release_output_reservations_matching(|owner| owners.contains(owner))
    }

    pub(super) fn release_output_reservation(&self, id: &str) -> Result<(), String> {
        self.release_output_reservations_matching(|owner| owner == id)
    }

    fn release_output_reservations_matching(
        &self,
        matches: impl Fn(&str) -> bool,
    ) -> Result<(), String> {
        let mut reservations = self
            .output_reservations
            .lock()
            .map_err(|_| "output reservation lock was poisoned".to_owned())?;
        let mut released = reservations
            .iter()
            .filter(|(_, owner)| matches(owner))
            .map(|(path, _)| path.clone())
            .collect::<Vec<_>>();
        // Recovery can run before the in-memory reservation index is reconstructed. Treat the
        // durable records as authoritative and fold matching owners into the same release.
        if let Ok(entries) = fs::read_dir(self.output_reservation_root.as_ref()) {
            for entry in entries
                .flatten()
                .filter(|entry| canonical_reservation_record(&entry.path()))
            {
                if let Ok(record) = read_json::<DurableOutputReservation>(&entry.path()) {
                    if matches(&record.job_id) && !released.contains(&record.destination) {
                        released.push(record.destination);
                    }
                }
            }
        }
        for destination in &released {
            let durable = durable_reservation_path(&self.output_reservation_root, destination);
            match remove_file_durable(&durable) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(format!(
                        "durably release output reservation {}: {error}",
                        destination.display()
                    ));
                }
            }
        }
        for destination in released {
            reservations.remove(&destination);
        }
        Ok(())
    }

    /// Reap only reservations whose durable owner is no longer active and whose admission grace
    /// has elapsed. Corrupt records are quarantined visibly instead of being treated as live or
    /// silently ignored. This operation is idempotent and safe to run periodically.
    pub fn reap_stale_output_reservations(&self) -> Result<usize, String> {
        let active_ids = self
            .lock()?
            .iter()
            .filter(|(_, job)| !job.summary.state.terminal())
            .map(|(id, _)| id.clone())
            .collect::<HashSet<_>>();
        let entries = fs::read_dir(self.output_reservation_root.as_ref())
            .map_err(|error| format!("read output reservations: {error}"))?;
        let mut removed = 0;
        for entry in entries {
            let entry = entry.map_err(|error| format!("read output reservation entry: {error}"))?;
            let path = entry.path();
            if !entry
                .file_type()
                .map_err(|error| format!("inspect output reservation: {error}"))?
                .is_file()
            {
                continue;
            }
            if !canonical_reservation_record(&path) {
                continue;
            }
            let reservation = match read_json::<DurableOutputReservation>(&path) {
                Ok(reservation) => reservation,
                Err(error) => {
                    quarantine_output_reservation(&self.output_reservation_root, &path)?;
                    eprintln!(
                        "quarantined corrupt output reservation {}: {error}",
                        path.display()
                    );
                    continue;
                }
            };
            if active_ids.contains(&reservation.job_id)
                || now_ms().saturating_sub(reservation.created_at_ms)
                    < OUTPUT_RESERVATION_ORPHAN_GRACE_MS
            {
                continue;
            }
            remove_file_durable(&path)
                .map_err(|error| format!("remove stale output reservation: {error}"))?;
            if let Ok(mut in_memory) = self.output_reservations.lock() {
                if in_memory.get(&reservation.destination) == Some(&reservation.job_id) {
                    in_memory.remove(&reservation.destination);
                }
            }
            removed += 1;
        }
        Ok(removed)
    }

    fn start_output_reservation_reaper(&self) {
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let store = self.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
            interval.tick().await;
            loop {
                interval.tick().await;
                if let Err(error) = store.reap_stale_output_reservations() {
                    eprintln!("output reservation maintenance failed: {error}");
                }
            }
        });
    }

    pub fn cancel(&self, id: &str) -> Result<JobSummary, String> {
        let (summary, prepared_review) = self.commit_summary_change(
            id,
            Some("cancelling"),
            Some("Cancellation requested"),
            None,
            |_, next| {
                if matches!(
                    next.state,
                    JobLifecycleState::Cancelling | JobLifecycleState::Cleaning
                ) {
                    return Ok((next.clone(), false));
                }
                if next.state == JobLifecycleState::Cancelled {
                    return Ok((next.clone(), false));
                }
                if next.state == JobLifecycleState::CleanupFailed {
                    return Err("cleanup failed; use Retry cleanup".into());
                }
                if next.state.terminal() {
                    return Err(format!(
                        "job is already {}; cancellation cannot replace its terminal outcome",
                        lifecycle_state_name(next.state)
                    ));
                }
                let prepared_review = next.state == JobLifecycleState::AwaitingReview;
                next.state = JobStateMachine::apply(next.state, JobEvent::CancelRequested)
                    .map_err(str::to_owned)?;
                next.progress.phase = "cancelling".into();
                next.progress.message = "Cancellation requested".into();
                Ok((next.clone(), prepared_review))
            },
        )?;
        if let Some(job) = self.lock()?.get(id) {
            job.cancel.store(true, Ordering::Release);
        }
        if !prepared_review {
            let handle_path = self.root.join(id).join("launch/backend.json");
            if let Ok(handle) = read_backend_handle(&handle_path) {
                let first_error = self
                    .backend_for_handle(&handle)
                    .and_then(|backend| backend.cancel(&handle))
                    .err();
                if let Some(error) = &first_error {
                    // Cancellation intent is already durable. Keep it authoritative and let the
                    // runner/recovery path retry or clean up when the backend exits.
                    append_text(
                        &self.root.join(id).join("stderr.log"),
                        &format!("backend cancellation will be retried: {error}\n"),
                    )?;
                }
                write_json_atomic(
                    &self.root.join(id).join("cleanup/cancel-intent.json"),
                    &BackendCancellationIntent {
                        attempts: 1,
                        last_error: first_error,
                        updated_at_ms: now_ms(),
                    },
                )?;
                let store = self.clone();
                let job_id = id.to_owned();
                tokio::spawn(async move {
                    store.supervise_cancellation(job_id, handle).await;
                });
            }
        }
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
        let summary = self.commit_summary_change(
            id,
            Some("paused"),
            Some("Execution paused"),
            None,
            |_, next| {
                if next.state != JobLifecycleState::Running {
                    let _ = self.backend_for_handle(&handle)?.resume(&handle);
                    return Err("job state changed while it was being paused".into());
                }
                next.state =
                    JobStateMachine::apply(next.state, JobEvent::Pause).map_err(str::to_owned)?;
                next.progress.phase = "paused".into();
                next.progress.message =
                    "Execution paused; reserved memory and devices are retained".into();
                Ok(next.clone())
            },
        )?;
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
        let backend = self.backend_for_handle(&handle)?;
        backend.resume(&handle)?;
        let summary = self.commit_summary_change(
            id,
            Some("running"),
            Some("Execution resumed"),
            None,
            |_, next| {
            if next.state != JobLifecycleState::Paused {
                backend.pause(&handle).map_err(|compensation| {
                    format!(
                        "job state changed while it was being resumed; failed to restore the backend pause: {compensation}"
                    )
                })?;
                return Err("job state changed while it was being resumed".into());
            }
            next.state = JobStateMachine::apply(next.state, JobEvent::Resume)
                .map_err(str::to_owned)?;
            next.progress.phase = "running".into();
            next.progress.message = "Execution resumed".into();
            Ok(next.clone())
        })?;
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
        if resolved.separate_output.is_none() {
            // The publication gate is shared with ordinary completion: invalidate the old
            // dataset epoch before a terminal success can be observed.
            let dataset = job.summary.input_dataset.clone();
            let hooks = self.dataset_change_hooks.get().cloned().unwrap_or_default();
            for hook in hooks {
                hook(&dataset, &resolved.input_root)?;
            }
        }
        let awaiting_publication = resolved.separate_output.is_some();
        let publication = resolved
            .separate_output
            .as_ref()
            .map(|output| self.persist_publication_intent(id, output))
            .transpose()?;
        let mut next = job.summary.clone();
        if awaiting_publication {
            next.state = JobStateMachine::apply(next.state, JobEvent::PublicationStarted)
                .map_err(str::to_owned)?;
        } else {
            next.state =
                JobStateMachine::apply(next.state, JobEvent::Succeeded).map_err(str::to_owned)?;
        }
        next.finished_at_ms = (!awaiting_publication).then(now_ms);
        next.progress = JobProgress {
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
        let lifecycle_phase = if awaiting_publication {
            "publishing"
        } else {
            "complete"
        };
        let lifecycle_message = if awaiting_publication {
            "Reviewed output is ready; publishing it to the dataset catalog"
        } else {
            "Reviewed result published"
        };
        commit_projection_transition(
            &self.root,
            &next,
            Some(lifecycle_phase),
            Some(lifecycle_message),
            None,
        )?;
        job.summary = next.clone();
        let summary = next;
        drop(jobs);
        if let Some(publication) = publication {
            self.notify_publication(publication);
        }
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
            if definition_descriptor(&job.manifest.definition_id)?.preview
                != JobPreviewPolicy::SamLabel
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
    pub(super) fn resume_failed_cleanup(&self, id: &str) -> Result<(), String> {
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
                self.release_output_reservation(id)?;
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
                definition_id: definition_descriptor(&job.manifest.definition_id)?
                    .retry_definition
                    .map(str::to_owned)
                    .unwrap_or_else(|| job.manifest.definition_id.clone()),
                input_dataset: job.manifest.input_dataset.clone(),
                input_dataset_version: job.manifest.input_dataset_version.map(DatasetVersion::from),
                payload: job.manifest.payload.clone(),
                output: job.manifest.output.clone(),
            },
            job.summary.submitter.clone(),
            additional_inputs,
        ))
    }

    pub fn clear(&self, id: &str) -> Result<PathBuf, String> {
        {
            let jobs = self.lock()?;
            let job = jobs
                .get(id)
                .ok_or_else(|| "job does not exist".to_owned())?;
            if !job.summary.state.terminal() {
                return Err("only a terminal job can be cleared".into());
            }
        }
        let retired_root = self.root.join(".cleared");
        fs::create_dir_all(&retired_root)
            .map_err(|error| format!("create retired job directory: {error}"))?;
        let retired = retired_root.join(id);
        fs::rename(self.root.join(id), &retired)
            .map_err(|error| format!("atomically retire job before clear: {error}"))?;
        self.lock()?.remove(id);
        self.notify();
        Ok(retired)
    }

    /// Retire every terminal job as one logical change. Job directories are atomically moved
    /// aside, so the request does not wait for recursive deletion of potentially large logs and
    /// staging trees. The caller owns the returned paths and may remove them in the background.
    /// The returned details contain only the fields needed for the durable audit tombstone;
    /// reading logs and lifecycle history here made bulk clearing proportional to all retained
    /// diagnostic output.
    pub fn completed_details_for_clear(&self) -> Result<Vec<JobDetail>, String> {
        let candidates = self
            .lock()?
            .values()
            .filter(|job| job.summary.state.terminal())
            .cloned()
            .collect::<Vec<_>>();
        let mut details = Vec::with_capacity(candidates.len());
        for job in candidates {
            let directory = self.root.join(&job.summary.id);
            let result_path = directory.join("result.json");
            let result = result_path
                .is_file()
                .then(|| {
                    read_json(&result_path)
                        .and_then(|value| decode_legacy_result(&job.manifest.definition_id, value))
                })
                .transpose()?;
            details.push(JobDetail {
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
        Ok(details)
    }

    /// Persist the cross-store clear authority before the audit database is changed. The caller
    /// may now commit tombstones bearing this ID, after which `commit_prepared_clear` makes the
    /// jobs invisible. Recovery compares both durable stores by the same ID.
    pub fn prepare_clear(&self, expected: &[JobDetail]) -> Result<String, String> {
        if expected.is_empty() {
            return Ok(String::new());
        }
        {
            let jobs = self.lock()?;
            for detail in expected {
                let current = jobs
                    .get(&detail.summary.id)
                    .ok_or_else(|| format!("job {} disappeared before clear", detail.summary.id))?;
                if !current.summary.state.terminal() || current.summary != detail.summary {
                    return Err(format!(
                        "job {} changed before its durable clear committed",
                        detail.summary.id
                    ));
                }
            }
        }

        let clear_intents = self.root.join("clear-intents");
        fs::create_dir_all(&clear_intents)
            .map_err(|error| format!("create clear-intent directory: {error}"))?;
        let clear_id = Uuid::new_v4().to_string();
        let clear_intent_path = clear_intents.join(format!("{clear_id}.json"));
        let clear_intent = DurableClearIntent {
            id: clear_id,
            job_ids: expected
                .iter()
                .map(|detail| detail.summary.id.clone())
                .collect(),
            created_at_ms: now_ms(),
            phase: DurableClearPhase::Prepared,
        };
        write_json_atomic(&clear_intent_path, &clear_intent)?;
        Ok(clear_intent.id)
    }

    pub fn abort_prepared_clear(&self, clear_id: &str) -> Result<(), String> {
        validate_store_id(clear_id)?;
        let path = self
            .root
            .join("clear-intents")
            .join(format!("{clear_id}.json"));
        let intent: DurableClearIntent = read_json(&path)?;
        if intent.phase != DurableClearPhase::Prepared {
            return Err("cannot abort a clear after tombstones committed".into());
        }
        remove_file_durable(&path).map_err(|error| format!("remove aborted clear intent: {error}"))
    }

    pub fn commit_prepared_clear(
        &self,
        clear_id: &str,
        expected: &[JobDetail],
    ) -> Result<(String, Vec<JobDetail>, Vec<PathBuf>), String> {
        if expected.is_empty() || clear_id.is_empty() {
            return Ok((String::new(), Vec::new(), Vec::new()));
        }
        validate_store_id(clear_id)?;
        let clear_intent_path = self
            .root
            .join("clear-intents")
            .join(format!("{clear_id}.json"));
        let mut clear_intent: DurableClearIntent = read_json(&clear_intent_path)?;
        let expected_ids = expected
            .iter()
            .map(|detail| detail.summary.id.clone())
            .collect::<Vec<_>>();
        if clear_intent.id != clear_id || clear_intent.job_ids != expected_ids {
            return Err("prepared clear does not match the requested jobs".into());
        }
        {
            let jobs = self.lock()?;
            for detail in expected {
                let current = jobs
                    .get(&detail.summary.id)
                    .ok_or_else(|| format!("job {} disappeared before clear", detail.summary.id))?;
                if !current.summary.state.terminal() || current.summary != detail.summary {
                    return Err(format!(
                        "job {} changed before its durable clear committed",
                        detail.summary.id
                    ));
                }
            }
        }
        if !matches!(
            clear_intent.phase,
            DurableClearPhase::Prepared | DurableClearPhase::Tombstoned
        ) {
            return Err("clear intent is already past tombstone admission".into());
        }
        clear_intent.phase = DurableClearPhase::Tombstoned;
        write_json_atomic(&clear_intent_path, &clear_intent)?;

        // Keep the authoritative live projection locked across retirement. Once Retired is
        // durable there must be no fallible lock acquisition that could tempt a filesystem
        // rollback into disagreement with the journal.
        let mut jobs = self.lock()?;
        for detail in expected {
            let current = jobs.get(&detail.summary.id).ok_or_else(|| {
                format!("job {} disappeared before retirement", detail.summary.id)
            })?;
            if !current.summary.state.terminal() || current.summary != detail.summary {
                return Err(format!(
                    "job {} changed before retirement",
                    detail.summary.id
                ));
            }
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

        let mut cleared = Vec::with_capacity(expected.len());
        let mut retired = Vec::with_capacity(expected.len());
        for detail in expected {
            let id = detail.summary.id.clone();
            let directory = self.root.join(&id);
            let retired_directory = retired_root.join(&id);
            if let Err(error) = fs::rename(&directory, &retired_directory) {
                for (original, staged) in retired.iter().rev() {
                    let _ = fs::rename(staged, original);
                }
                // Tombstones already committed in the audit store.  Keep the Tombstoned
                // coordinator record so this exact operation, rather than an inverse guess,
                // is resumed live or after restart.
                return Err(format!("retire job {id}: {error}"));
            }
            retired.push((directory, retired_directory));
            cleared.push(detail.clone());
        }
        sync_directory(&retired_root)?;
        sync_directory(&self.root)?;
        clear_intent.phase = DurableClearPhase::Retired;
        write_json_atomic(&clear_intent_path, &clear_intent)?;

        for detail in &cleared {
            jobs.remove(&detail.summary.id);
        }
        drop(jobs);
        self.notify();
        Ok((
            clear_intent.id,
            cleared,
            retired.into_iter().map(|(_, staged)| staged).collect(),
        ))
    }

    pub fn prepared_clear_intents(&self) -> Result<Vec<(String, Vec<String>)>, String> {
        let directory = self.root.join("clear-intents");
        let Ok(entries) = fs::read_dir(directory) else {
            return Ok(Vec::new());
        };
        let mut prepared = Vec::new();
        for entry in entries.flatten().filter(|entry| {
            entry.path().extension().and_then(|value| value.to_str()) == Some("json")
        }) {
            let intent: DurableClearIntent = read_json(&entry.path())?;
            if intent.phase == DurableClearPhase::Prepared {
                prepared.push((intent.id, intent.job_ids));
            }
        }
        Ok(prepared)
    }

    #[cfg(test)]
    pub(crate) fn install_prepared_clear_fixture(
        &self,
        clear_id: &str,
        job_ids: Vec<String>,
    ) -> Result<(), String> {
        validate_store_id(clear_id)?;
        let path = self
            .root
            .join("clear-intents")
            .join(format!("{clear_id}.json"));
        write_json_atomic(
            &path,
            &DurableClearIntent {
                id: clear_id.into(),
                job_ids,
                created_at_ms: now_ms(),
                phase: DurableClearPhase::Prepared,
            },
        )
    }

    pub fn resume_prepared_clear(
        &self,
        clear_id: &str,
    ) -> Result<(String, Vec<JobDetail>, Vec<PathBuf>), String> {
        let intent_path = self
            .root
            .join("clear-intents")
            .join(format!("{clear_id}.json"));
        let intent: DurableClearIntent = read_json(&intent_path)?;
        if intent.phase == DurableClearPhase::Retired {
            return Ok((
                intent.id,
                Vec::new(),
                intent
                    .job_ids
                    .iter()
                    .map(|id| self.root.join(".cleared").join(id))
                    .collect(),
            ));
        }
        let mut expected = Vec::with_capacity(intent.job_ids.len());
        for id in &intent.job_ids {
            expected.push(self.detail(id)?);
        }
        self.commit_prepared_clear(clear_id, &expected)
    }

    /// Complete the asynchronous purge half of a clear transaction. Retired directories are
    /// already invisible; failures deliberately leave the Retired intent for live/restart
    /// reconciliation instead of turning an acknowledged clear back into a visible job.
    pub fn finish_clear(&self, clear_id: &str, retired: &[PathBuf]) -> Result<(), String> {
        validate_store_id(clear_id)?;
        let intent_path = self
            .root
            .join("clear-intents")
            .join(format!("{clear_id}.json"));
        let mut intent: DurableClearIntent = read_json(&intent_path)?;
        if intent.id != clear_id || intent.phase != DurableClearPhase::Retired {
            return Err("clear intent is not ready for purge".into());
        }
        for path in retired {
            if path.parent() != Some(self.root.join(".cleared").as_path()) {
                return Err("retired job path escapes the clear directory".into());
            }
            if path.exists() {
                fs::remove_dir_all(path)
                    .map_err(|error| format!("purge retired job {}: {error}", path.display()))?;
            }
        }
        sync_directory(&self.root.join(".cleared"))?;
        intent.phase = DurableClearPhase::Purged;
        write_json_atomic(&intent_path, &intent)?;
        remove_file_durable(&intent_path)
            .map_err(|error| format!("remove completed clear intent: {error}"))
    }

    pub(super) async fn run_job(&self, id: String, input: ResolvedJobInput) {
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
                // Explicit V1 compatibility: upload conversions never had a catalog dataset pin.
                None if definition_descriptor(&manifest.definition_id)
                    .is_ok_and(|descriptor| !descriptor.pins_catalog_input) =>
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
                match definition.as_deref() {
                    Some(definition) => match DEFINITION_REGISTRY.embedded_execution(definition) {
                        Ok(Some(execute)) => execute(self, &id, &input).await,
                        Ok(None) => Err("job has no embedded handler".into()),
                        Err(error) => Err(error),
                    },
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

    pub(super) async fn run_embedded_inspection(
        &self,
        id: &str,
        input_root: &Path,
    ) -> Result<(), String> {
        self.check_cancelled(id)?;
        self.claim_execution_start(id, "Waiting for an embedded execution slot")?;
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

    pub(super) async fn run_embedded_movie(
        &self,
        id: &str,
        input: &ResolvedJobInput,
    ) -> Result<(), String> {
        self.check_cancelled(id)?;
        self.claim_execution_start(id, "Waiting for a movie rendering slot")?;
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

    pub(super) async fn run_embedded_conversion(
        &self,
        id: &str,
        input: &ResolvedJobInput,
    ) -> Result<(), String> {
        self.check_cancelled(id)?;
        self.claim_execution_start(id, "Waiting for a conversion slot")?;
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

    pub(super) async fn run_external_backend(
        &self,
        id: &str,
        input: &ResolvedJobInput,
    ) -> Result<(), String> {
        self.check_cancelled(id)?;
        self.claim_execution_start(id, "Waiting for a batch submission slot")?;
        let manifest = self
            .lock()?
            .get(id)
            .map(|job| job.manifest.clone())
            .ok_or("job disappeared")?;
        if DEFINITION_REGISTRY
            .external_execution(&manifest.definition_id)?
            .is_none()
        {
            return Err(format!(
                "definition {} has no external runner",
                manifest.definition_id
            ));
        }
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
        DEFINITION_REGISTRY.append_environment(self, &manifest, input, &mut environment)?;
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

    pub(super) fn prepare_execution_root(
        &self,
        id: &str,
        input: &ResolvedJobInput,
    ) -> Result<PathBuf, String> {
        let Some(output) = &input.separate_output else {
            return Ok(input.input_root.clone());
        };
        let parent = output
            .staging_root
            .parent()
            .ok_or("separate output staging has no parent")?;
        let configured_root = self
            .output_roots
            .get(&output.configured_root_id)
            .ok_or("separate output root is no longer configured")?;
        let capability = validate_output_paths(
            configured_root,
            parent,
            [
                &output.destination_root,
                &output.staging_root,
                &output.backup_root,
            ],
            true,
        )?;
        let staging_root = capability_child_path(capability.as_ref(), &output.staging_root)?;
        let destination_root =
            capability_child_path(capability.as_ref(), &output.destination_root)?;
        if staging_root.exists() {
            verify_attempt_owner(&staging_root, id)?;
            return Ok(output.staging_root.clone());
        }
        if output.conflict_policy == JobOutputConflictPolicy::Fail && destination_root.exists() {
            return Err(format!(
                "separate output appeared after submission: {}",
                output.destination_root.display()
            ));
        }
        let manifest = self
            .lock()?
            .get(id)
            .map(|job| job.manifest.clone())
            .ok_or("job disappeared while preparing output")?;
        let staging = definition_descriptor(&manifest.definition_id)?.separate_output_staging;
        if staging != SeparateOutputStaging::CloneInput {
            match capability.as_ref() {
                Some(capability) => capability.create_child_directory(
                    output
                        .staging_root
                        .file_name()
                        .ok_or("separate output staging has no child name")?,
                ),
                None => fs::create_dir(&output.staging_root).map_err(|error| error.to_string()),
            }
            .map_err(|error| format!("create {}: {error}", output.staging_root.display()))?;
            write_json_atomic(
                &staging_root.join(OUTPUT_OWNER_FILE),
                &json!({"schema":"rozt.job-output-owner/v1","jobId":id}),
            )?;
            if staging == SeparateOutputStaging::BeadOverlay {
                prepare_bead_overlay(
                    &staging_root,
                    &input.input_root,
                    &manifest.id,
                    manifest.input_dataset.as_str(),
                    manifest.definition_version,
                )?;
            }
            return Ok(output.staging_root.clone());
        }
        if let Err(error) = clone_dataset_for_output(&input.input_root, &staging_root, id, || {
            self.cancel_requested(id).unwrap_or(true)
        }) {
            let _ = remove_owned_tree(&staging_root, id);
            return Err(error);
        }
        Ok(output.staging_root.clone())
    }

    pub(super) fn output_root_for(
        &self,
        output: &ResolvedSeparateOutput,
    ) -> Result<&JobOutputRoot, String> {
        self.output_roots
            .get(&output.configured_root_id)
            .ok_or_else(|| {
                format!(
                    "separate output root {:?} is no longer configured",
                    output.configured_root_id
                )
            })
    }

    pub(super) fn check_cancelled(&self, id: &str) -> Result<(), String> {
        let cancelled = self.cancel_requested(id)?;
        if cancelled {
            Err("cancelled".into())
        } else {
            Ok(())
        }
    }

    pub(super) fn cancel_requested(&self, id: &str) -> Result<bool, String> {
        Ok(self
            .lock()?
            .get(id)
            .ok_or("job disappeared")?
            .cancel
            .load(Ordering::Acquire))
    }

    pub(super) fn finish_succeeded_from_result(&self, id: &str) -> Result<(), String> {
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
                .ok_or("job disappeared before dataset publication")?;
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
            let mut next = job.summary.clone();
            next.state =
                JobStateMachine::apply(next.state, JobEvent::ReviewReady).map_err(str::to_owned)?;
            next.finished_at_ms = None;
            next.progress = JobProgress {
                phase: "review".into(),
                completed: 1,
                total: 1,
                message: "Result is ready for review before publication".into(),
            };
            commit_projection_transition(
                &self.root,
                &next,
                Some("review"),
                Some("Result is ready for review before publication"),
                None,
            )?;
            job.summary = next;
            drop(jobs);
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
        let mut next = job.summary.clone();
        if awaiting_publication {
            next.state = JobStateMachine::apply(next.state, JobEvent::PublicationStarted)
                .map_err(str::to_owned)?;
        } else {
            next.state =
                JobStateMachine::apply(next.state, JobEvent::Succeeded).map_err(str::to_owned)?;
        }
        next.finished_at_ms = (!awaiting_publication).then(now_ms);
        next.progress = JobProgress {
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
        let phase = if awaiting_publication {
            "publishing"
        } else {
            "complete"
        };
        let transition_message = if awaiting_publication {
            "Output is ready; publishing it to the dataset catalog"
        } else {
            &message
        };
        if let Err(error) = commit_projection_transition(
            &self.root,
            &next,
            Some(phase),
            Some(transition_message),
            None,
        ) {
            if let Some(output) = &resolved.separate_output {
                let _ = cleanup_separate_output(self.output_root_for(output)?, output, id);
            }
            return Err(error);
        }
        job.summary = next;
        drop(jobs);
        if let Some(publication) = publication {
            self.notify_publication(publication);
        }
        self.notify();
        Ok(())
    }

    pub(super) fn finish_cancelled(&self, id: &str) -> Result<(), String> {
        self.update(id, JobEvent::Cancelled, "cancelled", 0, 1, "Cancelled")?;
        self.release_output_reservation(id)?;
        if let Ok(input) =
            read_json::<ResolvedJobInput>(&self.root.join(id).join("launch/input.json"))
        {
            release_upload_lease(&input.input_root, id);
        }
        let intent = self.root.join(id).join("cleanup/cancel-intent.json");
        if intent.is_file() {
            let _ = remove_file_durable(&intent);
        }
        Ok(())
    }

    pub(super) fn complete_cancellation(&self, id: &str) -> Result<(), String> {
        let cleanup_lock = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(self.root.join(id).join("cleanup/operation.lock"))
            .map_err(|error| format!("open cancellation cleanup lock: {error}"))?;
        cleanup_lock
            .lock_exclusive()
            .map_err(|error| format!("lock cancellation cleanup: {error}"))?;
        let state = self
            .lock()?
            .get(id)
            .ok_or_else(|| "job does not exist".to_owned())?
            .summary
            .state;
        if state == JobLifecycleState::Cancelled {
            return Ok(());
        }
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

    pub(super) fn finish_cleanup_failed(&self, id: &str, message: &str) -> Result<(), String> {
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
        self.commit_summary_change(id, Some("cleanupFailed"), Some(message), None, |_, next| {
            next.state = JobStateMachine::apply(next.state, JobEvent::CleanupFailed)
                .map_err(str::to_owned)?;
            next.finished_at_ms = None;
            next.error = Some(message.into());
            next.progress = JobProgress {
                phase: "cleanupFailed".into(),
                completed: 0,
                total: 1,
                message: message.into(),
            };
            Ok(())
        })
    }

    pub(super) fn cleanup_cancelled_outputs(&self, id: &str) -> Result<(), String> {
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
                let inventory =
                    DEFINITION_REGISTRY.owned_artifacts(&manifest.definition_id, &manifest)?;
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
                            && descriptor.owns_artifacts_directory) =>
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

    pub(super) fn complete_failed_attempt(&self, id: &str, message: String) -> Result<(), String> {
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
                self.release_output_reservation(id)?;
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

    pub(super) fn finish_failed(&self, id: &str, message: String) -> Result<(), String> {
        if message == "cancelled" {
            return Ok(());
        }
        let directory = self.root.join(id);
        append_text(&directory.join("stderr.log"), &(message.clone() + "\n"))?;
        self.commit_summary_change(id, Some("failed"), Some(&message), None, |_, next| {
            next.state =
                JobStateMachine::apply(next.state, JobEvent::Failed).map_err(str::to_owned)?;
            next.finished_at_ms = Some(now_ms());
            next.error = Some(message.clone());
            next.progress.phase = "failed".into();
            next.progress.message = message.clone();
            Ok(())
        })?;
        if let Ok(input) = read_json::<ResolvedJobInput>(&directory.join("launch/input.json")) {
            release_upload_lease(&input.input_root, id);
        }
        Ok(())
    }

    /// Claim the single Accepted -> Starting transition, or continue an already claimed deferred
    /// launch. This is the only entry to execution, so task creation and backend submission cannot
    /// race through independent check-then-act paths.
    fn claim_execution_start(&self, id: &str, message: &str) -> Result<(), String> {
        let state = self
            .lock()?
            .get(id)
            .map(|job| job.summary.state)
            .ok_or("job disappeared")?;
        match state {
            JobLifecycleState::Accepted => {
                self.update(id, JobEvent::Start, "admission", 0, 1, message)
            }
            JobLifecycleState::Starting => self.update_progress(id, "admission", 0, 1, message),
            _ => Err(format!("job cannot enter execution from {state:?}")),
        }
    }

    /// The sole in-memory projection mutation boundary. The next projection is constructed on a
    /// clone and committed while the per-store state lock serializes transitions; memory becomes
    /// visible only after the durable projection and lifecycle event are complete.
    fn commit_summary_change<R>(
        &self,
        id: &str,
        phase: Option<&str>,
        message: Option<&str>,
        actor: Option<&str>,
        mutate: impl FnOnce(&StoredJob, &mut JobSummary) -> Result<R, String>,
    ) -> Result<R, String> {
        let mut jobs = self.lock()?;
        let job = jobs.get_mut(id).ok_or("job disappeared")?;
        let mut next = job.summary.clone();
        let result = mutate(job, &mut next)?;
        if next == job.summary {
            return Ok(result);
        }
        commit_projection_transition(&self.root, &next, phase, message, actor)?;
        job.summary = next;
        drop(jobs);
        self.notify();
        Ok(result)
    }

    pub(super) fn update(
        &self,
        id: &str,
        event: JobEvent,
        phase: &str,
        completed: u64,
        total: u64,
        message: &str,
    ) -> Result<(), String> {
        self.commit_summary_change(id, Some(phase), Some(message), None, |job, next| {
            if matches!(event, JobEvent::Start | JobEvent::ExecutionStarted)
                && job.cancel.load(Ordering::Acquire)
            {
                return Err("cancelled".into());
            }
            let state = JobStateMachine::apply(next.state, event)
                .map_err(|error| format!("{error}: {:?} cannot apply {:?}", next.state, event))?;
            next.state = state;
            if matches!(
                state,
                JobLifecycleState::Starting | JobLifecycleState::Running
            ) && next.started_at_ms.is_none()
            {
                next.started_at_ms = Some(now_ms());
            }
            if state.terminal() {
                next.finished_at_ms = Some(now_ms());
            }
            if !matches!(
                state,
                JobLifecycleState::Failed
                    | JobLifecycleState::Lost
                    | JobLifecycleState::CleanupFailed
            ) {
                next.error = None;
            }
            next.progress = JobProgress {
                phase: phase.into(),
                completed,
                total,
                message: message.into(),
            };
            Ok(())
        })
    }

    /// Persist frequently changing progress without turning each sample into a lifecycle event.
    /// Lifecycle entries describe state/phase transitions; progress is the latest snapshot.
    pub(super) fn update_progress(
        &self,
        id: &str,
        phase: &str,
        completed: u64,
        total: u64,
        message: &str,
    ) -> Result<(), String> {
        self.commit_summary_change(id, None, None, None, |job, next| {
            if job.cancel.load(Ordering::Acquire) {
                return Err("cancelled".into());
            }
            next.progress = JobProgress {
                phase: phase.into(),
                completed,
                total,
                message: message.into(),
            };
            Ok(())
        })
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
        self.recover_clear_intents()?;
        self.reap_retired_jobs()?;
        let entries = fs::read_dir(self.root.as_ref())
            .map_err(|error| format!("read job root {}: {error}", self.root.display()))?;
        let mut jobs = self.lock()?;
        let mut reconcile = Vec::new();
        let mut restart = Vec::new();
        let mut recover_cancelled = Vec::new();
        let mut recover_succeeded = Vec::new();
        let mut recover_publication_finalization = Vec::new();
        for entry in entries.flatten().filter(|entry| {
            entry.path().is_dir()
                && entry.file_name().to_str().is_some_and(|name| {
                    !name.starts_with('.')
                        && !matches!(
                            name,
                            "clear-intents"
                                | "launch-batches"
                                | "launch-drafts"
                                | "model-registry"
                                | "output-reservations"
                        )
                })
        }) {
            let directory = entry.path();
            recover_projection_transition(&directory, &self.root)?;
            let manifest_path = directory.join("manifest.json");
            let status_path = directory.join("status.json");
            let manifest_result = read_json::<JobManifest>(&manifest_path);
            let summary_result = read_json::<JobSummary>(&status_path);
            let (manifest, mut summary) = match (manifest_result, summary_result) {
                (Ok(manifest), Ok(summary)) => (manifest, summary),
                (Ok(manifest), Err(error)) => {
                    quarantine_corrupt_record(&status_path)?;
                    let summary = lost_summary_from_manifest(
                        &manifest,
                        format!("Job status record is corrupt: {error}"),
                    );
                    commit_projection_transition(
                        &self.root,
                        &summary,
                        Some("corrupt"),
                        summary.error.as_deref(),
                        None,
                    )?;
                    (manifest, summary)
                }
                (Err(error), Ok(mut summary)) => {
                    quarantine_corrupt_record(&manifest_path)?;
                    let message = format!("Job manifest record is corrupt: {error}");
                    summary.state = JobLifecycleState::Lost;
                    summary.finished_at_ms = Some(now_ms());
                    summary.error = Some(message.clone());
                    summary.progress.phase = "corrupt".into();
                    summary.progress.message = message;
                    let manifest = recovery_manifest_from_summary(&summary);
                    write_json_atomic(&manifest_path, &manifest)?;
                    commit_projection_transition(
                        &self.root,
                        &summary,
                        Some("corrupt"),
                        summary.error.as_deref(),
                        None,
                    )?;
                    (manifest, summary)
                }
                (Err(manifest_error), Err(status_error)) => {
                    let Some(id) = directory.file_name().and_then(|name| name.to_str()) else {
                        continue;
                    };
                    if validate_store_id(id).is_err() {
                        continue;
                    }
                    quarantine_corrupt_record(&manifest_path)?;
                    quarantine_corrupt_record(&status_path)?;
                    let manifest = JobManifest {
                        schema_version: MANIFEST_SCHEMA_VERSION,
                        id: id.to_owned(),
                        definition_id: "corrupt-recovery".into(),
                        definition_version: 0,
                        input_dataset: DatasetId("unavailable".into()),
                        input_dataset_version: None,
                        inputs: Vec::new(),
                        submitted_at_ms: now_ms(),
                        submitter: "recovery".into(),
                        backend: "unknown".into(),
                        payload_schema: "corrupt-recovery".into(),
                        payload_version: 0,
                        payload: Value::Null,
                        output: JobOutputTarget::default(),
                        resources: self.profile.clone(),
                        artifact: None,
                        implementation_artifact: None,
                        model_artifact: None,
                        weights_artifact: None,
                        retry_of: None,
                    };
                    let summary = lost_summary_from_manifest(
                        &manifest,
                        format!(
                            "Job manifest and status are corrupt: {manifest_error}; {status_error}"
                        ),
                    );
                    write_json_atomic(&manifest_path, &manifest)?;
                    commit_projection_transition(
                        &self.root,
                        &summary,
                        Some("corrupt"),
                        summary.error.as_deref(),
                        None,
                    )?;
                    (manifest, summary)
                }
            };
            if directory.join("publication-finalization.json").is_file() {
                if summary.state != JobLifecycleState::Succeeded {
                    summary.finished_at_ms = None;
                    summary.progress.phase = "finalizingPublication".into();
                    summary.progress.message =
                        "Recovered acknowledged publication finalization".into();
                    commit_projection_transition(
                        &self.root,
                        &summary,
                        Some("finalizingPublication"),
                        Some("Recovered acknowledged publication finalization"),
                        None,
                    )?;
                }
                recover_publication_finalization.push(summary.id.clone());
            } else if !summary.state.terminal() {
                if directory.join("publication.json").is_file() {
                    summary.state =
                        JobStateMachine::apply(summary.state, JobEvent::RecoverPublishing)
                            .map_err(str::to_owned)?;
                    summary.finished_at_ms = None;
                    summary.progress.phase = "publishing".into();
                    summary.progress.message =
                        "Recovered output awaiting catalog publication".into();
                    commit_projection_transition(
                        &self.root,
                        &summary,
                        Some("publishing"),
                        Some("Recovered output awaiting catalog publication"),
                        None,
                    )?;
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
                                commit_projection_transition(
                                    &self.root,
                                    &summary,
                                    Some("running"),
                                    Some("Reattached to running backend job"),
                                    None,
                                )?;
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
                                commit_projection_transition(
                                    &self.root,
                                    &summary,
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
        // A crash may happen after committing a terminal projection but before releasing its
        // upload lease. Recovery makes that release idempotent before accepting new deletions.
        if let Ok(jobs) = self.lock() {
            for (id, _job) in jobs.iter().filter(|(_, job)| job.summary.state.terminal()) {
                if let Ok(input) =
                    read_json::<ResolvedJobInput>(&self.root.join(id).join("launch/input.json"))
                {
                    release_upload_lease(&input.input_root, id);
                }
            }
        }
        // Reservations are durable through the resolved launch input. Reconstruct them before
        // restarting any queued or reattached work so a new submission cannot claim the same
        // destination during recovery.
        {
            let jobs = self.lock()?;
            let active_ids = jobs
                .iter()
                .filter(|(_, job)| !job.summary.state.terminal())
                .map(|(id, _)| id.clone())
                .collect::<HashSet<_>>();
            if let Ok(entries) = fs::read_dir(self.output_reservation_root.as_ref()) {
                for entry in entries {
                    let entry =
                        entry.map_err(|error| format!("read output reservation entry: {error}"))?;
                    if !entry
                        .file_type()
                        .map_err(|error| format!("inspect output reservation: {error}"))?
                        .is_file()
                    {
                        continue;
                    }
                    if !canonical_reservation_record(&entry.path()) {
                        continue;
                    }
                    // Reservation creation intentionally precedes durable job creation. Another
                    // process recovering during that admission window must not steal the output.
                    // Orphans from a crashed submitter are reclaimed only after a bounded grace.
                    let stale = match read_json::<DurableOutputReservation>(&entry.path()) {
                        Ok(reservation) => {
                            !active_ids.contains(&reservation.job_id)
                                && now_ms().saturating_sub(reservation.created_at_ms)
                                    >= OUTPUT_RESERVATION_ORPHAN_GRACE_MS
                        }
                        Err(error) => {
                            quarantine_output_reservation(
                                &self.output_reservation_root,
                                &entry.path(),
                            )?;
                            eprintln!(
                                "quarantined corrupt output reservation {}: {error}",
                                entry.path().display()
                            );
                            continue;
                        }
                    };
                    if stale {
                        fs::remove_file(entry.path())
                            .map_err(|error| format!("remove stale output reservation: {error}"))?;
                    }
                }
            }
            let mut reservations = self
                .output_reservations
                .lock()
                .map_err(|_| "output reservation lock was poisoned".to_owned())?;
            for (id, _job) in jobs.iter().filter(|(_, job)| !job.summary.state.terminal()) {
                if let Ok(input) =
                    read_json::<ResolvedJobInput>(&self.root.join(id).join("launch/input.json"))
                {
                    if let Some(output) = input.separate_output {
                        create_durable_reservation(
                            &self.output_reservation_root,
                            &output.destination_root,
                            id,
                        )?;
                        reservations.insert(output.destination_root, id.clone());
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
        for id in recover_publication_finalization {
            if let Err(error) = self.finalize_acknowledged_publication(&id) {
                let _ = append_text(
                    &self.root.join(&id).join("stderr.log"),
                    &format!("publication finalization recovery failed: {error}\n"),
                );
            }
        }
        self.start_output_reservation_reaper();
        self.notify();
        Ok(())
    }

    pub(crate) fn recover_clear_intents(&self) -> Result<(), String> {
        let intents = self.root.join("clear-intents");
        let Ok(entries) = fs::read_dir(&intents) else {
            return Ok(());
        };
        let retired = self.root.join(".cleared");
        fs::create_dir_all(&retired)
            .map_err(|error| format!("create recovered clear directory: {error}"))?;
        for entry in entries.flatten().filter(|entry| {
            entry.path().is_file()
                && entry.path().extension().and_then(|value| value.to_str()) == Some("json")
        }) {
            let path = entry.path();
            let mut intent: DurableClearIntent = match read_json(&path) {
                Ok(intent) => intent,
                Err(error) => {
                    quarantine_corrupt_record(&path)?;
                    eprintln!(
                        "quarantined corrupt clear intent {}: {error}",
                        path.display()
                    );
                    continue;
                }
            };
            let file_identity_matches =
                path.file_stem().and_then(|name| name.to_str()) == Some(intent.id.as_str());
            if !file_identity_matches
                || validate_store_id(&intent.id).is_err()
                || intent
                    .job_ids
                    .iter()
                    .any(|id| validate_store_id(id).is_err())
            {
                quarantine_corrupt_record(&path)?;
                eprintln!(
                    "quarantined clear intent with invalid identity {}",
                    path.display()
                );
                continue;
            }
            // Prepared means the audit transaction has not been proven.  It must remain
            // visible until the cross-store coordinator either finds matching tombstones or
            // aborts it; retiring here would recreate the original split-brain bug.
            if intent.phase == DurableClearPhase::Prepared {
                continue;
            }
            for id in &intent.job_ids {
                let source = self.root.join(&id);
                let destination = retired.join(&id);
                if source.is_dir() && !destination.exists() {
                    fs::rename(&source, &destination)
                        .map_err(|error| format!("resume retirement of job {id}: {error}"))?;
                }
            }
            sync_directory(&retired)?;
            sync_directory(&self.root)?;
            intent.phase = DurableClearPhase::Retired;
            write_json_atomic(&path, &intent)?;
            let paths = intent
                .job_ids
                .iter()
                .map(|id| retired.join(id))
                .collect::<Vec<_>>();
            for retired_path in &paths {
                if retired_path.is_dir() {
                    fs::remove_dir_all(retired_path).map_err(|error| {
                        format!(
                            "complete recovered purge {}: {error}",
                            retired_path.display()
                        )
                    })?;
                }
            }
            sync_directory(&retired)?;
            intent.phase = DurableClearPhase::Purged;
            write_json_atomic(&path, &intent)?;
            remove_file_durable(&path)
                .map_err(|error| format!("complete recovered clear intent: {error}"))?;
        }
        Ok(())
    }

    fn reap_retired_jobs(&self) -> Result<(), String> {
        let retired = self.root.join(".cleared");
        let Ok(entries) = fs::read_dir(&retired) else {
            return Ok(());
        };
        for entry in entries {
            let entry = entry.map_err(|error| format!("read retired job: {error}"))?;
            if entry
                .file_type()
                .map_err(|error| format!("inspect retired job: {error}"))?
                .is_dir()
            {
                fs::remove_dir_all(entry.path())
                    .map_err(|error| format!("purge retired job: {error}"))?;
            }
        }
        sync_directory(&retired)
    }

    pub(crate) fn recover_incomplete_batch_admissions(&self) -> Result<(), String> {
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
            let child_ids = persisted
                .result
                .jobs
                .iter()
                .map(|child| child.job_id.0.clone())
                .collect::<Vec<_>>();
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
            self.release_batch_output_reservations(&child_ids)?;
            remove_file_durable(&path)
                .map_err(|error| format!("remove incomplete batch {}: {error}", path.display()))?;
        }
        sync_directory(&directory)?;
        sync_directory(&self.root)
    }

    pub(super) async fn reconcile_backend(&self, id: String, handle: BackendHandle) {
        let backend = match self.backend_for_handle(&handle) {
            Ok(backend) => backend,
            Err(error) => {
                let _ = self.finish_lost(&id, &error);
                return;
            }
        };
        let cancelling_now = self
            .lock()
            .ok()
            .and_then(|jobs| jobs.get(&id).map(|job| job.summary.state))
            == Some(JobLifecycleState::Cancelling);
        if cancelling_now {
            self.supervise_cancellation(id, handle).await;
            return;
        }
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
        let projection = if !cancelling
            && terminal
                .as_ref()
                .ok()
                .and_then(|value| value.get("outcome"))
                .and_then(Value::as_str)
                .is_some_and(|outcome| outcome == "succeeded" || outcome == "review")
        {
            TerminalProjection::Succeeded
        } else if cancelling {
            TerminalProjection::Cancelled
        } else {
            TerminalProjection::Lost(
                "Reattached local process ended without terminal evidence".into(),
            )
        };
        self.retry_terminal_projection(&id, projection).await;
    }

    /// Drive a durable cancellation intent until the backend has actually exited.  Retrying is
    /// harmless for the supported backends and closes the gap where one failed signal left a job
    /// in `Cancelling` forever.
    async fn supervise_cancellation(&self, id: String, handle: BackendHandle) {
        let backend = match self.backend_for_handle(&handle) {
            Ok(backend) => backend,
            Err(error) => {
                let _ = append_text(
                    &self.root.join(&id).join("stderr.log"),
                    &format!("cannot supervise backend cancellation: {error}\n"),
                );
                return;
            }
        };
        let intent_path = self.root.join(&id).join("cleanup/cancel-intent.json");
        let mut intent = read_json::<BackendCancellationIntent>(&intent_path).unwrap_or_default();
        loop {
            let state = self
                .lock()
                .ok()
                .and_then(|jobs| jobs.get(&id).map(|job| job.summary.state));
            if state != Some(JobLifecycleState::Cancelling) {
                return;
            }
            match backend.poll(&handle) {
                Ok(BackendState::Exited) => {
                    self.retry_terminal_projection(&id, TerminalProjection::Cancelled)
                        .await;
                    return;
                }
                Ok(BackendState::Running) => {
                    intent.attempts = intent.attempts.saturating_add(1);
                    intent.updated_at_ms = now_ms();
                    intent.last_error = backend.cancel(&handle).err();
                    let _ = write_json_atomic(&intent_path, &intent);
                    if let Some(error) = &intent.last_error {
                        let _ = append_text(
                            &self.root.join(&id).join("stderr.log"),
                            &format!(
                                "backend cancellation attempt {} failed: {error}\n",
                                intent.attempts
                            ),
                        );
                    }
                }
                Err(error) => {
                    intent.attempts = intent.attempts.saturating_add(1);
                    intent.updated_at_ms = now_ms();
                    intent.last_error = Some(format!("poll backend during cancellation: {error}"));
                    let _ = write_json_atomic(&intent_path, &intent);
                }
            }
            let shift = intent.attempts.min(4);
            let delay_ms = 250_u64.saturating_mul(1_u64 << shift).min(5_000);
            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
        }
    }

    /// Terminal evidence is durable, therefore projection into the in-memory summary must be
    /// retried live until it succeeds or another actor has already made the job terminal.  A
    /// transient filesystem/lock failure can no longer strand a completed backend indefinitely.
    async fn retry_terminal_projection(&self, id: &str, projection: TerminalProjection) {
        let mut attempts = 0_u32;
        loop {
            let already_terminal = self
                .lock()
                .ok()
                .and_then(|jobs| jobs.get(id).map(|job| job.summary.state.terminal()))
                .unwrap_or(true);
            if already_terminal {
                return;
            }
            let result = match &projection {
                TerminalProjection::Succeeded => self.finish_succeeded_from_result(id),
                TerminalProjection::Cancelled => self.complete_cancellation(id),
                TerminalProjection::Lost(message) => self.finish_lost(id, message),
            };
            match result {
                Ok(()) => return,
                Err(error) => {
                    attempts = attempts.saturating_add(1);
                    let _ = append_text(
                        &self.root.join(id).join("stderr.log"),
                        &format!(
                            "terminal projection attempt {attempts} failed; retrying: {error}\n"
                        ),
                    );
                    let delay_ms = 100_u64.saturating_mul(1_u64 << attempts.min(6)).min(5_000);
                    tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                }
            }
        }
    }

    pub(super) fn finish_lost(&self, id: &str, message: &str) -> Result<(), String> {
        let mut jobs = self.lock()?;
        let job = jobs.get_mut(id).ok_or("job disappeared")?;
        let mut next = job.summary.clone();
        mark_summary_lost(&self.root, &mut next, message)?;
        job.summary = next;
        drop(jobs);
        self.notify();
        Ok(())
    }

    pub(super) fn lock(
        &self,
    ) -> Result<std::sync::MutexGuard<'_, HashMap<String, StoredJob>>, String> {
        self.jobs
            .lock()
            .map_err(|_| "job store lock was poisoned".into())
    }
}
