//! Axum extraction adapter for the job application's narrow authority bundle.

use axum::extract::FromRef;

use crate::{
    app_state::AppState,
    jobs::{
        application::context::{JobControlContext, JobPreviewContext, JobResolutionContext},
        store::owner::JobStore,
    },
    upload_store::UploadStore,
};

/// Exact route authority for job-store-only endpoints.
///
/// The wrapper keeps Axum extraction off the durable [`JobStore`] owner itself, so transport
/// wiring cannot become another implementation site for the store's domain type.
#[derive(Clone)]
pub(super) struct JobStoreRouteState {
    pub(super) jobs: JobStore,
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
pub(super) struct UploadRouteState {
    pub(super) uploads: UploadStore,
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

impl FromRef<AppState> for JobResolutionContext {
    fn from_ref(state: &AppState) -> Self {
        Self {
            catalog: state.catalog.clone(),
            catalog_scan: state.catalog_scan.clone(),
            registry_config: state.registry_config.clone(),
            sessions: state.sessions.clone(),
            uploads: state.uploads.clone(),
            features: state.features.clone(),
            jobs: state.jobs.clone(),
            auth: state.auth.clone(),
            annotations: state.annotations.clone(),
            annotation_snapshots: state.annotation_snapshots.clone(),
            model_catalog: state.model_catalog.clone(),
            movies: state.movies.clone(),
        }
    }
}
