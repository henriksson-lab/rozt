#[cfg(test)]
use crate::jobs::repository::domain::JobOutputRoot;
use crate::jobs::store::owner::JobStore;
use crate::jobs::{
    cleanup::store_port::CleanupApplicationPort,
    coordinator::JobCoordinator,
    definitions::model::JobDefinitionDescriptor,
    publication::store_port::{JobOutputStorePort, JobPublicationCoordinator},
    repository::{
        domain::{DatasetPublication, ResolvedSeparateOutput},
        output_reservation::OutputReservationGuard,
        records::StoredJob,
    },
};
#[cfg(test)]
use newvolim_protocol::JobEvent;
use newvolim_protocol::{
    JobDetail, JobEventPage, JobLogSlice, JobOutputTarget, JobRunProgress, JobSubmission,
    JobSummary, PinnedDatasetInput,
};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};
use tokio::sync::broadcast;

#[derive(Clone)]
pub(crate) struct JobApplicationStore {
    repository: crate::jobs::repository::owner::JobRepository,
    cleanup: CleanupApplicationPort,
    output: JobOutputStorePort,
    publications: JobPublicationCoordinator,
    coordinator: JobCoordinator,
}

impl JobApplicationStore {
    pub(crate) fn new(store: JobStore) -> Self {
        Self {
            repository: store.repository.clone(),
            cleanup: CleanupApplicationPort::new(store.clone()),
            output: JobOutputStorePort::new(store.clone()),
            publications: JobPublicationCoordinator::new(store.clone()),
            coordinator: JobCoordinator::new(store),
        }
    }

    pub(in super::super) fn cancel(&self, id: &str) -> Result<JobSummary, String> {
        self.cleanup.cancel(id)
    }

    pub fn pause(&self, id: &str) -> Result<JobSummary, String> {
        self.cleanup.pause(id)
    }

    pub fn resume(&self, id: &str) -> Result<JobSummary, String> {
        self.cleanup.resume(id)
    }

    pub fn approve_review(&self, id: &str) -> Result<JobSummary, String> {
        self.cleanup.approve_review(id)
    }

    pub fn review_label_staging(&self, id: &str) -> Result<(PathBuf, String), String> {
        self.cleanup.review_label_staging(id)
    }

    pub fn reject_review(&self, id: &str) -> Result<JobSummary, String> {
        self.cleanup.reject_review(id)
    }

    pub fn retry_cleanup(&self, id: &str) -> Result<JobSummary, String> {
        self.cleanup.retry_cleanup(id)
    }

    pub fn retry_request(
        &self,
        id: &str,
    ) -> Result<(JobSubmission, String, Vec<PinnedDatasetInput>), String> {
        self.cleanup.retry_request(id)
    }

    pub(crate) fn completed_details_for_clear(&self) -> Result<Vec<JobDetail>, String> {
        self.cleanup.completed_details_for_clear()
    }

    pub(crate) fn prepare_clear(&self, expected: &[JobDetail]) -> Result<String, String> {
        self.cleanup.prepare_clear(expected)
    }

    pub(crate) fn abort_prepared_clear(&self, clear_id: &str) -> Result<(), String> {
        self.cleanup.abort_prepared_clear(clear_id)
    }

    pub(crate) fn commit_prepared_clear(
        &self,
        clear_id: &str,
        expected: &[JobDetail],
    ) -> Result<(String, Vec<JobDetail>, Vec<PathBuf>), String> {
        self.cleanup.commit_prepared_clear(clear_id, expected)
    }

    pub(crate) fn prepared_clear_intents(&self) -> Result<Vec<(String, Vec<String>)>, String> {
        self.cleanup.prepared_clear_intents()
    }

    #[cfg(test)]
    pub(crate) fn install_prepared_clear_fixture(
        &self,
        clear_id: &str,
        job_ids: Vec<String>,
    ) -> Result<(), String> {
        self.cleanup
            .install_prepared_clear_fixture(clear_id, job_ids)
    }

    pub(crate) fn resume_prepared_clear(
        &self,
        clear_id: &str,
    ) -> Result<(String, Vec<JobDetail>, Vec<PathBuf>), String> {
        self.cleanup.resume_prepared_clear(clear_id)
    }

    pub(crate) fn finish_clear(&self, clear_id: &str, retired: &[PathBuf]) -> Result<(), String> {
        self.cleanup.finish_clear(clear_id, retired)
    }

    pub(in super::super) fn complete_failed_attempt(
        &self,
        id: &str,
        message: String,
    ) -> Result<(), String> {
        self.cleanup.complete_failed_attempt(id, message)
    }

    pub fn publication_coordinator(&self) -> JobPublicationCoordinator {
        self.publications.clone()
    }

    pub(crate) fn subscribe_publications(&self) -> broadcast::Receiver<DatasetPublication> {
        self.publications.subscribe()
    }

    pub(crate) fn pending_publications(&self) -> Vec<DatasetPublication> {
        self.publications.pending()
    }

    pub(crate) fn acknowledge_publication(&self, id: &str) -> Result<(), String> {
        self.publications.acknowledge(id)
    }

    #[cfg(test)]
    pub(crate) fn persist_publication_intent(
        &self,
        id: &str,
        output: &ResolvedSeparateOutput,
    ) -> Result<DatasetPublication, String> {
        self.output.persist_publication_intent(id, output)
    }

    #[cfg(test)]
    pub(crate) fn mark_publication_installed(
        &self,
        id: &str,
        publication: DatasetPublication,
    ) -> Result<DatasetPublication, String> {
        self.output.mark_publication_installed(id, publication)
    }

    #[cfg(test)]
    pub(crate) fn mark_publication_ready(
        &self,
        id: &str,
        publication: DatasetPublication,
    ) -> Result<DatasetPublication, String> {
        self.output.mark_publication_ready(id, publication)
    }

    #[cfg(test)]
    pub(crate) fn notify_publication(&self, publication: DatasetPublication) {
        self.output.notify_publication(publication)
    }

    pub(crate) fn resolve_separate_output(
        &self,
        descriptor: JobDefinitionDescriptor,
        target: &JobOutputTarget,
        job_id: &str,
        input_root: &Path,
    ) -> Result<Option<ResolvedSeparateOutput>, String> {
        self.output
            .resolve_separate_output(descriptor, target, job_id, input_root)
    }

    pub(crate) fn reserve_output(
        &self,
        job_id: &str,
        output: Option<&ResolvedSeparateOutput>,
    ) -> Result<OutputReservationGuard, String> {
        self.output.reserve_output(job_id, output)
    }

    pub fn reserve_batch_outputs(
        &self,
        children: &[(String, JobSubmission, PathBuf)],
    ) -> Result<(), String> {
        self.output.reserve_batch_outputs(children)
    }

    pub fn release_batch_output_reservations(&self, ids: &[String]) -> Result<(), String> {
        self.output.release_batch_output_reservations(ids)
    }

    pub(crate) fn release_output_reservation(&self, id: &str) -> Result<(), String> {
        self.output.release_output_reservation(id)
    }

    #[cfg(test)]
    pub fn reap_stale_output_reservations(&self) -> Result<usize, String> {
        self.output.reap_stale_output_reservations()
    }

    #[cfg(test)]
    pub(crate) fn output_root_for(
        &self,
        output: &ResolvedSeparateOutput,
    ) -> Result<&JobOutputRoot, String> {
        self.output.output_root_for(output)
    }

    #[cfg(test)]
    pub(in super::super) fn finish_succeeded_from_result(&self, id: &str) -> Result<(), String> {
        self.output.finish_succeeded_from_result(id)
    }

    #[cfg(test)]
    pub(crate) fn rollback_installed_publication(
        &self,
        id: &str,
        output: &ResolvedSeparateOutput,
    ) -> Result<(), String> {
        self.output.rollback_installed_publication(id, output)
    }

    pub fn coordinator(&self) -> JobCoordinator {
        self.coordinator.clone()
    }
    pub fn list(&self) -> Result<Vec<JobSummary>, String> {
        self.repository.list()
    }
    pub fn active_job_ids(&self) -> Result<HashSet<String>, String> {
        self.repository.active_job_ids()
    }
    pub(crate) fn lock(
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
    pub(crate) fn commit_summary_change<R>(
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
