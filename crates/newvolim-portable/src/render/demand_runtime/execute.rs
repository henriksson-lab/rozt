use super::super::geometry::layer_world_box;
use super::super::model::{
    desktop_frame_size, NativePortableDrawRequest, DEMAND_SCENE_MAX_ITERATIONS,
};
use super::super::palace::{
    palace_annotated_scene_on_adapter, palace_demand_scene_feedback_on_adapter,
};
use super::super::rays::demand_world_ray;
use super::assemble::assemble_demand_scene;
use super::prepare::{prepare_demand_scene, PreparedDemandScene};
use crate::render::error::PortableRenderFailure;
use crate::session::LocalSession;
use newvolim_render::LayerRenderLimits;
use palace_frame::{CameraControls, FrameSize};

pub fn render_demand_driven_scene_camera_draw(
    session: &LocalSession,
    request: NativePortableDrawRequest,
) -> Result<palace_core::gpu::PortableFrameAttachments, PortableRenderFailure> {
    demand_driven_scene_camera_draw_with_rays(session, request).map(|(frame, _)| frame)
}

/// The demand route's frame together with the physical world rays it marched, one per pixel.
/// A pick against this frame must use these rays: the frame's first-opacity distances are
/// measured from their origins.
pub fn demand_driven_scene_camera_draw_with_rays(
    session: &LocalSession,
    request: NativePortableDrawRequest,
) -> Result<
    (
        palace_core::gpu::PortableFrameAttachments,
        Vec<palace_core::gpu::PortableRayInterval>,
    ),
    PortableRenderFailure,
> {
    let size = desktop_frame_size(request.width, request.height, 1)?;
    let controls = CameraControls {
        focus_xyz: request.focus_xyz,
        orientation: request.orientation,
        orbit_delta: [request.orbit_x, request.orbit_y],
        zoom: request.zoom,
    }
    .validate()
    .map_err(|error| error.to_string())?;
    // Choose each layer's level from the camera before touching any chunk. Level selection is a
    // per-frame decision and must not mutate the session: the source array and its physical
    // transform are pure functions of the dataset metadata and the level index.
    let mut levels = demand_scene_levels_fitting(session, size, controls)?;
    // The camera's level can need more chunks than the four static pages hold — a large pane
    // over a large volume. Rather than hand the frame to Vulkan, step every layer that still
    // has a coarser level one level up and try again; the frame is then as fine as the pages
    // allow. Only the page bound is retried; any other failure is reported as it is.
    loop {
        match demand_driven_scene_camera_draw_with_rays_at_levels(session, request, &levels) {
            Ok(frame) => return Ok(frame),
            Err(error) if error.is_resource_bound() => {
                let counts = demand_scene_level_counts(session)?;
                match coarsen_levels(&levels, &counts) {
                    Some(coarser) => levels = coarser,
                    None => {
                        return Err(PortableRenderFailure::resource_bound(format!(
                            "{error} at the coarsest levels {levels:?}"
                        )))
                    }
                }
            }
            Err(error) => return Err(error),
        }
    }
}

/// The camera's levels, stepped coarser up front while a layer's whole level cannot fit the
/// four pages and the camera sees the whole box (zoom ≥ 1): those attempts would be refused
/// after a bootstrap dispatch each, so a frame paid for two or three of them before rendering.
/// Zoomed in, the camera's level stands — the working set may be a fraction of the level, and
/// the loop's own refusal-and-coarsen handles the rest.
pub fn demand_scene_levels_fitting(
    session: &LocalSession,
    size: FrameSize,
    controls: CameraControls,
) -> Result<Vec<u32>, String> {
    let mut levels = demand_scene_levels(session, size, controls)?;
    if controls.zoom < 1.0 {
        return Ok(levels);
    }
    let budget_words = u64::from(newvolim_render::PortablePageSubmission::PAGE_COUNT)
        * newvolim_render::PortablePageSubmission::PAGE_BYTES
        / 4;
    let counts = demand_scene_level_counts(session)?;
    loop {
        let words = demand_scene_whole_level_words(session, &levels)?;
        if words <= budget_words {
            return Ok(levels);
        }
        match coarsen_levels(&levels, &counts) {
            Some(coarser) => levels = coarser,
            None => return Ok(levels),
        }
    }
}

fn demand_scene_whole_level_words(session: &LocalSession, levels: &[u32]) -> Result<u64, String> {
    let requests = session
        .local_layer_render_requests_at_levels(LayerRenderLimits::new(4, 4), levels)
        .map_err(|error| error.to_string())?;
    Ok(requests
        .iter()
        .map(|request| {
            let source = &request.source;
            let voxels: u64 = (0..3).map(|axis| source.spatial_shape(axis)).product();
            voxels.saturating_mul(request.layer.channels.len().max(1) as u64)
        })
        .sum())
}

fn demand_scene_whole_level_may_fit(
    session: &LocalSession,
    levels: &[u32],
) -> Result<bool, String> {
    let budget_words = u64::from(newvolim_render::PortablePageSubmission::PAGE_COUNT)
        * newvolim_render::PortablePageSubmission::PAGE_BYTES
        / 4;
    Ok(demand_scene_whole_level_words(session, levels)? <= budget_words)
}

/// The message prefix the demand route uses when a level's working set exceeds the four static
/// pages; [`demand_driven_scene_camera_draw_with_rays`] retries coarser levels on exactly this.
pub const DEMAND_EXCEEDS_PAGE_BOUND: &str = "demand-driven scene exceeds the portable page bound";

/// Every visible image layer's pyramid level count, in plan order (the order of
/// [`demand_scene_levels`]).
pub fn demand_scene_level_counts(session: &LocalSession) -> Result<Vec<usize>, String> {
    session
        .local_layer_render_requests(LayerRenderLimits::new(4, 4))
        .map_err(|error| error.to_string())?
        .iter()
        .map(|request| {
            session
                .portable_layer_level_spacings(request.layer.layer_id)
                .map(|spacings| spacings.len())
                .map_err(|error| error.to_string())
        })
        .collect()
}

/// One step coarser for every layer that has a coarser level; `None` when no layer does, so a
/// caller cannot loop forever. Layers already at their coarsest level stay there.
pub fn coarsen_levels(levels: &[u32], level_counts: &[usize]) -> Option<Vec<u32>> {
    let mut changed = false;
    let coarser = levels
        .iter()
        .zip(level_counts)
        .map(|(&level, &count)| {
            if (level as usize + 1) < count {
                changed = true;
                level + 1
            } else {
                level
            }
        })
        .collect();
    changed.then_some(coarser)
}

/// The demand route with every layer at one explicit pyramid level. The desktop always lets the
/// camera choose (see [`render_demand_driven_scene_camera_draw`]); a comparison against another
/// renderer needs the level pinned so that a level difference is not mistaken for a renderer
/// difference.
pub fn render_demand_driven_scene_camera_draw_at_level(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    level: u32,
) -> Result<palace_core::gpu::PortableFrameAttachments, PortableRenderFailure> {
    let layers = session
        .layer_render_plan(LayerRenderLimits::new(4, 4))
        .map_err(|error| error.to_string())?
        .image_layers
        .len();
    demand_driven_scene_camera_draw_with_rays_at_levels(session, request, &vec![level; layers])
        .map(|(frame, _)| frame)
}

/// One image layer's geometry as the demand route needs it: its grid at the chosen level, the
pub fn demand_driven_scene_camera_draw_with_rays_at_levels(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    levels: &[u32],
) -> Result<
    (
        palace_core::gpu::PortableFrameAttachments,
        Vec<palace_core::gpu::PortableRayInterval>,
    ),
    PortableRenderFailure,
> {
    // A camera at or beyond the fitted distance sees the whole level. The level chooser has
    // already coarsened it to the page budget, so plan every chunk directly and dispatch once.
    // The ordinary feedback loop remains for close views, where only a fraction may fit.
    if request.zoom >= 1.0 || demand_scene_whole_level_may_fit(session, levels)? {
        match full_level_scene_inputs(session, request, levels) {
            Ok((input, table, rays)) => {
                let (frame, _, requests) =
                    palace_annotated_scene_on_adapter(session, request, &input, Some(&table))?;
                if requests.iter().any(|word| *word != u32::MAX) {
                    return Err("full-level scene render reported a missing chunk".into());
                }
                return Ok((frame, rays));
            }
            Err(error) if error.is_resource_bound() => {}
            Err(error) => return Err(error),
        }
    }
    demand_scene_feedback_at_levels(session, request, levels)
}

pub(crate) fn demand_scene_feedback_at_levels(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    levels: &[u32],
) -> Result<
    (
        palace_core::gpu::PortableFrameAttachments,
        Vec<palace_core::gpu::PortableRayInterval>,
    ),
    PortableRenderFailure,
> {
    let mut scene = prepare_demand_scene(session, request, levels)?;
    // Probe a subset of the exact full-size rays before paying for a full feedback pass. If
    // these rays alone need more than four pages, the full pass cannot fit either. A probe
    // that fits changes nothing: the ordinary full-size feedback still decides the frame.
    if sparse_feedback_exceeds_page_bound(session, &scene)? {
        return Err(PortableRenderFailure::resource_bound(format!(
            "{DEMAND_EXCEEDS_PAGE_BOUND}: sampled rays alone exceed four pages"
        )));
    }
    let mut pass = 0_usize;
    while pass <= DEMAND_SCENE_MAX_ITERATIONS {
        pass += 1;
        let (input, table) = assemble_demand_scene(session, &scene)?;
        let requests = palace_demand_scene_feedback_on_adapter(session, &input, &table)
            .ok_or("demand-driven scene render needs an eligible WGPU adapter")?;

        // Route each recorded key back to the (layer, channel) whose ordinal it carries.
        let mut per_loop = vec![Vec::new(); scene.loops.len()];
        for packed in requests.into_iter().filter(|word| *word != u32::MAX) {
            let key =
                palace_core::gpu::PortableFeedbackKey::new(packed & 0x00ff_ffff, packed >> 24)
                    .ok_or("scene shader recorded an invalid chunk key")?;
            let ordinal = palace_core::gpu::PortableResidencyTag::channel(key.level()) as usize;
            per_loop
                .get_mut(ordinal)
                .ok_or("scene shader recorded a key for an unadmitted channel")?
                .push(key);
        }
        // The frame is finished only when *every* channel of every layer reported no misses.
        let mut complete = true;
        let mut retry_without_seed = false;
        for ((_, _, _, residency), keys) in scene.loops.iter_mut().zip(per_loop) {
            match residency
                .absorb(keys)
                .ok_or("scene shader demanded a chunk outside its own channel")?
            {
                palace_core::gpu::PortableResidencyStep::Complete => {}
                palace_core::gpu::PortableResidencyStep::Planned => complete = false,
                // A working set beyond the portable bound is a deterministic Vulkan fallback, and
                // an exhausted or desynchronized loop must not be presented as a finished frame.
                palace_core::gpu::PortableResidencyStep::ExceedsPortableBound {
                    required_pages,
                } => {
                    if scene.cache_seeded {
                        retry_without_seed = true;
                        break;
                    }
                    return Err(PortableRenderFailure::resource_bound(format!(
                        "{DEMAND_EXCEEDS_PAGE_BOUND}: {required_pages} pages needed"
                    )));
                }
                other => return Err(format!("demand-driven scene stopped: {other:?}").into()),
            }
        }
        if retry_without_seed {
            // Cached residency is only a latency hint. If its union with the new camera's demand
            // does not fit, rediscover from an empty plan; cache history must never force a
            // coarser level or change frame correctness.
            for (_, _, _, residency) in &mut scene.loops {
                residency.reset();
            }
            scene.cache_seeded = false;
            pass = 0;
            continue;
        }
        if complete {
            // Feedback passes intentionally never map their frame-sized output. Once residency
            // is complete, execute exactly one presentation pass and read its colour/depth.
            let (frame, _, final_requests) =
                palace_annotated_scene_on_adapter(session, request, &input, Some(&table))?;
            if final_requests.iter().any(|word| *word != u32::MAX) {
                return Err("complete residency changed before presentation".into());
            }
            return Ok((frame, scene.rays));
        }
    }
    Err("demand-driven scene exceeded its iteration budget".into())
}

fn sparse_feedback_exceeds_page_bound(
    session: &LocalSession,
    scene: &PreparedDemandScene,
) -> Result<bool, String> {
    const STRIDE: u32 = 8;
    let (input, table) = assemble_demand_scene(session, scene)?;
    let width = scene.size.width.div_ceil(STRIDE);
    let height = scene.size.height.div_ceil(STRIDE);
    let original_rays = input.rays();
    let rays = (0..height)
        .flat_map(|y| {
            (0..width)
                .map(move |x| original_rays[(y * STRIDE * scene.size.width + x * STRIDE) as usize])
        })
        .collect();
    let sampled = palace_core::gpu::PortableDvrSceneFrameInput::new(
        width,
        height,
        input.layers().to_vec(),
        rays,
        input.step_size(),
        input.opacity_reference(),
    )
    .ok_or("sparse feedback scene is not admitted")?;
    let requests = palace_demand_scene_feedback_on_adapter(session, &sampled, &table)
        .ok_or("sparse feedback needs an eligible WGPU adapter")?;
    let keys: Vec<_> = requests
        .into_iter()
        .filter(|word| *word != u32::MAX)
        .map(|packed| {
            palace_core::gpu::PortableFeedbackKey::new(packed & 0x00ff_ffff, packed >> 24)
                .ok_or("sparse feedback returned an invalid chunk key")
        })
        .collect::<Result<_, _>>()?;
    let mut pages = 0_usize;
    for (layer_index, _, tag, _) in &scene.loops {
        let channel_keys = keys.iter().copied().filter(|key| key.level() == *tag);
        let outcome = palace_core::gpu::PortableChunkPlan::from_demand(
            *tag,
            scene.layers[*layer_index].grid,
            channel_keys,
            1,
        )
        .ok_or("sparse feedback returned a chunk outside its level")?;
        pages += match outcome {
            palace_core::gpu::PortableChunkPlanOutcome::Planned(plan) => plan.page_owners().len(),
            palace_core::gpu::PortableChunkPlanOutcome::ExceedsPortableBound { required_pages } => {
                required_pages
            }
        };
        if pages > palace_core::gpu::PortableDvrPageFrameInput::MAX_PAGES {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The scene with **every** chunk of every layer's level planned up front, no feedback needed:
/// the shader input a host without this recorder — the browser — can render in one dispatch. A
/// level whose chunks exceed the four-page budget is refused (`ExceedsPortableBound`) rather
/// than partially resident; the caller chooses a coarser level.
pub fn full_level_scene_inputs(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    levels: &[u32],
) -> Result<
    (
        palace_core::gpu::PortableDvrSceneFrameInput,
        palace_core::gpu::PortablePageTable,
        Vec<palace_core::gpu::PortableRayInterval>,
    ),
    PortableRenderFailure,
> {
    let mut scene = prepare_demand_scene(session, request, levels)?;
    for (layer_index, _, tag, residency) in scene.loops.iter_mut() {
        // `prepare_demand_scene` may seed an exact recent working set so camera-local demand can
        // converge in one validation pass. Full-level planning is different: the complete set is
        // authoritative, not feedback. Rebuild that plan from empty so feeding the already-seeded
        // keys cannot be mistaken for a shader requesting resident chunks (Desynchronized).
        // Page assembly below still finds and reuses the cached pages by the resulting exact plan.
        residency.reset();
        let grid = scene.layers[*layer_index].grid;
        let counts = grid.counts_xyz();
        let keys = (0..counts[0] * counts[1] * counts[2])
            .map(|index| {
                palace_core::gpu::PortableFeedbackKey::new(index, *tag)
                    .ok_or_else(|| "a level's chunk index exceeds the portable key".to_owned())
            })
            .collect::<Result<Vec<_>, _>>()?;
        match residency
            .absorb(keys)
            .ok_or("full-level planning demanded a chunk outside its own channel")?
        {
            palace_core::gpu::PortableResidencyStep::Planned
            | palace_core::gpu::PortableResidencyStep::Complete => {}
            palace_core::gpu::PortableResidencyStep::ExceedsPortableBound { required_pages } => {
                return Err(PortableRenderFailure::resource_bound(format!(
                    "{DEMAND_EXCEEDS_PAGE_BOUND}: {required_pages} pages needed"
                )));
            }
            other => return Err(format!("full-level planning stopped: {other:?}").into()),
        }
    }
    let (input, table) = assemble_demand_scene(session, &scene)?;
    Ok((input, table, scene.rays))
}
/// One pyramid level per visible image layer, in plan order, chosen from the camera.
pub fn demand_scene_levels(
    session: &LocalSession,
    size: FrameSize,
    controls: CameraControls,
) -> Result<Vec<u32>, String> {
    let requests = session
        .local_layer_render_requests(LayerRenderLimits::new(4, 4))
        .map_err(|error| error.to_string())?;
    let reference = requests
        .first()
        .ok_or_else(|| "demand-driven level selection needs at least one image layer".to_owned())?
        .layer
        .layer_id;
    requests
        .iter()
        .map(|request| {
            let level = demand_scene_layer_level(
                session,
                request.layer.layer_id,
                reference,
                size,
                controls,
            )?;
            // Never sample a level whose chunks exceed a GPU page: no 3D route can place them.
            // A store whose fine levels have huge shards but whose added coarse levels do not
            // (an in-place pyramid build) then renders zoomed-in from its finest usable level.
            let finest = session
                .layer_storage_budget(request.layer.layer_id)
                .ok()
                .and_then(|budget| budget.finest_3d_level)
                .unwrap_or(0);
            Ok(level.max(finest))
        })
        .collect()
}

/// The first image layer's level: the scene's reference, and what the single-layer callers and
/// tests mean by "the level".
pub fn demand_scene_level(
    session: &LocalSession,
    size: FrameSize,
    controls: CameraControls,
) -> Result<u32, String> {
    demand_scene_levels(session, size, controls)?
        .first()
        .copied()
        .ok_or_else(|| "demand-driven level selection needs at least one image layer".to_owned())
}

/// Choose the pyramid level one layer should sample under the scene's camera.
///
/// The camera is fitted to the reference layer's geometry — it is the scene's camera — and the
/// footprint is measured between two horizontally neighbouring centre-row pixel rays where the
/// centre ray enters *this* layer's box. Two traps are recorded on the helpers used: a footprint
/// measured at the eye is zero, and two rays clipped independently do not share a
/// parameterization, so the rays are unclipped and only the centre ray's entry is taken.
pub fn demand_scene_layer_level(
    session: &LocalSession,
    layer_id: newvolim_scene::LayerId,
    reference_layer_id: newvolim_scene::LayerId,
    size: FrameSize,
    controls: CameraControls,
) -> Result<u32, String> {
    let spacings = session
        .portable_layer_level_spacings(layer_id)
        .map_err(|error| error.to_string())?;
    if spacings.len() == 1 {
        return Ok(0);
    }
    let requests = session
        .local_layer_render_requests_at_level(LayerRenderLimits::new(4, 4), 0)
        .map_err(|error| error.to_string())?;
    let geometry = |id: newvolim_scene::LayerId| -> Result<([u32; 3], newvolim_scene::LayerTransform), String> {
        let request = requests
            .iter()
            .find(|request| request.layer.layer_id == id)
            .ok_or_else(|| format!("layer {} is not in the render plan", id.0))?;
        let source = &request.source;
        let dimensions_zyx = [
            source.spatial_shape(2) as u32,
            source.spatial_shape(1) as u32,
            source.spatial_shape(0) as u32,
        ];
        let transform = session
            .portable_layer_level_transform(id, 0)
            .map_err(|error| error.to_string())?;
        Ok((dimensions_zyx, transform))
    };
    let (reference_dimensions_zyx, reference_transform) = geometry(reference_layer_id)?;
    let (dimensions_zyx, transform) = geometry(layer_id)?;
    let reference_spacing_zyx = [
        reference_transform.scale[2].abs() as f32,
        reference_transform.scale[1].abs() as f32,
        reference_transform.scale[0].abs() as f32,
    ];
    let centre = [size.width / 2, size.height / 2];
    if centre[0] + 1 >= size.width {
        return Ok(0);
    }
    // The physical box is level-invariant, so level zero's box is the box.
    let (minimum, maximum) = layer_world_box(
        transform,
        [0; 3],
        std::array::from_fn(|axis| dimensions_zyx[2 - axis]),
    );
    let ray = |x: u32| {
        demand_world_ray(
            reference_dimensions_zyx,
            reference_spacing_zyx,
            reference_transform,
            size,
            controls,
            [x, centre[1]],
        )
    };
    let first = ray(centre[0])?;
    let second = ray(centre[0] + 1)?;
    let Some(entry) = first
        .clipped_to_aabb(minimum, maximum)
        .map(|clipped| clipped.near())
        .filter(|near| near.is_finite() && *near > 0.0)
    else {
        // The centre ray misses this layer, so there is nothing to size a level against.
        return Ok(0);
    };
    let footprint = palace_core::gpu::portable_pixel_footprint(first, second, entry)
        .filter(|value| value.is_finite() && *value > 0.0)
        .ok_or_else(|| "demand-driven pixel footprint is not measurable".to_owned())?;
    let direction = first.direction();
    let selected = palace_core::gpu::select_portable_level(&spacings, &[direction], footprint, 1.0)
        .ok_or_else(|| "demand-driven level selection rejected its input".to_owned())?;
    u32::try_from(selected).map_err(|_| "selected level does not fit the wire contract".to_owned())
}
