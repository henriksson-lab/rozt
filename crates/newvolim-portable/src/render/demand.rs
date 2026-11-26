use super::demand_runtime::execute::{
    coarsen_levels, demand_scene_level_counts, demand_scene_levels_fitting, full_level_scene_inputs,
};
use super::demand_runtime::prepare::prepare_demand_scene_inner;
use super::error::PortableRenderFailure;
use super::geometry::{scene_to_source_rows, source_layer_world_box};
use super::model::{desktop_frame_size, NativePortableDrawRequest};
use super::overlays::hidden_scene_plan;
use super::projection::palace_scalar_encoding;
use super::rays::fixed_reference_geometry;
use crate::session::{portable_scalar_type, LocalSession};
use newvolim_protocol::{Axis3, PlaneFrame, SourcePlaneChunkRegion, Xyz};
use newvolim_render::LayerRenderLimits;
use newvolim_scene::{ChannelState, ChannelWindow};
use palace_frame::CameraControls;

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
        palace_core::gpu::PortableDvrRayTable,
        Vec<u32>,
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
    let mut levels = demand_scene_levels_fitting(session, size, controls)?;
    loop {
        match full_level_scene_inputs(session, request, &levels) {
            Ok((input, table, rays)) => return Ok((input, table, rays, levels)),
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
        palace_core::gpu::PortableDvrRayTable,
    ),
    PortableRenderFailure,
> {
    demand_scene_plan_inner(session, request, levels, true, true)
}

/// The small plan sent to the browser. Its fitted camera replaces the per-pixel ray response.
pub fn demand_scene_plan_only(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    levels: Option<&[u32]>,
) -> Result<newvolim_residency::ScenePlan, PortableRenderFailure> {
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
            let occupancy = crate::session::chunk_occupancy(
                &request.source,
                &channels
                    .iter()
                    .map(|channel| channel.source_index)
                    .collect::<Vec<_>>(),
                &identity.source_revision,
            );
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
                occupancy,
                array_timepoint: Some(request.source.timepoint),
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
        palace_core::gpu::PortableDvrRayTable,
    ),
    PortableRenderFailure,
> {
    if enforce_three_d_admission {
        if let Some(reason) = session.three_d_unrenderable() {
            return Err(PortableRenderFailure::unrenderable(reason));
        }
    }
    if !session.has_visible_image_layer() {
        return Ok(hidden_scene_plan(session, request).map(|plan| (plan, Vec::new().into()))?);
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
    let level_counts = demand_scene_level_counts(session)?
        .into_iter()
        .map(|count| {
            u32::try_from(count).map_err(|_| "pyramid level count exceeds the wire contract".into())
        })
        .collect::<Result<Vec<_>, String>>()?;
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
    layer_chunk_native_shared(session, layer_id, level, source_index, chunks_xyz).map(
        |(scalar, chunks)| {
            (
                scalar,
                chunks.iter().map(|bytes| bytes.as_ref().clone()).collect(),
            )
        },
    )
}

/// The `/chunks` reply body for the named chunks, in request order: per chunk a little-endian
/// `u32` word count, then its words (each scalar widened to `u32`, X fastest). Equal to framing
/// [`layer_chunk_words`], but written straight from the cached native bytes without building
/// intermediate word vectors. With `compact_uniform`, a chunk whose scalars are all equal
/// (absent chunks read as fill) is sent as `[UNIFORM_CHUNK_MARKER, count, value]`.
pub fn layer_chunk_words_le_bytes(
    session: &LocalSession,
    layer_id: u64,
    level: u32,
    source_index: u32,
    chunks_xyz: &[Xyz<u32>],
    compact_uniform: bool,
) -> Result<Vec<u8>, String> {
    use crate::session::NativeChunkScalar;
    if chunks_xyz.is_empty() {
        return Ok(Vec::new());
    }
    let (scalar, chunks) =
        layer_chunk_native_shared(session, layer_id, level, source_index, chunks_xyz)?;
    let width = scalar.bytes();
    let word = |value: &[u8]| -> u32 {
        let mut le = [0_u8; 4];
        le[..value.len()].copy_from_slice(value);
        u32::from_le_bytes(le)
    };
    // The uniform value of each chunk, when compact records were asked for.
    let uniform = chunks
        .iter()
        .map(|bytes| {
            let first = bytes.get(..width)?;
            (compact_uniform
                && bytes.len() / width > 3
                && bytes.chunks_exact(width).all(|value| value == first))
            .then(|| word(first))
        })
        .collect::<Vec<_>>();
    let mut total = 0_usize;
    for (bytes, uniform) in chunks.iter().zip(&uniform) {
        if !bytes.len().is_multiple_of(width) {
            return Err(format!(
                "native {scalar:?} chunk has {} incomplete bytes",
                bytes.len()
            ));
        }
        let words = if uniform.is_some() {
            Some(3)
        } else {
            (bytes.len() / width).checked_add(1)
        };
        total = words
            .and_then(|words| words.checked_mul(4))
            .and_then(|bytes| total.checked_add(bytes))
            .ok_or("chunk reply size overflows usize")?;
    }
    let mut out = vec![0_u8; total];
    let mut at = 0_usize;
    for (bytes, uniform) in chunks.iter().zip(&uniform) {
        let count = bytes.len() / width;
        let count_word = u32::try_from(count)
            .ok()
            .filter(|&count| count != newvolim_protocol::UNIFORM_CHUNK_MARKER)
            .ok_or("chunk word count exceeds u32")?;
        if let Some(value) = uniform {
            for word in [newvolim_protocol::UNIFORM_CHUNK_MARKER, count_word, *value] {
                out[at..at + 4].copy_from_slice(&word.to_le_bytes());
                at += 4;
            }
            continue;
        }
        out[at..at + 4].copy_from_slice(&count_word.to_le_bytes());
        at += 4;
        let target = &mut out[at..at + count * 4];
        match scalar {
            NativeChunkScalar::U8 => {
                for (word, &value) in target.chunks_exact_mut(4).zip(bytes.iter()) {
                    word[0] = value;
                }
            }
            NativeChunkScalar::U16 => {
                for (word, value) in target.chunks_exact_mut(4).zip(bytes.chunks_exact(2)) {
                    word[0] = value[0];
                    word[1] = value[1];
                }
            }
            NativeChunkScalar::U32 | NativeChunkScalar::F32 => target.copy_from_slice(bytes),
        }
        at += count * 4;
    }
    Ok(out)
}

fn layer_chunk_native_shared(
    session: &LocalSession,
    layer_id: u64,
    level: u32,
    source_index: u32,
    chunks_xyz: &[Xyz<u32>],
) -> Result<
    (
        crate::session::NativeChunkScalar,
        Vec<std::sync::Arc<Vec<u8>>>,
    ),
    String,
> {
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
    let regions = chunks_xyz
        .iter()
        .copied()
        .map(|chunk| RequestedPlaneRegion { chunk, crop: None })
        .collect::<Vec<_>>();
    layer_chunk_native_plane_inner(session, layer_id, level, source_index, &regions, frame, cut)
}

/// High-zoom variant of [`layer_chunk_native_plane`] which returns only fixed regions inside each
/// storage chunk. Decoding still uses the shared three-dimensional chunk cache, so transport
/// cropping neither adds disk reads nor changes scientific scalar values.
pub fn layer_chunk_native_plane_regions(
    session: &LocalSession,
    layer_id: u64,
    level: u32,
    source_index: u32,
    regions: &[SourcePlaneChunkRegion],
    frame: PlaneFrame,
    cut: u32,
) -> Result<(crate::session::NativeChunkScalar, Vec<Vec<u8>>), String> {
    let regions = regions
        .iter()
        .map(|region| RequestedPlaneRegion {
            chunk: region.chunk,
            crop: Some((region.offset_uv, region.extent_uv)),
        })
        .collect::<Vec<_>>();
    layer_chunk_native_plane_inner(session, layer_id, level, source_index, &regions, frame, cut)
}

#[derive(Clone, Copy)]
struct RequestedPlaneRegion {
    chunk: Xyz<u32>,
    crop: Option<([u32; 2], [u32; 2])>,
}

fn layer_chunk_native_plane_inner(
    session: &LocalSession,
    layer_id: u64,
    level: u32,
    source_index: u32,
    regions: &[RequestedPlaneRegion],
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
    let chunk_indices = regions
        .iter()
        .map(|region| {
            let chunk = region.chunk;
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
    crop_plane_regions(
        scalar,
        &chunks,
        regions,
        dimensions,
        chunk_shape,
        frame,
        cut,
    )
}

/// Native-width plane pixels of one dataset's source array, without a session or layer: the
/// content-addressed route's reader. Values are identical to [`layer_chunk_native_plane`] and
/// [`layer_chunk_native_plane_regions`] for a layer that reads the same array.
pub fn dataset_chunk_native_plane(
    content: &crate::session::DatasetLevelContent,
    pixels: &crate::session::DatasetPixels,
    source_index: u32,
    chunks_xyz: &[Xyz<u32>],
    regions: &[SourcePlaneChunkRegion],
    frame: PlaneFrame,
    cut: u32,
) -> Result<(crate::session::NativeChunkScalar, Vec<Vec<u8>>), String> {
    let regions = match (chunks_xyz.is_empty(), regions.is_empty()) {
        (false, true) => chunks_xyz
            .iter()
            .copied()
            .map(|chunk| RequestedPlaneRegion { chunk, crop: None })
            .collect::<Vec<_>>(),
        (true, false) => regions
            .iter()
            .map(|region| RequestedPlaneRegion {
                chunk: region.chunk,
                crop: Some((region.offset_uv, region.extent_uv)),
            })
            .collect(),
        _ => return Err("name exactly one of chunks or regions".into()),
    };
    let dimensions = Xyz(content.dimensions_xyz());
    let chunk_shape = Xyz(content.chunk_shape_xyz());
    if cut >= dimensions[frame.cut] {
        return Err(format!(
            "plane cut {cut} is outside source dimension {}",
            dimensions[frame.cut]
        ));
    }
    let coordinates = regions
        .iter()
        .map(|region| region.chunk.0.map(u64::from))
        .collect::<Vec<_>>();
    let (scalar, chunks) = content
        .native_chunks(pixels, source_index, &coordinates)
        .map_err(|error| error.to_string())?;
    crop_plane_regions(
        scalar,
        &chunks,
        &regions,
        dimensions,
        chunk_shape,
        frame,
        cut,
    )
}

/// Thick-slab plane pixels: the cut plane of each named chunk (or crop) reduced over
/// `slab.before` slices below and `slab.after` above the cut (clamped to the array). Named
/// chunks are the ones containing `cut`; their neighbours along the cut axis are read here.
/// The result has the plane reader's layout and scalar type; `Mean` rounds to nearest.
pub fn dataset_chunk_native_slab(
    content: &crate::session::DatasetLevelContent,
    pixels: &crate::session::DatasetPixels,
    source_index: u32,
    chunks_xyz: &[Xyz<u32>],
    regions: &[SourcePlaneChunkRegion],
    frame: PlaneFrame,
    cut: u32,
    slab: newvolim_protocol::SourceSlabRange,
) -> Result<(crate::session::NativeChunkScalar, Vec<Vec<u8>>), String> {
    use crate::session::NativeChunkScalar as S;
    let dimensions = Xyz(content.dimensions_xyz());
    let chunk_shape = Xyz(content.chunk_shape_xyz());
    if cut >= dimensions[frame.cut] {
        return Err(format!(
            "plane cut {cut} is outside source dimension {}",
            dimensions[frame.cut]
        ));
    }
    let first = cut.saturating_sub(slab.before);
    let last = cut
        .saturating_add(slab.after)
        .min(dimensions[frame.cut].saturating_sub(1));
    let depth = chunk_shape[frame.cut].max(1);
    let mut accumulator: Option<(S, Vec<Vec<f64>>)> = None;
    let mut count = 0_u32;
    for slice in first..=last {
        let moved_chunks = chunks_xyz
            .iter()
            .map(|chunk| {
                let mut chunk = *chunk;
                chunk[frame.cut] = slice / depth;
                chunk
            })
            .collect::<Vec<_>>();
        let moved_regions = regions
            .iter()
            .map(|region| {
                let mut region = *region;
                region.chunk[frame.cut] = slice / depth;
                region
            })
            .collect::<Vec<_>>();
        let (scalar, planes) = dataset_chunk_native_plane(
            content,
            pixels,
            source_index,
            &moved_chunks,
            &moved_regions,
            frame,
            slice,
        )?;
        let values = planes
            .iter()
            .map(|plane| decode_native_values(scalar, plane))
            .collect::<Vec<_>>();
        count += 1;
        match &mut accumulator {
            None => accumulator = Some((scalar, values)),
            Some((_, sums)) => {
                for (sum, plane) in sums.iter_mut().zip(values) {
                    for (acc, value) in sum.iter_mut().zip(plane) {
                        *acc = match slab.reduction {
                            newvolim_protocol::SlabReduction::Max => acc.max(value),
                            newvolim_protocol::SlabReduction::Min => acc.min(value),
                            newvolim_protocol::SlabReduction::Mean => *acc + value,
                        };
                    }
                }
            }
        }
    }
    let (scalar, planes) = accumulator.ok_or("slab has no slices")?;
    let mean = slab.reduction == newvolim_protocol::SlabReduction::Mean;
    let planes = planes
        .into_iter()
        .map(|plane| {
            let mut bytes = Vec::with_capacity(plane.len() * scalar.bytes());
            for value in plane {
                let value = if mean { value / f64::from(count) } else { value };
                match scalar {
                    S::U8 => bytes.push(value.round().clamp(0.0, 255.0) as u8),
                    S::U16 => bytes.extend_from_slice(
                        &(value.round().clamp(0.0, 65_535.0) as u16).to_le_bytes(),
                    ),
                    S::U32 => bytes.extend_from_slice(
                        &(value.round().clamp(0.0, u32::MAX as f64) as u32).to_le_bytes(),
                    ),
                    S::F32 => bytes.extend_from_slice(&(value as f32).to_le_bytes()),
                }
            }
            bytes
        })
        .collect();
    Ok((scalar, planes))
}

fn decode_native_values(scalar: crate::session::NativeChunkScalar, bytes: &[u8]) -> Vec<f64> {
    use crate::session::NativeChunkScalar as S;
    match scalar {
        S::U8 => bytes.iter().map(|&v| f64::from(v)).collect(),
        S::U16 => bytes
            .chunks_exact(2)
            .map(|v| f64::from(u16::from_le_bytes([v[0], v[1]])))
            .collect(),
        S::U32 => bytes
            .chunks_exact(4)
            .map(|v| f64::from(u32::from_le_bytes([v[0], v[1], v[2], v[3]])))
            .collect(),
        S::F32 => bytes
            .chunks_exact(4)
            .map(|v| f64::from(f32::from_le_bytes([v[0], v[1], v[2], v[3]])))
            .collect(),
    }
}

fn crop_plane_regions(
    scalar: crate::session::NativeChunkScalar,
    chunks: &[std::sync::Arc<Vec<u8>>],
    regions: &[RequestedPlaneRegion],
    dimensions: Xyz<u32>,
    chunk_shape: Xyz<u32>,
    frame: PlaneFrame,
    cut: u32,
) -> Result<(crate::session::NativeChunkScalar, Vec<Vec<u8>>), String> {
    if chunks.len() != regions.len() {
        return Err(format!(
            "read {} chunks for {} plane regions",
            chunks.len(),
            regions.len()
        ));
    }
    let width = scalar.bytes();
    let planes = regions
        .iter()
        .zip(chunks)
        .map(|(region, bytes)| {
            let chunk_xyz = region.chunk;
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
            let (offset, region_extent) = region.crop.unwrap_or((
                [0, 0],
                [extent[frame.horizontal], extent[frame.vertical]],
            ));
            if region_extent.contains(&0)
                || offset[0]
                    .checked_add(region_extent[0])
                    .is_none_or(|end| end > extent[frame.horizontal])
                || offset[1]
                    .checked_add(region_extent[1])
                    .is_none_or(|end| end > extent[frame.vertical])
            {
                return Err(format!(
                    "plane region {offset:?}+{region_extent:?} is outside chunk {chunk_xyz:?} extent {}x{}",
                    extent[frame.horizontal], extent[frame.vertical]
                ));
            }
            let local_cut = cut - origin[frame.cut];
            let mut output = Vec::with_capacity(
                region_extent[0] as usize * region_extent[1] as usize * width,
            );
            for v in offset[1]..offset[1] + region_extent[1] {
                for h in offset[0]..offset[0] + region_extent[0] {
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
