use crate::jobs::repository::domain::{
    DatasetPublication, DatasetPublicationPhase, PublicationFinalization, ResolvedJobInput,
    ResolvedSeparateOutput,
};
use crate::jobs::repository::lifecycle::quarantine_corrupt_record;
use crate::jobs::repository::persistence::{
    now_ms, read_json, remove_file_durable, validate_store_id, write_json_atomic,
};
use crate::jobs::repository::upload_lease::release_upload_lease;
use newvolim_protocol::{JobEvent, JobLifecycleState, JobProgress, JobStateMachine, JobSummary};
use std::{fs, path::Path};
use tokio::sync::broadcast;

/// Minimal durable authority required by publication orchestration.
pub(crate) trait PublicationPort {
    fn root(&self) -> &Path;
    fn job_ids(&self) -> Result<Vec<String>, String>;
    fn job_summary(&self, id: &str) -> Result<JobSummary, String>;
    fn commit_publication_summary<R>(
        &self,
        id: &str,
        phase: &str,
        message: &str,
        mutate: impl FnOnce(&mut JobSummary) -> Result<R, String>,
    ) -> Result<R, String>;
    fn complete_failed_attempt(&self, id: &str, message: String) -> Result<(), String>;
    fn release_output_reservation(&self, id: &str) -> Result<(), String>;
    fn notify(&self) -> Result<(), String>;
    fn publication_sender(&self) -> &broadcast::Sender<DatasetPublication>;
}

pub(crate) struct JobPublication;

impl JobPublication {
    pub(crate) fn subscribe_publications(
        store: &impl PublicationPort,
    ) -> broadcast::Receiver<DatasetPublication> {
        store.publication_sender().subscribe()
    }

    pub(crate) fn pending_publications(store: &impl PublicationPort) -> Vec<DatasetPublication> {
        let Ok(ids) = store.job_ids() else {
            return Vec::new();
        };
        let mut publications = Vec::new();
        let mut corrupt = Vec::new();
        for id in ids {
            let directory = store.root().join(&id);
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
                let path = store.root().join(&id).join("publication.json");
                if let Err(quarantine) = quarantine_corrupt_record(&path) {
                    eprintln!("could not quarantine {path:?}: {quarantine}");
                    continue;
                }
                // Corrupt publication is an ordinary failed attempt: the durable cleanup state
                // machine owns output rollback and lease/reservation release.
                if let Err(cleanup) = store.complete_failed_attempt(&id, message.clone()) {
                    eprintln!("publication failure cleanup for job {id} failed: {cleanup}");
                }
            }
        }
        publications
    }

    /// The catalog calls this only after the immutable snapshot containing the output is visible.
    pub(crate) fn acknowledge_publication(
        store: &impl PublicationPort,
        publication_id: &str,
    ) -> Result<(), String> {
        validate_store_id(publication_id)?;
        let directory = store.root().join(publication_id);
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
        Self::finalize_acknowledged_publication(store, publication_id)
    }

    /// Resume the local half of publication after the catalogue has acknowledged visibility.
    /// Every operation is idempotent and the durable finalization record remains until the
    /// terminal projection and lifecycle entry have both committed.
    pub(crate) fn finalize_acknowledged_publication(
        store: &impl PublicationPort,
        publication_id: &str,
    ) -> Result<(), String> {
        validate_store_id(publication_id)?;
        let directory = store.root().join(publication_id);
        let finalization_path = directory.join("publication-finalization.json");
        let finalization: PublicationFinalization = read_json(&finalization_path)?;
        if finalization.publication.publication_id != publication_id
            || finalization.publication.job_id != publication_id
        {
            return Err("publication finalization identity mismatch".into());
        }
        let resolved: ResolvedJobInput = read_json(&directory.join("launch/input.json"))?;
        if store.job_summary(publication_id)?.state != JobLifecycleState::Succeeded {
            store.commit_publication_summary(
                publication_id,
                "finalizingPublication",
                "Finalizing acknowledged dataset publication",
                |next| {
                    next.progress = JobProgress {
                        phase: "finalizingPublication".into(),
                        completed: 0,
                        total: 1,
                        message: "Finalizing acknowledged dataset publication".into(),
                    };
                    Ok(())
                },
            )?;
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
        store.release_output_reservation(publication_id)?;
        release_upload_lease(&resolved.input_root, publication_id);
        let publication_path = directory.join("publication.json");
        if publication_path.is_file() {
            remove_file_durable(&publication_path)
                .map_err(|error| format!("remove acknowledged publication intent: {error}"))?;
        }
        let already_succeeded =
            store.job_summary(publication_id)?.state == JobLifecycleState::Succeeded;
        if !already_succeeded {
            store.commit_publication_summary(
                publication_id,
                "complete",
                "Published output is visible in the catalog",
                |next| {
                    next.state = JobStateMachine::apply(next.state, JobEvent::Succeeded)
                        .map_err(str::to_owned)?;
                    next.finished_at_ms = Some(now_ms());
                    next.progress = JobProgress {
                        phase: "complete".into(),
                        completed: 1,
                        total: 1,
                        message: "Published output is visible in the catalog".into(),
                    };
                    Ok(())
                },
            )?;
        }
        if finalization_path.is_file() {
            remove_file_durable(&finalization_path)
                .map_err(|error| format!("remove publication finalization record: {error}"))?;
        }
        store.notify()?;
        Ok(())
    }

    pub(crate) fn persist_publication_intent(
        store: &impl PublicationPort,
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
        write_json_atomic(
            &store.root().join(id).join("publication.json"),
            &publication,
        )?;
        Ok(publication)
    }

    pub(crate) fn mark_publication_installed(
        store: &impl PublicationPort,
        id: &str,
        mut publication: DatasetPublication,
    ) -> Result<DatasetPublication, String> {
        publication.phase = DatasetPublicationPhase::Installed;
        write_json_atomic(
            &store.root().join(id).join("publication.json"),
            &publication,
        )?;
        Ok(publication)
    }

    pub(crate) fn mark_publication_ready(
        store: &impl PublicationPort,
        id: &str,
        mut publication: DatasetPublication,
    ) -> Result<DatasetPublication, String> {
        if publication.phase != DatasetPublicationPhase::Installed {
            return Err("only an installed publication can become catalog-ready".into());
        }
        publication.phase = DatasetPublicationPhase::Ready;
        write_json_atomic(
            &store.root().join(id).join("publication.json"),
            &publication,
        )?;
        Ok(publication)
    }

    pub(crate) fn notify_publication(
        store: &impl PublicationPort,
        publication: DatasetPublication,
    ) {
        let _ = store.publication_sender().send(publication);
    }
}
