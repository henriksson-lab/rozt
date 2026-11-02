use crate::jobs::coordinator::{CoordinatorPort, CoordinatorSubmission};
use crate::jobs::store::owner::JobStore;
use newvolim_protocol::{JobDetail, JobSubmission, JobSummary, PinnedDatasetInput};
use std::path::PathBuf;

impl CoordinatorPort for JobStore {
    fn cancel(&self, id: &str) -> Result<JobSummary, String> {
        crate::jobs::application::store_service::JobApplicationStore::new(self.clone()).cancel(id)
    }

    fn prepare_batch_cancellation(&self, owner: &str, id: &str) -> Result<Vec<String>, String> {
        crate::jobs::application::batch_store::JobBatchStore::from_store(self)
            .prepare_batch_cancellation(owner, id)
    }

    fn detail(&self, id: &str) -> Result<JobDetail, String> {
        self.repository.detail(id)
    }

    fn record_batch_cancellation_dispatched(&self, batch: &str, child: &str) -> Result<(), String> {
        self.repository
            .record_batch_cancellation_dispatched(batch, child)
    }

    fn pause(&self, id: &str) -> Result<JobSummary, String> {
        crate::jobs::application::store_service::JobApplicationStore::new(self.clone()).pause(id)
    }

    fn resume(&self, id: &str) -> Result<JobSummary, String> {
        crate::jobs::application::store_service::JobApplicationStore::new(self.clone()).resume(id)
    }

    fn approve_review(&self, id: &str) -> Result<JobSummary, String> {
        crate::jobs::application::store_service::JobApplicationStore::new(self.clone())
            .approve_review(id)
    }

    fn reject_review(&self, id: &str) -> Result<JobSummary, String> {
        crate::jobs::application::store_service::JobApplicationStore::new(self.clone())
            .reject_review(id)
    }

    fn retry_cleanup(&self, id: &str) -> Result<JobSummary, String> {
        crate::jobs::application::store_service::JobApplicationStore::new(self.clone())
            .retry_cleanup(id)
    }

    fn review_label_staging(&self, id: &str) -> Result<(PathBuf, String), String> {
        crate::jobs::application::store_service::JobApplicationStore::new(self.clone())
            .review_label_staging(id)
    }

    fn retry_request(
        &self,
        id: &str,
    ) -> Result<(JobSubmission, String, Vec<PinnedDatasetInput>), String> {
        crate::jobs::application::store_service::JobApplicationStore::new(self.clone())
            .retry_request(id)
    }

    fn submit(&self, submission: CoordinatorSubmission) -> Result<JobSummary, String> {
        match (submission.deferred, submission.reserved_job_id) {
            (true, Some(id)) => {
                crate::jobs::admission::scheduler::JobAdmissionScheduler::from_store(self.clone())
                    .submit_deferred_for_batch(
                        submission.request,
                        submission.input_root,
                        submission.feature_root,
                        submission.additional_input_roots,
                        submission.additional_inputs,
                        submission.movie_annotations,
                        submission.submitter,
                        submission.retry_of,
                        id,
                    )
            }
            (true, None) => {
                crate::jobs::admission::scheduler::JobAdmissionScheduler::from_store(self.clone())
                    .submit_deferred(
                        submission.request,
                        submission.input_root,
                        submission.feature_root,
                        submission.additional_input_roots,
                        submission.additional_inputs,
                        submission.movie_annotations,
                        submission.submitter,
                        submission.retry_of,
                    )
            }
            (false, None) => {
                crate::jobs::admission::scheduler::JobAdmissionScheduler::from_store(self.clone())
                    .submit(
                        submission.request,
                        submission.input_root,
                        submission.feature_root,
                        submission.additional_input_roots,
                        submission.additional_inputs,
                        submission.movie_annotations,
                        submission.submitter,
                        submission.retry_of,
                    )
            }
            (false, Some(_)) => Err("a reserved job ID requires deferred admission".into()),
        }
    }

    fn completed_details_for_clear(&self) -> Result<Vec<JobDetail>, String> {
        crate::jobs::application::store_service::JobApplicationStore::new(self.clone())
            .completed_details_for_clear()
    }

    fn prepare_clear(&self, planned: &[JobDetail]) -> Result<String, String> {
        crate::jobs::application::store_service::JobApplicationStore::new(self.clone())
            .prepare_clear(planned)
    }

    fn abort_prepared_clear(&self, clear_id: &str) -> Result<(), String> {
        crate::jobs::application::store_service::JobApplicationStore::new(self.clone())
            .abort_prepared_clear(clear_id)
    }

    fn commit_prepared_clear(
        &self,
        clear_id: &str,
        planned: &[JobDetail],
    ) -> Result<(String, Vec<JobDetail>, Vec<PathBuf>), String> {
        crate::jobs::application::store_service::JobApplicationStore::new(self.clone())
            .commit_prepared_clear(clear_id, planned)
    }

    fn resume_prepared_clear(
        &self,
        clear_id: &str,
    ) -> Result<(String, Vec<JobDetail>, Vec<PathBuf>), String> {
        crate::jobs::application::store_service::JobApplicationStore::new(self.clone())
            .resume_prepared_clear(clear_id)
    }

    fn finish_clear(&self, clear_id: &str, retired: &[PathBuf]) -> Result<(), String> {
        crate::jobs::application::store_service::JobApplicationStore::new(self.clone())
            .finish_clear(clear_id, retired)
    }

    fn prepared_clear_intents(&self) -> Result<Vec<(String, Vec<String>)>, String> {
        crate::jobs::application::store_service::JobApplicationStore::new(self.clone())
            .prepared_clear_intents()
    }
}
