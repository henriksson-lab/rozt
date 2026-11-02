use super::model::{
    DatasetPublication, DatasetPublicationPhase, PublicationFinalization, ResolvedJobInput,
    ResolvedSeparateOutput,
};
use super::persistence::{
    now_ms, read_json, remove_file_durable, validate_store_id, write_json_atomic,
};
use super::upload_lease::release_upload_lease;
use super::{
    broadcast, commit_projection_transition, quarantine_corrupt_record, JobEvent,
    JobLifecycleState, JobProgress, JobStateMachine, JobStore,
};
use std::fs;
use std::ops::Deref;

pub(super) struct JobPublication<'a>(&'a JobStore);

impl<'a> JobPublication<'a> {
    pub(super) fn new(store: &'a JobStore) -> Self {
        Self(store)
    }
}

impl Deref for JobPublication<'_> {
    type Target = JobStore;

    fn deref(&self) -> &Self::Target {
        self.0
    }
}

#[derive(Clone)]
pub struct JobPublicationCoordinator {
    store: JobStore,
}

impl JobPublicationCoordinator {
    pub(super) fn new(store: JobStore) -> Self {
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

impl JobPublication<'_> {
    pub(super) fn subscribe_publications(&self) -> broadcast::Receiver<DatasetPublication> {
        self.publications.subscribe()
    }

    pub(super) fn pending_publications(&self) -> Vec<DatasetPublication> {
        let Ok(ids) = self
            .lock()
            .map(|jobs| jobs.keys().cloned().collect::<Vec<_>>())
        else {
            return Vec::new();
        };
        let mut publications = Vec::new();
        let mut corrupt = Vec::new();
        for id in ids {
            let directory = self.root().join(&id);
            if directory.join("publication-finalization.json").is_file()
                || !directory.join("publication.json").is_file()
            {
                continue;
            }
            match read_json::<DatasetPublication>(&directory.join("publication.json")) {
                Ok(publication) if publication.phase == DatasetPublicationPhase::Ready => {
                    publications.push(publication)
                }
                Ok(_) => {}
                Err(error) => corrupt.push((id, error)),
            }
        }
        if !corrupt.is_empty() {
            for (id, error) in corrupt {
                let message = format!("corrupt publication intent: {error}");
                let path = self.root().join(&id).join("publication.json");
                if let Err(quarantine) = quarantine_corrupt_record(&path) {
                    eprintln!("could not quarantine {path:?}: {quarantine}");
                    continue;
                }
                // Corrupt publication is an ordinary failed attempt: the durable cleanup state
                // machine owns output rollback and lease/reservation release.
                if let Err(cleanup) = self.complete_failed_attempt(&id, message.clone()) {
                    eprintln!("publication failure cleanup for job {id} failed: {cleanup}");
                }
            }
        }
        publications
    }

    /// The catalog calls this only after the immutable snapshot containing the output is visible.
    pub(super) fn acknowledge_publication(&self, publication_id: &str) -> Result<(), String> {
        validate_store_id(publication_id)?;
        let directory = self.root().join(publication_id);
        let intent: DatasetPublication = read_json(&directory.join("publication.json"))?;
        if intent.publication_id != publication_id || intent.job_id != publication_id {
            return Err("publication acknowledgement identity mismatch".into());
        }
        if intent.phase != DatasetPublicationPhase::Ready {
            return Err("publication is not ready for catalog acknowledgement".into());
        }
        let finalization_path = directory.join("publication-finalization.json");
        if !finalization_path.is_file() {
            write_json_atomic(
                &finalization_path,
                &PublicationFinalization {
                    publication: intent,
                    acknowledged_at_ms: now_ms(),
                },
            )?;
        }
        self.finalize_acknowledged_publication(publication_id)
    }

    /// Resume the local half of publication after the catalogue has acknowledged visibility.
    /// Every operation is idempotent and the durable finalization record remains until the
    /// terminal projection and lifecycle entry have both committed.
    pub(super) fn finalize_acknowledged_publication(
        &self,
        publication_id: &str,
    ) -> Result<(), String> {
        validate_store_id(publication_id)?;
        let directory = self.root().join(publication_id);
        let finalization_path = directory.join("publication-finalization.json");
        let finalization: PublicationFinalization = read_json(&finalization_path)?;
        if finalization.publication.publication_id != publication_id
            || finalization.publication.job_id != publication_id
        {
            return Err("publication finalization identity mismatch".into());
        }
        let resolved: ResolvedJobInput = read_json(&directory.join("launch/input.json"))?;
        {
            let mut jobs = self.lock()?;
            let job = jobs
                .get_mut(publication_id)
                .ok_or("publication job disappeared")?;
            if job.summary.state != JobLifecycleState::Succeeded {
                let mut next = job.summary.clone();
                next.progress = JobProgress {
                    phase: "finalizingPublication".into(),
                    completed: 0,
                    total: 1,
                    message: "Finalizing acknowledged dataset publication".into(),
                };
                commit_projection_transition(
                    &self.root(),
                    &next,
                    Some("finalizingPublication"),
                    Some("Finalizing acknowledged dataset publication"),
                    None,
                )?;
                job.summary = next;
            }
        }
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
        self.release_output_reservation(publication_id)?;
        release_upload_lease(&resolved.input_root, publication_id);
        let publication_path = directory.join("publication.json");
        if publication_path.is_file() {
            remove_file_durable(&publication_path)
                .map_err(|error| format!("remove acknowledged publication intent: {error}"))?;
        }
        let already_succeeded = self
            .lock()?
            .get(publication_id)
            .is_some_and(|job| job.summary.state == JobLifecycleState::Succeeded);
        if !already_succeeded {
            let mut jobs = self.lock()?;
            let job = jobs
                .get_mut(publication_id)
                .ok_or("publication job disappeared")?;
            let mut next = job.summary.clone();
            next.state =
                JobStateMachine::apply(next.state, JobEvent::Succeeded).map_err(str::to_owned)?;
            next.finished_at_ms = Some(now_ms());
            next.progress = JobProgress {
                phase: "complete".into(),
                completed: 1,
                total: 1,
                message: "Published output is visible in the catalog".into(),
            };
            commit_projection_transition(
                &self.root(),
                &next,
                Some("complete"),
                Some("Published output is visible in the catalog"),
                None,
            )?;
            job.summary = next;
        }
        if finalization_path.is_file() {
            remove_file_durable(&finalization_path)
                .map_err(|error| format!("remove publication finalization record: {error}"))?;
        }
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
            conflict_policy: output.conflict_policy,
            phase: DatasetPublicationPhase::Prepared,
        };
        write_json_atomic(&self.root().join(id).join("publication.json"), &publication)?;
        Ok(publication)
    }

    pub(super) fn mark_publication_installed(
        &self,
        id: &str,
        mut publication: DatasetPublication,
    ) -> Result<DatasetPublication, String> {
        publication.phase = DatasetPublicationPhase::Installed;
        write_json_atomic(&self.root().join(id).join("publication.json"), &publication)?;
        Ok(publication)
    }

    pub(super) fn mark_publication_ready(
        &self,
        id: &str,
        mut publication: DatasetPublication,
    ) -> Result<DatasetPublication, String> {
        if publication.phase != DatasetPublicationPhase::Installed {
            return Err("only an installed publication can become catalog-ready".into());
        }
        publication.phase = DatasetPublicationPhase::Ready;
        write_json_atomic(&self.root().join(id).join("publication.json"), &publication)?;
        Ok(publication)
    }

    pub(super) fn notify_publication(&self, publication: DatasetPublication) {
        let _ = self.publications.send(publication);
    }
}
