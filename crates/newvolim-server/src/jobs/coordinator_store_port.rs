use crate::jobs::coordinator::{CoordinatorPort, CoordinatorSubmission};
use crate::jobs::store::JobStore;
use newvolim_protocol::{JobDetail, JobSubmission, JobSummary, PinnedDatasetInput};
use std::path::PathBuf;

impl CoordinatorPort for JobStore {
    fn cancel(&self, id: &str) -> Result<JobSummary, String> {
        self.application().cancel(id)
    }

    fn prepare_batch_cancellation(&self, owner: &str, id: &str) -> Result<Vec<String>, String> {
        self.batches().prepare_batch_cancellation(owner, id)
    }

    fn detail(&self, id: &str) -> Result<JobDetail, String> {
        self.repository.detail(id)
    }

    fn record_batch_cancellation_dispatched(&self, batch: &str, child: &str) -> Result<(), String> {
        self.repository
            .record_batch_cancellation_dispatched(batch, child)
    }

    fn pause(&self, id: &str) -> Result<JobSummary, String> {
        self.application().pause(id)
    }

    fn resume(&self, id: &str) -> Result<JobSummary, String> {
        self.application().resume(id)
    }

    fn approve_review(&self, id: &str) -> Result<JobSummary, String> {
        self.application().approve_review(id)
    }

    fn reject_review(&self, id: &str) -> Result<JobSummary, String> {
        self.application().reject_review(id)
    }

    fn retry_cleanup(&self, id: &str) -> Result<JobSummary, String> {
        self.application().retry_cleanup(id)
    }

    fn review_label_staging(&self, id: &str) -> Result<(PathBuf, String), String> {
        self.application().review_label_staging(id)
    }

    fn retry_request(
        &self,
        id: &str,
    ) -> Result<(JobSubmission, String, Vec<PinnedDatasetInput>), String> {
        self.application().retry_request(id)
    }

    fn submit(&self, submission: CoordinatorSubmission) -> Result<JobSummary, String> {
        match (submission.deferred, submission.reserved_job_id) {
            (true, Some(id)) => self.admission().submit_deferred_for_batch(
                submission.request,
                submission.input_root,
                submission.feature_root,
                submission.additional_input_roots,
                submission.additional_inputs,
                submission.movie_annotations,
                submission.submitter,
                submission.retry_of,
                id,
            ),
            (true, None) => self.admission().submit_deferred(
                submission.request,
                submission.input_root,
                submission.feature_root,
                submission.additional_input_roots,
                submission.additional_inputs,
                submission.movie_annotations,
                submission.submitter,
                submission.retry_of,
            ),
            (false, None) => self.admission().submit(
                submission.request,
                submission.input_root,
                submission.feature_root,
                submission.additional_input_roots,
                submission.additional_inputs,
                submission.movie_annotations,
                submission.submitter,
                submission.retry_of,
            ),
            (false, Some(_)) => Err("a reserved job ID requires deferred admission".into()),
        }
    }

    fn completed_details_for_clear(&self) -> Result<Vec<JobDetail>, String> {
        self.application().completed_details_for_clear()
    }

    fn prepare_clear(&self, planned: &[JobDetail]) -> Result<String, String> {
        self.application().prepare_clear(planned)
    }

    fn abort_prepared_clear(&self, clear_id: &str) -> Result<(), String> {
        self.application().abort_prepared_clear(clear_id)
    }

    fn commit_prepared_clear(
        &self,
        clear_id: &str,
        planned: &[JobDetail],
    ) -> Result<(String, Vec<JobDetail>, Vec<PathBuf>), String> {
        self.application().commit_prepared_clear(clear_id, planned)
    }

    fn resume_prepared_clear(
        &self,
        clear_id: &str,
    ) -> Result<(String, Vec<JobDetail>, Vec<PathBuf>), String> {
        self.application().resume_prepared_clear(clear_id)
    }

    fn finish_clear(&self, clear_id: &str, retired: &[PathBuf]) -> Result<(), String> {
        self.application().finish_clear(clear_id, retired)
    }

    fn prepared_clear_intents(&self) -> Result<Vec<(String, Vec<String>)>, String> {
        self.application().prepared_clear_intents()
    }
}
