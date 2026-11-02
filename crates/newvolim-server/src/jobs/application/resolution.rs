//! Stateful compatibility resolution shared by preview and admission.

use newvolim_protocol::{
    JobCompatibilityRequest, JobCompatibilityResult, JobInputSelection, JobOutputTarget,
    JobSubmission,
};
use sha2::{Digest, Sha256};

use super::compatibility::{compatibility_for, CompatibilityError, CompatibilityErrorKind};
use crate::jobs::admission::service::resolve_submission;
use crate::jobs::application::context::JobCompatibilityResolutionContext;

fn compatibility_submission(
    state: &JobCompatibilityResolutionContext,
    request: &JobCompatibilityRequest,
) -> Result<JobSubmission, CompatibilityError> {
    let definition = state
        .jobs
        .definitions()
        .into_iter()
        .find(|definition| definition.id == request.definition_id.0)
        .ok_or_else(|| CompatibilityError::invalid("unknown job definition"))?;
    if definition.version != request.definition_version.0 {
        return Err(CompatibilityError::conflict(
            "job definition version changed",
        ));
    }
    let policy = crate::jobs::definitions::DEFINITION_REGISTRY
        .submission_policy(&definition.id)
        .map_err(CompatibilityError::invalid)?;
    let (input_dataset, input_dataset_version) = match &request.inputs {
        JobInputSelection::Datasets { datasets } => {
            let primary = datasets
                .iter()
                .min_by_key(|dataset| dataset.ordinal)
                .ok_or_else(|| CompatibilityError::invalid("a dataset input is required"))?;
            (primary.dataset_id.clone(), primary.expected_version)
        }
        JobInputSelection::Uploads { uploads } => {
            let primary = uploads
                .iter()
                .min_by_key(|upload| upload.ordinal)
                .ok_or_else(|| CompatibilityError::invalid("an upload input is required"))?;
            (
                newvolim_protocol::DatasetId(format!("upload:{}", primary.upload_id.0)),
                None,
            )
        }
        JobInputSelection::None => {
            return Err(CompatibilityError::invalid("a job input is required"));
        }
    };
    // Compatibility resolution must exercise every scientific/stateful admission check, while
    // output reservation remains a launch-only side effect. Definitions which require a separate
    // output only inspect the variant during resolution, so use a non-reservable sentinel target.
    let output = match policy {
        crate::jobs::definitions::model::SubmissionPolicy::Collection
        | crate::jobs::definitions::model::SubmissionPolicy::Conversion
        | crate::jobs::definitions::model::SubmissionPolicy::Registration => {
            JobOutputTarget::SeparateDataset {
                configured_root_id: "__compatibility_preview__".into(),
                relative_name: "__compatibility_preview__".into(),
                conflict_policy: newvolim_protocol::JobOutputConflictPolicy::Fail,
            }
        }
        _ => JobOutputTarget::default(),
    };
    Ok(JobSubmission {
        definition_id: definition.id,
        input_dataset,
        input_dataset_version,
        payload: request.payload.clone(),
        output,
    })
}

pub(crate) async fn resolve_compatibility(
    state: JobCompatibilityResolutionContext,
    actor: &str,
    request: &JobCompatibilityRequest,
) -> Result<JobCompatibilityResult, CompatibilityError> {
    let basic = compatibility_for(&state, request);
    if !basic.compatible {
        return Ok(basic);
    }
    let policy = crate::jobs::definitions::DEFINITION_REGISTRY
        .submission_policy(&request.definition_id.0)
        .map_err(CompatibilityError::invalid)?;
    if !matches!(
        policy,
        crate::jobs::definitions::model::SubmissionPolicy::Movie
            | crate::jobs::definitions::model::SubmissionPolicy::Training
            | crate::jobs::definitions::model::SubmissionPolicy::Collection
            | crate::jobs::definitions::model::SubmissionPolicy::Conversion
            | crate::jobs::definitions::model::SubmissionPolicy::Registration
    ) {
        let mut basic = basic;
        let actor_token = serde_json::to_vec(&(actor, &basic.compatibility_token))
            .expect("identity and compatibility digest are serializable");
        basic.compatibility_token = format!("sha256:{:x}", Sha256::digest(actor_token));
        return Ok(basic);
    }
    let submission = compatibility_submission(&state, request)?;
    resolve_submission(state.admission, actor, submission)
        .await
        .map(|resolved| resolved.compatibility)
        .map_err(|error| {
            let (kind, message) = error.into_parts();
            let kind = match kind {
                crate::jobs::admission::service::JobAdmissionErrorKind::Invalid => {
                    CompatibilityErrorKind::Invalid
                }
                crate::jobs::admission::service::JobAdmissionErrorKind::Conflict => {
                    CompatibilityErrorKind::Conflict
                }
                crate::jobs::admission::service::JobAdmissionErrorKind::Unavailable => {
                    CompatibilityErrorKind::Unavailable
                }
                crate::jobs::admission::service::JobAdmissionErrorKind::Internal => {
                    CompatibilityErrorKind::Internal
                }
            };
            CompatibilityError { kind, message }
        })
}
