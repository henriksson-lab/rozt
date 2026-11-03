use crate::jobs::store::owner::JobStore;
use crate::jobs::{
    cleanup::service::JobCleanup,
    publication::{
        embedded::{JobPublication, PublicationPort},
        output::{JobOutputPublication, OutputPublicationPort, PublicationDefinitionAuthority},
    },
    repository::domain::{DatasetPublication, JobOutputRoot},
};
use newvolim_protocol::{JobManifest, JobSummary};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tokio::sync::broadcast;

/// Stable public handle exposing only catalog-publication commands.
#[derive(Clone)]

pub struct JobPublicationCoordinator {
    store: JobStore,
}

#[derive(Clone)]
pub(crate) struct JobOutputStorePort {
    store: JobStore,
}

impl JobOutputStorePort {
    pub(crate) fn new(store: JobStore) -> Self {
        Self { store }
    }

    pub(crate) fn persist_publication_intent(
        &self,
        id: &str,
        output: &crate::jobs::repository::domain::ResolvedSeparateOutput,
    ) -> Result<DatasetPublication, String> {
        JobPublication::persist_publication_intent(&self.store, id, output)
    }

    pub(crate) fn mark_publication_installed(
        &self,
        id: &str,
        publication: DatasetPublication,
    ) -> Result<DatasetPublication, String> {
        JobPublication::mark_publication_installed(&self.store, id, publication)
    }

    pub(crate) fn mark_publication_ready(
        &self,
        id: &str,
        publication: DatasetPublication,
    ) -> Result<DatasetPublication, String> {
        JobPublication::mark_publication_ready(&self.store, id, publication)
    }

    pub(crate) fn notify_publication(&self, publication: DatasetPublication) {
        JobPublication::notify_publication(&self.store, publication)
    }

    pub(crate) fn resolve_separate_output(
        &self,
        descriptor: crate::jobs::definitions::model::JobDefinitionDescriptor,
        target: &newvolim_protocol::JobOutputTarget,
        job_id: &str,
        input_root: &Path,
    ) -> Result<Option<crate::jobs::repository::domain::ResolvedSeparateOutput>, String> {
        JobOutputPublication::new(&self.store)
            .resolve_separate_output(descriptor, target, job_id, input_root)
    }

    pub(crate) fn reserve_output(
        &self,
        job_id: &str,
        output: Option<&crate::jobs::repository::domain::ResolvedSeparateOutput>,
    ) -> Result<crate::jobs::repository::output_reservation::OutputReservationGuard, String> {
        JobOutputPublication::new(&self.store).reserve_output(job_id, output)
    }

    pub(crate) fn reserve_batch_outputs(
        &self,
        children: &[(String, newvolim_protocol::JobSubmission, PathBuf)],
    ) -> Result<(), String> {
        JobOutputPublication::new(&self.store).reserve_batch_outputs(children)
    }

    pub(crate) fn release_batch_output_reservations(&self, ids: &[String]) -> Result<(), String> {
        JobOutputPublication::new(&self.store).release_batch_output_reservations(ids)
    }

    pub(crate) fn release_output_reservation(&self, id: &str) -> Result<(), String> {
        JobOutputPublication::new(&self.store).release_output_reservation(id)
    }

    pub(crate) fn reap_stale_output_reservations(&self) -> Result<usize, String> {
        JobOutputPublication::new(&self.store).reap_stale_output_reservations()
    }

    pub(crate) fn output_root_for(
        &self,
        output: &crate::jobs::repository::domain::ResolvedSeparateOutput,
    ) -> Result<&crate::jobs::repository::domain::JobOutputRoot, String> {
        JobOutputPublication::new(&self.store).output_root_for(output)
    }

    pub(crate) fn finish_succeeded_from_result(&self, id: &str) -> Result<(), String> {
        JobOutputPublication::new(&self.store).finish_succeeded_from_result(id)
    }

    pub(crate) fn rollback_installed_publication(
        &self,
        id: &str,
        output: &crate::jobs::repository::domain::ResolvedSeparateOutput,
    ) -> Result<(), String> {
        JobOutputPublication::new(&self.store).rollback_installed_publication(id, output)
    }
}

impl JobPublicationCoordinator {
    pub(crate) fn new(store: JobStore) -> Self {
        Self { store }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<DatasetPublication> {
        JobPublication::subscribe_publications(&self.store)
    }

    pub fn pending(&self) -> Vec<DatasetPublication> {
        JobPublication::pending_publications(&self.store)
    }

    pub fn acknowledge(&self, publication_id: &str) -> Result<(), String> {
        JobPublication::acknowledge_publication(&self.store, publication_id)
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
            .commit_summary_change(id, Some(phase), Some(message), None, |_, next| mutate(next))
    }

    fn complete_failed_attempt(&self, id: &str, message: String) -> Result<(), String> {
        JobCleanup::complete_failed_attempt(self, id, message)
    }

    fn release_output_reservation(&self, id: &str) -> Result<(), String> {
        JobOutputPublication::new(self).release_output_reservation(id)
    }

    fn notify(&self) -> Result<(), String> {
        self.repository.notify().map_err(|error| error.to_string())
    }

    fn publication_sender(&self) -> &broadcast::Sender<DatasetPublication> {
        &self.publication.sender
    }
}

impl OutputPublicationPort for JobStore {
    fn publication_definitions(&self) -> PublicationDefinitionAuthority {
        PublicationDefinitionAuthority::new(self.definitions.registry)
    }

    fn configured_output_root(&self, id: &str) -> Option<&JobOutputRoot> {
        self.publication.output_roots.get(id)
    }

    fn output_reservations(&self) -> Arc<Mutex<HashMap<PathBuf, String>>> {
        self.publication.output_reservations.clone()
    }

    fn output_reservation_root(&self) -> &Path {
        self.publication.output_reservation_root.as_ref()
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
        for hook in self
            .publication
            .dataset_change_hooks
            .get()
            .cloned()
            .unwrap_or_default()
        {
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
