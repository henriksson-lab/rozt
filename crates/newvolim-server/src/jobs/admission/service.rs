use std::path::PathBuf;

use newvolim_protocol::{
    DatasetInputRef, JobCompatibilityRequest, JobCompatibilityResult, JobDefinitionId,
    JobDefinitionVersion, JobInputSelection, JobSubmission, JobSummary,
};
use sha2::{Digest, Sha256};

use crate::annotation_store::layer::AnnotationLayer;
use crate::catalog::service::{CatalogAccessError, CatalogAccessErrorKind};
use crate::jobs::application::compatibility::compatibility_for;
use crate::jobs::application::context::{JobAdmissionContext, JobResolutionContext};
use crate::jobs::definitions::model::{JobResolutionPort, ResolvedAdditionalInputs};
use crate::jobs::store::owner::JobStore;
use crate::server_services::BlockingWorkLimiter;

/// The immutable result of definition evaluation.  No scheduler or persistence code is allowed
/// to rediscover inputs from the JSON payload: it consumes this value verbatim.  Keeping the
/// canonical request together with every resolved root also makes retry and batch admission use
/// the same authority as direct submission.
pub(crate) struct ResolvedJobPlan {
    pub(crate) request: JobSubmission,
    pub(crate) input_root: PathBuf,
    pub(crate) feature_root: PathBuf,
    pub(crate) additional_input_roots: Vec<PathBuf>,
    pub(crate) additional_inputs: Vec<newvolim_protocol::PinnedDatasetInput>,
    pub(crate) movie_annotations: Option<Vec<AnnotationLayer>>,
    pub(crate) compatibility: JobCompatibilityResult,
    digest: String,
}

impl JobResolutionPort for JobResolutionContext {
    fn datasets(&self) -> &crate::jobs::application::context::DatasetResolverContext {
        JobResolutionContext::resolver(self)
    }

    fn compatibility(&self) -> &crate::jobs::application::context::JobCompatibilityContext {
        JobResolutionContext::compatibility(self)
    }

    fn completed_upload_root(&self, id: &str, owner: &str) -> Result<PathBuf, String> {
        JobResolutionContext::completed_upload_root(self, id, owner)
    }

    fn annotation_snapshot(
        &self,
        id: &str,
    ) -> Result<newvolim_protocol::AnnotationSnapshot, String> {
        JobResolutionContext::annotation_snapshot(self, id)
    }

    fn model_revision(
        &self,
        id: &str,
    ) -> Result<Option<newvolim_protocol::SegmentationModelRevision>, String> {
        JobResolutionContext::model_revision(self, id)
    }

    fn movie_project(
        &self,
        owner: &str,
        dataset: &str,
        id: &str,
    ) -> Result<newvolim_protocol::MovieProject, String> {
        JobResolutionContext::movie_project(self, owner, dataset, id)
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum JobAdmissionErrorKind {
    Invalid,
    Conflict,
    Unavailable,
    Internal,
}

#[derive(Debug)]
pub(crate) struct JobAdmissionError {
    kind: JobAdmissionErrorKind,
    message: String,
}

impl JobAdmissionError {
    pub(crate) fn new(kind: JobAdmissionErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub(crate) fn into_parts(self) -> (JobAdmissionErrorKind, String) {
        (self.kind, self.message)
    }

    pub(crate) fn into_message(self) -> String {
        self.message
    }
}

impl From<(JobAdmissionErrorKind, String)> for JobAdmissionError {
    fn from((kind, message): (JobAdmissionErrorKind, String)) -> Self {
        Self { kind, message }
    }
}

impl From<CatalogAccessError> for JobAdmissionError {
    fn from(error: CatalogAccessError) -> Self {
        let kind = match error.kind {
            CatalogAccessErrorKind::NotFound => JobAdmissionErrorKind::Invalid,
            CatalogAccessErrorKind::Internal => JobAdmissionErrorKind::Internal,
        };
        Self::new(kind, error.message)
    }
}

#[derive(Clone)]
struct JobAdmissionService {
    jobs: JobStore,
    audit: crate::auth_store::AuditEventStore,
    blocking_work: BlockingWorkLimiter,
}

impl JobAdmissionService {
    fn new(
        jobs: JobStore,
        audit: crate::auth_store::AuditEventStore,
        blocking_work: BlockingWorkLimiter,
    ) -> Self {
        Self {
            jobs,
            audit,
            blocking_work,
        }
    }

    async fn admit(
        self,
        actor: String,
        resolved: ResolvedJobPlan,
        deferred: bool,
        reserved_job_id: Option<String>,
    ) -> Result<JobSummary, JobAdmissionError> {
        let _admission_evidence = (
            &resolved.compatibility.compatibility_token,
            &resolved.digest,
        );
        let jobs = self.jobs.clone();
        let persisted_actor = actor.clone();
        let job = self
            .blocking_work
            .run(move || {
                crate::jobs::application::store_service::JobApplicationStore::new(jobs.clone())
                    .coordinator()
                    .submit_resolved(
                        resolved.request,
                        resolved.input_root,
                        resolved.feature_root,
                        resolved.additional_input_roots,
                        resolved.additional_inputs,
                        resolved.movie_annotations,
                        persisted_actor,
                        None,
                        deferred,
                        reserved_job_id,
                    )
            })
            .await
            .map_err(|message| JobAdmissionError {
                kind: JobAdmissionErrorKind::Unavailable,
                message,
            })?
            .map_err(|message| JobAdmissionError {
                kind: JobAdmissionErrorKind::Invalid,
                message,
            })?;
        if let Err(message) = self.audit.record(&actor, "job.submit", &job.id) {
            eprintln!("job submit audit failed after commit: {message}");
        }
        Ok(job)
    }
}

pub(crate) async fn resolve_submission(
    state: JobResolutionContext,
    actor: &str,
    mut request: JobSubmission,
) -> Result<ResolvedJobPlan, JobAdmissionError> {
    let resolution = crate::jobs::definitions::DEFINITION_REGISTRY
        .resolution(&request.definition_id)
        .map_err(|message| JobAdmissionError::new(JobAdmissionErrorKind::Invalid, message))?;
    (resolution.hydrate)(&state, actor, &mut request)?;
    let primary = (resolution.primary)(&state, actor, &mut request)?;
    let root = primary.root;
    let conversion_input = primary.is_upload;
    let ResolvedAdditionalInputs {
        roots: additional_roots,
        dataset_ids: additional_dataset_ids,
    } = (resolution.additional)(&state, &mut request)?;
    let feature_root = if conversion_input {
        root.clone()
    } else {
        state.resolver().resolve_features(&request.input_dataset)?
    };
    let movie_annotations = (resolution.annotations)(&state, &request, &feature_root)?;
    /* definition-owned hooks above replace the former scientific-policy branches. */
    let additional_versions = state
        .resolver()
        .dataset_versions(additional_dataset_ids.iter().map(String::as_str))
        .map_err(|message| JobAdmissionError::new(JobAdmissionErrorKind::Internal, message))?;
    let additional_inputs = additional_dataset_ids
        .into_iter()
        .map(|dataset_id| {
            Ok(newvolim_protocol::PinnedDatasetInput {
                expected_version: additional_versions[&dataset_id].try_into().map_err(
                    |message: &'static str| (JobAdmissionErrorKind::Invalid, message.to_owned()),
                )?,
                dataset_id: newvolim_protocol::DatasetId(dataset_id),
                // JobStore binds the resolved immutable roots below before persistence.
                locator: newvolim_protocol::PinnedDatasetLocator::default(),
                source_revision: String::new(),
                access: newvolim_protocol::DatasetAccess::Read,
            })
        })
        .collect::<Result<Vec<_>, JobAdmissionError>>()?;
    let definition = state
        .compatibility()
        .definitions()
        .into_iter()
        .find(|definition| definition.id == request.definition_id)
        .ok_or_else(|| {
            (
                JobAdmissionErrorKind::Invalid,
                "unknown job definition".into(),
            )
        })?;
    let inputs = if conversion_input {
        let payload: newvolim_protocol::ConvertOmeZarrJobPayload =
            serde_json::from_value(request.payload.clone()).map_err(|error| {
                (
                    JobAdmissionErrorKind::Invalid,
                    format!("invalid conversion payload: {error}"),
                )
            })?;
        JobInputSelection::Uploads {
            uploads: vec![newvolim_protocol::UploadInputRef {
                upload_id: newvolim_protocol::UploadId(payload.upload_id),
                expected_version: 1,
                file_name: "resolved upload".into(),
                ordinal: 0,
            }],
        }
    } else {
        let mut datasets = vec![DatasetInputRef {
            dataset_id: request.input_dataset.clone(),
            expected_version: request.input_dataset_version,
            role: newvolim_protocol::InputRole("primary".into()),
            ordinal: 0,
        }];
        datasets.extend(additional_inputs.iter().enumerate().map(|(index, input)| {
            DatasetInputRef {
                dataset_id: input.dataset_id.clone(),
                expected_version: Some(newvolim_protocol::DatasetVersion(
                    input.expected_version.get(),
                )),
                role: newvolim_protocol::InputRole("additional".into()),
                ordinal: u32::try_from(index + 1).unwrap_or(u32::MAX),
            }
        }));
        JobInputSelection::Datasets { datasets }
    };
    let mut compatibility = compatibility_for(
        state.compatibility(),
        &JobCompatibilityRequest {
            definition_id: JobDefinitionId(request.definition_id.clone()),
            definition_version: JobDefinitionVersion(definition.version),
            inputs: inputs.clone(),
            payload: request.payload.clone(),
        },
    );
    if !compatibility.compatible {
        return Err(JobAdmissionError::from((
            JobAdmissionErrorKind::Conflict,
            serde_json::to_string(&compatibility)
                .unwrap_or_else(|_| "resolved inputs are incompatible".into()),
        )));
    }
    let resolved_payload = crate::jobs::definitions::DEFINITION_REGISTRY
        .resolve_submission_payload(
            &request.definition_id,
            request.payload.clone(),
            &compatibility.datasets,
        )
        .map_err(|message| JobAdmissionError::new(JobAdmissionErrorKind::Conflict, message))?;
    if resolved_payload != request.payload {
        request.payload = resolved_payload;
        compatibility = compatibility_for(
            state.compatibility(),
            &JobCompatibilityRequest {
                definition_id: JobDefinitionId(request.definition_id.clone()),
                definition_version: JobDefinitionVersion(definition.version),
                inputs,
                payload: request.payload.clone(),
            },
        );
        if !compatibility.compatible {
            return Err(JobAdmissionError::from((
                JobAdmissionErrorKind::Conflict,
                serde_json::to_string(&compatibility)
                    .unwrap_or_else(|_| "resolved inputs are incompatible".into()),
            )));
        }
    }
    // This is the compatibility authority shared by preview, drafts and admission. Output
    // placement is intentionally absent: it is validated/reserved after scientific admission and
    // cannot change the resolved pixels, tables, model snapshot or semantic bindings.
    let compatibility_payload = serde_json::to_vec(&(
        actor,
        &request.definition_id,
        request.input_dataset.as_str(),
        request.input_dataset_version,
        &request.payload,
        &compatibility.datasets,
        &compatibility.group_issues,
        &root,
        &feature_root,
        &additional_roots,
        &additional_inputs,
        &movie_annotations,
    ))
    .map_err(|error| {
        (
            JobAdmissionErrorKind::Internal,
            format!("serialize compatibility evidence: {error}"),
        )
    })?;
    compatibility.compatibility_token =
        format!("sha256:{:x}", Sha256::digest(compatibility_payload));
    let digest_payload = serde_json::to_vec(&(
        &request,
        &compatibility,
        &root,
        &feature_root,
        &additional_roots,
        &additional_inputs,
        &movie_annotations,
    ))
    .map_err(|error| {
        (
            JobAdmissionErrorKind::Internal,
            format!("serialize resolved submission: {error}"),
        )
    })?;
    Ok(ResolvedJobPlan {
        request,
        input_root: root,
        feature_root,
        additional_input_roots: additional_roots,
        additional_inputs,
        movie_annotations,
        compatibility,
        digest: format!("sha256:{:x}", Sha256::digest(digest_payload)),
    })
}

pub(crate) async fn submit_job_impl(
    state: JobAdmissionContext,
    actor: String,
    request: JobSubmission,
    deferred: bool,
    reserved_job_id: Option<String>,
) -> Result<JobSummary, JobAdmissionError> {
    let resolved = resolve_submission(state.resolution().clone(), &actor, request).await?;
    let (_, jobs, auth, blocking_work) = state.into_parts();
    JobAdmissionService::new(jobs, auth, blocking_work)
        .admit(actor, resolved, deferred, reserved_job_id)
        .await
}
