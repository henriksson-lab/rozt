use crate::batch_backend::{BatchBackend, JobExecutionBackend};
use crate::jobs::store::owner::JobStore;
use crate::jobs::{
    admission::leases::DatasetLeaseGuard,
    cleanup::service::JobCleanup,
    definitions::model::{EmbeddedExecutionFuture, EmbeddedExecutionPort},
    execution::service::{ExecutionDefinitionAuthority, ExecutionJob, ExecutionPort, JobExecution},
    publication::output::JobOutputPublication,
    repository::domain::{JobOutputRoot, ResolvedJobInput},
};
use rozt_protocol::{JobEvent, JobManifest, JobProgress, JobResources, PinnedDatasetInput};
use std::{
    ffi::OsString,
    path::Path,
    sync::{atomic::Ordering, Arc},
};
use tokio::sync::OwnedSemaphorePermit;

impl EmbeddedExecutionPort for JobStore {
    fn run_embedded_inspection<'a>(
        &'a self,
        id: &'a str,
        input_root: &'a Path,
    ) -> EmbeddedExecutionFuture<'a> {
        Box::pin(JobExecution::run_embedded_inspection(self, id, input_root))
    }

    fn run_embedded_movie<'a>(
        &'a self,
        id: &'a str,
        input: &'a ResolvedJobInput,
    ) -> EmbeddedExecutionFuture<'a> {
        Box::pin(JobExecution::run_embedded_movie(self, id, input))
    }

    #[cfg(feature = "job-convert")]
    fn run_embedded_conversion<'a>(
        &'a self,
        id: &'a str,
        input: &'a ResolvedJobInput,
    ) -> EmbeddedExecutionFuture<'a> {
        Box::pin(JobExecution::run_embedded_conversion(self, id, input))
    }
}

impl ExecutionPort for JobStore {
    fn refresh_work(&self, id: &str) {
        // Missing or malformed optional telemetry must not fail the job.
        let _ = self.repository.refresh_work(id);
    }

    fn root(&self) -> &Path {
        self.repository.root()
    }

    fn execution_definitions(&self) -> ExecutionDefinitionAuthority {
        ExecutionDefinitionAuthority::new(self.definitions.registry)
    }

    fn scientific_sessions(
        &self,
    ) -> Result<crate::session_store::ScientificSessionProvider, String> {
        self.execution
            .scientific_sessions
            .get()
            .cloned()
            .ok_or_else(|| "job scientific session provider is not configured".to_owned())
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
        self.admission_resources.dataset_leases.acquire(inputs)
    }

    fn validate_input(&self, input: &PinnedDatasetInput) -> Result<(), String> {
        let validator = self
            .publication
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
        self.execution
            .backends
            .resolve_execution(&manifest.backend, manifest.backend_version)
    }

    fn execute_embedded<'a>(
        &'a self,
        definition: &'a str,
        id: &'a str,
        input: &'a ResolvedJobInput,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + 'a>> {
        match self.definitions.registry.embedded_execution(definition) {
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
        let slots = self.execution.local_slots.clone();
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
        self.execution
            .backends
            .require(&manifest.backend, manifest.backend_version)
    }

    fn append_environment(
        &self,
        manifest: &JobManifest,
        input: &ResolvedJobInput,
        environment: &mut Vec<(OsString, OsString)>,
    ) -> Result<(), String> {
        if let Some(checkpoint) = &self.definitions.sam_checkpoint {
            environment.push((
                "ROZT_SAM_CHECKPOINT".into(),
                checkpoint.as_ref().as_os_str().to_owned(),
            ));
        }
        for (name, checkpoint) in [
            (
                "ROZT_SAM2_SMALL_CHECKPOINT",
                &self.definitions.sam2_small_checkpoint,
            ),
            (
                "ROZT_SAM2_BASE_PLUS_CHECKPOINT",
                &self.definitions.sam2_base_plus_checkpoint,
            ),
            (
                "ROZT_SAM2_LARGE_CHECKPOINT",
                &self.definitions.sam2_large_checkpoint,
            ),
        ] {
            if let Some(checkpoint) = checkpoint {
                environment.push((name.into(), checkpoint.as_ref().as_os_str().to_owned()));
            }
        }
        if let Some(checkpoint) = &self.definitions.sam1_checkpoint {
            environment.push((
                "ROZT_SAM1_CHECKPOINT".into(),
                checkpoint.as_ref().as_os_str().to_owned(),
            ));
        }
        environment.push((
            "ROZT_MODEL_REGISTRY".into(),
            self.definitions.model_registry_root.as_os_str().to_owned(),
        ));
        self.definitions.registry.append_environment(
            &self.definition_runtime(),
            manifest,
            input,
            environment,
        )
    }

    fn configured_output_root(&self, id: &str) -> Option<&JobOutputRoot> {
        self.publication.output_roots.get(id)
    }
}
