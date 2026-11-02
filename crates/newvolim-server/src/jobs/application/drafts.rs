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

fn pin_effective_patch_inputs(
    patch: &mut PatchJobLaunchDraftRequest,
    current: &newvolim_protocol::JobInputSelection,
    pin: impl FnOnce(&mut newvolim_protocol::JobInputSelection) -> Result<(), DraftError>,
) -> Result<newvolim_protocol::JobInputSelection, DraftError> {
    let mut inputs = patch.inputs.clone().unwrap_or_else(|| current.clone());
    pin(&mut inputs)?;
    // Persist exactly the immutable selection used to compute compatibility, including when the
    // client omitted inputs and the current selection needed publication pinning.
    patch.inputs = Some(inputs.clone());
    Ok(inputs)
}

pub(crate) async fn create_draft(
    state: JobDraftContext,
    owner: String,
    mut request: CreateJobLaunchDraftRequest,
) -> Result<JobLaunchDraft, DraftError> {
    pin_current_dataset_versions(state.compatibility(), &mut request.inputs)?;
    let compatibility = resolve_compatibility(
        state.resolution().clone(),
        &owner,
        &JobCompatibilityRequest {
            definition_id: request.definition_id.clone(),
            definition_version: request.definition_version,
            inputs: request.inputs.clone(),
            payload: request.payload.clone(),
        },
    )
    .await?;
    let blocking_work = state.blocking_work().clone();
    blocking_work
        .run(move || {
            JobBatchStore::from_store(state.jobs()).create_launch_draft(
                &owner,
                request,
                compatibility,
            )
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
    JobBatchStore::from_store(state.jobs())
        .launch_draft(owner, id)
        .map_err(|message| DraftError::new(DraftErrorKind::NotFound, message))
}

pub(crate) async fn patch_draft(
    state: JobDraftContext,
    owner: String,
    id: String,
    mut patch: PatchJobLaunchDraftRequest,
) -> Result<JobLaunchDraft, DraftError> {
    let current = get_draft(
        &JobDraftStoreContext::new(state.jobs().clone(), state.blocking_work().clone()),
        &owner,
        &id,
    )?;
    let effective_inputs = pin_effective_patch_inputs(&mut patch, &current.inputs, |inputs| {
        pin_current_dataset_versions(state.compatibility(), inputs).map_err(Into::into)
    })?;
    let compatibility = resolve_compatibility(
        state.resolution().clone(),
        &owner,
        &JobCompatibilityRequest {
            definition_id: current.definition_id.clone(),
            definition_version: current.definition_version,
            inputs: effective_inputs,
            payload: patch
                .payload
                .clone()
                .unwrap_or_else(|| current.payload.clone()),
        },
    )
    .await?;
    let blocking_work = state.blocking_work().clone();
    blocking_work
        .run(move || {
            JobBatchStore::from_store(state.jobs()).patch_launch_draft(
                &owner,
                &id,
                patch,
                compatibility,
            )
        })
        .await
        .map_err(|message| DraftError::new(DraftErrorKind::Unavailable, message))?
        .map_err(|message| DraftError::new(DraftErrorKind::Conflict, message))
}

#[cfg(test)]
mod tests {
    use super::*;
    use newvolim_protocol::{
        DatasetId, DatasetInputRef, DatasetVersion, InputRole, JobInputSelection,
    };

    #[test]
    fn patched_dataset_inputs_are_persisted_after_publication_pinning() {
        let current = JobInputSelection::None;
        let replacement = JobInputSelection::Datasets {
            datasets: vec![DatasetInputRef {
                dataset_id: DatasetId("sample".into()),
                expected_version: None,
                role: InputRole("primary".into()),
                ordinal: 0,
            }],
        };
        let mut patch = PatchJobLaunchDraftRequest {
            expected_revision: 3,
            inputs: Some(replacement),
            payload: None,
            output: None,
        };

        let effective = pin_effective_patch_inputs(&mut patch, &current, |inputs| {
            let JobInputSelection::Datasets { datasets } = inputs else {
                panic!("replacement inputs must be datasets")
            };
            datasets[0].expected_version = Some(DatasetVersion(17));
            Ok(())
        })
        .expect("pinning succeeds");

        assert_eq!(patch.inputs.as_ref(), Some(&effective));
        let JobInputSelection::Datasets { datasets } = effective else {
            panic!("effective inputs must remain datasets")
        };
        assert_eq!(datasets[0].expected_version, Some(DatasetVersion(17)));
    }
}

pub(crate) async fn delete_draft(
    state: JobDraftStoreContext,
    owner: String,
    id: String,
) -> Result<(), DraftError> {
    let blocking_work = state.blocking_work().clone();
    blocking_work
        .run(move || JobBatchStore::from_store(state.jobs()).delete_launch_draft(&owner, &id))
        .await
        .map_err(|message| DraftError::new(DraftErrorKind::Unavailable, message))?
        .map_err(|message| DraftError::new(DraftErrorKind::NotFound, message))
}
