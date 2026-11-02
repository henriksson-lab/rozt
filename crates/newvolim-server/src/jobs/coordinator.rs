use newvolim_protocol::{JobDetail, JobSubmission, JobSummary, PinnedDatasetInput};
use std::path::PathBuf;
use std::sync::Arc;

pub(crate) struct CoordinatorSubmission {
    pub(crate) request: JobSubmission,
    pub(crate) input_root: PathBuf,
    pub(crate) feature_root: PathBuf,
    pub(crate) additional_input_roots: Vec<PathBuf>,
    pub(crate) additional_inputs: Vec<PinnedDatasetInput>,
    pub(crate) movie_annotations: Option<Vec<crate::annotation_store::layer::AnnotationLayer>>,
    pub(crate) submitter: String,
    pub(crate) retry_of: Option<String>,
    pub(crate) deferred: bool,
    pub(crate) reserved_job_id: Option<String>,
}

pub(crate) trait CoordinatorPort: Send + Sync + 'static {
    fn cancel(&self, id: &str) -> Result<JobSummary, String>;
    fn prepare_batch_cancellation(&self, owner: &str, id: &str) -> Result<Vec<String>, String>;
    fn detail(&self, id: &str) -> Result<JobDetail, String>;
    fn record_batch_cancellation_dispatched(&self, batch: &str, child: &str) -> Result<(), String>;
    fn pause(&self, id: &str) -> Result<JobSummary, String>;
    fn resume(&self, id: &str) -> Result<JobSummary, String>;
    fn approve_review(&self, id: &str) -> Result<JobSummary, String>;
    fn reject_review(&self, id: &str) -> Result<JobSummary, String>;
    fn retry_cleanup(&self, id: &str) -> Result<JobSummary, String>;
    fn review_label_staging(&self, id: &str) -> Result<(PathBuf, String), String>;
    fn retry_request(
        &self,
        id: &str,
    ) -> Result<(JobSubmission, String, Vec<PinnedDatasetInput>), String>;
    fn submit(&self, submission: CoordinatorSubmission) -> Result<JobSummary, String>;
    fn completed_details_for_clear(&self) -> Result<Vec<JobDetail>, String>;
    fn prepare_clear(&self, planned: &[JobDetail]) -> Result<String, String>;
    fn abort_prepared_clear(&self, clear_id: &str) -> Result<(), String>;
    fn commit_prepared_clear(
        &self,
        clear_id: &str,
        planned: &[JobDetail],
    ) -> Result<(String, Vec<JobDetail>, Vec<PathBuf>), String>;
    fn resume_prepared_clear(
        &self,
        clear_id: &str,
    ) -> Result<(String, Vec<JobDetail>, Vec<PathBuf>), String>;
    fn finish_clear(&self, clear_id: &str, retired: &[PathBuf]) -> Result<(), String>;
    fn prepared_clear_intents(&self) -> Result<Vec<(String, Vec<String>)>, String>;
}

#[derive(Clone)]
pub struct JobCoordinator {
    port: Arc<dyn CoordinatorPort>,
}

pub struct ClearCommit {
    pub clear_id: String,
    pub cleared: Vec<JobDetail>,
    retired: Vec<PathBuf>,
}

impl JobCoordinator {
    pub(crate) fn new(port: impl CoordinatorPort) -> Self {
        Self {
            port: Arc::new(port),
        }
    }

    pub fn cancel(&self, id: &str) -> Result<JobSummary, String> {
        self.port.cancel(id)
    }

    /// Durably request cancellation for every child before dispatching any individual request.
    /// Progress is checkpointed child-by-child, so replay after a crash is idempotent.
    pub fn cancel_batch(&self, owner: &str, id: &str) -> Result<(), String> {
        let remaining = self.port.prepare_batch_cancellation(owner, id)?;
        for child_id in remaining {
            if self
                .port
                .detail(&child_id)
                .is_ok_and(|detail| !detail.summary.state.terminal())
            {
                self.port.cancel(&child_id)?;
            }
            self.port
                .record_batch_cancellation_dispatched(id, &child_id)?;
        }
        Ok(())
    }

    pub fn pause(&self, id: &str) -> Result<JobSummary, String> {
        self.port.pause(id)
    }

    pub fn resume(&self, id: &str) -> Result<JobSummary, String> {
        self.port.resume(id)
    }

    pub fn approve_review(&self, id: &str) -> Result<JobSummary, String> {
        self.port.approve_review(id)
    }

    pub fn reject_review(&self, id: &str) -> Result<JobSummary, String> {
        self.port.reject_review(id)
    }

    pub fn retry_cleanup(&self, id: &str) -> Result<JobSummary, String> {
        self.port.retry_cleanup(id)
    }

    pub fn review_label_staging(&self, id: &str) -> Result<(PathBuf, String), String> {
        self.port.review_label_staging(id)
    }

    pub fn retry_request(
        &self,
        id: &str,
    ) -> Result<(JobSubmission, String, Vec<PinnedDatasetInput>), String> {
        self.port.retry_request(id)
    }

    #[allow(clippy::too_many_arguments)]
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
        self.port.submit(CoordinatorSubmission {
            request,
            input_root,
            feature_root,
            additional_input_roots,
            additional_inputs,
            movie_annotations,
            submitter,
            retry_of,
            deferred: false,
            reserved_job_id: None,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn submit_resolved(
        &self,
        request: JobSubmission,
        input_root: PathBuf,
        feature_root: PathBuf,
        additional_input_roots: Vec<PathBuf>,
        additional_inputs: Vec<PinnedDatasetInput>,
        movie_annotations: Option<Vec<crate::annotation_store::layer::AnnotationLayer>>,
        submitter: String,
        retry_of: Option<String>,
        deferred: bool,
        reserved_job_id: Option<String>,
    ) -> Result<JobSummary, String> {
        if !deferred && reserved_job_id.is_some() {
            return Err("a reserved job ID requires deferred admission".into());
        }
        self.port.submit(CoordinatorSubmission {
            request,
            input_root,
            feature_root,
            additional_input_roots,
            additional_inputs,
            movie_annotations,
            submitter,
            retry_of,
            deferred,
            reserved_job_id,
        })
    }

    pub fn clear_one(
        &self,
        id: &str,
        record_tombstones: impl FnOnce(&str, &[JobDetail]) -> Result<(), String>,
    ) -> Result<ClearCommit, String> {
        let detail = self.port.detail(id)?;
        self.clear_planned(vec![detail], record_tombstones)
    }

    pub fn clear_completed(
        &self,
        record_tombstones: impl FnOnce(&str, &[JobDetail]) -> Result<(), String>,
    ) -> Result<ClearCommit, String> {
        self.clear_planned(self.port.completed_details_for_clear()?, record_tombstones)
    }

    fn clear_planned(
        &self,
        planned: Vec<JobDetail>,
        record_tombstones: impl FnOnce(&str, &[JobDetail]) -> Result<(), String>,
    ) -> Result<ClearCommit, String> {
        let clear_id = self.port.prepare_clear(&planned)?;
        if clear_id.is_empty() {
            return Ok(ClearCommit {
                clear_id,
                cleared: Vec::new(),
                retired: Vec::new(),
            });
        }
        if let Err(error) = record_tombstones(&clear_id, &planned) {
            let _ = self.port.abort_prepared_clear(&clear_id);
            return Err(error);
        }
        match self.port.commit_prepared_clear(&clear_id, &planned) {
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
        let port = self.port.clone();
        tokio::spawn(async move {
            let mut attempts = 0_u32;
            let mut retired = commit.retired;
            loop {
                let worker = port.clone();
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
        self.port.prepared_clear_intents()
    }

    pub fn reconcile_prepared_clear(
        &self,
        clear_id: &str,
        tombstone_authorized: bool,
    ) -> Result<(), String> {
        if tombstone_authorized {
            let (transaction, _, retired) = self.port.resume_prepared_clear(clear_id)?;
            self.port.finish_clear(&transaction, &retired)
        } else {
            self.port.abort_prepared_clear(clear_id)
        }
    }
}
