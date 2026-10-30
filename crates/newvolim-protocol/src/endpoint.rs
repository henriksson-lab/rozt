//! Typed HTTP endpoint descriptors shared by server and Rust clients.
//!
//! These descriptors do not prescribe a web framework. They bind method, path template, request
//! and response types, allowing route adapters and clients to migrate incrementally without a
//! second set of wire structs.

use std::marker::PhantomData;

use crate::{
    CompatibleJobDefinitions, CompatibleJobDefinitionsRequest, CreateJobLaunchDraftRequest,
    DatasetVersion, JobBatchSubmission, JobBatchSubmissionResult, JobDefinitionSummary, JobDetail,
    JobLaunchDraft, JobSubmission, JobSummary,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HttpMethod {
    Get,
    Post,
    Put,
    Patch,
    Delete,
}

#[derive(Clone, Copy, Debug)]
pub struct Endpoint<Request, Response> {
    pub method: HttpMethod,
    /// Colon-prefixed components are path parameters, not literal URL syntax.
    pub path: &'static str,
    marker: PhantomData<fn(Request) -> Response>,
}

impl<Request, Response> Endpoint<Request, Response> {
    pub const fn new(method: HttpMethod, path: &'static str) -> Self {
        Self {
            method,
            path,
            marker: PhantomData,
        }
    }
}

pub mod endpoints {
    use super::*;

    pub const LIST_JOBS: Endpoint<(), Vec<JobSummary>> = Endpoint::new(HttpMethod::Get, "/v1/jobs");
    pub const SUBMIT_JOB: Endpoint<JobSubmission, JobSummary> =
        Endpoint::new(HttpMethod::Post, "/v1/jobs");
    pub const JOB_DETAIL: Endpoint<(), JobDetail> =
        Endpoint::new(HttpMethod::Get, "/v1/jobs/:job_id");
    pub const JOB_DEFINITIONS: Endpoint<(), Vec<JobDefinitionSummary>> =
        Endpoint::new(HttpMethod::Get, "/v1/job-definitions");
    pub const COMPATIBLE_JOB_DEFINITIONS: Endpoint<
        CompatibleJobDefinitionsRequest,
        CompatibleJobDefinitions,
    > = Endpoint::new(HttpMethod::Post, "/v2/job-definitions/compatible");
    pub const CREATE_JOB_LAUNCH_DRAFT: Endpoint<CreateJobLaunchDraftRequest, JobLaunchDraft> =
        Endpoint::new(HttpMethod::Post, "/v2/job-launch-drafts");
    pub const SUBMIT_JOB_BATCH: Endpoint<JobBatchSubmission, JobBatchSubmissionResult> =
        Endpoint::new(HttpMethod::Post, "/v2/job-batches");
    /// External publishers call this after atomically replacing dataset pixels.
    pub const INVALIDATE_DATASET: Endpoint<(), DatasetVersion> =
        Endpoint::new(HttpMethod::Post, "/v1/datasets/:dataset/invalidate");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn job_endpoint_contracts_are_stable() {
        assert_eq!(endpoints::SUBMIT_JOB.method, HttpMethod::Post);
        assert_eq!(endpoints::SUBMIT_JOB.path, "/v1/jobs");
        assert_eq!(endpoints::JOB_DETAIL.path, "/v1/jobs/:job_id");
        assert_eq!(
            endpoints::COMPATIBLE_JOB_DEFINITIONS.path,
            "/v2/job-definitions/compatible"
        );
        assert_eq!(
            endpoints::CREATE_JOB_LAUNCH_DRAFT.path,
            "/v2/job-launch-drafts"
        );
        assert_eq!(endpoints::SUBMIT_JOB_BATCH.path, "/v2/job-batches");
    }
}
