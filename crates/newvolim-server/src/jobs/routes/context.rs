//! Axum extraction adapter for the job application's narrow authority bundle.

use axum::extract::FromRef;

use crate::{
    app_state::AppState,
    jobs::{
        application::context::{
            DatasetResolverContext, JobAdmissionContext, JobBatchContext, JobCompatibilityContext,
            JobCompatibilityResolutionContext, JobControlContext, JobDraftContext,
            JobDraftStoreContext, JobPreviewContext, JobRetryContext,
        },
        store::owner::JobStore,
    },
    upload_store::UploadStore,
};

/// Exact route authority for job-store-only endpoints.
///
/// The wrapper keeps Axum extraction off the durable [`JobStore`] owner itself, so transport
/// wiring cannot become another implementation site for the store's domain type.
#[derive(Clone)]
pub(crate) struct JobStoreRouteState {
    pub(crate) jobs: JobStore,
}

impl FromRef<AppState> for JobStoreRouteState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            jobs: state.jobs.clone(),
        }
    }
}

/// Exact route authority for upload-only endpoints.
#[derive(Clone)]
pub(crate) struct UploadRouteState {
    pub(crate) uploads: UploadStore,
}

impl FromRef<AppState> for UploadRouteState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            uploads: state.uploads.clone(),
        }
    }
}

impl FromRef<AppState> for JobControlContext {
    fn from_ref(state: &AppState) -> Self {
        Self {
            jobs: state.jobs.clone(),
            auth: state.auth.clone(),
        }
    }
}

impl FromRef<AppState> for JobPreviewContext {
    fn from_ref(state: &AppState) -> Self {
        Self {
            jobs: state.jobs.clone(),
            features: state.features.clone(),
        }
    }
}

fn resolver(state: &AppState) -> DatasetResolverContext {
    DatasetResolverContext {
        catalog: state.catalog.clone(),
        catalog_scan: state.catalog_scan.clone(),
        registry_config: state.registry_config.clone(),
        sessions: state.sessions.clone(),
    }
}

fn compatibility(state: &AppState) -> JobCompatibilityContext {
    JobCompatibilityContext {
        resolver: resolver(state),
        features: state.features.clone(),
        annotations: state.annotations.clone(),
        jobs: state.jobs.clone(),
    }
}

fn admission(state: &AppState) -> JobAdmissionContext {
    JobAdmissionContext {
        compatibility: compatibility(state),
        uploads: state.uploads.clone(),
        auth: state.auth.clone(),
        annotation_snapshots: state.annotation_snapshots.clone(),
        model_catalog: state.model_catalog.clone(),
        movies: state.movies.clone(),
    }
}

impl FromRef<AppState> for JobAdmissionContext {
    fn from_ref(state: &AppState) -> Self {
        admission(state)
    }
}

impl FromRef<AppState> for JobCompatibilityResolutionContext {
    fn from_ref(state: &AppState) -> Self {
        Self {
            admission: admission(state),
        }
    }
}

impl FromRef<AppState> for JobBatchContext {
    fn from_ref(state: &AppState) -> Self {
        Self {
            admission: admission(state),
        }
    }
}

impl FromRef<AppState> for JobRetryContext {
    fn from_ref(state: &AppState) -> Self {
        Self {
            admission: admission(state),
        }
    }
}

impl FromRef<AppState> for JobDraftContext {
    fn from_ref(state: &AppState) -> Self {
        Self {
            compatibility: JobCompatibilityResolutionContext {
                admission: admission(state),
            },
            jobs: state.jobs.clone(),
        }
    }
}

impl FromRef<AppState> for JobDraftStoreContext {
    fn from_ref(state: &AppState) -> Self {
        Self {
            jobs: state.jobs.clone(),
        }
    }
}
