use crate::batch_backend::{BackendHandle, BatchBackend, JobExecutionBackend};
use crate::jobs::store::owner::JobStore;
use crate::jobs::{
    cleanup::{
        port::{CleanupDefinitionAuthority, CleanupPort},
        service::JobCleanup,
    },
    publication::{embedded::JobPublication, output::JobOutputPublication},
    recovery::service::JobRecovery,
    repository::{
        domain::{DatasetPublication, JobOutputRoot, ResolvedSeparateOutput},
        legacy_result::LegacyDefinitionAuthority,
        records::StoredJob,
    },
};
use newvolim_protocol::{DatasetId, JobDetail, JobEvent, JobManifest, JobSummary};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Clone)]
pub(crate) struct CleanupApplicationPort {
    store: JobStore,
}

impl CleanupApplicationPort {
    pub(crate) fn new(store: JobStore) -> Self {
        Self { store }
    }

    pub(crate) fn cancel(&self, id: &str) -> Result<JobSummary, String> {
        JobCleanup::cancel(&self.store, id)
    }

    pub(crate) fn pause(&self, id: &str) -> Result<JobSummary, String> {
        JobCleanup::pause(&self.store, id)
    }

    pub(crate) fn resume(&self, id: &str) -> Result<JobSummary, String> {
        JobCleanup::resume(&self.store, id)
    }

    pub(crate) fn approve_review(&self, id: &str) -> Result<JobSummary, String> {
        JobCleanup::approve_review(&self.store, id)
    }

    pub(crate) fn review_label_staging(&self, id: &str) -> Result<(PathBuf, String), String> {
        JobCleanup::review_label_staging(&self.store, id)
    }

    pub(crate) fn reject_review(&self, id: &str) -> Result<JobSummary, String> {
        JobCleanup::reject_review(&self.store, id)
    }

    pub(crate) fn retry_cleanup(&self, id: &str) -> Result<JobSummary, String> {
        JobCleanup::retry_cleanup(&self.store, id)
    }

    pub(crate) fn complete_failed_attempt(&self, id: &str, message: String) -> Result<(), String> {
        JobCleanup::complete_failed_attempt(&self.store, id, message)
    }

    pub(crate) fn retry_request(
        &self,
        id: &str,
    ) -> Result<
        (
            newvolim_protocol::JobSubmission,
            String,
            Vec<newvolim_protocol::PinnedDatasetInput>,
        ),
        String,
    > {
        JobCleanup::retry_request(&self.store, id)
    }

    pub(crate) fn completed_details_for_clear(&self) -> Result<Vec<JobDetail>, String> {
        JobCleanup::completed_details_for_clear(&self.store)
    }

    pub(crate) fn prepare_clear(&self, expected: &[JobDetail]) -> Result<String, String> {
        JobCleanup::prepare_clear(&self.store, expected)
    }

    pub(crate) fn abort_prepared_clear(&self, clear_id: &str) -> Result<(), String> {
        JobCleanup::abort_prepared_clear(&self.store, clear_id)
    }

    pub(crate) fn commit_prepared_clear(
        &self,
        clear_id: &str,
        expected: &[JobDetail],
    ) -> Result<(String, Vec<JobDetail>, Vec<PathBuf>), String> {
        JobCleanup::commit_prepared_clear(&self.store, clear_id, expected)
    }

    pub(crate) fn prepared_clear_intents(&self) -> Result<Vec<(String, Vec<String>)>, String> {
        JobCleanup::prepared_clear_intents(&self.store)
    }

    #[cfg(test)]
    pub(crate) fn install_prepared_clear_fixture(
        &self,
        clear_id: &str,
        job_ids: Vec<String>,
    ) -> Result<(), String> {
        JobCleanup::install_prepared_clear_fixture(&self.store, clear_id, job_ids)
    }

    pub(crate) fn resume_prepared_clear(
        &self,
        clear_id: &str,
    ) -> Result<(String, Vec<JobDetail>, Vec<PathBuf>), String> {
        JobCleanup::resume_prepared_clear(&self.store, clear_id)
    }

    pub(crate) fn finish_clear(&self, clear_id: &str, retired: &[PathBuf]) -> Result<(), String> {
        JobCleanup::finish_clear(&self.store, clear_id, retired)
    }
}

impl CleanupPort for JobStore {
    fn root(&self) -> &Path {
        self.repository.root()
    }

    fn legacy_definitions(&self) -> LegacyDefinitionAuthority {
        LegacyDefinitionAuthority::new(self.definitions.registry)
    }

    fn cleanup_definitions(&self) -> CleanupDefinitionAuthority {
        CleanupDefinitionAuthority::new(self.definitions.registry)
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

    fn notify(&self) -> Result<(), String> {
        self.repository.notify().map_err(|error| error.to_string())
    }

    fn backend_for_handle(&self, handle: &BackendHandle) -> Result<Arc<dyn BatchBackend>, String> {
        self.execution.backends.for_handle(handle)
    }

    fn backend_supports_pause(&self, manifest: &JobManifest) -> Result<bool, String> {
        Ok(!matches!(
            self.execution
                .backends
                .resolve_execution(&manifest.backend, manifest.backend_version)?,
            JobExecutionBackend::Embedded(_)
        ))
    }

    fn notify_dataset_changed(&self, dataset: &DatasetId, root: &Path) -> Result<(), String> {
        let hooks = self
            .publication
            .dataset_change_hooks
            .get()
            .cloned()
            .unwrap_or_default();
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
        self.definitions.model_registry_root.as_ref().clone()
    }
}
