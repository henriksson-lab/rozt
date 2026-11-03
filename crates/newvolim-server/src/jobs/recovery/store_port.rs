use crate::batch_backend::{BackendHandle, BatchBackend, JobExecutionBackend};
use crate::jobs::store::owner::JobStore;
use crate::jobs::{
    cleanup::service::JobCleanup,
    execution::service::JobExecution,
    publication::{embedded::JobPublication, output::JobOutputPublication},
    recovery::port::RecoveryPort,
    repository::{
        domain::{
            DatasetChangeHook, DatasetPublication, DatasetVersionValidator, JobOutputRoot,
            ResolvedJobInput, ResolvedSeparateOutput,
        },
        output_reservation::create_durable_reservation,
        records::StoredJob,
    },
};
use newvolim_protocol::{JobDetail, JobManifest, JobResources, JobSummary};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};

impl RecoveryPort for JobStore {
    fn root(&self) -> &Path {
        self.repository.root()
    }

    fn profile(&self) -> JobResources {
        self.execution.profile.clone()
    }

    fn install_recovery_dependencies(
        &self,
        validator: DatasetVersionValidator,
        hooks: Vec<DatasetChangeHook>,
    ) -> Result<(), String> {
        self.publication
            .input_version_validator
            .set(validator)
            .map_err(|_| "job input validator was already installed".to_owned())?;
        self.publication
            .dataset_change_hooks
            .set(hooks)
            .map_err(|_| "job dataset-change hooks were already installed".to_owned())
    }

    fn lock_jobs(&self) -> Result<std::sync::MutexGuard<'_, HashMap<String, StoredJob>>, String> {
        self.repository.lock()
    }

    fn lock_batch_admission(&self) -> Result<std::fs::File, String> {
        self.repository.durable_launch_state_lock()
    }

    fn detail(&self, id: &str) -> Result<JobDetail, String> {
        self.repository.detail(id)
    }

    fn notify(&self) -> Result<(), String> {
        self.repository.notify().map_err(|error| error.to_string())
    }

    fn backend_for_handle(&self, handle: &BackendHandle) -> Result<Arc<dyn BatchBackend>, String> {
        self.execution.backends.for_handle(handle)
    }

    fn backend_is_embedded(&self, manifest: &JobManifest) -> bool {
        matches!(
            self.execution
                .backends
                .resolve_execution(&manifest.backend, manifest.backend_version),
            Ok(JobExecutionBackend::Embedded(_))
        )
    }

    fn definition_is_registered(&self, id: &str) -> bool {
        self.definitions.registry.descriptor(id).is_ok()
    }

    fn schedule_job_restart(&self, id: String, input: ResolvedJobInput) {
        let store = self.clone();
        tokio::spawn(async move { JobExecution::run_job(&store, id, input).await });
    }

    fn output_reservation_root(&self) -> &Path {
        self.publication.output_reservation_root.as_ref()
    }

    fn restore_output_reservation(&self, destination: PathBuf, id: String) -> Result<(), String> {
        create_durable_reservation(&self.publication.output_reservation_root, &destination, &id)?;
        self.publication
            .output_reservations
            .lock()
            .map_err(|_| "output reservation lock was poisoned".to_owned())?
            .insert(destination, id);
        Ok(())
    }

    fn release_batch_output_reservations(&self, ids: &[String]) -> Result<(), String> {
        JobOutputPublication::new(self).release_batch_output_reservations(ids)
    }

    fn release_batch_capacity(&self, ids: &[String]) -> Result<(), String> {
        let mut claims = self
            .admission_resources
            .batch_capacity_claims
            .lock()
            .map_err(|_| "batch capacity claim lock was poisoned".to_owned())?;
        for id in ids {
            claims.remove(id);
        }
        Ok(())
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
