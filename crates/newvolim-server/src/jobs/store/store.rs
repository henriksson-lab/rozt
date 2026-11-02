use super::artifact_identity::compiled_in_server_artifact;
use super::coordinator::{CoordinatorPort, CoordinatorSubmission};
use super::dataset_lease_manager::{DatasetLeaseGuard, DatasetLeaseManager};
use super::definition_model::{
    DefinitionRuntime, EmbeddedExecutionFuture, EmbeddedExecutionPort, JobAvailability,
    JobDefinitionDescriptor, JobExecutionClass, JobImplementationPolicy, JobResourcePolicy,
};
use super::definition_registry::DefinitionRegistry;
use super::legacy_result::LegacyDefinitionAuthority;
use super::model::{
    DatasetChangeHook, DatasetPublication, DatasetVersionValidator, JobOutputRoot, ModelJobConfig,
    ResolvedJobInput, ResolvedSeparateOutput,
};
use super::output_reservation::{create_durable_reservation, OutputReservationGuard};
use super::persistence::{now_ms, read_json, sync_directory, validate_store_id, write_json_atomic};
use super::store_policy::{memory_permits, MANIFEST_SCHEMA_VERSION};
use super::upload_lease::{acquire_upload_lease, release_upload_lease};
pub(super) mod repository_model;
#[cfg(feature = "job-convert")]
use super::ConvertOmeZarrJobPayload;
use super::{
    add_job_scratch_artifacts, append_lifecycle_transition, broadcast, capability_child_path,
    cleanup_model_segmentation_attempt, cleanup_model_training_attempt, cleanup_sam_label_attempt,
    cleanup_sam_object_table_attempt, cleanup_separate_output, clone_dataset_for_output,
    commit_projection_transition, executable_artifact, json, lost_summary_from_manifest,
    mark_summary_lost, marker_owned_by_job, prepare_bead_overlay, publish_sam_review,
    publish_separate_output, quarantine_corrupt_record, read_backend_handle, rebase_sam_review,
    recover_projection_transition, recovery_manifest_from_summary, remove_owned_tree,
    stable_output_dataset_name, validate_output_paths, verify_attempt_owner, Arc, BackendHandle,
    BackendLaunch, BackendState, BatchBackend, BuiltinJobDefinition, ComputeBackendId,
    ComputeBackendRegistry, CreateJobLaunchDraftRequest, DatasetId, HashMap, HashSet,
    InspectDatasetJobPayload, JobArtifact, JobBatchChild, JobBatchId, JobBatchMode, JobBatchState,
    JobBatchSubmissionResult, JobBatchSummary, JobCleanupStatus, JobCompatibilityResult,
    JobCoordinator, JobDefinitionId, JobDefinitionSummary, JobDefinitionVersion, JobDetail,
    JobEvent, JobEventPage, JobExecutionBackend, JobId, JobLaunchDraft, JobLaunchDraftId,
    JobLifecycleState, JobLogSlice, JobManifest, JobMonitor, JobOutputConflictPolicy,
    JobOutputRootSummary, JobOutputTarget, JobPhaseProgress, JobProgress, JobProgressTile,
    JobProjectionEvent, JobResources, JobRunProgress, JobStateMachine, JobSubmission, JobSummary,
    JobTileState, LocalProcessBackend, MovieRenderJobPayload, Mutex, OnceLock, OpenOptions,
    OsString, OwnedSemaphorePermit, PatchJobLaunchDraftRequest, Path, PathBuf, PinnedDatasetInput,
    PinnedDatasetLocator, SamJobReview, SamWholeImageJobPayload, Semaphore,
    SequencedJobExecutionEvent, SlurmBackend, SlurmBackendConfig, Uuid, Value,
    SAM_REVIEW_SCHEMA_VERSION,
};
use repository_model::StoredJob;
use std::{
    fs::{self, File},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
};

#[derive(Clone)]
pub struct JobStore {
    definition_registry: &'static DefinitionRegistry,
    repository: JobRepository,
    pub(super) admission_lock: Arc<Mutex<()>>,
    pub(super) profile: JobResources,
    pub(super) backends: ComputeBackendRegistry,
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
    pub(super) publications: broadcast::Sender<DatasetPublication>,
    pub(super) dataset_change_hooks: Arc<OnceLock<Vec<DatasetChangeHook>>>,
    pub(super) input_version_validator: Arc<OnceLock<DatasetVersionValidator>>,
    pub(super) dataset_leases: DatasetLeaseManager,
    pub(super) output_reservations: Arc<Mutex<HashMap<PathBuf, String>>>,
    pub(super) output_reservation_root: Arc<PathBuf>,
    batch_capacity_claims: Arc<Mutex<HashMap<String, String>>>,
}

mod recovery;
use recovery::JobRecovery;

mod cleanup_coordinator;
use cleanup_coordinator::JobCleanup;
mod cleanup_port;
use cleanup_port::{CleanupDefinitionAuthority, CleanupPort};
mod recovery_port;
use recovery_port::RecoveryPort;

mod publication_coordinator;
use super::publication::{JobPublication, PublicationPort};
use publication_coordinator::{
    JobOutputPublication, OutputPublicationPort, PublicationDefinitionAuthority,
};

mod execution;
use execution::{ExecutionDefinitionAuthority, ExecutionJob, ExecutionPort, JobExecution};

mod repository;
mod repository_owner;
use repository_owner::{JobRepository, RepositoryDefinitionAuthority};

impl EmbeddedExecutionPort for JobStore {
    fn run_embedded_inspection<'a>(
        &'a self,
        id: &'a str,
        input_root: &'a Path,
    ) -> EmbeddedExecutionFuture<'a> {
        Box::pin(JobStore::run_embedded_inspection(self, id, input_root))
    }

    fn run_embedded_movie<'a>(
        &'a self,
        id: &'a str,
        input: &'a ResolvedJobInput,
    ) -> EmbeddedExecutionFuture<'a> {
        Box::pin(JobStore::run_embedded_movie(self, id, input))
    }

    #[cfg(feature = "job-convert")]
    fn run_embedded_conversion<'a>(
        &'a self,
        id: &'a str,
        input: &'a ResolvedJobInput,
    ) -> EmbeddedExecutionFuture<'a> {
        Box::pin(JobStore::run_embedded_conversion(self, id, input))
    }
}

impl CoordinatorPort for JobStore {
    fn cancel(&self, id: &str) -> Result<JobSummary, String> {
        JobStore::cancel(self, id)
    }

    fn prepare_batch_cancellation(&self, owner: &str, id: &str) -> Result<Vec<String>, String> {
        JobStore::prepare_batch_cancellation(self, owner, id)
    }

    fn detail(&self, id: &str) -> Result<JobDetail, String> {
        self.repository.detail(id)
    }

    fn record_batch_cancellation_dispatched(
        &self,
        batch: &str,
        child: &str,
    ) -> Result<(), String> {
        self.repository
            .record_batch_cancellation_dispatched(batch, child)
    }

    fn pause(&self, id: &str) -> Result<JobSummary, String> {
        JobStore::pause(self, id)
    }

    fn resume(&self, id: &str) -> Result<JobSummary, String> {
        JobStore::resume(self, id)
    }

    fn approve_review(&self, id: &str) -> Result<JobSummary, String> {
        JobStore::approve_review(self, id)
    }

    fn reject_review(&self, id: &str) -> Result<JobSummary, String> {
        JobStore::reject_review(self, id)
    }

    fn retry_cleanup(&self, id: &str) -> Result<JobSummary, String> {
        JobStore::retry_cleanup(self, id)
    }

    fn review_label_staging(&self, id: &str) -> Result<(PathBuf, String), String> {
        JobStore::review_label_staging(self, id)
    }

    fn retry_request(
        &self,
        id: &str,
    ) -> Result<(JobSubmission, String, Vec<PinnedDatasetInput>), String> {
        JobStore::retry_request(self, id)
    }

    fn submit(&self, submission: CoordinatorSubmission) -> Result<JobSummary, String> {
        match (submission.deferred, submission.reserved_job_id) {
            (true, Some(id)) => self.submit_deferred_for_batch(
                submission.request,
                submission.input_root,
                submission.feature_root,
                submission.additional_input_roots,
                submission.additional_inputs,
                submission.movie_annotations,
                submission.submitter,
                submission.retry_of,
                id,
            ),
            (true, None) => self.submit_deferred(
                submission.request,
                submission.input_root,
                submission.feature_root,
                submission.additional_input_roots,
                submission.additional_inputs,
                submission.movie_annotations,
                submission.submitter,
                submission.retry_of,
            ),
            (false, None) => JobStore::submit(
                self,
                submission.request,
                submission.input_root,
                submission.feature_root,
                submission.additional_input_roots,
                submission.additional_inputs,
                submission.movie_annotations,
                submission.submitter,
                submission.retry_of,
            ),
            (false, Some(_)) => Err("a reserved job ID requires deferred admission".into()),
        }
    }

    fn completed_details_for_clear(&self) -> Result<Vec<JobDetail>, String> {
        JobStore::completed_details_for_clear(self)
    }

    fn prepare_clear(&self, planned: &[JobDetail]) -> Result<String, String> {
        JobStore::prepare_clear(self, planned)
    }

    fn abort_prepared_clear(&self, clear_id: &str) -> Result<(), String> {
        JobStore::abort_prepared_clear(self, clear_id)
    }

    fn commit_prepared_clear(
        &self,
        clear_id: &str,
        planned: &[JobDetail],
    ) -> Result<(String, Vec<JobDetail>, Vec<PathBuf>), String> {
        JobStore::commit_prepared_clear(self, clear_id, planned)
    }

    fn resume_prepared_clear(
        &self,
        clear_id: &str,
    ) -> Result<(String, Vec<JobDetail>, Vec<PathBuf>), String> {
        JobStore::resume_prepared_clear(self, clear_id)
    }

    fn finish_clear(&self, clear_id: &str, retired: &[PathBuf]) -> Result<(), String> {
        JobStore::finish_clear(self, clear_id, retired)
    }

    fn prepared_clear_intents(&self) -> Result<Vec<(String, Vec<String>)>, String> {
        JobStore::prepared_clear_intents(self)
    }
}

impl ExecutionPort for JobStore {
    fn root(&self) -> &Path {
        self.repository.root()
    }

    fn execution_definitions(&self) -> ExecutionDefinitionAuthority {
        ExecutionDefinitionAuthority::new(self.definition_registry)
    }

    fn job(&self, id: &str) -> Result<ExecutionJob, String> {
        self.repository
            .lock()?
            .get(id)
            .map(|job| ExecutionJob {
                manifest: job.manifest.clone(),
                cancel: job.cancel.clone(),
            })
            .ok_or_else(|| "job disappeared".to_owned())
    }

    fn install_pinned_inputs(
        &self,
        id: &str,
        inputs: Vec<PinnedDatasetInput>,
    ) -> Result<JobManifest, String> {
        let mut jobs = self.repository.lock()?;
        let job = jobs.get_mut(id).ok_or("job disappeared")?;
        job.manifest.inputs = inputs;
        Ok(job.manifest.clone())
    }

    fn acquire_dataset_leases(
        &self,
        inputs: &[PinnedDatasetInput],
    ) -> impl std::future::Future<Output = Result<Vec<DatasetLeaseGuard>, String>> + Send {
        self.dataset_leases.acquire(inputs)
    }

    fn validate_input(&self, input: &PinnedDatasetInput) -> Result<(), String> {
        let validator = self
            .input_version_validator
            .get()
            .ok_or("dataset version validator is not configured")?;
        validator(&input.dataset_id, input.expected_version.into()).map_err(|message| {
            format!(
                "input dataset {} changed before execution (expected publication {}): {message}",
                input.dataset_id.0,
                input.expected_version.get()
            )
        })
    }

    fn resolve_execution(&self, manifest: &JobManifest) -> Result<JobExecutionBackend, String> {
        self.backends
            .resolve_execution(&manifest.backend, manifest.backend_version)
    }

    fn execute_embedded<'a>(
        &'a self,
        definition: &'a str,
        id: &'a str,
        input: &'a ResolvedJobInput,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + 'a>> {
        match self.definition_registry.embedded_execution(definition) {
            Ok(Some(execute)) => execute(self, id, input),
            Ok(None) => Box::pin(async { Err("job has no embedded handler".into()) }),
            Err(error) => Box::pin(async move { Err(error) }),
        }
    }

    fn complete_failed_attempt(&self, id: &str, message: String) -> Result<(), String> {
        JobCleanup::complete_failed_attempt(self, id, message)
    }

    fn complete_cancellation(&self, id: &str) -> Result<(), String> {
        JobCleanup::complete_cancellation(self, id)
    }

    fn cancel_requested(&self, id: &str) -> Result<bool, String> {
        Ok(self
            .repository
            .lock()?
            .get(id)
            .ok_or("job disappeared")?
            .cancel
            .load(Ordering::Acquire))
    }

    fn check_cancelled(&self, id: &str) -> Result<(), String> {
        if ExecutionPort::cancel_requested(self, id)? {
            Err("cancelled".into())
        } else {
            Ok(())
        }
    }

    fn claim_execution_start(&self, id: &str, message: &str) -> Result<(), String> {
        self.repository.claim_execution_start(id, message)
    }

    fn acquire_local_slot(
        &self,
    ) -> impl std::future::Future<Output = Result<OwnedSemaphorePermit, String>> + Send {
        let slots = self.local_slots.clone();
        async move {
            slots
                .acquire_owned()
                .await
                .map_err(|_| "local execution admission is closed".to_owned())
        }
    }

    fn acquire_local_resources(
        &self,
        resources: &JobResources,
    ) -> impl std::future::Future<
        Output = Result<(OwnedSemaphorePermit, OwnedSemaphorePermit), String>,
    > + Send {
        JobStore::acquire_local_resources(self, resources)
    }

    fn update(
        &self,
        id: &str,
        event: JobEvent,
        phase: &str,
        completed: u64,
        total: u64,
        message: &str,
    ) -> Result<(), String> {
        self.repository
            .update(id, event, phase, completed, total, message)
    }

    fn update_progress(
        &self,
        id: &str,
        phase: &str,
        completed: u64,
        total: u64,
        message: &str,
    ) -> Result<(), String> {
        self.repository
            .update_progress(id, phase, completed, total, message)
    }

    fn progress(&self, id: &str) -> Result<JobProgress, String> {
        self.repository
            .lock()?
            .get(id)
            .map(|job| job.summary.progress.clone())
            .ok_or_else(|| "job disappeared".to_owned())
    }

    fn finish_succeeded_from_result(&self, id: &str) -> Result<(), String> {
        JobOutputPublication::new(self).finish_succeeded_from_result(id)
    }

    fn backend(&self, manifest: &JobManifest) -> Result<Arc<dyn BatchBackend>, String> {
        self.backends
            .require(&manifest.backend, manifest.backend_version)
    }

    fn append_environment(
        &self,
        manifest: &JobManifest,
        input: &ResolvedJobInput,
        environment: &mut Vec<(OsString, OsString)>,
    ) -> Result<(), String> {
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
        self.definition_registry.append_environment(
            &self.definition_runtime(),
            manifest,
            input,
            environment,
        )
    }

    fn configured_output_root(&self, id: &str) -> Option<&JobOutputRoot> {
        self.output_roots.get(id)
    }
}

/// Stable public handle exposing only catalog-publication commands.
#[derive(Clone)]
pub struct JobPublicationCoordinator {
    store: JobStore,
}

impl JobPublicationCoordinator {
    fn new(store: JobStore) -> Self {
        Self { store }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<DatasetPublication> {
        self.store.subscribe_publications()
    }

    pub fn pending(&self) -> Vec<DatasetPublication> {
        self.store.pending_publications()
    }

    pub fn acknowledge(&self, publication_id: &str) -> Result<(), String> {
        self.store.acknowledge_publication(publication_id)
    }
}

impl PublicationPort for JobStore {
    fn root(&self) -> &Path {
        self.repository.root()
    }

    fn job_ids(&self) -> Result<Vec<String>, String> {
        Ok(self.repository.lock()?.keys().cloned().collect())
    }

    fn job_summary(&self, id: &str) -> Result<JobSummary, String> {
        self.repository
            .lock()?
            .get(id)
            .map(|job| job.summary.clone())
            .ok_or_else(|| "publication job disappeared".to_owned())
    }

    fn commit_publication_summary<R>(
        &self,
        id: &str,
        phase: &str,
        message: &str,
        mutate: impl FnOnce(&mut JobSummary) -> Result<R, String>,
    ) -> Result<R, String> {
        self.repository
            .commit_summary_change(id, Some(phase), Some(message), None, |_, next| {
                mutate(next)
            })
    }

    fn complete_failed_attempt(&self, id: &str, message: String) -> Result<(), String> {
        JobCleanup::complete_failed_attempt(self, id, message)
    }

    fn release_output_reservation(&self, id: &str) -> Result<(), String> {
        JobOutputPublication::new(self).release_output_reservation(id)
    }

    fn notify(&self) {
        self.repository.notify()
    }

    fn publication_sender(&self) -> &broadcast::Sender<DatasetPublication> {
        &self.publications
    }
}

impl OutputPublicationPort for JobStore {
    fn publication_definitions(&self) -> PublicationDefinitionAuthority {
        PublicationDefinitionAuthority::new(self.definition_registry)
    }

    fn configured_output_root(&self, id: &str) -> Option<&JobOutputRoot> {
        self.output_roots.get(id)
    }

    fn output_reservations(&self) -> Arc<Mutex<HashMap<PathBuf, String>>> {
        self.output_reservations.clone()
    }

    fn output_reservation_root(&self) -> &Path {
        self.output_reservation_root.as_ref()
    }

    fn active_job_ids(&self) -> Result<HashSet<String>, String> {
        Ok(self
            .repository
            .lock()?
            .iter()
            .filter(|(_, job)| !job.summary.state.terminal())
            .map(|(id, _)| id.clone())
            .collect())
    }

    fn notify_dataset_changed(&self, manifest: &JobManifest, root: &Path) -> Result<(), String> {
        for hook in self.dataset_change_hooks.get().cloned().unwrap_or_default() {
            hook(&manifest.input_dataset, root)?;
        }
        Ok(())
    }

    fn with_publication_job<R>(
        &self,
        id: &str,
        action: impl FnOnce(
            &JobManifest,
            &std::sync::atomic::AtomicBool,
            &mut JobSummary,
        ) -> Result<R, String>,
    ) -> Result<R, String> {
        let mut jobs = self.repository.lock()?;
        let job = jobs.get_mut(id).ok_or("job disappeared")?;
        action(&job.manifest, &job.cancel, &mut job.summary)
    }
}

impl CleanupPort for JobStore {
    fn root(&self) -> &Path {
        self.repository.root()
    }

    fn legacy_definitions(&self) -> LegacyDefinitionAuthority {
        LegacyDefinitionAuthority::new(self.definition_registry)
    }

    fn cleanup_definitions(&self) -> CleanupDefinitionAuthority {
        CleanupDefinitionAuthority::new(self.definition_registry)
    }

    fn lock_jobs(&self) -> Result<std::sync::MutexGuard<'_, HashMap<String, StoredJob>>, String> {
        self.repository.lock()
    }

    fn commit_summary_change<R>(
        &self,
        id: &str,
        phase: Option<&str>,
        message: Option<&str>,
        actor: Option<&str>,
        mutate: impl FnOnce(&StoredJob, &mut JobSummary) -> Result<R, String>,
    ) -> Result<R, String> {
        self.repository
            .commit_summary_change(id, phase, message, actor, mutate)
    }

    fn update(
        &self,
        id: &str,
        event: JobEvent,
        phase: &str,
        completed: u64,
        total: u64,
        message: &str,
    ) -> Result<(), String> {
        self.repository
            .update(id, event, phase, completed, total, message)
    }

    fn detail(&self, id: &str) -> Result<JobDetail, String> {
        self.repository.detail(id)
    }

    fn notify(&self) {
        self.repository.notify()
    }

    fn backend_for_handle(&self, handle: &BackendHandle) -> Result<Arc<dyn BatchBackend>, String> {
        self.backends.for_handle(handle)
    }

    fn backend_supports_pause(&self, manifest: &JobManifest) -> Result<bool, String> {
        Ok(!matches!(
            self.backends
                .resolve_execution(&manifest.backend, manifest.backend_version)?,
            JobExecutionBackend::Embedded(_)
        ))
    }

    fn notify_dataset_changed(&self, dataset: &DatasetId, root: &Path) -> Result<(), String> {
        let hooks = self.dataset_change_hooks.get().cloned().unwrap_or_default();
        for hook in hooks {
            hook(dataset, root)?;
        }
        Ok(())
    }

    fn schedule_cancellation(&self, id: String, handle: BackendHandle) {
        let store = self.clone();
        tokio::spawn(async move {
            JobRecovery::supervise_cancellation(&store, id, handle).await;
        });
    }

    fn persist_publication_intent(
        &self,
        id: &str,
        output: &ResolvedSeparateOutput,
    ) -> Result<DatasetPublication, String> {
        JobPublication::persist_publication_intent(self, id, output)
    }

    fn mark_publication_installed(
        &self,
        id: &str,
        publication: DatasetPublication,
    ) -> Result<DatasetPublication, String> {
        JobPublication::mark_publication_installed(self, id, publication)
    }

    fn mark_publication_ready(
        &self,
        id: &str,
        publication: DatasetPublication,
    ) -> Result<DatasetPublication, String> {
        JobPublication::mark_publication_ready(self, id, publication)
    }

    fn notify_publication(&self, publication: DatasetPublication) {
        JobPublication::notify_publication(self, publication)
    }

    fn output_root_for(&self, output: &ResolvedSeparateOutput) -> Result<&JobOutputRoot, String> {
        JobOutputPublication::new(self).output_root_for(output)
    }

    fn release_output_reservation(&self, id: &str) -> Result<(), String> {
        JobOutputPublication::new(self).release_output_reservation(id)
    }

    fn model_registry_root(&self) -> PathBuf {
        self.model_registry_root.as_ref().clone()
    }
}

impl RecoveryPort for JobStore {
    fn root(&self) -> &Path {
        self.repository.root()
    }

    fn profile(&self) -> JobResources {
        self.profile.clone()
    }

    fn install_recovery_dependencies(
        &self,
        validator: DatasetVersionValidator,
        hooks: Vec<DatasetChangeHook>,
    ) -> Result<(), String> {
        self.input_version_validator
            .set(validator)
            .map_err(|_| "job input validator was already installed".to_owned())?;
        self.dataset_change_hooks
            .set(hooks)
            .map_err(|_| "job dataset-change hooks were already installed".to_owned())
    }

    fn lock_jobs(&self) -> Result<std::sync::MutexGuard<'_, HashMap<String, StoredJob>>, String> {
        self.repository.lock()
    }

    fn detail(&self, id: &str) -> Result<JobDetail, String> {
        self.repository.detail(id)
    }

    fn notify(&self) {
        self.repository.notify()
    }

    fn backend_for_handle(&self, handle: &BackendHandle) -> Result<Arc<dyn BatchBackend>, String> {
        self.backends.for_handle(handle)
    }

    fn backend_is_embedded(&self, manifest: &JobManifest) -> bool {
        matches!(
            self.backends
                .resolve_execution(&manifest.backend, manifest.backend_version),
            Ok(JobExecutionBackend::Embedded(_))
        )
    }

    fn definition_is_registered(&self, id: &str) -> bool {
        self.definition_registry.descriptor(id).is_ok()
    }

    fn schedule_job_restart(&self, id: String, input: ResolvedJobInput) {
        let store = self.clone();
        tokio::spawn(async move { store.run_job(id, input).await });
    }

    fn output_reservation_root(&self) -> &Path {
        self.output_reservation_root.as_ref()
    }

    fn restore_output_reservation(&self, destination: PathBuf, id: String) -> Result<(), String> {
        create_durable_reservation(&self.output_reservation_root, &destination, &id)?;
        self.output_reservations
            .lock()
            .map_err(|_| "output reservation lock was poisoned".to_owned())?
            .insert(destination, id);
        Ok(())
    }

    fn release_batch_output_reservations(&self, ids: &[String]) -> Result<(), String> {
        JobOutputPublication::new(self).release_batch_output_reservations(ids)
    }

    fn output_root_for(&self, output: &ResolvedSeparateOutput) -> Result<&JobOutputRoot, String> {
        JobOutputPublication::new(self).output_root_for(output)
    }

    fn mark_publication_installed(
        &self,
        id: &str,
        publication: DatasetPublication,
    ) -> Result<DatasetPublication, String> {
        JobPublication::mark_publication_installed(self, id, publication)
    }

    fn mark_publication_ready(
        &self,
        id: &str,
        publication: DatasetPublication,
    ) -> Result<DatasetPublication, String> {
        JobPublication::mark_publication_ready(self, id, publication)
    }

    fn finalize_acknowledged_publication(&self, id: &str) -> Result<(), String> {
        JobPublication::finalize_acknowledged_publication(self, id)
    }

    fn cancel(&self, id: &str) -> Result<JobSummary, String> {
        JobCleanup::cancel(self, id)
    }

    fn resume_failed_cleanup(&self, id: &str) -> Result<(), String> {
        JobCleanup::resume_failed_cleanup(self, id)
    }

    fn complete_cancellation(&self, id: &str) -> Result<(), String> {
        JobCleanup::complete_cancellation(self, id)
    }

    fn finish_succeeded_from_result(&self, id: &str) -> Result<(), String> {
        JobOutputPublication::new(self).finish_succeeded_from_result(id)
    }

    fn record_batch_cancellation_dispatched(
        &self,
        batch_id: &str,
        child_id: &str,
    ) -> Result<(), String> {
        self.repository
            .record_batch_cancellation_dispatched(batch_id, child_id)
    }

    fn start_output_reservation_reaper(&self) {
        JobOutputPublication::new(self).start_output_reservation_reaper()
    }
}

impl JobStore {
    const MAX_ACTIVE_JOBS_PER_SUBMITTER: usize = 64;
    const MAX_ACTIVE_JOBS_GLOBAL: usize = 1024;

    pub(super) fn root(&self) -> &Path {
        self.repository.root()
    }

    pub(in super::super) async fn run_job(&self, id: String, input: ResolvedJobInput) {
        JobExecution::run_job(self, id, input).await
    }

    pub(in super::super) async fn run_embedded_inspection(
        &self,
        id: &str,
        input_root: &Path,
    ) -> Result<(), String> {
        JobExecution::run_embedded_inspection(self, id, input_root).await
    }

    pub(in super::super) async fn run_embedded_movie(
        &self,
        id: &str,
        input: &ResolvedJobInput,
    ) -> Result<(), String> {
        JobExecution::run_embedded_movie(self, id, input).await
    }

    #[cfg(feature = "job-convert")]
    pub(in super::super) async fn run_embedded_conversion(
        &self,
        id: &str,
        input: &ResolvedJobInput,
    ) -> Result<(), String> {
        JobExecution::run_embedded_conversion(self, id, input).await
    }

    pub fn recover(
        &self,
        validator: DatasetVersionValidator,
        dataset_change_hooks: Vec<DatasetChangeHook>,
    ) -> Result<(), String> {
        JobRecovery::recover(self, validator, dataset_change_hooks)
    }

    #[cfg(test)]
    pub(crate) fn recover_clear_intents(&self) -> Result<(), String> {
        JobRecovery::recover_clear_intents(self)
    }

    pub(crate) fn recover_incomplete_batch_admissions(&self) -> Result<(), String> {
        JobRecovery::recover_incomplete_batch_admissions(self)
    }

    /// Viewer/source reads participate in the same dataset lease graph as batch jobs. The owned
    /// guards are intentionally transferable into render jobs and HTTP bodies so publication
    /// cannot mutate an input while an admitted reader still consumes it.
    pub(crate) async fn acquire_dataset_reads(
        &self,
        datasets: impl IntoIterator<Item = DatasetId>,
    ) -> Result<Vec<DatasetLeaseGuard>, String> {
        self.dataset_leases.acquire_reads(datasets).await
    }
    pub const MAX_BATCH_JOBS: usize = 64;

    pub(super) fn open_with_registry(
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
            definition_registry,
            repository: JobRepository::new(
                RepositoryDefinitionAuthority::new(definition_registry),
                root,
                projection_revision,
                projection_events,
            ),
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
            backends,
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

    pub fn model_registry_root(&self) -> PathBuf {
        self.model_registry_root.as_ref().clone()
    }

    pub fn subscribe_projection(&self) -> broadcast::Receiver<JobProjectionEvent> {
        self.repository.subscribe_projection()
    }

    pub fn job_projection(&self) -> Result<JobProjectionEvent, String> {
        self.repository.job_projection()
    }

    pub(super) fn notify(&self) {
        self.repository.notify()
    }

    pub fn publish_dataset_change(&self, change: newvolim_protocol::DatasetChangeEvent) {
        self.repository.publish_dataset_change(change)
    }

    pub fn definitions(&self) -> Vec<JobDefinitionSummary> {
        self.definitions_cache
            .get_or_init(|| self.compute_definitions())
            .clone()
    }

    fn definition_runtime(&self) -> DefinitionRuntime<'_> {
        DefinitionRuntime {
            job_root: self.repository.root(),
            sam_checkpoint: self.sam_checkpoint.as_deref().map(PathBuf::as_path),
            sam2_small_checkpoint: self.sam2_small_checkpoint.as_deref().map(PathBuf::as_path),
            sam2_base_plus_checkpoint: self
                .sam2_base_plus_checkpoint
                .as_deref()
                .map(PathBuf::as_path),
            sam2_large_checkpoint: self.sam2_large_checkpoint.as_deref().map(PathBuf::as_path),
            sam1_checkpoint: self.sam1_checkpoint.as_deref().map(PathBuf::as_path),
            cellpose: self.cellpose.as_deref(),
            stardist: self.stardist.as_deref(),
            registration_executable: self
                .registration_executable
                .as_deref()
                .map(PathBuf::as_path),
            bead_executable: self.bead_executable.as_deref().map(PathBuf::as_path),
        }
    }

    pub(super) fn compute_definitions(&self) -> Vec<JobDefinitionSummary> {
        self.definition_registry
            .descriptors()
            .filter(|descriptor| self.definition_available(*descriptor))
            .map(|descriptor| {
                self.definition_registry.summary(
                    descriptor,
                    self.resources_for(descriptor),
                    self.artifact_for(descriptor).ok(),
                )
            })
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
            JobExecutionClass::Batch => self.backends.advertised().artifact(),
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
        self.definition_registry.model_artifacts(
            &self.definition_runtime(),
            descriptor.kind.id(),
            payload,
        )
    }

    /// Perform the durable store's validation and output admission checks without creating a
    /// job. Batch submission uses this for every child before it admits the first child.
    pub fn preflight_submission(
        &self,
        request: &JobSubmission,
        input_root: &Path,
    ) -> Result<(), String> {
        self.definition_registry.validate_payload(
            &request.definition_id,
            JobDefinitionVersion(
                self.definition_registry
                    .descriptor(&request.definition_id)?
                    .version,
            ),
            request.payload.clone(),
        )?;
        self.definitions()
            .into_iter()
            .find(|definition| definition.id == request.definition_id)
            .ok_or_else(|| format!("unknown job definition {}", request.definition_id))?;
        self.resolve_separate_output(
            self.definition_registry
                .descriptor(&request.definition_id)?,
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
        let descriptor = self
            .definition_registry
            .descriptor(&request.definition_id)?;
        let payload = self.definition_registry.validate_payload(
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
        if self.root().join(&id).exists() {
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
            backend_version: Some(
                self.backends
                    .resolve_execution(&backend, None)?
                    .identity()
                    .version,
            ),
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
        if let JobExecutionBackend::Batch(backend) = self
            .backends
            .resolve_execution(&manifest.backend, manifest.backend_version)?
        {
            backend.validate(&manifest)?;
        }
        let directory = self.root().join(&id);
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
            &self
                .definition_registry
                .owned_artifacts(&request.definition_id, &manifest)?,
        )?;
        commit_projection_transition(
            &self.root(),
            &summary,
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
                    true,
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
        let input = read_json::<ResolvedJobInput>(&self.root().join(id).join("launch/input.json"))?;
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
                    if let Ok(input) = read_json::<ResolvedJobInput>(
                        &self.root().join(id).join("launch/input.json"),
                    ) {
                        release_upload_lease(&input.input_root, id);
                    }
                    let _ = fs::remove_dir_all(self.root().join(id));
                    removed = true;
                    let _ = self.release_output_reservation(id);
                }
            }
        }
        if removed {
            let _ = sync_directory(&self.root());
        }
        self.notify();
    }

}
impl JobStore {
    pub(in super::super) fn cancel(&self, id: &str) -> Result<JobSummary, String> {
        JobCleanup::cancel(self, id)
    }

    pub fn pause(&self, id: &str) -> Result<JobSummary, String> {
        JobCleanup::pause(self, id)
    }

    pub fn resume(&self, id: &str) -> Result<JobSummary, String> {
        JobCleanup::resume(self, id)
    }

    pub fn approve_review(&self, id: &str) -> Result<JobSummary, String> {
        JobCleanup::approve_review(self, id)
    }

    pub fn review_label_staging(&self, id: &str) -> Result<(PathBuf, String), String> {
        JobCleanup::review_label_staging(self, id)
    }

    pub fn reject_review(&self, id: &str) -> Result<JobSummary, String> {
        JobCleanup::reject_review(self, id)
    }

    pub fn retry_cleanup(&self, id: &str) -> Result<JobSummary, String> {
        JobCleanup::retry_cleanup(self, id)
    }

    pub fn retry_request(
        &self,
        id: &str,
    ) -> Result<(JobSubmission, String, Vec<PinnedDatasetInput>), String> {
        JobCleanup::retry_request(self, id)
    }

    pub(in crate::jobs::store) fn completed_details_for_clear(
        &self,
    ) -> Result<Vec<JobDetail>, String> {
        JobCleanup::completed_details_for_clear(self)
    }

    pub(in crate::jobs::store) fn prepare_clear(
        &self,
        expected: &[JobDetail],
    ) -> Result<String, String> {
        JobCleanup::prepare_clear(self, expected)
    }

    pub(in crate::jobs::store) fn abort_prepared_clear(
        &self,
        clear_id: &str,
    ) -> Result<(), String> {
        JobCleanup::abort_prepared_clear(self, clear_id)
    }

    pub(in crate::jobs::store) fn commit_prepared_clear(
        &self,
        clear_id: &str,
        expected: &[JobDetail],
    ) -> Result<(String, Vec<JobDetail>, Vec<PathBuf>), String> {
        JobCleanup::commit_prepared_clear(self, clear_id, expected)
    }

    pub(in crate::jobs::store) fn prepared_clear_intents(
        &self,
    ) -> Result<Vec<(String, Vec<String>)>, String> {
        JobCleanup::prepared_clear_intents(self)
    }

    #[cfg(test)]
    pub(crate) fn install_prepared_clear_fixture(
        &self,
        clear_id: &str,
        job_ids: Vec<String>,
    ) -> Result<(), String> {
        JobCleanup::install_prepared_clear_fixture(self, clear_id, job_ids)
    }

    pub(in crate::jobs::store) fn resume_prepared_clear(
        &self,
        clear_id: &str,
    ) -> Result<(String, Vec<JobDetail>, Vec<PathBuf>), String> {
        JobCleanup::resume_prepared_clear(self, clear_id)
    }

    pub(in crate::jobs::store) fn finish_clear(
        &self,
        clear_id: &str,
        retired: &[PathBuf],
    ) -> Result<(), String> {
        JobCleanup::finish_clear(self, clear_id, retired)
    }

    pub(in super::super) fn complete_failed_attempt(
        &self,
        id: &str,
        message: String,
    ) -> Result<(), String> {
        JobCleanup::complete_failed_attempt(self, id, message)
    }

    pub fn publication_coordinator(&self) -> JobPublicationCoordinator {
        JobPublicationCoordinator::new(self.clone())
    }

    pub(in crate::jobs::store) fn subscribe_publications(
        &self,
    ) -> broadcast::Receiver<DatasetPublication> {
        JobPublication::subscribe_publications(self)
    }

    pub(in crate::jobs::store) fn pending_publications(&self) -> Vec<DatasetPublication> {
        JobPublication::pending_publications(self)
    }

    pub(in crate::jobs::store) fn acknowledge_publication(&self, id: &str) -> Result<(), String> {
        JobPublication::acknowledge_publication(self, id)
    }

    #[cfg(test)]
    pub(super) fn persist_publication_intent(
        &self,
        id: &str,
        output: &ResolvedSeparateOutput,
    ) -> Result<DatasetPublication, String> {
        JobPublication::persist_publication_intent(self, id, output)
    }

    #[cfg(test)]
    pub(super) fn mark_publication_installed(
        &self,
        id: &str,
        publication: DatasetPublication,
    ) -> Result<DatasetPublication, String> {
        JobPublication::mark_publication_installed(self, id, publication)
    }

    #[cfg(test)]
    pub(super) fn mark_publication_ready(
        &self,
        id: &str,
        publication: DatasetPublication,
    ) -> Result<DatasetPublication, String> {
        JobPublication::mark_publication_ready(self, id, publication)
    }

    #[cfg(test)]
    pub(super) fn notify_publication(&self, publication: DatasetPublication) {
        JobPublication::notify_publication(self, publication)
    }

    pub(in crate::jobs::store) fn resolve_separate_output(
        &self,
        descriptor: JobDefinitionDescriptor,
        target: &JobOutputTarget,
        job_id: &str,
        input_root: &Path,
    ) -> Result<Option<ResolvedSeparateOutput>, String> {
        JobOutputPublication::new(self)
            .resolve_separate_output(descriptor, target, job_id, input_root)
    }

    pub(in crate::jobs::store) fn reserve_output(
        &self,
        job_id: &str,
        output: Option<&ResolvedSeparateOutput>,
    ) -> Result<OutputReservationGuard, String> {
        JobOutputPublication::new(self).reserve_output(job_id, output)
    }

    pub fn reserve_batch_outputs(
        &self,
        children: &[(String, JobSubmission, PathBuf)],
    ) -> Result<(), String> {
        JobOutputPublication::new(self).reserve_batch_outputs(children)
    }

    pub fn release_batch_output_reservations(&self, ids: &[String]) -> Result<(), String> {
        JobOutputPublication::new(self).release_batch_output_reservations(ids)
    }

    pub(in crate::jobs::store) fn release_output_reservation(
        &self,
        id: &str,
    ) -> Result<(), String> {
        JobOutputPublication::new(self).release_output_reservation(id)
    }

    #[cfg(test)]
    pub fn reap_stale_output_reservations(&self) -> Result<usize, String> {
        JobOutputPublication::new(self).reap_stale_output_reservations()
    }

    #[cfg(test)]
    pub(in crate::jobs::store) fn output_root_for(
        &self,
        output: &ResolvedSeparateOutput,
    ) -> Result<&JobOutputRoot, String> {
        JobOutputPublication::new(self).output_root_for(output)
    }

    #[cfg(test)]
    pub(in super::super) fn finish_succeeded_from_result(&self, id: &str) -> Result<(), String> {
        JobOutputPublication::new(self).finish_succeeded_from_result(id)
    }

    #[cfg(test)]
    pub(in crate::jobs::store) fn rollback_installed_publication(
        &self,
        id: &str,
        output: &ResolvedSeparateOutput,
    ) -> Result<(), String> {
        JobOutputPublication::new(self).rollback_installed_publication(id, output)
    }

    pub fn coordinator(&self) -> JobCoordinator {
        JobCoordinator::new(self.clone())
    }
    pub fn create_launch_draft(
        &self,
        owner: &str,
        request: CreateJobLaunchDraftRequest,
        compatibility: JobCompatibilityResult,
    ) -> Result<JobLaunchDraft, String> {
        self.repository
            .create_launch_draft(owner, request, compatibility)
    }
    pub fn launch_draft(&self, owner: &str, id: &str) -> Result<JobLaunchDraft, String> {
        self.repository.launch_draft(owner, id)
    }
    pub fn patch_launch_draft(
        &self,
        owner: &str,
        id: &str,
        patch: PatchJobLaunchDraftRequest,
        compatibility: JobCompatibilityResult,
    ) -> Result<JobLaunchDraft, String> {
        self.repository
            .patch_launch_draft(owner, id, patch, compatibility)
    }
    pub fn delete_launch_draft(&self, owner: &str, id: &str) -> Result<(), String> {
        self.repository.delete_launch_draft(owner, id)
    }
    pub fn mark_launch_draft_submitted(
        &self,
        owner: &str,
        id: &str,
        revision: u64,
        batch_id: JobBatchId,
    ) -> Result<(), String> {
        self.repository
            .mark_launch_draft_submitted(owner, id, revision, batch_id)
    }
    #[cfg(test)]
    pub fn save_batch(
        &self,
        owner: &str,
        definition_id: &str,
        definition_version: u32,
        mode: JobBatchMode,
        children: Vec<(String, Option<String>)>,
    ) -> Result<JobBatchSubmissionResult, String> {
        self.repository
            .save_batch(owner, definition_id, definition_version, mode, children)
    }
    pub fn begin_batch_admission(
        &self,
        owner: &str,
        definition_id: &str,
        definition_version: u32,
        mode: JobBatchMode,
        children: Vec<(String, Option<String>)>,
    ) -> Result<JobBatchSubmissionResult, String> {
        self.repository.begin_batch_admission(
            owner,
            definition_id,
            definition_version,
            mode,
            children,
        )
    }
    pub fn commit_batch_admission(
        &self,
        owner: &str,
        batch_id: &str,
    ) -> Result<JobBatchSubmissionResult, String> {
        self.repository.commit_batch_admission(owner, batch_id)
    }
    pub(in super::super) fn prepare_batch_cancellation(
        &self,
        owner: &str,
        id: &str,
    ) -> Result<Vec<String>, String> {
        self.repository.prepare_batch_cancellation(owner, id)
    }
    #[cfg(test)]
    pub(in super::super) fn record_batch_cancellation_dispatched(
        &self,
        id: &str,
        child_id: &str,
    ) -> Result<(), String> {
        self.repository
            .record_batch_cancellation_dispatched(id, child_id)
    }
    pub fn discard_batch(&self, owner: &str, id: &str) -> Result<(), String> {
        self.repository.discard_batch(owner, id)
    }
    #[cfg(test)]
    pub fn batch_cancellation_remaining(&self, id: &str) -> Result<Option<Vec<String>>, String> {
        Ok(self
            .repository
            .read_batch(id)?
            .cancellation
            .map(|state| state.remaining_job_ids))
    }
    pub fn batch_summary(&self, owner: &str, id: &str) -> Result<JobBatchSummary, String> {
        self.repository.batch_summary(owner, id)
    }
    pub fn list(&self) -> Result<Vec<JobSummary>, String> {
        self.repository.list()
    }
    pub fn active_job_ids(&self) -> Result<HashSet<String>, String> {
        self.repository.active_job_ids()
    }
    pub(in crate::jobs::store) fn lock(
        &self,
    ) -> Result<std::sync::MutexGuard<'_, HashMap<String, StoredJob>>, String> {
        self.repository.lock()
    }
    pub fn detail(&self, id: &str) -> Result<JobDetail, String> {
        self.repository.detail(id)
    }
    pub fn progress(&self, id: &str) -> Result<Option<JobRunProgress>, String> {
        self.repository.progress(id)
    }
    pub fn events(&self, id: &str, since: u64, limit: usize) -> Result<JobEventPage, String> {
        self.repository.events(id, since, limit)
    }
    pub fn log(
        &self,
        id: &str,
        stream: &str,
        offset: u64,
        limit: usize,
    ) -> Result<JobLogSlice, String> {
        self.repository.log(id, stream, offset, limit)
    }
    pub fn artifact_path(&self, id: &str, name: &str) -> Result<PathBuf, String> {
        self.repository.artifact_path(id, name)
    }
    pub(super) fn commit_summary_change<R>(
        &self,
        id: &str,
        phase: Option<&str>,
        message: Option<&str>,
        actor: Option<&str>,
        mutate: impl FnOnce(&StoredJob, &mut JobSummary) -> Result<R, String>,
    ) -> Result<R, String> {
        self.repository
            .commit_summary_change(id, phase, message, actor, mutate)
    }
    #[cfg(test)]
    pub(in super::super) fn update(
        &self,
        id: &str,
        event: JobEvent,
        phase: &str,
        completed: u64,
        total: u64,
        message: &str,
    ) -> Result<(), String> {
        self.repository
            .update(id, event, phase, completed, total, message)
    }
    #[cfg(test)]
    pub(in super::super) fn update_progress(
        &self,
        id: &str,
        phase: &str,
        completed: u64,
        total: u64,
        message: &str,
    ) -> Result<(), String> {
        self.repository
            .update_progress(id, phase, completed, total, message)
    }
}
