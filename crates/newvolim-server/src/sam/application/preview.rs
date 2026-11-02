//! SAM preview orchestration and image-recipe application.

use super::{SamContext, SamError, SamErrorKind};
use crate::sam::geometry;
use crate::{sam_worker::SamImage, server_services::scoped_blocking};
use newvolim_portable::{
    render::{
        slices::{portable_plane_crop_rgba, rgba_over_black_rgb},
        transfer::ChannelStateInputExt,
    },
    session::LocalSession,
};
use newvolim_protocol::{
    ChannelStateInput, SamMaskCandidate, SamPreviewRequest, SamPreviewResponse,
    SamWorkAreaImageRecipe, SegmentationPromptCapability,
};

pub(crate) async fn compute(
    context: &SamContext,
    owner: &str,
    dataset: &str,
    request: SamPreviewRequest,
) -> Result<SamPreviewResponse, SamError> {
    let selected_model = match request.model_revision_id.as_deref() {
        Some(revision) => {
            match context
                .model_catalog
                .get(revision)
                .map_err(|message| SamError::new(SamErrorKind::Internal, message))?
            {
                Some(model) => Some(model),
                None => {
                    return Err(SamError::from((
                        SamErrorKind::BadRequest,
                        "selected segmentation model revision is not installed".into(),
                    )));
                }
            }
        }
        None if !context
            .model_catalog
            .list()
            .map_err(|message| SamError::new(SamErrorKind::Internal, message))?
            .is_empty() =>
        {
            return Err(SamError::from((
                SamErrorKind::BadRequest,
                "a segmentation model revision must be selected".into(),
            )));
        }
        None => None,
    };
    if let Some(model) = &selected_model {
        if !model.interactive_planes.contains(&request.plane) {
            return Err(SamError::from((
                SamErrorKind::BadRequest,
                format!(
                    "selected model does not accept {} interactive crops",
                    request.plane.label()
                ),
            )));
        }
        let supports = |capability| model.prompts.contains(&capability);
        if request.prompts.points.iter().any(|point| point.positive)
            && !supports(SegmentationPromptCapability::PositivePoints)
        {
            return Err(SamError::from((
                SamErrorKind::BadRequest,
                "selected model does not accept positive points".into(),
            )));
        }
        if request.prompts.points.iter().any(|point| !point.positive)
            && !supports(SegmentationPromptCapability::NegativePoints)
        {
            return Err(SamError::from((
                SamErrorKind::BadRequest,
                "selected model does not accept negative points".into(),
            )));
        }
        if !request.prompts.boxes.is_empty() && !supports(SegmentationPromptCapability::Boxes) {
            return Err(SamError::from((
                SamErrorKind::BadRequest,
                "selected model does not accept box prompts".into(),
            )));
        }
        if request.prompts.mask_session.is_some()
            && !supports(SegmentationPromptCapability::DenseMask)
        {
            return Err(SamError::from((
                SamErrorKind::BadRequest,
                "selected model does not accept drawn mask prompts".into(),
            )));
        }
    }
    let root = context.resolve_dataset(&dataset)?;
    let work_area = request
        .work_area_id
        .as_deref()
        .map(|id| context.masks.work_area(owner, dataset, id))
        .transpose()
        .map_err(|message| SamError::new(SamErrorKind::NotFound, message))?;
    if let Some(area) = &work_area {
        if area.plane != request.plane {
            return Err(SamError::from((
                SamErrorKind::Conflict,
                "SAM work-area plane changed before preview".into(),
            )));
        }
        if area.model_revision_id != request.model_revision_id {
            return Err(SamError::from((
                SamErrorKind::Conflict,
                "selected model revision differs from the SAM work area".into(),
            )));
        }
        if area.prompts.revision != request.prompts.revision
            || area.prompts.z != request.prompts.z
            || area.prompts.points != request.prompts.points
            || area.prompts.boxes != request.prompts.boxes
            || area.prompts.mask_session != request.prompts.mask_session
            || area.image_recipe.revision != request.image_recipe_revision
        {
            return Err(SamError::from((
                SamErrorKind::Conflict,
                "SAM work area changed before preview".into(),
            )));
        }
    }
    let mask_bounds = request
        .prompts
        .mask_session
        .as_ref()
        .map(|reference| {
            context
                .masks
                .bounds(owner, dataset, reference, request.prompts.z)
        })
        .transpose()
        .map_err(|message| SamError::new(SamErrorKind::Conflict, message))?
        .flatten();
    if !geometry::prompts_have_seed(&request.prompts) && mask_bounds.is_none() {
        return Err(SamError::from((
            SamErrorKind::BadRequest,
            "add a positive point, box, or mask stroke before preview".into(),
        )));
    }
    let prompt_bounds = geometry::merge_bounds(geometry::prompt_bounds(&request), mask_bounds)
        .ok_or_else(|| {
            (
                SamErrorKind::BadRequest,
                "add a positive point, box, or mask stroke before preview".into(),
            )
        })?;
    let selected_worker = request
        .model_revision_id
        .as_deref()
        .map(|revision| context.model_catalog.worker(revision))
        .transpose()
        .map_err(|message| SamError::new(SamErrorKind::Unavailable, message))?
        .flatten();
    let response = if let Some(worker) = selected_worker {
        let session = context
            .sessions
            .session_for(&dataset, &root)
            .map_err(|message| SamError::new(SamErrorKind::Internal, message))?;
        let z = request.prompts.z;
        let cut_axis = request.plane.axes().2;
        let recipe_revision = request.image_recipe_revision;
        let image_dataset = dataset.to_owned();
        let work_area_bounds = work_area.as_ref().map(|area| area.bounds.map(f64::from));
        let plane = request.plane;
        let image_recipe = work_area.as_ref().map(|area| area.image_recipe.clone());
        let image = scoped_blocking(move || {
            const CONTEXT: f64 = 128.0;
            // The work area limits where prompts may be placed; it need not all be decoded for
            // every object. Keep inference local to the actual prompts, with enough surrounding
            // image context for SAM, and clip that crop to the durable work area. A box remains a
            // stable crop when positive/negative points are subsequently added inside it, so the
            // worker can reuse its image embedding.
            let mut bounds = [
                prompt_bounds[0] - CONTEXT,
                prompt_bounds[1] - CONTEXT,
                prompt_bounds[2] + CONTEXT,
                prompt_bounds[3] + CONTEXT,
            ];
            if let Some(area) = work_area_bounds {
                bounds[0] = bounds[0].max(area[0]);
                bounds[1] = bounds[1].max(area[1]);
                bounds[2] = bounds[2].min(area[2]);
                bounds[3] = bounds[3].min(area[3]);
            }
            let mut session = session;
            if let Some(recipe) = &image_recipe {
                apply_sam_image_recipe(&mut session, recipe)?;
            }
            let crop = portable_plane_crop_rgba(&session, cut_axis, z, bounds, 1024)?;
            let rgb = rgba_over_black_rgb(&crop.rgba);
            Ok::<_, String>(SamImage {
                key: format!(
                    "{image_dataset}:plane={plane:?}:z={}:level={}:crop={:?}:{:?}:recipe={recipe_revision}",
                    crop.z, crop.level, crop.origin_xy, crop.extent_xy
                ),
                rgb,
                width: crop.width as usize,
                height: crop.height as usize,
                crop_origin: crop.origin_xy,
                crop_extent: crop.extent_xy,
            })
        })
        .await
        .map_err(|error| {
            (
                SamErrorKind::Internal,
                format!("SAM image preparation stopped: {error}"),
            )
        })?
        .map_err(|message| SamError::new(SamErrorKind::Internal, message))?;
        // Every durable work area owns a mask session, including a newly created area with no
        // painted tiles. SAM's "no mask prompt" embedding is not equivalent to supplying a
        // 256x256 plane of zero logits, so only materialize mask input when the sparse mask has
        // actual foreground or background pixels.
        let mask_input = if mask_bounds.is_some() {
            request
                .prompts
                .mask_session
                .as_ref()
                .map(|reference| {
                    context.masks.logits(
                        owner,
                        dataset,
                        reference,
                        request.prompts.z,
                        image.crop_origin,
                        image.crop_extent,
                    )
                })
                .transpose()
                .map_err(|message| SamError::new(SamErrorKind::Conflict, message))?
        } else {
            None
        };
        worker
            .preview(image, request.prompts, mask_input, recipe_revision)
            .await
            .map_err(|message| SamError::new(SamErrorKind::Unavailable, message))?
    } else {
        let candidates = [0.84_f32, 0.91, 0.87]
            .into_iter()
            .enumerate()
            .map(|(candidate, score)| SamMaskCandidate {
                candidate: candidate as u32,
                score,
                mask: None,
                boundary: geometry::ellipse_boundary(prompt_bounds, [0.86, 1.0, 1.14][candidate]),
            })
            .collect();
        SamPreviewResponse {
            prompt_revision: request.prompts.revision,
            image_recipe_revision: request.image_recipe_revision,
            candidates,
            selected_candidate: 1,
            predictor: "deterministic-development".into(),
        }
    };
    if let Some(id) = request.work_area_id.as_deref() {
        context
            .masks
            .record_preview(
                owner,
                dataset,
                id,
                request.model_revision_id.clone(),
                &response,
            )
            .map_err(|message| SamError::new(SamErrorKind::Internal, message))?;
    }
    Ok(response)
}

pub(crate) fn apply_sam_image_recipe(
    session: &mut LocalSession,
    recipe: &SamWorkAreaImageRecipe,
) -> Result<(), String> {
    // Empty recipes predate durable work areas and retain the session snapshot for compatibility.
    if recipe.channels.is_empty() {
        return Ok(());
    }
    let layers = session.layer_channels();
    let visible_layers = layers
        .iter()
        .filter(|layer| {
            recipe
                .channels
                .iter()
                .any(|channel| channel.layer_id == layer.layer_id && channel.enabled)
        })
        .count();
    if visible_layers != 1 {
        return Err(format!(
            "SAM image recipes require exactly one visible image layer; found {visible_layers}"
        ));
    }
    for layer in layers {
        let configured = recipe
            .channels
            .iter()
            .filter(|channel| channel.layer_id == layer.layer_id)
            .collect::<Vec<_>>();
        let visible = configured.iter().any(|channel| channel.enabled);
        session
            .set_layer_visible(newvolim_scene::LayerId(layer.layer_id), visible)
            .map_err(|error| error.to_string())?;
        if !visible {
            continue;
        }
        // Enable desired channels before disabling others so changing the sole enabled channel
        // never transiently violates LocalSession's nonempty-channel invariant.
        for enabled in [true, false] {
            for channel in configured
                .iter()
                .filter(|channel| channel.enabled == enabled)
            {
                let index = layer
                    .channels
                    .iter()
                    .position(|candidate| candidate.source_index == channel.source_index)
                    .ok_or_else(|| {
                        format!(
                            "SAM image recipe channel {} is absent from layer {}",
                            channel.source_index, layer.layer_id
                        )
                    })?;
                session
                    .set_channel_state(
                        newvolim_scene::LayerId(layer.layer_id),
                        index,
                        ChannelStateInput {
                            enabled: channel.enabled,
                            color_srgb: channel.color_srgb,
                            window_start: channel.window[0],
                            window_end: channel.window[1],
                            opacity: channel.opacity,
                            inverted: channel.inverted,
                        }
                        .into_state()?,
                    )
                    .map_err(|error| error.to_string())?;
            }
        }
    }
    Ok(())
}
