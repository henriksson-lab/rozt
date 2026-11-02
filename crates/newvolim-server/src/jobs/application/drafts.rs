//! Typed launch-draft commands. HTTP routes only adapt transport values to these operations.

use newvolim_protocol::{
    CreateJobLaunchDraftRequest, JobCompatibilityRequest, JobLaunchDraft,
    PatchJobLaunchDraftRequest,
};

use super::{
    batch_store::JobBatchStore,
    compatibility::{pin_current_dataset_versions, CompatibilityError, CompatibilityErrorKind},
    context::{JobDraftContext, JobDraftStoreContext},
    resolution::resolve_compatibility,
};
use crate::server_services::bounded_storage;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DraftErrorKind {
    Invalid,
    NotFound,
    Conflict,
    Unavailable,
    Internal,
}

#[derive(Debug)]
pub(crate) struct DraftError {
    pub(crate) kind: DraftErrorKind,
    pub(crate) message: String,
}

impl DraftError {
    fn new(kind: DraftErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl From<CompatibilityError> for DraftError {
    fn from(error: CompatibilityError) -> Self {
        let kind = match error.kind {
            CompatibilityErrorKind::Invalid => DraftErrorKind::Invalid,
            CompatibilityErrorKind::Conflict => DraftErrorKind::Conflict,
            CompatibilityErrorKind::Unavailable => DraftErrorKind::Unavailable,
            CompatibilityErrorKind::Internal => DraftErrorKind::Internal,
        };
        Self::new(kind, error.message)
    }
}

pub(crate) async fn create_draft(
    state: JobDraftContext,
    owner: String,
    mut request: CreateJobLaunchDraftRequest,
) -> Result<JobLaunchDraft, DraftError> {
    pin_current_dataset_versions(&state.compatibility, &mut request.inputs)?;
    let compatibility = resolve_compatibility(
        state.compatibility,
        &owner,
        &JobCompatibilityRequest {
            definition_id: request.definition_id.clone(),
            definition_version: request.definition_version,
            inputs: request.inputs.clone(),
            payload: request.payload.clone(),
        },
    )
    .await?;
    bounded_storage(move || {
        JobBatchStore::from_store(&state.jobs).create_launch_draft(&owner, request, compatibility)
    })
    .await
    .map_err(|message| DraftError::new(DraftErrorKind::Unavailable, message))?
    .map_err(|message| DraftError::new(DraftErrorKind::Invalid, message))
}

pub(crate) fn get_draft(
    state: &JobDraftStoreContext,
    owner: &str,
    id: &str,
) -> Result<JobLaunchDraft, DraftError> {
    JobBatchStore::from_store(&state.jobs)
        .launch_draft(owner, id)
        .map_err(|message| DraftError::new(DraftErrorKind::NotFound, message))
}

pub(crate) async fn patch_draft(
    state: JobDraftContext,
    owner: String,
    id: String,
    patch: PatchJobLaunchDraftRequest,
) -> Result<JobLaunchDraft, DraftError> {
    let current = get_draft(
        &JobDraftStoreContext {
            jobs: state.jobs.clone(),
        },
        &owner,
        &id,
    )?;
    let compatibility = resolve_compatibility(
        state.compatibility,
        &owner,
        &JobCompatibilityRequest {
            definition_id: current.definition_id.clone(),
            definition_version: current.definition_version,
            inputs: patch
                .inputs
                .clone()
                .unwrap_or_else(|| current.inputs.clone()),
            payload: patch
                .payload
                .clone()
                .unwrap_or_else(|| current.payload.clone()),
        },
    )
    .await?;
    bounded_storage(move || {
        JobBatchStore::from_store(&state.jobs).patch_launch_draft(&owner, &id, patch, compatibility)
    })
    .await
    .map_err(|message| DraftError::new(DraftErrorKind::Unavailable, message))?
    .map_err(|message| DraftError::new(DraftErrorKind::Conflict, message))
}

pub(crate) async fn delete_draft(
    state: JobDraftStoreContext,
    owner: String,
    id: String,
) -> Result<(), DraftError> {
    bounded_storage(move || JobBatchStore::from_store(&state.jobs).delete_launch_draft(&owner, &id))
        .await
        .map_err(|message| DraftError::new(DraftErrorKind::Unavailable, message))?
        .map_err(|message| DraftError::new(DraftErrorKind::NotFound, message))
}
