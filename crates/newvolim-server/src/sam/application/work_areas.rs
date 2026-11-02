//! Durable SAM work-area and editable-mask use cases.

use super::{SamContext, SamError};
use crate::sam_mask_store::{SamMutationError, SamMutationErrorKind};
use newvolim_protocol::SamMaskPatch;
use newvolim_protocol::{
    SamMaskSessionCreate, SamMaskSessionState, SamWorkArea, SamWorkAreaCreate, SamWorkAreaUpdate,
};

pub(crate) fn list(
    context: &SamContext,
    owner: &str,
    dataset: &str,
) -> Result<Vec<SamWorkArea>, SamError> {
    context.resolve_dataset(dataset)?;
    context
        .masks
        .list_work_areas(owner, dataset)
        .map_err(SamError::internal)
}

pub(crate) fn create(
    context: &SamContext,
    owner: String,
    dataset: String,
    request: SamWorkAreaCreate,
) -> Result<SamWorkArea, SamError> {
    let root = context.resolve_dataset(&dataset)?;
    let session = context
        .sessions
        .session_for(&dataset, &root)
        .map_err(SamError::internal)?;
    let shape = session
        .summary()
        .voxel_shape_xyz
        .ok_or_else(|| SamError::bad_request("dataset has no spatial shape"))?;
    let (h_axis, v_axis, cut_axis) = request.plane.axes();
    if u64::from(request.bounds[2]) > shape[h_axis]
        || u64::from(request.bounds[3]) > shape[v_axis]
        || u64::from(request.z) >= shape[cut_axis]
    {
        return Err(SamError::bad_request(
            "SAM work area lies outside the dataset",
        ));
    }
    context
        .masks
        .create_work_area(owner, dataset, request)
        .map_err(SamError::bad_request)
}

pub(crate) fn get(
    context: &SamContext,
    owner: &str,
    dataset: &str,
    id: &str,
) -> Result<SamWorkArea, SamError> {
    context.resolve_dataset(dataset)?;
    context
        .masks
        .work_area(owner, dataset, id)
        .map_err(SamError::not_found)
}

pub(crate) fn update(
    context: &SamContext,
    owner: &str,
    dataset: &str,
    id: &str,
    request: SamWorkAreaUpdate,
) -> Result<SamWorkArea, SamError> {
    context.resolve_dataset(dataset)?;
    context
        .masks
        .update_work_area(owner, dataset, id, request)
        .map_err(classify_mutation_error)
}

pub(crate) fn delete_work_area(
    context: &SamContext,
    owner: &str,
    dataset: &str,
    id: &str,
) -> Result<(), SamError> {
    context.resolve_dataset(dataset)?;
    context
        .masks
        .delete_work_area(owner, dataset, id)
        .map_err(SamError::not_found)?;
    context
        .audit
        .record(owner, "sam.work_area_delete", &format!("{dataset}/{id}"))
        .map_err(SamError::internal)
}

pub(crate) fn preview(
    context: &SamContext,
    owner: &str,
    dataset: &str,
    id: &str,
) -> Result<Vec<u8>, SamError> {
    context.resolve_dataset(dataset)?;
    context
        .masks
        .preview(owner, dataset, id)
        .map_err(SamError::not_found)
}

pub(crate) fn clear(
    context: &SamContext,
    owner: &str,
    dataset: &str,
    id: &str,
) -> Result<SamWorkArea, SamError> {
    context.resolve_dataset(dataset)?;
    context
        .masks
        .clear_work_area(owner, dataset, id)
        .map_err(SamError::bad_request)
}

pub(crate) fn create_mask_session(
    context: &SamContext,
    owner: String,
    dataset: String,
    request: SamMaskSessionCreate,
) -> Result<SamMaskSessionState, SamError> {
    context.resolve_dataset(&dataset)?;
    context
        .masks
        .create(owner, dataset, request.z)
        .map_err(SamError::bad_request)
}

pub(crate) fn patch_mask_session(
    context: &SamContext,
    owner: &str,
    dataset: &str,
    id: &str,
    patch: SamMaskPatch,
) -> Result<SamMaskSessionState, SamError> {
    context.resolve_dataset(dataset)?;
    context
        .masks
        .patch(owner, dataset, id, patch)
        .map_err(classify_mutation_error)
}

pub(crate) fn delete_mask_session(
    context: &SamContext,
    owner: &str,
    dataset: &str,
    id: &str,
) -> Result<(), SamError> {
    context.resolve_dataset(dataset)?;
    context
        .masks
        .delete(owner, dataset, id)
        .map_err(SamError::not_found)
}

fn classify_mutation_error(error: SamMutationError) -> SamError {
    let kind = match error.kind() {
        SamMutationErrorKind::Invalid => super::SamErrorKind::BadRequest,
        SamMutationErrorKind::Conflict => super::SamErrorKind::Conflict,
    };
    SamError::new(kind, error.into_message())
}
