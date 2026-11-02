use super::super::{
    coarsen_levels, demand_scene_level_counts, demand_scene_levels_fitting, demand_world_ray,
    desktop_frame_size, fixed_reference_geometry, full_level_scene_inputs, hidden_scene_plan,
    layer_world_box, palace_scalar_encoding, portable_scalar_type, prepare_demand_scene_inner,
    scene_to_source_rows, source_layer_world_box, Axis3, CameraControls, ChannelState,
    ChannelWindow, FrameSize, LayerRenderLimits, LocalSession, NativePortableDrawRequest,
    PlaneFrame, Xyz, DEMAND_EXCEEDS_PAGE_BOUND,
};

/// [`full_level_scene_inputs`] at the camera's levels, stepped coarser until every layer's whole
/// level fits the four static pages — the same retry the demand route makes — returning the
/// levels actually used. This is what the browser packet must use: a pane-sized frame over a
/// real volume asks for a level the pages cannot hold, and a refusal there empties the page's
/// 3D view.
pub fn full_level_scene_inputs_fitting(
    session: &LocalSession,
    request: NativePortableDrawRequest,
) -> Result<
    (
        palace_core::gpu::PortableDvrSceneFrameInput,
        palace_core::gpu::PortablePageTable,
        Vec<palace_core::gpu::PortableRayInterval>,
        Vec<u32>,
    ),
    String,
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
    let mut levels = demand_scene_levels_fitting(session, size, controls)?;
    loop {
        match full_level_scene_inputs(session, request, &levels) {
            Ok((input, table, rays)) => return Ok((input, table, rays, levels)),
            Err(error) if error.starts_with(DEMAND_EXCEEDS_PAGE_BOUND) => {
                let counts = demand_scene_level_counts(session)?;
                match coarsen_levels(&levels, &counts) {
                    Some(coarser) => levels = coarser,
                    None => return Err(format!("{error} at the coarsest levels {levels:?}")),
                }
            }
            Err(error) => return Err(error),
        }
    }
}

/// The client residency plan for a camera: `prepare_demand_scene` minus the pages and rays —
/// what a browser needs to run the residency loop itself and fetch only missed chunks
/// (`newvolim_residency::ClientResidency`). `levels` overrides the camera's choice, which is
/// how a client coarsens after `ExceedsPortableBound`.
pub fn demand_scene_plan(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    levels: Option<&[u32]>,
) -> Result<
    (
        newvolim_residency::ScenePlan,
        Vec<palace_core::gpu::PortableRayInterval>,
    ),
    String,
> {
    demand_scene_plan_inner(session, request, levels, true, true)
}

/// The small plan sent to the browser. Its fitted camera replaces the per-pixel ray response.
pub fn demand_scene_plan_only(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    levels: Option<&[u32]>,
) -> Result<newvolim_residency::ScenePlan, String> {
    demand_scene_plan_inner(session, request, levels, false, true).map(|(plan, _)| plan)
}

/// Source metadata for 2D WebGL assembly. Unlike a 3D render plan this remains available when a
/// store exceeds Palace's four-page volume bound; the browser requests only plane-intersecting
/// chunks and therefore does not inherit that unrelated admission failure.
pub fn source_chunk_plan_only(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    levels: &[u32],
) -> Result<newvolim_residency::SourcePlan, String> {
    // A 2D source manifest is display-neutral: all channels of every visible image layer are
    // listed even when a channel is currently hidden. WebGL can therefore toggle visibility,
    // colour and windows without asking the server to rebuild a pixel/metadata recipe.
    let mut source_session = session.clone();
    for layer in session
        .layer_channels()
        .into_iter()
        .filter(|layer| layer.visible)
    {
        for (channel_index, channel) in layer.channels.into_iter().enumerate() {
            let state = ChannelState {
                enabled: true,
                color_srgb: channel.color_srgb,
                window: ChannelWindow::new(channel.window_start, channel.window_end)
                    .map_err(|error| format!("channel window: {error:?}"))?,
                opacity: channel.opacity,
                inverted: channel.inverted,
                volume_mode: newvolim_scene::ChannelVolumeMode::Volume,
                isosurface_value: ((channel.window_start + channel.window_end) * 0.5) as f32,
            };
            source_session
                .set_source_manifest_channel_state(
                    newvolim_scene::LayerId(layer.layer_id),
                    channel_index,
                    state,
                )
                .map_err(|error| error.to_string())?;
        }
    }
    // Validate the public extent contract even though a source manifest contains no camera.
    desktop_frame_size(request.width, request.height, 1)?;
    let requests = source_session
        .local_layer_render_requests_at_levels(
            LayerRenderLimits::new(usize::MAX, usize::MAX),
            levels,
        )
        .map_err(|error| error.to_string())?;
    let mut ordinal = 0_u32;
    let layers = requests
        .into_iter()
        .zip(levels.iter().copied())
        .map(|(request, level)| {
            let identity = source_session
                .source_identity(request.layer.layer_id, source_session.timepoint())
                .map_err(|error| error.to_string())?;
            let channels = request
                .layer
                .channels
                .into_iter()
                .map(|channel| {
                    let current = ordinal;
                    ordinal = ordinal
                        .checked_add(1)
                        .ok_or_else(|| "source plan channel ordinal overflow".to_owned())?;
                    Ok(newvolim_residency::SourcePlanChannel {
                        source_index: channel.source_index,
                        ordinal: current,
                    })
                })
                .collect::<Result<Vec<_>, String>>()?;
            let transform = source_session
                .portable_layer_level_transform(request.layer.layer_id, level)
                .map_err(|error| error.to_string())?;
            let origin = transform.voxel_to_world([0.0; 3]);
            let voxel_to_world = std::array::from_fn(|row| {
                let basis = std::array::from_fn::<_, 3, _>(|axis| {
                    let mut point = [0.0; 3];
                    point[axis] = 1.0;
                    transform.voxel_to_world(point)[row] - origin[row]
                });
                [basis[0], basis[1], basis[2], origin[row]]
            });
            Ok(newvolim_residency::SourcePlanLayer {
                layer_id: request.layer.layer_id.0,
                source: identity,
                scalar_encoding: palace_scalar_encoding(
                    portable_scalar_type(&request.source.dtype)
                        .map_err(|error| error.to_string())?,
                ) as u32,
                level,
                dimensions_xyz: std::array::from_fn(|axis| {
                    request.source.spatial_shape(axis) as u32
                }),
                chunk_shape_xyz: std::array::from_fn(|axis| {
                    request.source.spatial_chunk_shape(axis) as u32
                }),
                voxel_to_world,
                channels,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(newvolim_residency::SourcePlan { layers })
}

fn demand_scene_plan_inner(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    levels: Option<&[u32]>,
    include_rays: bool,
    enforce_three_d_admission: bool,
) -> Result<
    (
        newvolim_residency::ScenePlan,
        Vec<palace_core::gpu::PortableRayInterval>,
    ),
    String,
> {
    if enforce_three_d_admission {
        if let Some(reason) = session.three_d_unrenderable() {
            return Err(reason);
        }
    }
    if !session.has_visible_image_layer() {
        return hidden_scene_plan(session, request).map(|plan| (plan, Vec::new()));
    }
    let size = desktop_frame_size(request.width, request.height, 1)?;
    let controls = CameraControls {
        focus_xyz: request.focus_xyz,
        orientation: request.orientation,
        orbit_delta: [request.orbit_x, request.orbit_y],
        zoom: request.zoom,
    }
    .validate()
    .map_err(|error| error.to_string())?;
    let levels = match levels {
        Some(levels) => levels.to_vec(),
        None => demand_scene_levels_fitting(session, size, controls)?,
    };
    let limits = if enforce_three_d_admission {
        LayerRenderLimits::new(4, 4)
    } else {
        // WebGL2 composites layers and channels in repeated draw calls; it does not inherit the
        // statically-bound four-by-four Palace pipeline limit.
        LayerRenderLimits::new(usize::MAX, usize::MAX)
    };
    let scene = prepare_demand_scene_inner(session, request, &levels, include_rays, limits)?;
    let level_counts = demand_scene_level_counts(session)?;
    let (reference_transform, reference_dimensions) = fixed_reference_geometry(session)?;
    let dimensions_zyx = [
        reference_dimensions[2],
        reference_dimensions[1],
        reference_dimensions[0],
    ];
    let spacing_zyx = [
        reference_transform.scale[2] as f32,
        reference_transform.scale[1] as f32,
        reference_transform.scale[0] as f32,
    ];
    let basis = palace_frame::camera_ray_basis_for_geometry(dimensions_zyx, spacing_zyx, controls)
        .map_err(|error| error.to_string())?;
    let scene_minimum = std::array::from_fn(|axis| {
        scene
            .layers
            .iter()
            .map(|layer| layer.minimum[axis])
            .fold(f32::INFINITY, f32::min)
    });
    let scene_maximum = std::array::from_fn(|axis| {
        scene
            .layers
            .iter()
            .map(|layer| layer.maximum[axis])
            .fold(f32::NEG_INFINITY, f32::max)
    });
    let mut layers = Vec::with_capacity(scene.layers.len());
    let mut loop_index = 0_usize;
    for layer in &scene.layers {
        let mut channels = Vec::with_capacity(layer.channels.len());
        for selected in &layer.channels {
            let (_, source_index, tag, _) = &scene.loops[loop_index];
            let transfer = &scene.transfers[loop_index];
            channels.push(newvolim_residency::PlanChannel {
                source_index: *source_index,
                ordinal: palace_core::gpu::PortableResidencyTag::channel(*tag),
                tag: *tag,
                owner_base: scene.owners[loop_index],
                transfer_min: transfer.min(),
                transfer_max: transfer.max(),
                transfer_entries: transfer.entries().to_vec(),
                render_mode: match selected.state.volume_mode {
                    newvolim_scene::ChannelVolumeMode::Volume => 0,
                    newvolim_scene::ChannelVolumeMode::Isosurface => 1,
                },
                isosurface_value: selected.state.isosurface_value,
            });
            loop_index += 1;
        }
        layers.push(newvolim_residency::PlanLayer {
            layer_id: layer.layer_id.0,
            scalar_encoding: palace_scalar_encoding(layer.scalar_type) as u32,
            source: session
                .source_identity(layer.layer_id, session.timepoint())
                .map_err(|error| error.to_string())?,
            level: layer.level,
            dimensions_xyz: layer.dimensions,
            chunk_shape_xyz: layer.grid.chunk_shape_xyz(),
            minimum: source_layer_world_box(layer.transform, [0; 3], layer.dimensions).0,
            maximum: source_layer_world_box(layer.transform, [0; 3], layer.dimensions).1,
            scene_to_source: scene_to_source_rows(layer.transform)?,
            channels,
        });
    }
    let plan = newvolim_residency::ScenePlan {
        width: size.width,
        height: size.height,
        camera: newvolim_residency::RayCamera {
            origin_zyx: basis.origin,
            forward_zyx: basis.forward,
            right_zyx: basis.right,
            up_zyx: basis.up,
            focal_scale: basis.focal_scale,
            translation_xyz: reference_transform.translation,
            minimum: scene_minimum,
            maximum: scene_maximum,
        },
        levels,
        level_counts,
        step: scene.step,
        opacity_reference: scene.opacity_reference,
        layers,
    };
    Ok((plan, scene.rays))
}

/// The words of the named chunks of one layer, level and source channel, in request order:
/// what the client residency loop places into its pages. Each chunk is its logical (edge-
/// clipped) extent, X fastest — the same words `demand_scene_layer_pages` would page.
pub fn layer_chunk_words(
    session: &LocalSession,
    layer_id: u64,
    level: u32,
    source_index: u32,
    chunks_xyz: &[Xyz<u32>],
) -> Result<Vec<Vec<u32>>, String> {
    if chunks_xyz.is_empty() {
        return Ok(Vec::new());
    }
    // Raw source consumers composite in WebGL/WebGPU and are not constrained by Palace's
    // statically bound four-layer/four-channel shader interface.
    let request = session
        .local_layer_source_request_at_level(newvolim_scene::LayerId(layer_id), level, source_index)
        .map_err(|error| error.to_string())?;
    let limits = LayerRenderLimits::new(usize::MAX, usize::MAX);
    let counts: [u32; 3] = std::array::from_fn(|axis| {
        request
            .source
            .spatial_shape(axis)
            .div_ceil(request.source.spatial_chunk_shape(axis).max(1)) as u32
    });
    let indices = chunks_xyz
        .iter()
        .map(|chunk| {
            (chunk[Axis3::X] < counts[0]
                && chunk[Axis3::Y] < counts[1]
                && chunk[Axis3::Z] < counts[2])
                .then(|| {
                    chunk[Axis3::X] + counts[0] * (chunk[Axis3::Y] + counts[1] * chunk[Axis3::Z])
                })
                .ok_or_else(|| format!("chunk {chunk:?} is outside the {counts:?} grid"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    session
        .layer_chunk_words_cached(
            limits,
            newvolim_scene::LayerId(layer_id),
            level,
            source_index,
            &indices,
        )
        .map(|words| words.iter().map(|words| words.as_ref().clone()).collect())
        .map_err(|error| error.to_string())
}

/// Native-width X-fastest XYZ chunks for the raw 2D WebGL compositor. This shares the same
/// source planning and decoded cache as [`layer_chunk_words`] but avoids widening u8/u16 pixels.
pub fn layer_chunk_native(
    session: &LocalSession,
    layer_id: u64,
    level: u32,
    source_index: u32,
    chunks_xyz: &[Xyz<u32>],
) -> Result<(crate::session::NativeChunkScalar, Vec<Vec<u8>>), String> {
    if chunks_xyz.is_empty() {
        return Err("native chunk request is empty".into());
    }
    let request = session
        .local_layer_source_request_at_level(newvolim_scene::LayerId(layer_id), level, source_index)
        .map_err(|error| error.to_string())?;
    let limits = LayerRenderLimits::new(usize::MAX, usize::MAX);
    let counts: [u32; 3] = std::array::from_fn(|axis| {
        request
            .source
            .spatial_shape(axis)
            .div_ceil(request.source.spatial_chunk_shape(axis).max(1)) as u32
    });
    let indices = chunks_xyz
        .iter()
        .map(|chunk| {
            (chunk[Axis3::X] < counts[0]
                && chunk[Axis3::Y] < counts[1]
                && chunk[Axis3::Z] < counts[2])
                .then(|| {
                    chunk[Axis3::X] + counts[0] * (chunk[Axis3::Y] + counts[1] * chunk[Axis3::Z])
                })
                .ok_or_else(|| format!("chunk {chunk:?} is outside the {counts:?} grid"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    session
        .layer_chunk_native_cached(
            limits,
            newvolim_scene::LayerId(layer_id),
            level,
            source_index,
            &indices,
        )
        .map(|(scalar, chunks)| {
            (
                scalar,
                chunks.iter().map(|bytes| bytes.as_ref().clone()).collect(),
            )
        })
        .map_err(|error| error.to_string())
}

/// Native-width pixels for one orthogonal plane through each requested XYZ chunk. The decoded
/// source cache remains three-dimensional, but the browser receives only values it can display.
/// `cut` is a source-level voxel coordinate on `cut_axis`; `h_axis` and `v_axis` define output
/// row order, with the horizontal coordinate fastest.
pub fn layer_chunk_native_plane(
    session: &LocalSession,
    layer_id: u64,
    level: u32,
    source_index: u32,
    chunks_xyz: &[Xyz<u32>],
    frame: PlaneFrame,
    cut: u32,
) -> Result<(crate::session::NativeChunkScalar, Vec<Vec<u8>>), String> {
    let request = session
        .local_layer_source_request_at_level(newvolim_scene::LayerId(layer_id), level, source_index)
        .map_err(|error| error.to_string())?;
    let limits = LayerRenderLimits::new(usize::MAX, usize::MAX);
    let dimensions = Xyz::from_fn(|axis| request.source.spatial_shape(axis.index()) as u32);
    let chunk_shape = Xyz::from_fn(|axis| request.source.spatial_chunk_shape(axis.index()) as u32);
    if cut >= dimensions[frame.cut] {
        return Err(format!(
            "plane cut {cut} is outside source dimension {}",
            dimensions[frame.cut]
        ));
    }
    let counts = Xyz::from_fn(|axis| dimensions[axis].div_ceil(chunk_shape[axis]));
    let chunk_indices = chunks_xyz
        .iter()
        .map(|chunk| {
            (chunk[Axis3::X] < counts[Axis3::X]
                && chunk[Axis3::Y] < counts[Axis3::Y]
                && chunk[Axis3::Z] < counts[Axis3::Z])
                .then(|| {
                    chunk[Axis3::X]
                        + counts[Axis3::X] * (chunk[Axis3::Y] + counts[Axis3::Y] * chunk[Axis3::Z])
                })
                .ok_or_else(|| format!("chunk {chunk:?} is outside the {counts:?} grid"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let (scalar, chunks) = session
        .layer_chunk_native_cached(
            limits,
            newvolim_scene::LayerId(layer_id),
            level,
            source_index,
            &chunk_indices,
        )
        .map_err(|error| error.to_string())?;
    let width = scalar.bytes();
    let planes = chunks_xyz
        .iter()
        .zip(chunks)
        .map(|(chunk_xyz, bytes)| {
            let origin = Xyz::from_fn(|axis| chunk_xyz[axis] * chunk_shape[axis]);
            let extent = Xyz::from_fn(|axis| {
                chunk_shape[axis].min(dimensions[axis].saturating_sub(origin[axis]))
            });
            if cut < origin[frame.cut] || cut >= origin[frame.cut] + extent[frame.cut] {
                return Err(format!(
                    "chunk {chunk_xyz:?} does not intersect plane cut {cut}"
                ));
            }
            let expected = extent
                .0
                .iter()
                .try_fold(width, |bytes, extent| bytes.checked_mul(*extent as usize));
            if expected != Some(bytes.len()) {
                return Err(format!(
                    "chunk {chunk_xyz:?} has {} native bytes, expected {:?}",
                    bytes.len(),
                    expected
                ));
            }
            let local_cut = cut - origin[frame.cut];
            let mut output = Vec::with_capacity(
                extent[frame.horizontal] as usize * extent[frame.vertical] as usize * width,
            );
            for v in 0..extent[frame.vertical] {
                for h in 0..extent[frame.horizontal] {
                    let mut local = Xyz([0_u32; 3]);
                    local[frame.horizontal] = h;
                    local[frame.vertical] = v;
                    local[frame.cut] = local_cut;
                    let index = local[Axis3::X] as usize
                        + extent[Axis3::X] as usize
                            * (local[Axis3::Y] as usize
                                + extent[Axis3::Y] as usize * local[Axis3::Z] as usize);
                    output.extend_from_slice(&bytes[index * width..(index + 1) * width]);
                }
            }
            Ok(output)
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok((scalar, planes))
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
