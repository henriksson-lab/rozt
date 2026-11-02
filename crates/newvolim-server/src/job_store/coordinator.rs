use super::{JobDetail, JobStore, JobSubmission, JobSummary, PinnedDatasetInput};
use std::path::PathBuf;

#[derive(Clone)]
pub struct JobCoordinator {
    store: JobStore,
}

pub struct ClearCommit {
    pub clear_id: String,
    pub cleared: Vec<JobDetail>,
    retired: Vec<PathBuf>,
}

impl JobCoordinator {
    pub(super) fn new(store: JobStore) -> Self {
        Self { store }
    }

    pub fn cancel(&self, id: &str) -> Result<JobSummary, String> {
        self.store.cancel(id)
    }

    /// Durably request cancellation for every child before dispatching any individual request.
    /// Progress is checkpointed child-by-child, so replay after a crash is idempotent.
    pub fn cancel_batch(&self, owner: &str, id: &str) -> Result<(), String> {
        let remaining = self.store.prepare_batch_cancellation(owner, id)?;
        for child_id in remaining {
            if self
                .store
                .detail(&child_id)
                .is_ok_and(|detail| !detail.summary.state.terminal())
            {
                self.store.cancel(&child_id)?;
            }
            self.store
                .record_batch_cancellation_dispatched(id, &child_id)?;
        }
        Ok(())
    }

    pub fn pause(&self, id: &str) -> Result<JobSummary, String> {
        self.store.pause(id)
    }

    pub fn resume(&self, id: &str) -> Result<JobSummary, String> {
        self.store.resume(id)
    }

    pub fn approve_review(&self, id: &str) -> Result<JobSummary, String> {
        self.store.approve_review(id)
    }

    pub fn reject_review(&self, id: &str) -> Result<JobSummary, String> {
        self.store.reject_review(id)
    }

    pub fn retry_cleanup(&self, id: &str) -> Result<JobSummary, String> {
        self.store.retry_cleanup(id)
    }

    pub fn review_label_staging(&self, id: &str) -> Result<(PathBuf, String), String> {
        self.store.review_label_staging(id)
    }

    pub fn retry_request(
        &self,
        id: &str,
    ) -> Result<(JobSubmission, String, Vec<PinnedDatasetInput>), String> {
        self.store.retry_request(id)
    }

    #[allow(clippy::too_many_arguments)]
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
        self.store.submit(
            request,
            input_root,
            feature_root,
            additional_input_roots,
            additional_inputs,
            movie_annotations,
            submitter,
            retry_of,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn submit_resolved(
        &self,
        request: JobSubmission,
        input_root: PathBuf,
        feature_root: PathBuf,
        additional_input_roots: Vec<PathBuf>,
        additional_inputs: Vec<PinnedDatasetInput>,
        movie_annotations: Option<Vec<crate::annotation_store::AnnotationLayer>>,
        submitter: String,
        retry_of: Option<String>,
        deferred: bool,
        reserved_job_id: Option<String>,
    ) -> Result<JobSummary, String> {
        match (deferred, reserved_job_id) {
            (true, Some(id)) => self.store.submit_deferred_for_batch(
                request,
                input_root,
                feature_root,
                additional_input_roots,
                additional_inputs,
                movie_annotations,
                submitter,
                retry_of,
                id,
            ),
            (true, None) => self.store.submit_deferred(
                request,
                input_root,
                feature_root,
                additional_input_roots,
                additional_inputs,
                movie_annotations,
                submitter,
                retry_of,
            ),
            (false, None) => self.submit(
                request,
                input_root,
                feature_root,
                additional_input_roots,
                additional_inputs,
                movie_annotations,
                submitter,
                retry_of,
            ),
            (false, Some(_)) => Err("a reserved job ID requires deferred admission".into()),
        }
    }

    pub fn clear_one(
        &self,
        id: &str,
        record_tombstones: impl FnOnce(&str, &[JobDetail]) -> Result<(), String>,
    ) -> Result<ClearCommit, String> {
        let detail = self.store.detail(id)?;
        self.clear_planned(vec![detail], record_tombstones)
    }

    pub fn clear_completed(
        &self,
        record_tombstones: impl FnOnce(&str, &[JobDetail]) -> Result<(), String>,
    ) -> Result<ClearCommit, String> {
        self.clear_planned(self.store.completed_details_for_clear()?, record_tombstones)
    }

    fn clear_planned(
        &self,
        planned: Vec<JobDetail>,
        record_tombstones: impl FnOnce(&str, &[JobDetail]) -> Result<(), String>,
    ) -> Result<ClearCommit, String> {
        let clear_id = self.store.prepare_clear(&planned)?;
        if clear_id.is_empty() {
            return Ok(ClearCommit {
                clear_id,
                cleared: Vec::new(),
                retired: Vec::new(),
            });
        }
        if let Err(error) = record_tombstones(&clear_id, &planned) {
            let _ = self.store.abort_prepared_clear(&clear_id);
            return Err(error);
        }
        match self.store.commit_prepared_clear(&clear_id, &planned) {
            Ok((clear_id, cleared, retired)) => Ok(ClearCommit {
                clear_id,
                cleared,
                retired,
            }),
            Err(message) => {
                // The shared clear ID already owns both durable halves. Never compensate by
                // deleting committed audit history; background reconciliation resumes retirement.
                eprintln!("clear {clear_id} is committed and pending retirement: {message}");
                Ok(ClearCommit {
                    clear_id,
                    cleared: planned,
                    retired: Vec::new(),
                })
            }
        }
    }

    pub fn finish_clear_in_background(&self, commit: ClearCommit) {
        if commit.clear_id.is_empty() {
            return;
        }
        let store = self.store.clone();
        tokio::spawn(async move {
            let mut attempts = 0_u32;
            let mut retired = commit.retired;
            loop {
                let worker = store.clone();
                let transaction = commit.clear_id.clone();
                let known_retired = retired.clone();
                let result = tokio::task::spawn_blocking(move || {
                    let paths = if known_retired.is_empty() {
                        let (_, _, paths) = worker.resume_prepared_clear(&transaction)?;
                        paths
                    } else {
                        known_retired
                    };
                    worker.finish_clear(&transaction, &paths)?;
                    Ok::<_, String>(paths)
                })
                .await;
                match result {
                    Ok(Ok(_)) => return,
                    Ok(Err(error)) => {
                        attempts = attempts.saturating_add(1);
                        eprintln!(
                            "clear {} completion attempt {attempts} failed: {error}",
                            commit.clear_id
                        );
                        retired.clear();
                    }
                    Err(error) => {
                        attempts = attempts.saturating_add(1);
                        eprintln!(
                            "clear {} completion task {attempts} failed: {error}",
                            commit.clear_id
                        );
                        retired.clear();
                    }
                }
                let delay_ms = 250_u64.saturating_mul(1_u64 << attempts.min(5)).min(5_000);
                tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
            }
        });
    }

    pub fn prepared_clear_intents(&self) -> Result<Vec<(String, Vec<String>)>, String> {
        self.store.prepared_clear_intents()
    }

    pub fn reconcile_prepared_clear(
        &self,
        clear_id: &str,
        tombstone_authorized: bool,
    ) -> Result<(), String> {
        if tombstone_authorized {
            let (transaction, _, retired) = self.store.resume_prepared_clear(clear_id)?;
            self.store.finish_clear(&transaction, &retired)
        } else {
            self.store.abort_prepared_clear(clear_id)
        }
    }
}
