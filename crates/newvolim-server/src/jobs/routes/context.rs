//! Axum extraction adapter for the job application's narrow authority bundle.

use axum::extract::FromRef;

use crate::{
    app_state::AppState,
    jobs::{
        application::capabilities::{
            JobArtifactService, JobDiscoveryService, JobProjectionService, JobQueryService,
        },
        application::context::{
            DatasetResolverContext, JobAdmissionContext, JobBatchContext, JobBatchControlContext,
            JobCompatibilityContext, JobControlContext, JobDraftContext, JobDraftStoreContext,
            JobPreviewContext, JobResolutionContext, JobRetryContext,
        },
        application::uploads::UploadApplicationContext,
    },
};

impl FromRef<AppState> for JobQueryService {
    fn from_ref(state: &AppState) -> Self {
        Self::new(state.jobs.clone())
    }
}

impl FromRef<AppState> for JobArtifactService {
    fn from_ref(state: &AppState) -> Self {
        Self::new(state.jobs.clone())
    }
}

impl FromRef<AppState> for JobProjectionService {
    fn from_ref(state: &AppState) -> Self {
        Self::new(state.jobs.clone())
    }
}

impl FromRef<AppState> for JobDiscoveryService {
    fn from_ref(state: &AppState) -> Self {
        Self::new(state.jobs.clone())
    }
}

impl FromRef<AppState> for JobBatchControlContext {
    fn from_ref(state: &AppState) -> Self {
        Self::new(state.jobs.clone(), state.blocking_work.clone())
    }
}

impl FromRef<AppState> for UploadApplicationContext {
    fn from_ref(state: &AppState) -> Self {
        Self::new(state.uploads.clone(), state.blocking_work.clone())
    }
}

impl FromRef<AppState> for JobControlContext {
    fn from_ref(state: &AppState) -> Self {
        Self::new(
            state.jobs.clone(),
            state.auth.audit_events(),
            state.auth.job_clears(),
            state.blocking_work.clone(),
        )
    }
}

impl FromRef<AppState> for JobPreviewContext {
    fn from_ref(state: &AppState) -> Self {
        Self::new(state.jobs.clone(), state.features.clone())
    }
}

fn resolver(state: &AppState) -> DatasetResolverContext {
    DatasetResolverContext::new(
        state.catalog.clone(),
        state.catalog_scan.clone(),
        state.registry_config.clone(),
        state.sessions.clone(),
    )
}

fn compatibility(state: &AppState) -> JobCompatibilityContext {
    JobCompatibilityContext::new(
        resolver(state),
        state.features.clone(),
        state.annotations.clone(),
        state.jobs.clone(),
    )
}

fn resolution(state: &AppState) -> JobResolutionContext {
    JobResolutionContext::new(
        compatibility(state),
        state.uploads.clone(),
        state.annotation_snapshots.clone(),
        state.model_catalog.clone(),
        state.movies.clone(),
    )
}

impl FromRef<AppState> for JobAdmissionContext {
    fn from_ref(state: &AppState) -> Self {
        JobAdmissionContext::new(
            resolution(state),
            state.jobs.clone(),
            state.auth.audit_events(),
            state.blocking_work.clone(),
        )
    }
}

impl FromRef<AppState> for JobResolutionContext {
    fn from_ref(state: &AppState) -> Self {
        resolution(state)
    }
}

impl FromRef<AppState> for JobBatchContext {
    fn from_ref(state: &AppState) -> Self {
        JobBatchContext::new(
            resolution(state),
            state.jobs.clone(),
            state.auth.audit_events(),
            state.blocking_work.clone(),
        )
    }
}

impl FromRef<AppState> for JobRetryContext {
    fn from_ref(state: &AppState) -> Self {
        JobRetryContext::new(
            resolution(state),
            state.jobs.clone(),
            state.auth.audit_events(),
            state.blocking_work.clone(),
        )
    }
}

impl FromRef<AppState> for JobDraftContext {
    fn from_ref(state: &AppState) -> Self {
        JobDraftContext::new(
            resolution(state),
            state.jobs.clone(),
            state.blocking_work.clone(),
        )
    }
}

impl FromRef<AppState> for JobDraftStoreContext {
    fn from_ref(state: &AppState) -> Self {
        JobDraftStoreContext::new(state.jobs.clone(), state.blocking_work.clone())
    }
}
