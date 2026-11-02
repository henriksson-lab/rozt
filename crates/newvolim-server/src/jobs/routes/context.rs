//! Axum extraction adapter for the job application's narrow authority bundle.

use axum::extract::FromRef;

use crate::{app_state::AppState, jobs::application::context::JobApplicationContext};

impl FromRef<AppState> for JobApplicationContext {
    fn from_ref(state: &AppState) -> Self {
        Self {
            catalog: state.catalog.clone(),
            catalog_scan: state.catalog_scan.clone(),
            registry_config: state.registry_config.clone(),
            sessions: state.sessions.clone(),
            features: state.features.clone(),
            jobs: state.jobs.clone(),
            uploads: state.uploads.clone(),
            auth: state.auth.clone(),
            annotations: state.annotations.clone(),
            annotation_snapshots: state.annotation_snapshots.clone(),
            model_catalog: state.model_catalog.clone(),
            movies: state.movies.clone(),
        }
    }
}
