//! Axum extraction wiring for the SAM application authority.

use axum::extract::FromRef;

use crate::{app_state::AppState, sam::application::SamContext};

impl FromRef<AppState> for SamContext {
    fn from_ref(state: &AppState) -> Self {
        SamContext::new(
            state.catalog.clone(),
            state.sessions.clone(),
            state.features.clone(),
            state.auth.audit_events(),
            state.model_catalog.clone(),
            state.sam.clone(),
            state.sam_masks.clone(),
        )
    }
}
