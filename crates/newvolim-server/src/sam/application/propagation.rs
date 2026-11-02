//! SAM propagation lifecycle, correction, and volume publication.

use super::{SamContext, SamError, SamErrorKind};
use crate::sam::geometry;
use crate::{sam_worker::SamImage, server_services::scoped_blocking};
use newvolim_portable::render::slices::{portable_xy_crop_rgba, rgba_over_black_rgb};
use newvolim_protocol::{
    SamAcceptResponse, SamPreviewResponse, SamPropagationCommitRequest, SamPropagationCorrection,
    SamPropagationRequest, SamPropagationStatus,
};

pub(crate) async fn start(
    context: &SamContext,
    owner: String,
    dataset: String,
    request: SamPropagationRequest,
) -> Result<SamPropagationStatus, SamError> {
    let worker = context.worker.clone().ok_or_else(|| {
        (
            SamErrorKind::Unavailable,
            "SAM propagation requires a configured checkpoint".into(),
        )
    })?;
    let root = context.resolve_dataset(&dataset)?;
    if !geometry::prompts_have_seed(&request.prompts) {
        return Err(SamError::from((
            SamErrorKind::BadRequest,
            "add a positive point, box, or mask stroke before propagation".into(),
        )));
    }
    let bounds = geometry::prompt_bounds_for(&request.prompts).ok_or_else(|| {
        (
            SamErrorKind::BadRequest,
            "add a positive point, box, or mask stroke before propagation".into(),
        )
    })?;
    if request.z_start > request.z_end
        || request.prompts.z < request.z_start
        || request.prompts.z > request.z_end
    {
        return Err(SamError::new(
            SamErrorKind::BadRequest,
            "invalid SAM z range",
        ));
    }
    let session = context
        .sessions
        .session_for(&dataset, &root)
        .map_err(|message| SamError::new(SamErrorKind::Internal, message))?;
    let shape_z = session
        .summary()
        .voxel_shape_xyz
        .map(|shape| shape[2])
        .ok_or_else(|| {
            (
                SamErrorKind::BadRequest,
                "dataset does not expose a z extent".into(),
            )
        })?;
    if u64::from(request.z_end) >= shape_z {
        return Err(SamError::from((
            SamErrorKind::BadRequest,
            format!("SAM z range exceeds dataset depth {shape_z}"),
        )));
    }
    let image_dataset = dataset.clone();
    let image_revision = request.image_recipe_revision;
    let z_start = request.z_start;
    let z_end = request.z_end;
    let images = scoped_blocking(move || {
        const CONTEXT: f64 = 128.0;
        let crop_bounds = [
            bounds[0] - CONTEXT,
            bounds[1] - CONTEXT,
            bounds[2] + CONTEXT,
            bounds[3] + CONTEXT,
        ];
        let mut images = Vec::with_capacity((z_end - z_start + 1) as usize);
        for z in z_start..=z_end {
            let crop = portable_xy_crop_rgba(&session, z, crop_bounds, 1024)?;
            let rgb = rgba_over_black_rgb(&crop.rgba);
            images.push(SamImage {
                key: format!(
                    "{image_dataset}:z={}:level={}:crop={:?}:{:?}:recipe={image_revision}",
                    crop.z, crop.level, crop.origin_xy, crop.extent_xy
                ),
                rgb,
                width: crop.width as usize,
                height: crop.height as usize,
                crop_origin: crop.origin_xy,
                crop_extent: crop.extent_xy,
            });
        }
        Ok::<_, String>(images)
    })
    .await
    .map_err(|error| {
        (
            SamErrorKind::Internal,
            format!("SAM z-stack preparation stopped: {error}"),
        )
    })?
    .map_err(|message| SamError::new(SamErrorKind::Internal, message))?;
    let status = worker
        .start_propagation(dataset, owner, images, request)
        .map_err(propagation_error)?;
    Ok(status)
}

pub(crate) fn status(
    context: &SamContext,
    owner: &str,
    dataset: &str,
    id: &str,
) -> Result<SamPropagationStatus, SamError> {
    let worker = context.worker.as_ref().ok_or_else(|| {
        (
            SamErrorKind::Unavailable,
            "SAM propagation requires a configured checkpoint".into(),
        )
    })?;
    let status = worker
        .propagation_status(&id, &owner)
        .map_err(propagation_error)?;
    require_dataset(&status, &dataset)?;
    Ok(status)
}

pub(crate) fn slice(
    context: &SamContext,
    owner: &str,
    dataset: &str,
    id: &str,
    z: u32,
) -> Result<SamPreviewResponse, SamError> {
    let worker = context.worker.as_ref().ok_or_else(|| {
        (
            SamErrorKind::Unavailable,
            "SAM propagation requires a configured checkpoint".into(),
        )
    })?;
    let status = worker
        .propagation_status(&id, &owner)
        .map_err(propagation_error)?;
    require_dataset(&status, &dataset)?;
    let preview = worker
        .propagation_preview(&id, &owner, z)
        .map_err(propagation_error)?;
    Ok(preview)
}

pub(crate) async fn correct(
    context: &SamContext,
    owner: String,
    dataset: String,
    id: String,
    correction: SamPropagationCorrection,
) -> Result<SamPropagationStatus, SamError> {
    let worker = context.worker.clone().ok_or_else(|| {
        (
            SamErrorKind::Unavailable,
            "SAM propagation requires a configured checkpoint".into(),
        )
    })?;
    let current = worker
        .propagation_status(&id, &owner)
        .map_err(propagation_error)?;
    require_dataset(&current, &dataset)?;
    let status = worker
        .correct_propagation(id, owner, correction)
        .await
        .map_err(propagation_error)?;
    Ok(status)
}

pub(crate) async fn commit(
    context: &SamContext,
    owner: String,
    dataset: String,
    id: String,
    request: SamPropagationCommitRequest,
) -> Result<SamAcceptResponse, SamError> {
    if request.result_name.trim().is_empty() || request.label_id == 0 {
        return Err(SamError::from((
            SamErrorKind::BadRequest,
            "propagated SAM result requires a name and nonzero label ID".into(),
        )));
    }
    let worker = context.worker.clone().ok_or_else(|| {
        (
            SamErrorKind::Unavailable,
            "SAM propagation requires a configured checkpoint".into(),
        )
    })?;
    let current = worker
        .propagation_status(&id, &owner)
        .map_err(propagation_error)?;
    require_dataset(&current, &dataset)?;
    let (status, masks) = worker
        .begin_propagation_commit(&id, &owner, request.expected_revision)
        .map_err(propagation_error)?;
    let root = context.resolve_dataset(&dataset)?;
    let result_name = request.result_name.trim().to_owned();
    let label_id = request.label_id;
    let provenance = serde_json::json!({
        "schema": "rozt.sam.propagation-commit/v1",
        "actor": owner.clone(),
        "dataset": dataset.clone(),
        "propagationId": id.clone(),
        "revision": status.revision,
        "promptRevision": status.prompt_revision,
        "seedZ": status.seed_z,
        "zStart": status.z_start,
        "zEnd": status.z_end,
        "direction": status.direction,
        "predictor": "blockflow-sam2.1-video",
    });
    let publication = scoped_blocking(move || {
        let pyramid = blockflow::ome_zarr::OmeVolumePyramid::open(&root, 0, 0)
            .map_err(|error| error.to_string())?;
        let sparse = masks
            .iter()
            .map(|(z, mask)| {
                (
                    *z as usize,
                    blockflow::label_publish::SparseBinaryMask {
                        width: mask.width as usize,
                        height: mask.height as usize,
                        origin_xy: mask.origin_xy,
                        extent_xy: mask.extent_xy,
                        runs: &mask.runs,
                    },
                )
            })
            .collect::<Vec<_>>();
        let spacing_zyx = pyramid.voxel_size();
        blockflow::label_publish::publish_sparse_volume_segmentation(
            &pyramid,
            &result_name,
            &sparse,
            label_id,
            blockflow::label_publish::ObjectTableMeasurement {
                spacing_xyz: [spacing_zyx[2], spacing_zyx[1], spacing_zyx[0]],
                selected_score: 1.0,
                class_id: 0,
            },
            Some(&provenance),
        )
        .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| format!("SAM volume publication stopped: {error}"))
    .and_then(|result| result);
    match publication {
        Ok(published) => {
            worker
                .finish_propagation_commit(&id, &owner, Ok(()))
                .map_err(|message| SamError::new(SamErrorKind::Internal, message))?;
            context
                .features
                .invalidate_discovery()
                .map_err(|message| SamError::new(SamErrorKind::Internal, message))?;
            context
                .audit
                .record(
                    &owner,
                    "sam.propagation.commit",
                    &format!("{dataset}/{}", published.name),
                )
                .map_err(|message| SamError::new(SamErrorKind::Internal, message))?;
            Ok(SamAcceptResponse {
                result_name: published.name,
                label_id: published.label_id,
                foreground_voxels: published.foreground_voxels,
            })
        }
        Err(message) => {
            let _ = worker.finish_propagation_commit(&id, &owner, Err(message.clone()));
            Err(SamError::new(SamErrorKind::BadRequest, message))
        }
    }
}

pub(crate) fn cancel(
    context: &SamContext,
    owner: &str,
    dataset: &str,
    id: &str,
) -> Result<SamPropagationStatus, SamError> {
    let worker = context.worker.as_ref().ok_or_else(|| {
        (
            SamErrorKind::Unavailable,
            "SAM propagation requires a configured checkpoint".into(),
        )
    })?;
    let current = worker
        .propagation_status(&id, &owner)
        .map_err(propagation_error)?;
    require_dataset(&current, &dataset)?;
    worker
        .cancel_propagation(&id, &owner)
        .map_err(propagation_error)
}

fn require_dataset(status: &SamPropagationStatus, dataset: &str) -> Result<(), SamError> {
    if status.dataset == dataset {
        Ok(())
    } else {
        Err(SamError::from((
            SamErrorKind::NotFound,
            "SAM propagation session does not exist for this dataset".into(),
        )))
    }
}

fn propagation_error(error: crate::sam_worker::SamPropagationError) -> SamError {
    let status = match error.kind() {
        crate::sam_worker::SamPropagationErrorKind::Invalid => SamErrorKind::BadRequest,
        crate::sam_worker::SamPropagationErrorKind::NotFound => SamErrorKind::NotFound,
        crate::sam_worker::SamPropagationErrorKind::Conflict => SamErrorKind::Conflict,
        crate::sam_worker::SamPropagationErrorKind::Unavailable => SamErrorKind::Unavailable,
    };
    SamError::new(status, error.into_message())
}
