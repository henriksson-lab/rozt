//! SAM candidate acceptance, correction, and label publication.

use super::{preview, SamContext, SamError, SamErrorKind};
use crate::sam::mask_codec;
use crate::server_services::scoped_blocking;
use newvolim_protocol::{
    OrthogonalPlane, SamAcceptMode, SamAcceptRequest, SamAcceptResponse, SamWorkAreaPublishedResult,
};

pub(crate) async fn accept(
    context: &SamContext,
    owner: String,
    dataset: String,
    request: SamAcceptRequest,
) -> Result<SamAcceptResponse, SamError> {
    if let Some(class) = &request.annotation_class {
        if class.class_id == 0 || class.name.trim().is_empty() {
            return Err(SamError::from((
                SamErrorKind::BadRequest,
                "an annotation type needs a nonzero ID and a name".into(),
            )));
        }
        if request
            .label_schema_revision_id
            .as_deref()
            .is_none_or(str::is_empty)
        {
            return Err(SamError::from((
                SamErrorKind::BadRequest,
                "a named annotation type requires a schema revision".into(),
            )));
        }
    }
    if let Some(work_area_id) = request.preview.work_area_id.as_deref() {
        let area = context
            .masks
            .work_area(&owner, &dataset, work_area_id)
            .map_err(|message| SamError::new(SamErrorKind::NotFound, message))?;
        let expected_class = area.active_class_id.and_then(|class_id| {
            area.label_schema
                .as_ref()?
                .classes
                .iter()
                .find(|class| class.class_id == class_id)
                .cloned()
        });
        let expected_schema = area
            .label_schema
            .as_ref()
            .map(|schema| schema.revision_id.as_str());
        if expected_class != request.annotation_class
            || expected_schema != request.label_schema_revision_id.as_deref()
        {
            return Err(SamError::from((
                SamErrorKind::Conflict,
                "annotation type differs from the SAM work area".into(),
            )));
        }
    }
    let label_id = match request.mode {
        SamAcceptMode::NewResult => 1,
        SamAcceptMode::Add | SamAcceptMode::Replace | SamAcceptMode::Subtract => {
            request.label_id.filter(|id| *id != 0).ok_or_else(|| {
                (
                    SamErrorKind::BadRequest,
                    "editing an existing result requires a nonzero labelId".into(),
                )
            })?
        }
    };
    let root = context.resolve_dataset(&dataset)?;
    let preview = preview::compute(context, &owner, &dataset, request.preview.clone()).await?;
    if preview.prompt_revision != request.preview.prompts.revision
        || preview.image_recipe_revision != request.preview.image_recipe_revision
    {
        return Err(SamError::new(
            SamErrorKind::Conflict,
            "SAM preview inputs changed",
        ));
    }
    let candidate = preview
        .candidates
        .into_iter()
        .find(|candidate| candidate.candidate == request.candidate)
        .ok_or_else(|| {
            (
                SamErrorKind::BadRequest,
                "SAM candidate does not exist".into(),
            )
        })?;
    let candidate_score = candidate.score;
    let proposal_mask = candidate.mask.ok_or_else(|| {
        (
            SamErrorKind::Unavailable,
            "the configured SAM predictor did not return a publishable mask".into(),
        )
    })?;
    let mask = mask_codec::apply_corrections(&proposal_mask, &request.corrections)
        .map_err(|message| SamError::new(SamErrorKind::BadRequest, message))?;
    let (added_pixels, removed_pixels) = mask_codec::correction_counts(&proposal_mask, &mask)
        .map_err(|message| SamError::new(SamErrorKind::BadRequest, message))?;
    let final_mask_sha256 = mask_codec::digest(&mask);
    let accepted_mask = mask.clone();
    let correction_revision = request.corrections.len() as u64;
    let annotation_class_id = request
        .annotation_class
        .as_ref()
        .map(|class| class.class_id)
        .unwrap_or(0);
    let result_name = request.result_name.trim().to_owned();
    let work_area_id = request.preview.work_area_id.clone();
    let mode = request.mode;
    let plane = request.preview.plane;
    let z = request.preview.prompts.z as usize;
    let operation = match mode {
        SamAcceptMode::NewResult => "newResult",
        SamAcceptMode::Add => "add",
        SamAcceptMode::Replace => "replace",
        SamAcceptMode::Subtract => "subtract",
    };
    let provenance = serde_json::json!({
        "schema": "rozt.sam.commit/v1",
        "actor": owner.clone(),
        "dataset": dataset.clone(),
        "workAreaId": work_area_id,
        "operation": operation,
        "labelId": label_id,
        "z": z,
        "candidate": request.candidate,
        "promptRevision": request.preview.prompts.revision,
        "imageRecipeRevision": request.preview.image_recipe_revision,
        "predictor": preview.predictor,
        "modelRevisionId": request.preview.model_revision_id,
        "annotationClass": request.annotation_class,
        "labelSchemaRevisionId": request.label_schema_revision_id,
        "correctionRevision": correction_revision,
        "addedPixels": added_pixels,
        "removedPixels": removed_pixels,
        "finalMaskSha256": final_mask_sha256,
    });
    let published = scoped_blocking(move || {
        let pyramid = blockflow::ome_zarr::OmeVolumePyramid::open(&root, 0, 0)
            .map_err(|error| error.to_string())?;
        let sparse_mask = blockflow::label_publish::SparseBinaryMask {
            width: mask.width as usize,
            height: mask.height as usize,
            origin_xy: mask.origin_xy,
            extent_xy: mask.extent_xy,
            runs: &mask.runs,
        };
        let spacing_zyx = pyramid.voxel_size();
        let measurement = blockflow::label_publish::ObjectTableMeasurement {
            spacing_xyz: [spacing_zyx[2], spacing_zyx[1], spacing_zyx[0]],
            selected_score: candidate_score,
            class_id: annotation_class_id,
        };
        match (plane, mode) {
            (OrthogonalPlane::Xy, SamAcceptMode::NewResult) => {
                blockflow::label_publish::publish_sparse_plane_segmentation(
                    &pyramid,
                    &result_name,
                    z,
                    sparse_mask,
                    label_id,
                    measurement,
                    Some(&provenance),
                )
            }
            (
                OrthogonalPlane::Xy,
                SamAcceptMode::Add | SamAcceptMode::Replace | SamAcceptMode::Subtract,
            ) => {
                let edit_mode = match mode {
                    SamAcceptMode::Add => blockflow::label_publish::LabelEditMode::Add,
                    SamAcceptMode::Replace => blockflow::label_publish::LabelEditMode::Replace,
                    SamAcceptMode::Subtract => blockflow::label_publish::LabelEditMode::Subtract,
                    SamAcceptMode::NewResult => unreachable!(),
                };
                blockflow::label_publish::edit_sparse_plane_segmentation(
                    &pyramid,
                    &result_name,
                    z,
                    sparse_mask,
                    label_id,
                    edit_mode,
                    measurement,
                    Some(&provenance),
                )
            }
            (OrthogonalPlane::Xz | OrthogonalPlane::Yz, SamAcceptMode::NewResult) => {
                let owned = match mask_codec::side_mask_as_xy_slices(&mask, plane, z) {
                    Ok(owned) => owned,
                    Err(message) => return Err(message),
                };
                let masks = owned
                    .iter()
                    .map(|slice| {
                        (
                            slice.z,
                            blockflow::label_publish::SparseBinaryMask {
                                width: slice.width,
                                height: slice.height,
                                origin_xy: slice.origin_xy,
                                extent_xy: slice.extent_xy,
                                runs: &slice.runs,
                            },
                        )
                    })
                    .collect::<Vec<_>>();
                blockflow::label_publish::publish_sparse_volume_segmentation(
                    &pyramid,
                    &result_name,
                    &masks,
                    label_id,
                    measurement,
                    Some(&provenance),
                )
            }
            (
                OrthogonalPlane::Xz | OrthogonalPlane::Yz,
                SamAcceptMode::Add | SamAcceptMode::Replace | SamAcceptMode::Subtract,
            ) => {
                let owned = match mask_codec::side_mask_as_xy_slices(&mask, plane, z) {
                    Ok(owned) => owned,
                    Err(message) => return Err(message),
                };
                let requested_mode = match mode {
                    SamAcceptMode::Add => blockflow::label_publish::LabelEditMode::Add,
                    SamAcceptMode::Replace => blockflow::label_publish::LabelEditMode::Replace,
                    SamAcceptMode::Subtract => blockflow::label_publish::LabelEditMode::Subtract,
                    SamAcceptMode::NewResult => unreachable!(),
                };
                let mut published = None;
                for (index, slice) in owned.iter().enumerate() {
                    // Replace clears the old ID once. Further planes add the remainder of the
                    // new side-plane mask instead of clearing what the preceding plane wrote.
                    let edit_mode = if requested_mode
                        == blockflow::label_publish::LabelEditMode::Replace
                        && index > 0
                    {
                        blockflow::label_publish::LabelEditMode::Add
                    } else {
                        requested_mode
                    };
                    published = Some(
                        match blockflow::label_publish::edit_sparse_plane_segmentation(
                            &pyramid,
                            &result_name,
                            slice.z,
                            blockflow::label_publish::SparseBinaryMask {
                                width: slice.width,
                                height: slice.height,
                                origin_xy: slice.origin_xy,
                                extent_xy: slice.extent_xy,
                                runs: &slice.runs,
                            },
                            label_id,
                            edit_mode,
                            measurement,
                            Some(&provenance),
                        ) {
                            Ok(published) => published,
                            Err(error) => return Err(error.to_string()),
                        },
                    );
                }
                Ok(published.expect("side-mask conversion rejects an empty mask"))
            }
        }
        .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| {
        (
            SamErrorKind::Internal,
            format!("SAM publication stopped: {error}"),
        )
    })?
    .map_err(|message| SamError::new(SamErrorKind::BadRequest, message))?;
    context
        .features
        .invalidate_discovery()
        .map_err(|message| SamError::new(SamErrorKind::Internal, message))?;
    if let Some(work_area_id) = request.preview.work_area_id.as_deref() {
        context
            .masks
            .record_publication(
                &owner,
                &dataset,
                work_area_id,
                SamWorkAreaPublishedResult {
                    result_name: published.name.clone(),
                    label_id: published.label_id,
                    foreground_voxels: published.foreground_voxels,
                    model_revision_id: request.preview.model_revision_id.clone(),
                    annotation_class: request.annotation_class.clone(),
                    label_schema_revision_id: request.label_schema_revision_id.clone(),
                    prompt_revision: request.preview.prompts.revision,
                    correction_revision,
                    added_pixels,
                    removed_pixels,
                    selected_score: Some(candidate_score),
                    final_mask_sha256: final_mask_sha256.clone(),
                },
                &accepted_mask,
            )
            .map_err(|message| SamError::new(SamErrorKind::Internal, message))?;
    }
    context
        .audit
        .record(
            &owner,
            "sam.accept",
            &format!("{dataset}/{}", published.name),
        )
        .map_err(|message| SamError::new(SamErrorKind::Internal, message))?;
    Ok(SamAcceptResponse {
        result_name: published.name,
        label_id: published.label_id,
        foreground_voxels: published.foreground_voxels,
    })
}
