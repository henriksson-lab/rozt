//! HTTP adapters for job-definition compatibility queries.

use axum::extract::{Extension, State};
use axum::Json;
use newvolim_protocol::{
    CompatibilityIssue, CompatibleJobDefinitions, CompatibleJobDefinitionsRequest,
    JobCompatibilityRequest, JobCompatibilityResult,
};

use crate::auth_store::Identity;
use crate::jobs::application::compatibility::{
    compatibility_for, compatible_job_definitions as compatible_definitions,
};
use crate::jobs::application::context::JobCompatibilityResolutionContext;
use crate::jobs::application::resolution::resolve_compatibility;
use crate::jobs::routes::context::JobStoreRouteState;

pub(crate) async fn job_definitions(
    State(JobStoreRouteState { jobs }): State<JobStoreRouteState>,
) -> Json<Vec<newvolim_protocol::JobDefinitionSummary>> {
    Json(jobs.definitions())
}

pub(crate) async fn job_definition_compatibility(
    State(state): State<JobCompatibilityResolutionContext>,
    Extension(identity): Extension<Identity>,
    Json(request): Json<JobCompatibilityRequest>,
) -> Json<JobCompatibilityResult> {
    let result = match resolve_compatibility(state.clone(), &identity.0, &request).await {
        Ok(result) => result,
        Err(error) => {
            let mut result = compatibility_for(&state, &request);
            result.compatible = false;
            result
                .group_issues
                .push(CompatibilityIssue::IncompatibleGroup {
                    message: error.message,
                });
            result.compatibility_token.clear();
            result
        }
    };
    Json(result)
}

pub(crate) async fn compatible_job_definitions(
    State(state): State<JobCompatibilityResolutionContext>,
    Json(request): Json<CompatibleJobDefinitionsRequest>,
) -> Json<CompatibleJobDefinitions> {
    Json(compatible_definitions(&state, &request))
}
