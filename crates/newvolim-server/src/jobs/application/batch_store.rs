use crate::jobs::repository::owner::JobRepository;
use crate::jobs::store::owner::JobStore;
use newvolim_protocol::{
    CreateJobLaunchDraftRequest, JobBatchId, JobBatchMode, JobBatchSubmissionResult,
    JobBatchSummary, JobCompatibilityResult, JobLaunchDraft, PatchJobLaunchDraftRequest,
};

#[derive(Clone)]
pub(crate) struct JobBatchStore {
    repository: JobRepository,
}

impl JobBatchStore {
    pub(crate) fn new(repository: JobRepository) -> Self {
        Self { repository }
    }

    pub(crate) fn from_store(store: &JobStore) -> Self {
        Self::new(store.repository.clone())
    }

    pub fn create_launch_draft(
        &self,
        owner: &str,
        request: CreateJobLaunchDraftRequest,
        compatibility: JobCompatibilityResult,
    ) -> Result<JobLaunchDraft, String> {
        self.repository
            .create_launch_draft(owner, request, compatibility)
    }
    pub fn launch_draft(&self, owner: &str, id: &str) -> Result<JobLaunchDraft, String> {
        self.repository.launch_draft(owner, id)
    }
    pub fn patch_launch_draft(
        &self,
        owner: &str,
        id: &str,
        patch: PatchJobLaunchDraftRequest,
        compatibility: JobCompatibilityResult,
    ) -> Result<JobLaunchDraft, String> {
        self.repository
            .patch_launch_draft(owner, id, patch, compatibility)
    }
    pub fn delete_launch_draft(&self, owner: &str, id: &str) -> Result<(), String> {
        self.repository.delete_launch_draft(owner, id)
    }
    pub fn mark_launch_draft_submitted(
        &self,
        owner: &str,
        id: &str,
        revision: u64,
        batch_id: JobBatchId,
    ) -> Result<(), String> {
        self.repository
            .mark_launch_draft_submitted(owner, id, revision, batch_id)
    }
    #[cfg(test)]
    pub fn save_batch(
        &self,
        owner: &str,
        definition_id: &str,
        definition_version: u32,
        mode: JobBatchMode,
        children: Vec<(String, Option<String>)>,
    ) -> Result<JobBatchSubmissionResult, String> {
        self.repository
            .save_batch(owner, definition_id, definition_version, mode, children)
    }
    pub fn begin_batch_admission(
        &self,
        owner: &str,
        definition_id: &str,
        definition_version: u32,
        mode: JobBatchMode,
        children: Vec<(String, Option<String>)>,
    ) -> Result<JobBatchSubmissionResult, String> {
        self.repository.begin_batch_admission(
            owner,
            definition_id,
            definition_version,
            mode,
            children,
        )
    }
    pub fn commit_batch_admission(
        &self,
        owner: &str,
        batch_id: &str,
    ) -> Result<JobBatchSubmissionResult, String> {
        self.repository.commit_batch_admission(owner, batch_id)
    }
    pub fn mark_batch_outputs_reserved(
        &self,
        owner: &str,
        batch_id: &str,
    ) -> Result<JobBatchSubmissionResult, String> {
        self.repository.mark_batch_outputs_reserved(owner, batch_id)
    }
    pub fn mark_batch_children_admitted(
        &self,
        owner: &str,
        batch_id: &str,
    ) -> Result<JobBatchSubmissionResult, String> {
        self.repository
            .mark_batch_children_admitted(owner, batch_id)
    }
    pub(in super::super) fn prepare_batch_cancellation(
        &self,
        owner: &str,
        id: &str,
    ) -> Result<Vec<String>, String> {
        self.repository.prepare_batch_cancellation(owner, id)
    }
    #[cfg(test)]
    pub(in super::super) fn record_batch_cancellation_dispatched(
        &self,
        id: &str,
        child_id: &str,
    ) -> Result<(), String> {
        self.repository
            .record_batch_cancellation_dispatched(id, child_id)
    }
    #[cfg(test)]
    pub fn batch_cancellation_remaining(&self, id: &str) -> Result<Option<Vec<String>>, String> {
        Ok(self
            .repository
            .read_batch(id)?
            .cancellation
            .map(|state| state.remaining_job_ids))
    }
    pub fn batch_summary(&self, owner: &str, id: &str) -> Result<JobBatchSummary, String> {
        self.repository.batch_summary(owner, id)
    }
}
