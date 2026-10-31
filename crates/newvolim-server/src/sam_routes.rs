use super::{
    apply_binary_mask_strokes, decode_sam_mask_patch, encode_sam_preview_binary, endpoints, header,
    portable_plane_crop_rgba, portable_xy_crop_rgba, rgba_over_black_rgb, scoped_blocking,
    AppState, AxumPath, BinaryRouteResponse, Bytes, CanonicalApiError, ChannelStateInput,
    Extension, HeaderMap, HeaderValue, Identity, Json, LocalSession, MaskRasterShape,
    OrthogonalPlane, OwnedSamXySlice, SamAcceptMode, SamAcceptRequest, SamAcceptResponse, SamImage,
    SamMaskCandidate, SamMaskMode, SamMaskSessionCreate, SamMaskSessionState, SamMaskShape,
    SamMaskStroke, SamPreviewRequest, SamPreviewResponse, SamPromptSet,
    SamPropagationCommitRequest, SamPropagationCorrection, SamPropagationRequest,
    SamPropagationStatus, SamRleMask, SamWorkArea, SamWorkAreaCreate, SamWorkAreaImageRecipe,
    SamWorkAreaPublishedResult, SamWorkAreaUpdate, SegmentationPromptCapability, Sha256, State,
    StatusCode, SAM_MASK_PATCH_CONTENT_TYPE, SAM_PREVIEW_BINARY_CONTENT_TYPE,
};
use newvolim_portable::routes::ChannelStateInputExt;
use sha2::Digest;

/// Deterministic phase-1 predictor. It exercises the complete prompt transport and stale-revision
/// handling without coupling the editor to a model runtime. The real SAM worker implements this
/// same contract and replaces this predictor when a checkpoint is configured.
pub(super) async fn list_sam_work_areas(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(dataset): AxumPath<String>,
) -> Result<Json<Vec<SamWorkArea>>, CanonicalApiError> {
    state.resolve_dataset(&dataset)?;
    state
        .sam_masks
        .list_work_areas(&identity.0, &dataset)
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))
}

pub(super) async fn create_sam_work_area(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(dataset): AxumPath<String>,
    Json(request): Json<SamWorkAreaCreate>,
) -> Result<(StatusCode, Json<SamWorkArea>), CanonicalApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let session = state
        .sessions
        .session_for(&dataset, &root)
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    let shape = session.summary().voxel_shape_xyz.ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "dataset has no spatial shape".into(),
        )
    })?;
    let (h_axis, v_axis, cut_axis) = request.plane.axes();
    if u64::from(request.bounds[2]) > shape[h_axis]
        || u64::from(request.bounds[3]) > shape[v_axis]
        || u64::from(request.z) >= shape[cut_axis]
    {
        return Err(CanonicalApiError::from((
            StatusCode::BAD_REQUEST,
            "SAM work area lies outside the dataset".into(),
        )));
    }
    state
        .sam_masks
        .create_work_area(identity.0, dataset, request)
        .map(|area| (StatusCode::CREATED, Json(area)))
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(super) async fn get_sam_work_area(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
) -> Result<Json<SamWorkArea>, CanonicalApiError> {
    state.resolve_dataset(&dataset)?;
    state
        .sam_masks
        .work_area(&identity.0, &dataset, &id)
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::NOT_FOUND, message))
}

pub(super) async fn update_sam_work_area(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
    Json(request): Json<SamWorkAreaUpdate>,
) -> Result<Json<SamWorkArea>, CanonicalApiError> {
    state.resolve_dataset(&dataset)?;
    state
        .sam_masks
        .update_work_area(&identity.0, &dataset, &id, request)
        .map(Json)
        .map_err(|message| {
            let status = if message.contains("revision changed") {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            CanonicalApiError::new(status, message)
        })
}

pub(super) async fn delete_sam_work_area(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
) -> Result<StatusCode, CanonicalApiError> {
    state.resolve_dataset(&dataset)?;
    state
        .sam_masks
        .delete_work_area(&identity.0, &dataset, &id)
        .map_err(|message| CanonicalApiError::new(StatusCode::NOT_FOUND, message))?;
    state
        .auth
        .audit(
            &identity.0,
            "sam.work_area_delete",
            &format!("{dataset}/{id}"),
        )
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn get_sam_work_area_preview(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
) -> Result<BinaryRouteResponse<endpoints::LegacySamWorkAreaPreview>, CanonicalApiError> {
    state.resolve_dataset(&dataset)?;
    let bytes = state
        .sam_masks
        .preview(&identity.0, &dataset, &id)
        .map_err(|message| CanonicalApiError::new(StatusCode::NOT_FOUND, message))?;
    BinaryRouteResponse::<endpoints::LegacySamWorkAreaPreview>::from_parts(
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static(SAM_PREVIEW_BINARY_CONTENT_TYPE),
        )],
        bytes,
    )
}

pub(super) async fn clear_sam_work_area(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
) -> Result<Json<SamWorkArea>, CanonicalApiError> {
    state.resolve_dataset(&dataset)?;
    state
        .sam_masks
        .clear_work_area(&identity.0, &dataset, &id)
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(super) async fn create_sam_mask_session(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(dataset): AxumPath<String>,
    Json(request): Json<SamMaskSessionCreate>,
) -> Result<(StatusCode, Json<SamMaskSessionState>), CanonicalApiError> {
    state.resolve_dataset(&dataset)?;
    state
        .sam_masks
        .create(identity.0, dataset, request.z)
        .map(|session| (StatusCode::CREATED, Json(session)))
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(super) async fn patch_sam_mask_session(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<SamMaskSessionState>, CanonicalApiError> {
    state.resolve_dataset(&dataset)?;
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    if content_type != SAM_MASK_PATCH_CONTENT_TYPE {
        return Err(CanonicalApiError::from((
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            format!("SAM mask patches require {SAM_MASK_PATCH_CONTENT_TYPE}"),
        )));
    }
    let patch = decode_sam_mask_patch(&body)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    state
        .sam_masks
        .patch(&identity.0, &dataset, &id, patch)
        .map(Json)
        .map_err(|message| {
            let status = if message.contains("revision changed") {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            CanonicalApiError::new(status, message)
        })
}

pub(super) async fn delete_sam_mask_session(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
) -> Result<StatusCode, CanonicalApiError> {
    state.resolve_dataset(&dataset)?;
    state
        .sam_masks
        .delete(&identity.0, &dataset, &id)
        .map_err(|message| CanonicalApiError::new(StatusCode::NOT_FOUND, message))?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn sam_preview(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(dataset): AxumPath<String>,
    Json(request): Json<SamPreviewRequest>,
) -> Result<BinaryRouteResponse<endpoints::LegacySamPreview>, CanonicalApiError> {
    let response = compute_sam_preview(&state, &identity.0, &dataset, request).await?;
    let bytes = encode_sam_preview_binary(&response).map_err(|message| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("could not encode SAM preview: {message}"),
        )
    })?;
    BinaryRouteResponse::<endpoints::LegacySamPreview>::from_parts(
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static(SAM_PREVIEW_BINARY_CONTENT_TYPE),
        )],
        bytes,
    )
}

async fn compute_sam_preview(
    state: &AppState,
    owner: &str,
    dataset: &str,
    request: SamPreviewRequest,
) -> Result<SamPreviewResponse, CanonicalApiError> {
    let selected_model = match request.model_revision_id.as_deref() {
        Some(revision) => {
            match state.model_catalog.get(revision).map_err(|message| {
                CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message)
            })? {
                Some(model) => Some(model),
                None => {
                    return Err(CanonicalApiError::from((
                        StatusCode::BAD_REQUEST,
                        "selected segmentation model revision is not installed".into(),
                    )));
                }
            }
        }
        None if !state
            .model_catalog
            .list()
            .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?
            .is_empty() =>
        {
            return Err(CanonicalApiError::from((
                StatusCode::BAD_REQUEST,
                "a segmentation model revision must be selected".into(),
            )));
        }
        None => None,
    };
    if let Some(model) = &selected_model {
        if !model.interactive_planes.contains(&request.plane) {
            return Err(CanonicalApiError::from((
                StatusCode::BAD_REQUEST,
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
            return Err(CanonicalApiError::from((
                StatusCode::BAD_REQUEST,
                "selected model does not accept positive points".into(),
            )));
        }
        if request.prompts.points.iter().any(|point| !point.positive)
            && !supports(SegmentationPromptCapability::NegativePoints)
        {
            return Err(CanonicalApiError::from((
                StatusCode::BAD_REQUEST,
                "selected model does not accept negative points".into(),
            )));
        }
        if !request.prompts.boxes.is_empty() && !supports(SegmentationPromptCapability::Boxes) {
            return Err(CanonicalApiError::from((
                StatusCode::BAD_REQUEST,
                "selected model does not accept box prompts".into(),
            )));
        }
        if request.prompts.mask_session.is_some()
            && !supports(SegmentationPromptCapability::DenseMask)
        {
            return Err(CanonicalApiError::from((
                StatusCode::BAD_REQUEST,
                "selected model does not accept drawn mask prompts".into(),
            )));
        }
    }
    let root = state.resolve_dataset(&dataset)?;
    let work_area = request
        .work_area_id
        .as_deref()
        .map(|id| state.sam_masks.work_area(owner, dataset, id))
        .transpose()
        .map_err(|message| CanonicalApiError::new(StatusCode::NOT_FOUND, message))?;
    if let Some(area) = &work_area {
        if area.plane != request.plane {
            return Err(CanonicalApiError::from((
                StatusCode::CONFLICT,
                "SAM work-area plane changed before preview".into(),
            )));
        }
        if area.model_revision_id != request.model_revision_id {
            return Err(CanonicalApiError::from((
                StatusCode::CONFLICT,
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
            return Err(CanonicalApiError::from((
                StatusCode::CONFLICT,
                "SAM work area changed before preview".into(),
            )));
        }
    }
    let mask_bounds = request
        .prompts
        .mask_session
        .as_ref()
        .map(|reference| {
            state
                .sam_masks
                .bounds(owner, dataset, reference, request.prompts.z)
        })
        .transpose()
        .map_err(|message| CanonicalApiError::new(StatusCode::CONFLICT, message))?
        .flatten();
    if !sam_prompts_have_seed(&request.prompts) && mask_bounds.is_none() {
        return Err(CanonicalApiError::from((
            StatusCode::BAD_REQUEST,
            "add a positive point, box, or mask stroke before preview".into(),
        )));
    }
    let prompt_bounds =
        merge_bounds(sam_prompt_bounds(&request), mask_bounds).ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                "add a positive point, box, or mask stroke before preview".into(),
            )
        })?;
    let selected_worker = request
        .model_revision_id
        .as_deref()
        .map(|revision| state.model_catalog.worker(revision))
        .transpose()
        .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?
        .flatten();
    let response = if let Some(worker) = selected_worker {
        let session = state
            .sessions
            .session_for(&dataset, &root)
            .map_err(|message| {
                CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message)
            })?;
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
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("SAM image preparation stopped: {error}"),
            )
        })?
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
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
                    state.sam_masks.logits(
                        owner,
                        dataset,
                        reference,
                        request.prompts.z,
                        image.crop_origin,
                        image.crop_extent,
                    )
                })
                .transpose()
                .map_err(|message| CanonicalApiError::new(StatusCode::CONFLICT, message))?
        } else {
            None
        };
        worker
            .preview(image, request.prompts, mask_input, recipe_revision)
            .await
            .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?
    } else {
        let candidates = [0.84_f32, 0.91, 0.87]
            .into_iter()
            .enumerate()
            .map(|(candidate, score)| SamMaskCandidate {
                candidate: candidate as u32,
                score,
                mask: None,
                boundary: ellipse_boundary(prompt_bounds, [0.86, 1.0, 1.14][candidate]),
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
        state
            .sam_masks
            .record_preview(
                owner,
                dataset,
                id,
                request.model_revision_id.clone(),
                &response,
            )
            .map_err(|message| {
                CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message)
            })?;
    }
    Ok(response)
}

pub(super) fn apply_sam_image_recipe(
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

pub(super) async fn sam_start_propagation(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(dataset): AxumPath<String>,
    Json(request): Json<SamPropagationRequest>,
) -> Result<(StatusCode, Json<SamPropagationStatus>), CanonicalApiError> {
    let worker = state.sam.clone().ok_or_else(|| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "SAM propagation requires a configured checkpoint".into(),
        )
    })?;
    let root = state.resolve_dataset(&dataset)?;
    if !sam_prompts_have_seed(&request.prompts) {
        return Err(CanonicalApiError::from((
            StatusCode::BAD_REQUEST,
            "add a positive point, box, or mask stroke before propagation".into(),
        )));
    }
    let bounds = sam_prompt_bounds_for(&request.prompts).ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "add a positive point, box, or mask stroke before propagation".into(),
        )
    })?;
    if request.z_start > request.z_end
        || request.prompts.z < request.z_start
        || request.prompts.z > request.z_end
    {
        return Err(CanonicalApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid SAM z range".into(),
        ));
    }
    let session = state
        .sessions
        .session_for(&dataset, &root)
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    let shape_z = session
        .summary()
        .voxel_shape_xyz
        .map(|shape| shape[2])
        .ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                "dataset does not expose a z extent".into(),
            )
        })?;
    if u64::from(request.z_end) >= shape_z {
        return Err(CanonicalApiError::from((
            StatusCode::BAD_REQUEST,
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
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("SAM z-stack preparation stopped: {error}"),
        )
    })?
    .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    let status = worker
        .start_propagation(dataset, identity.0, images, request)
        .map_err(sam_propagation_error)?;
    Ok((StatusCode::ACCEPTED, Json(status)))
}

pub(super) async fn sam_propagation_status(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
) -> Result<Json<SamPropagationStatus>, CanonicalApiError> {
    let worker = state.sam.as_ref().ok_or_else(|| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "SAM propagation requires a configured checkpoint".into(),
        )
    })?;
    let status = worker
        .propagation_status(&id, &identity.0)
        .map_err(sam_propagation_error)?;
    require_propagation_dataset(&status, &dataset)?;
    Ok(Json(status))
}

pub(super) async fn sam_propagation_slice(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id, z)): AxumPath<(String, String, u32)>,
) -> Result<BinaryRouteResponse<endpoints::LegacySamPropagationSlice>, CanonicalApiError> {
    let worker = state.sam.as_ref().ok_or_else(|| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "SAM propagation requires a configured checkpoint".into(),
        )
    })?;
    let status = worker
        .propagation_status(&id, &identity.0)
        .map_err(sam_propagation_error)?;
    require_propagation_dataset(&status, &dataset)?;
    let preview = worker
        .propagation_preview(&id, &identity.0, z)
        .map_err(sam_propagation_error)?;
    let bytes = encode_sam_preview_binary(&preview).map_err(|message| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("could not encode SAM propagation slice: {message}"),
        )
    })?;
    BinaryRouteResponse::<endpoints::LegacySamPropagationSlice>::from_parts(
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static(SAM_PREVIEW_BINARY_CONTENT_TYPE),
        )],
        bytes,
    )
}

pub(super) async fn sam_correct_propagation(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
    Json(correction): Json<SamPropagationCorrection>,
) -> Result<Json<SamPropagationStatus>, CanonicalApiError> {
    let worker = state.sam.clone().ok_or_else(|| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "SAM propagation requires a configured checkpoint".into(),
        )
    })?;
    let current = worker
        .propagation_status(&id, &identity.0)
        .map_err(sam_propagation_error)?;
    require_propagation_dataset(&current, &dataset)?;
    let status = worker
        .correct_propagation(id, identity.0, correction)
        .await
        .map_err(sam_propagation_error)?;
    Ok(Json(status))
}

pub(super) async fn sam_commit_propagation(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
    Json(request): Json<SamPropagationCommitRequest>,
) -> Result<Json<SamAcceptResponse>, CanonicalApiError> {
    if request.result_name.trim().is_empty() || request.label_id == 0 {
        return Err(CanonicalApiError::from((
            StatusCode::BAD_REQUEST,
            "propagated SAM result requires a name and nonzero label ID".into(),
        )));
    }
    let worker = state.sam.clone().ok_or_else(|| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "SAM propagation requires a configured checkpoint".into(),
        )
    })?;
    let current = worker
        .propagation_status(&id, &identity.0)
        .map_err(sam_propagation_error)?;
    require_propagation_dataset(&current, &dataset)?;
    let (status, masks) = worker
        .begin_propagation_commit(&id, &identity.0, request.expected_revision)
        .map_err(sam_propagation_error)?;
    let root = state.resolve_dataset(&dataset)?;
    let result_name = request.result_name.trim().to_owned();
    let label_id = request.label_id;
    let provenance = serde_json::json!({
        "schema": "rozt.sam.propagation-commit/v1",
        "actor": identity.0.clone(),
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
                .finish_propagation_commit(&id, &identity.0, Ok(()))
                .map_err(|message| {
                    CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message)
                })?;
            state.features.invalidate_discovery().map_err(|message| {
                CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message)
            })?;
            state
                .auth
                .audit(
                    &identity.0,
                    "sam.propagation.commit",
                    &format!("{dataset}/{}", published.name),
                )
                .map_err(|message| {
                    CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message)
                })?;
            Ok(Json(SamAcceptResponse {
                result_name: published.name,
                label_id: published.label_id,
                foreground_voxels: published.foreground_voxels,
            }))
        }
        Err(message) => {
            let _ = worker.finish_propagation_commit(&id, &identity.0, Err(message.clone()));
            Err(CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
        }
    }
}

pub(super) async fn sam_cancel_propagation(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
) -> Result<Json<SamPropagationStatus>, CanonicalApiError> {
    let worker = state.sam.as_ref().ok_or_else(|| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "SAM propagation requires a configured checkpoint".into(),
        )
    })?;
    let current = worker
        .propagation_status(&id, &identity.0)
        .map_err(sam_propagation_error)?;
    require_propagation_dataset(&current, &dataset)?;
    worker
        .cancel_propagation(&id, &identity.0)
        .map(Json)
        .map_err(sam_propagation_error)
}

fn require_propagation_dataset(
    status: &SamPropagationStatus,
    dataset: &str,
) -> Result<(), CanonicalApiError> {
    if status.dataset == dataset {
        Ok(())
    } else {
        Err(CanonicalApiError::from((
            StatusCode::NOT_FOUND,
            "SAM propagation session does not exist for this dataset".into(),
        )))
    }
}

fn sam_propagation_error(message: String) -> CanonicalApiError {
    let status = if message.contains("does not exist") {
        StatusCode::NOT_FOUND
    } else if message.contains("stale") || message.contains("not ready") {
        StatusCode::CONFLICT
    } else if message.contains("busy") || message.contains("active SAM") {
        StatusCode::SERVICE_UNAVAILABLE
    } else {
        StatusCode::BAD_REQUEST
    };
    CanonicalApiError::new(status, message)
}

fn apply_sam_corrections(
    mask: &SamRleMask,
    corrections: &[SamMaskStroke],
) -> Result<SamRleMask, String> {
    if corrections.is_empty() {
        return Ok(mask.clone());
    }
    let pixels = (mask.width as usize)
        .checked_mul(mask.height as usize)
        .ok_or_else(|| "SAM mask dimensions overflow".to_owned())?;
    let mut base = Vec::with_capacity(pixels);
    let mut foreground = false;
    for run in &mask.runs {
        let end = base
            .len()
            .checked_add(*run as usize)
            .filter(|end| *end <= pixels)
            .ok_or_else(|| "SAM mask RLE exceeds its dimensions".to_owned())?;
        base.resize(end, foreground);
        foreground = !foreground;
    }
    if base.len() != pixels {
        return Err("SAM mask RLE is shorter than its dimensions".into());
    }
    let strokes = corrections
        .iter()
        .map(|stroke| {
            let shape = match stroke.shape {
                SamMaskShape::Brush => MaskRasterShape::Brush(stroke.radius_level_zero as f32),
                SamMaskShape::Polygon => MaskRasterShape::Polygon,
            };
            let value = match stroke.mode {
                SamMaskMode::Add => Some(true),
                SamMaskMode::Subtract => Some(false),
                SamMaskMode::Erase => None,
            };
            let points = stroke
                .points
                .iter()
                .map(|point| {
                    [
                        (point[0] - mask.origin_xy[0]) as f32,
                        (point[1] - mask.origin_xy[1]) as f32,
                    ]
                })
                .collect::<Vec<_>>();
            (shape, value, points)
        })
        .collect::<Vec<_>>();
    let corrected = apply_binary_mask_strokes(
        &base,
        [mask.width as usize, mask.height as usize],
        [
            mask.extent_xy[0].ceil().max(1.0) as usize,
            mask.extent_xy[1].ceil().max(1.0) as usize,
        ],
        &strokes,
    )?;
    let mut runs = Vec::new();
    let mut current = false;
    let mut length = 0_u32;
    for value in corrected {
        if value == current {
            length = length
                .checked_add(1)
                .ok_or_else(|| "corrected SAM mask is too large".to_owned())?;
        } else {
            runs.push(length);
            current = value;
            length = 1;
        }
    }
    runs.push(length);
    Ok(SamRleMask {
        runs,
        ..mask.clone()
    })
}

fn decode_sam_rle(mask: &SamRleMask) -> Result<Vec<bool>, String> {
    let pixels = (mask.width as usize)
        .checked_mul(mask.height as usize)
        .ok_or_else(|| "SAM mask dimensions overflow".to_owned())?;
    let mut decoded = Vec::with_capacity(pixels);
    let mut foreground = false;
    for run in &mask.runs {
        let end = decoded
            .len()
            .checked_add(*run as usize)
            .filter(|end| *end <= pixels)
            .ok_or_else(|| "SAM mask RLE exceeds its dimensions".to_owned())?;
        decoded.resize(end, foreground);
        foreground = !foreground;
    }
    if decoded.len() != pixels {
        return Err("SAM mask RLE is shorter than its dimensions".into());
    }
    Ok(decoded)
}

fn encode_binary_runs(values: impl IntoIterator<Item = bool>) -> Result<Vec<u32>, String> {
    let mut runs = Vec::new();
    let mut current = false;
    let mut length = 0_u32;
    for value in values {
        if value == current {
            length = length.checked_add(1).ok_or("SAM mask run is too large")?;
        } else {
            runs.push(length);
            current = value;
            length = 1;
        }
    }
    runs.push(length);
    Ok(runs)
}

/// Convert a mask drawn on XZ or YZ into ordinary one-voxel-thick XY masks, one per Z plane.
/// This lets the existing atomic sparse-volume publisher retain the exact side-plane geometry.
fn sam_side_mask_as_xy_slices(
    mask: &SamRleMask,
    plane: OrthogonalPlane,
    cut_index: usize,
) -> Result<Vec<OwnedSamXySlice>, String> {
    if !matches!(plane, OrthogonalPlane::Xz | OrthogonalPlane::Yz) {
        return Err("side-mask conversion requires XZ or YZ".into());
    }
    let decoded = decode_sam_rle(mask)?;
    let width = mask.width as usize;
    let z0 = mask.origin_xy[1].floor().max(0.0) as usize;
    let z1 = (mask.origin_xy[1] + mask.extent_xy[1]).ceil().max(0.0) as usize;
    let mut slices = Vec::new();
    for z in z0..z1 {
        let row = (((z as f64 + 0.5 - mask.origin_xy[1]) / mask.extent_xy[1])
            * f64::from(mask.height))
        .floor()
        .clamp(0.0, f64::from(mask.height.saturating_sub(1))) as usize;
        let values = decoded[row * width..(row + 1) * width].iter().copied();
        let values = values.collect::<Vec<_>>();
        if !values.iter().any(|value| *value) {
            continue;
        }
        let (slice_width, slice_height, origin_xy, extent_xy) = match plane {
            OrthogonalPlane::Xz => (
                width,
                1,
                [mask.origin_xy[0], cut_index as f64],
                [mask.extent_xy[0], 1.0],
            ),
            OrthogonalPlane::Yz => (
                1,
                width,
                [cut_index as f64, mask.origin_xy[0]],
                [1.0, mask.extent_xy[0]],
            ),
            OrthogonalPlane::Xy => unreachable!(),
        };
        slices.push(OwnedSamXySlice {
            z,
            width: slice_width,
            height: slice_height,
            origin_xy,
            extent_xy,
            runs: encode_binary_runs(values)?,
        });
    }
    if slices.is_empty() {
        return Err("side-plane SAM mask has no foreground voxels".into());
    }
    Ok(slices)
}

fn sam_mask_digest(mask: &SamRleMask) -> String {
    let mut digest = Sha256::new();
    digest.update(b"rozt.final-binary-mask/v1\0");
    digest.update(mask.width.to_le_bytes());
    digest.update(mask.height.to_le_bytes());
    for value in mask.origin_xy.into_iter().chain(mask.extent_xy) {
        digest.update(value.to_bits().to_le_bytes());
    }
    for run in &mask.runs {
        digest.update(run.to_le_bytes());
    }
    format!("{:x}", digest.finalize())
}

fn sam_correction_counts(
    proposal: &SamRleMask,
    corrected: &SamRleMask,
) -> Result<(u64, u64), String> {
    if proposal.width != corrected.width
        || proposal.height != corrected.height
        || proposal.origin_xy != corrected.origin_xy
        || proposal.extent_xy != corrected.extent_xy
    {
        return Err("corrected SAM mask changed its coordinate transform".into());
    }
    let proposal = decode_sam_rle(proposal)?;
    let corrected = decode_sam_rle(corrected)?;
    Ok(proposal.into_iter().zip(corrected).fold(
        (0, 0),
        |(added, removed), (before, after)| match (before, after) {
            (false, true) => (added + 1, removed),
            (true, false) => (added, removed + 1),
            _ => (added, removed),
        },
    ))
}

pub(super) async fn sam_accept(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(dataset): AxumPath<String>,
    Json(request): Json<SamAcceptRequest>,
) -> Result<Json<SamAcceptResponse>, CanonicalApiError> {
    if let Some(class) = &request.annotation_class {
        if class.class_id == 0 || class.name.trim().is_empty() {
            return Err(CanonicalApiError::from((
                StatusCode::BAD_REQUEST,
                "an annotation type needs a nonzero ID and a name".into(),
            )));
        }
        if request
            .label_schema_revision_id
            .as_deref()
            .is_none_or(str::is_empty)
        {
            return Err(CanonicalApiError::from((
                StatusCode::BAD_REQUEST,
                "a named annotation type requires a schema revision".into(),
            )));
        }
    }
    if let Some(work_area_id) = request.preview.work_area_id.as_deref() {
        let area = state
            .sam_masks
            .work_area(&identity.0, &dataset, work_area_id)
            .map_err(|message| CanonicalApiError::new(StatusCode::NOT_FOUND, message))?;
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
            return Err(CanonicalApiError::from((
                StatusCode::CONFLICT,
                "annotation type differs from the SAM work area".into(),
            )));
        }
    }
    let label_id = match request.mode {
        SamAcceptMode::NewResult => 1,
        SamAcceptMode::Add | SamAcceptMode::Replace | SamAcceptMode::Subtract => {
            request.label_id.filter(|id| *id != 0).ok_or_else(|| {
                (
                    StatusCode::BAD_REQUEST,
                    "editing an existing result requires a nonzero labelId".into(),
                )
            })?
        }
    };
    let root = state.resolve_dataset(&dataset)?;
    let preview =
        compute_sam_preview(&state, &identity.0, &dataset, request.preview.clone()).await?;
    if preview.prompt_revision != request.preview.prompts.revision
        || preview.image_recipe_revision != request.preview.image_recipe_revision
    {
        return Err(CanonicalApiError::new(
            StatusCode::CONFLICT,
            "SAM preview inputs changed".into(),
        ));
    }
    let candidate = preview
        .candidates
        .into_iter()
        .find(|candidate| candidate.candidate == request.candidate)
        .ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                "SAM candidate does not exist".into(),
            )
        })?;
    let candidate_score = candidate.score;
    let proposal_mask = candidate.mask.ok_or_else(|| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "the configured SAM predictor did not return a publishable mask".into(),
        )
    })?;
    let mask = apply_sam_corrections(&proposal_mask, &request.corrections)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    let (added_pixels, removed_pixels) = sam_correction_counts(&proposal_mask, &mask)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    let final_mask_sha256 = sam_mask_digest(&mask);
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
        "actor": identity.0.clone(),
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
                let owned = match sam_side_mask_as_xy_slices(&mask, plane, z) {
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
                let owned = match sam_side_mask_as_xy_slices(&mask, plane, z) {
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
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("SAM publication stopped: {error}"),
        )
    })?
    .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    state
        .features
        .invalidate_discovery()
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    if let Some(work_area_id) = request.preview.work_area_id.as_deref() {
        state
            .sam_masks
            .record_publication(
                &identity.0,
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
            .map_err(|message| {
                CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message)
            })?;
    }
    state
        .auth
        .audit(
            &identity.0,
            "sam.accept",
            &format!("{dataset}/{}", published.name),
        )
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok(Json(SamAcceptResponse {
        result_name: published.name,
        label_id: published.label_id,
        foreground_voxels: published.foreground_voxels,
    }))
}

fn sam_prompt_bounds(request: &SamPreviewRequest) -> Option<[f64; 4]> {
    sam_prompt_bounds_for(&request.prompts)
}

fn sam_prompts_have_seed(prompts: &SamPromptSet) -> bool {
    prompts.points.iter().any(|point| point.positive)
        || !prompts.boxes.is_empty()
        || !prompts.mask_strokes.is_empty()
}

fn merge_bounds(left: Option<[f64; 4]>, right: Option<[f64; 4]>) -> Option<[f64; 4]> {
    match (left, right) {
        (Some(left), Some(right)) => Some([
            left[0].min(right[0]),
            left[1].min(right[1]),
            left[2].max(right[2]),
            left[3].max(right[3]),
        ]),
        (Some(bounds), None) | (None, Some(bounds)) => Some(bounds),
        (None, None) => None,
    }
}

fn sam_prompt_bounds_for(prompts: &SamPromptSet) -> Option<[f64; 4]> {
    let mut bounds = None::<[f64; 4]>;
    let mut include = |candidate: [f64; 4]| {
        bounds = Some(match bounds {
            Some(current) => [
                current[0].min(candidate[0]),
                current[1].min(candidate[1]),
                current[2].max(candidate[2]),
                current[3].max(candidate[3]),
            ],
            None => candidate,
        });
    };
    for item in &prompts.boxes {
        include([
            item.min_xy[0],
            item.min_xy[1],
            item.max_xy[0],
            item.max_xy[1],
        ]);
    }
    for point in &prompts.points {
        include([
            point.xy[0] - 36.0,
            point.xy[1] - 36.0,
            point.xy[0] + 36.0,
            point.xy[1] + 36.0,
        ]);
    }
    for stroke in &prompts.mask_strokes {
        for point in &stroke.points {
            include([
                point[0] - stroke.radius_level_zero,
                point[1] - stroke.radius_level_zero,
                point[0] + stroke.radius_level_zero,
                point[1] + stroke.radius_level_zero,
            ]);
        }
    }
    bounds
}

fn ellipse_boundary(bounds: [f64; 4], scale: f64) -> Vec<[f64; 2]> {
    let centre = [(bounds[0] + bounds[2]) * 0.5, (bounds[1] + bounds[3]) * 0.5];
    let radius = [
        ((bounds[2] - bounds[0]).abs() * 0.5).max(1.0) * scale,
        ((bounds[3] - bounds[1]).abs() * 0.5).max(1.0) * scale,
    ];
    let mut boundary = (0..64)
        .map(|step| {
            let angle = std::f64::consts::TAU * step as f64 / 64.0;
            [
                centre[0] + radius[0] * angle.cos(),
                centre[1] + radius[1] * angle.sin(),
            ]
        })
        .collect::<Vec<_>>();
    boundary.push(boundary[0]);
    boundary
}
