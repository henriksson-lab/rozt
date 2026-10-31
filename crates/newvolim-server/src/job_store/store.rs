// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use super::*;

#[derive(Clone)]
pub struct JobStore {
    pub(super) root: Arc<PathBuf>,
    pub(super) jobs: Arc<Mutex<HashMap<String, StoredJob>>>,
    pub(super) launch_state_lock: Arc<Mutex<()>>,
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
    pub(super) notifications: broadcast::Sender<u64>,
    pub(super) notification_revision: Arc<AtomicU64>,
    pub(super) projection_events: broadcast::Sender<JobProjectionEvent>,
    pub(super) projection_snapshot: Arc<Mutex<HashMap<String, JobSummary>>>,
    pub(super) publications: broadcast::Sender<DatasetPublication>,
    pub(super) dataset_change_hooks: Arc<OnceLock<Vec<DatasetChangeHook>>>,
    pub(super) input_version_validator: Arc<OnceLock<DatasetVersionValidator>>,
    pub(super) dataset_leases: DatasetLeaseManager,
    pub(super) output_reservations: Arc<Mutex<HashMap<PathBuf, String>>>,
}

impl JobStore {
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

    pub(super) fn persist_publication_intent(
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

    pub(super) fn notify_publication(&self, publication: DatasetPublication) {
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

    pub(super) fn notify(&self) {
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
        BuiltinJobDefinition::ALL
            .into_iter()
            .map(JobDefinitionDescriptor::for_kind)
            .filter(|descriptor| self.definition_available(*descriptor))
            .map(|descriptor| self.definition_summary(descriptor))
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

    pub(super) fn definition_summary(
        &self,
        descriptor: JobDefinitionDescriptor,
    ) -> JobDefinitionSummary {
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

    pub(super) fn reserve_output(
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

    pub(super) fn release_output_reservation(&self, id: &str) {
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

    pub(super) async fn run_embedded_inspection(
        &self,
        id: &str,
        input_root: &Path,
    ) -> Result<(), String> {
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

    pub(super) async fn run_embedded_movie(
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

    pub(super) async fn run_embedded_conversion(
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

    pub(super) async fn run_external_backend(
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

    pub(super) fn prepare_execution_root(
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

    pub(super) fn finish_cancelled(&self, id: &str) -> Result<(), String> {
        self.update(id, JobEvent::Cancelled, "cancelled", 0, 1, "Cancelled")?;
        self.release_output_reservation(id);
        Ok(())
    }

    pub(super) fn complete_cancellation(&self, id: &str) -> Result<(), String> {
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

    pub(super) fn finish_failed(&self, id: &str, message: String) -> Result<(), String> {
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

    pub(super) fn update(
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
    pub(super) fn update_progress(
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

    pub(super) fn recover_incomplete_batch_admissions(&self) -> Result<(), String> {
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

    pub(super) async fn reconcile_backend(&self, id: String, handle: BackendHandle) {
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

    pub(super) fn finish_lost(&self, id: &str, message: &str) -> Result<(), String> {
        let mut jobs = self.lock()?;
        let summary = &mut jobs.get_mut(id).ok_or("job disappeared")?.summary;
        mark_summary_lost(&self.root, summary, message)?;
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
