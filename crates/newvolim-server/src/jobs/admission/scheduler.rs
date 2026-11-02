use crate::batch_backend::JobExecutionBackend;
use crate::jobs::admission::store_port::AdmissionStorePort;
use crate::jobs::repository::{
    domain::ResolvedJobInput,
    lifecycle::commit_projection_transition,
    monitor::JobMonitor,
    persistence::{now_ms, read_json, sync_directory, validate_store_id, write_json_atomic},
    policy::MANIFEST_SCHEMA_VERSION,
    records::StoredJob,
    upload_lease::{acquire_upload_lease, release_upload_lease},
};
use crate::jobs::store::owner::JobStore;
use newvolim_protocol::{
    BuiltinJobDefinition, JobDefinitionVersion, JobEvent, JobLifecycleState, JobManifest,
    JobProgress, JobStateMachine, JobSubmission, JobSummary, PinnedDatasetInput,
    PinnedDatasetLocator,
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};
use uuid::Uuid;

#[derive(Clone)]
pub(crate) struct JobAdmissionScheduler {
    port: AdmissionStorePort,
}

impl JobAdmissionScheduler {
    pub(crate) const MAX_BATCH_JOBS: usize = 64;
    const MAX_ACTIVE_JOBS_PER_SUBMITTER: usize = 64;
    const MAX_ACTIVE_JOBS_GLOBAL: usize = 1024;

    pub(crate) fn new(port: AdmissionStorePort) -> Self {
        Self { port }
    }

    pub(crate) fn from_store(store: JobStore) -> Self {
        Self::new(AdmissionStorePort::new(store))
    }

    /// Perform the durable store's validation and output admission checks without creating a
    /// job. Batch submission uses this for every child before it admits the first child.
    pub fn preflight_submission(
        &self,
        request: &JobSubmission,
        input_root: &Path,
    ) -> Result<(), String> {
        self.port.registry().validate_payload(
            &request.definition_id,
            JobDefinitionVersion(
                self.port
                    .registry()
                    .descriptor(&request.definition_id)?
                    .version,
            ),
            request.payload.clone(),
        )?;
        self.port
            .definitions()
            .into_iter()
            .find(|definition| definition.id == request.definition_id)
            .ok_or_else(|| format!("unknown job definition {}", request.definition_id))?;
        self.port.application().resolve_separate_output(
            self.port.registry().descriptor(&request.definition_id)?,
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
        movie_annotations: Option<Vec<crate::annotation_store::layer::AnnotationLayer>>,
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
        movie_annotations: Option<Vec<crate::annotation_store::layer::AnnotationLayer>>,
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
        movie_annotations: Option<Vec<crate::annotation_store::layer::AnnotationLayer>>,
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
    pub(crate) fn submit_internal(
        &self,
        request: JobSubmission,
        input_root: PathBuf,
        feature_root: PathBuf,
        additional_input_roots: Vec<PathBuf>,
        additional_inputs: Vec<PinnedDatasetInput>,
        movie_annotations: Option<Vec<crate::annotation_store::layer::AnnotationLayer>>,
        submitter: String,
        retry_of: Option<String>,
        launch: bool,
        reserved_job_id: Option<String>,
    ) -> Result<JobSummary, String> {
        let _admission = self
            .port
            .admission_lock()
            .lock()
            .map_err(|_| "job admission lock was poisoned".to_owned())?;
        if let Some(id) = reserved_job_id.as_deref() {
            let claimed = self
                .port
                .capacity_claims()
                .lock()
                .map_err(|_| "batch capacity claim lock was poisoned".to_owned())?
                .remove(id);
            if claimed.as_deref() != Some(submitter.as_str()) {
                return Err("batch child has no matching capacity claim".into());
            }
        } else {
            self.admit_job_capacity(&submitter)?;
        }
        let descriptor = self.port.registry().descriptor(&request.definition_id)?;
        let payload = self.port.registry().validate_payload(
            &request.definition_id,
            JobDefinitionVersion(descriptor.version),
            request.payload,
        )?;
        let definition = self
            .port
            .definitions()
            .into_iter()
            .find(|definition| definition.id == request.definition_id)
            .ok_or_else(|| format!("unknown job definition {}", request.definition_id))?;
        let monitor_definition = definition.id.clone();
        let id = reserved_job_id.unwrap_or_else(|| Uuid::new_v4().to_string());
        if self.port.repository().root().join(&id).exists() {
            return Err(format!("job {id} already exists"));
        }
        let additional_input_locations = additional_input_roots.clone();
        let resolved_input = ResolvedJobInput {
            input_root: input_root.clone(),
            feature_root,
            additional_input_roots,
            movie_annotations,
            separate_output: self.port.application().resolve_separate_output(
                descriptor,
                &request.output,
                &id,
                &input_root,
            )?,
        };
        let output_reservation = self
            .port
            .application()
            .reserve_output(&id, resolved_input.separate_output.as_ref())?;
        let upload_lease = (descriptor.kind == BuiltinJobDefinition::ConvertOmeZarr)
            .then(|| acquire_upload_lease(&input_root, &id))
            .transpose()?;
        let submitted_at_ms = now_ms();
        let resources = self.port.resources_for(descriptor);
        let backend = resources.backend.clone();
        let artifact = self.port.artifact_for(descriptor)?;
        let implementation_artifact = self
            .port
            .implementation_artifact_for_definition(descriptor)?;
        let (model_artifact, weights_artifact) = self
            .port
            .model_artifacts_for_definition(descriptor, &payload)?;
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
                self.port
                    .backends()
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
            .port
            .backends()
            .resolve_execution(&manifest.backend, manifest.backend_version)?
        {
            backend.validate(&manifest)?;
        }
        let directory = self.port.repository().root().join(&id);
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
                .port
                .registry()
                .owned_artifacts(&request.definition_id, &manifest)?,
        )?;
        commit_projection_transition(
            &self.port.repository().root(),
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
        self.port.repository().lock()?.insert(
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
            self.port.spawn_run(id, resolved_input);
        }
        self.port.repository().notify();
        Ok(summary)
    }

    /// Bound the number of accepted/running tasks before any output reservation, upload lease or
    /// task is created. This turns task count into an admitted resource rather than relying on the
    /// executor to absorb an unbounded queue of semaphore waiters.
    fn admit_job_capacity(&self, submitter: &str) -> Result<(), String> {
        let jobs = self.port.repository().lock()?;
        let active = jobs
            .values()
            .filter(|job| !job.summary.state.terminal())
            .collect::<Vec<_>>();
        let claims = self
            .port
            .capacity_claims()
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
            .port
            .admission_lock()
            .lock()
            .map_err(|_| "job admission lock was poisoned".to_owned())?;
        let jobs = self.port.repository().lock()?;
        let active_global = jobs
            .values()
            .filter(|job| !job.summary.state.terminal())
            .count();
        let active_owner = jobs
            .values()
            .filter(|job| !job.summary.state.terminal() && job.summary.submitter == submitter)
            .count();
        let mut claims = self
            .port
            .capacity_claims()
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
        if let Ok(mut claims) = self.port.capacity_claims().lock() {
            for id in ids {
                claims.remove(id);
            }
        }
    }

    pub fn launch_deferred(&self, id: &str) -> Result<(), String> {
        let input = read_json::<ResolvedJobInput>(
            &self
                .port
                .repository()
                .root()
                .join(id)
                .join("launch/input.json"),
        )?;
        // Claim launch durably before creating a task. Repeated launch requests observe Starting
        // and are idempotent; no second runner can later clean artifacts owned by the first.
        let claimed = self.port.repository().commit_summary_change(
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
        let id = id.to_owned();
        self.port.spawn_run(id, input);
        Ok(())
    }

    /// Reconcile every child after the batch commit point. Launch failure belongs to the durable
    /// child state; it must never be reflected to the caller as if batch admission had rolled back.
    pub fn dispatch_committed_batch(&self, ids: &[String]) {
        for id in ids {
            if let Err(message) = self.launch_deferred(id) {
                let _ = self.port.application().complete_failed_attempt(
                    id,
                    format!("committed batch child could not be launched: {message}"),
                );
            }
        }
    }

    pub fn discard_deferred(&self, ids: &[String]) {
        let mut removed = false;
        if let Ok(mut jobs) = self.port.repository().lock() {
            for id in ids {
                if jobs
                    .get(id)
                    .is_some_and(|job| job.summary.state == JobLifecycleState::Accepted)
                {
                    jobs.remove(id);
                    if let Ok(input) = read_json::<ResolvedJobInput>(
                        &self
                            .port
                            .repository()
                            .root()
                            .join(id)
                            .join("launch/input.json"),
                    ) {
                        release_upload_lease(&input.input_root, id);
                    }
                    let _ = fs::remove_dir_all(self.port.repository().root().join(id));
                    removed = true;
                    let _ = self.port.application().release_output_reservation(id);
                }
            }
        }
        if removed {
            let _ = sync_directory(&self.port.repository().root());
        }
        self.port.repository().notify();
    }
}
