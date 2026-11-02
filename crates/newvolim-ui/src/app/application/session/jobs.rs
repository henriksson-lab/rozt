//! Thin session commands for the independently owned background-job lifecycle.

use super::job_controller::{JobController, JobEffect};
use super::Session;
use leptos::prelude::Callback;
use newvolim_protocol::{
    BuildCollectionJobPayload, CellposeJobPayload, JobDefinition, JobLaunchDraft, JobOutputTarget,
    JobProjectionEvent, JobSummary, RegisterMergeJobPayload, SamWholeImageJobPayload,
    StardistJobPayload, TrainSamDecoderJobPayload,
};

impl Session {
    fn job_controller(self) -> JobController {
        JobController::new(
            self.identity.origin(),
            self.identity.dataset(),
            self.identity.auth_session(),
            self.request_authority(),
            self.resources.job_contexts(),
            self.job_store,
            self.shell,
            Callback::new(move |effect| self.apply_job_effect(effect)),
        )
    }

    fn apply_job_effect(self, effect: JobEffect) {
        match effect {
            JobEffect::ApplyDatasetList(datasets) => self.apply_dataset_list(datasets),
            JobEffect::RefreshObjectReviews => self.refresh_object_reviews(),
            JobEffect::RefreshLabelReviews => self.refresh_label_reviews(),
            JobEffect::RefreshSegmentMaps => self.refresh_segment_maps(true),
            JobEffect::RefreshLayers => self.refresh_layers(),
            JobEffect::RefreshFeatures => self.refresh_features(),
            JobEffect::ReloadDataset => self.reload_dataset(),
            JobEffect::OpenDataset(dataset) => self.open(dataset),
        }
    }

    pub(in crate::app) fn refresh_jobs(self) {
        self.job_controller().refresh_jobs();
    }
    pub(in crate::app) fn refresh_job_projection(self) {
        self.job_controller().refresh_job_projection();
    }
    pub(in crate::app) fn apply_job_projection(self, event: JobProjectionEvent) {
        self.job_controller().apply_job_projection(event);
    }
    pub(in crate::app) fn open_jobs_socket(self) {
        self.job_controller().open_jobs_socket();
    }
    pub(in crate::app) fn set_model_alias(self, alias: String, revision_id: String) {
        self.job_controller().set_model_alias(alias, revision_id);
    }
    pub(in crate::app) fn set_model_archived(
        self,
        model_id: String,
        revision_id: String,
        archived: bool,
    ) {
        self.job_controller()
            .set_model_archived(model_id, revision_id, archived);
    }
    pub(in crate::app) fn begin_job_submission(self, definition_id: &str, count: usize) -> bool {
        self.job_controller()
            .begin_job_submission(definition_id, count)
    }
    pub(in crate::app) fn job_submission_failed(self, message: String) {
        self.job_controller().job_submission_failed(message);
    }
    pub(in crate::app) fn submit_job_batch(
        self,
        definition_id: &'static str,
        ids: Vec<String>,
        payload: serde_json::Value,
        draft: Option<JobLaunchDraft>,
    ) {
        self.job_controller()
            .submit_job_batch(definition_id, ids, payload, draft);
    }
    pub(in crate::app) fn track_pyramid_job(self, jobs: &[JobSummary]) {
        self.job_controller().track_pyramid_job(jobs);
    }
    pub(in crate::app) fn whole_image_sam_job(
        self,
        dataset: String,
        payload: SamWholeImageJobPayload,
        output: JobOutputTarget,
    ) {
        self.job_controller()
            .whole_image_sam_job(dataset, payload, output);
    }
    pub(in crate::app) fn train_sam_decoder_job(
        self,
        dataset: String,
        payload: TrainSamDecoderJobPayload,
    ) {
        self.job_controller()
            .train_sam_decoder_job(dataset, payload);
    }
    pub(in crate::app) fn cellpose_job(
        self,
        dataset: String,
        payload: CellposeJobPayload,
        output: JobOutputTarget,
    ) {
        self.job_controller().cellpose_job(dataset, payload, output);
    }
    pub(in crate::app) fn stardist_job(
        self,
        dataset: String,
        payload: StardistJobPayload,
        output: JobOutputTarget,
    ) {
        self.job_controller().stardist_job(dataset, payload, output);
    }
    pub(in crate::app) fn register_merge_job(
        self,
        dataset: String,
        payload: RegisterMergeJobPayload,
        output: JobOutputTarget,
    ) {
        self.job_controller()
            .register_merge_job(dataset, payload, output);
    }
    pub(in crate::app) fn build_collection_job(
        self,
        dataset: String,
        payload: BuildCollectionJobPayload,
        output: JobOutputTarget,
    ) {
        self.job_controller()
            .build_collection_job(dataset, payload, output);
    }
    pub(in crate::app) fn submit_typed_job<D: JobDefinition>(
        self,
        dataset: String,
        payload: D::Payload,
        output: JobOutputTarget,
    ) -> bool {
        self.job_controller()
            .submit_typed_job::<D>(dataset, payload, output)
    }
    pub(in crate::app) fn select_job(self, id: String) {
        self.job_controller().select_job(id);
    }
    pub(in crate::app) fn load_job_diagnostics(self, id: String) {
        self.job_controller().load_job_diagnostics(id);
    }
    pub(in crate::app) fn download_job_log(self, id: String, stream: &'static str) {
        self.job_controller().download_job_log(id, stream);
    }
    pub(in crate::app) fn open_job_label_preview(self, id: String) {
        self.job_controller().open_job_label_preview(id);
    }
    pub(in crate::app) fn job_action(self, id: String, action: &'static str) {
        self.job_controller().job_action(id, action);
    }
    pub(in crate::app) fn clear_job(self, id: String) {
        self.job_controller().clear_job(id);
    }
    pub(in crate::app) fn clear_completed_jobs(self) {
        self.job_controller().clear_completed_jobs();
    }
}
