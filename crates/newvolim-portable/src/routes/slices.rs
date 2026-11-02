use super::{
    palace_scene_slice_rgba, plan_orthogonal_views_within_budget,
    portable_linear_premultiplied_to_srgb8, portable_orthogonal_view_plane, portable_scalar_type,
    portable_scalar_value, render_orthogonal_view_plane, LayerRenderLimits, LineProfile,
    LocalLayerRenderRequest, LocalSession, OrthogonalPlane, PortableOrthogonalSlices,
    PortableOrthogonalViewSlices, PortableXyCrop, ProfileChannel, ProfileSample,
};

pub fn portable_orthogonal_slices(
    session: &LocalSession,
    crosshair_xyz: Option<[u32; 3]>,
) -> Result<PortableOrthogonalSlices, String> {
    portable_orthogonal_slices_for_view(session, crosshair_xyz, None)
}

/// Select a pyramid level for the displayed 2D pane. `view` is the physical pane extent, its
/// zoom, and the cut axis (2=XY, 1=XZ, 0=YZ). The coarsest admitted level that still supplies at
/// least one source pixel per screen pixel is used; when no admitted level reaches that density,
/// the finest admitted level is used.
pub fn portable_orthogonal_slices_for_view(
    session: &LocalSession,
    crosshair_xyz: Option<[u32; 3]>,
    view: Option<([u32; 2], f32, u32)>,
) -> Result<PortableOrthogonalSlices, String> {
    let limits = LayerRenderLimits::new(4, 4);
    let budget_words = u64::from(newvolim_render::PortablePageSubmission::PAGE_COUNT)
        * newvolim_render::PortablePageSubmission::PAGE_BYTES
        / 4;
    let spatial_shape = |request: &LocalLayerRenderRequest| -> Result<[u64; 3], String> {
        let source = &request.source;
        Ok(std::array::from_fn(|axis| source.spatial_shape(axis)))
    };
    let base = session
        .local_layer_render_requests(limits)
        .map_err(|error| error.to_string())?
        .into_iter()
        .next()
        .ok_or_else(|| "no image layer to slice".to_owned())?;
    let shape0 = spatial_shape(&base)?;
    let voxel_shape_xyz: [u32; 3] =
        std::array::from_fn(|axis| u32::try_from(shape0[axis]).unwrap_or(u32::MAX));
    let channel_count = base.layer.channels.len().max(1) as u64;
    let meets_view = |shape: [u64; 3]| {
        let Some(([pane_width, pane_height], zoom, axis)) = view else {
            return false;
        };
        let plane = |shape: [u64; 3]| match axis {
            0 => [shape[1], shape[2]],
            1 => [shape[0], shape[2]],
            _ => [shape[0], shape[1]],
        };
        let base = plane(shape0);
        let candidate = plane(shape);
        let fit = (pane_width as f64 / base[0].max(1) as f64)
            .min(pane_height as f64 / base[1].max(1) as f64);
        let zoom = f64::from(zoom.max(0.01));
        candidate[0] as f64 >= base[0] as f64 * fit * zoom
            && candidate[1] as f64 >= base[1] as f64 * fit * zoom
    };
    // Without a view target retain the original command/API behavior: choose the finest level
    // that fits both the source pages and the GPU slice page. Interactive 2D views are composed
    // on the CPU and may produce a larger image, still from at most four bounded source pages.
    let mut chosen = None;
    for level in 0.. {
        let Ok(requests) = session.local_layer_render_requests_at_level(limits, level) else {
            break;
        };
        let Some(request) = requests.into_iter().next() else {
            break;
        };
        let shape = spatial_shape(&request)?;
        let words = shape.iter().product::<u64>().saturating_mul(channel_count);
        let largest_plane_words = [
            shape[0].saturating_mul(shape[1]),
            shape[0].saturating_mul(shape[2]),
            shape[1].saturating_mul(shape[2]),
        ]
        .into_iter()
        .max()
        .unwrap_or(0);
        if words > budget_words {
            continue;
        }
        if view.is_none() {
            if largest_plane_words <= palace_core::gpu::PortableTensorPage::MAX_WORDS as u64 {
                chosen = Some((level, request, shape));
                break;
            }
        } else if chosen.is_none() || meets_view(shape) {
            chosen = Some((level, request, shape));
        }
    }
    let (level, request, shape) = chosen.ok_or_else(|| {
        "no pyramid level of the base layer fits the portable page budget".to_owned()
    })?;
    let chunk_shape: [u64; 3] =
        std::array::from_fn(|axis| request.source.spatial_chunk_shape(axis).max(1));
    let counts: [u64; 3] = std::array::from_fn(|axis| shape[axis].div_ceil(chunk_shape[axis]));
    let mut chunks = Vec::with_capacity((counts[0] * counts[1] * counts[2]) as usize);
    for z in 0..counts[2] {
        for y in 0..counts[1] {
            for x in 0..counts[0] {
                chunks.push([x, y, z]);
            }
        }
    }
    let layer_id = request.layer.layer_id;
    let plans = session
        .local_layer_chunk_plan_for_chunks_at_level(
            limits,
            level,
            &chunks,
            chunks.len().max(1) * 64,
        )
        .map_err(|error| error.to_string())?
        .into_iter()
        .filter(|plan| plan.request.layer.layer_id == layer_id)
        .collect::<Vec<_>>();
    let loaded = session
        .read_local_layer_chunks(&plans, 64 * 1024 * 1024, 256 * 1024 * 1024)
        .map_err(|error| error.to_string())?;
    let (descriptors, _) = session
        .native_layer_admission(limits)
        .map_err(|error| error.to_string())?;
    let descriptors = descriptors
        .into_iter()
        .filter(|descriptor| descriptor.layer_id == layer_id)
        .collect::<Vec<_>>();
    let scene = session
        .native_portable_scene_page_admission(descriptors, &plans, &loaded)
        .map_err(|error| error.to_string())?;
    let first = scene
        .layers
        .first()
        .ok_or_else(|| "portable orthogonal scene has no layers".to_owned())?;
    let requested = crosshair_xyz.unwrap_or(std::array::from_fn(|axis| voxel_shape_xyz[axis] / 2));
    let crosshair_xyz: [u32; 3] =
        std::array::from_fn(|axis| requested[axis].min(voxel_shape_xyz[axis].saturating_sub(1)));
    // Level-zero voxel to this level's voxel: the same fraction along the axis.
    let local: [u32; 3] = std::array::from_fn(|axis| {
        let at = u64::from(crosshair_xyz[axis]) * shape[axis] / shape0[axis].max(1);
        u32::try_from(at)
            .unwrap_or(u32::MAX)
            .min(first.dimensions_xyz[axis].saturating_sub(1))
    });
    let xy = palace_scene_slice_rgba(&scene, 2, local[2])?;
    let xz = palace_scene_slice_rgba(&scene, 1, local[1])?;
    let yz = palace_scene_slice_rgba(&scene, 0, local[0])?;
    Ok(PortableOrthogonalSlices {
        planes: [xy, xz, yz],
        level,
        voxel_shape_xyz,
        crosshair_xyz,
    })
}

/// [`portable_orthogonal_slices`] encoded as three PNGs, in XY, XZ, YZ order.
pub fn portable_orthogonal_slice_pngs(
    session: &LocalSession,
    crosshair_xyz: Option<[u32; 3]>,
) -> Result<([Vec<u8>; 3], PortableOrthogonalSlices), String> {
    let slices = portable_orthogonal_slices(session, crosshair_xyz)?;
    let encode = |plane: &(u32, u32, Vec<u8>)| -> Result<Vec<u8>, String> {
        let frame = palace_png::RgbaFrame::new(plane.0, plane.1, plane.2.clone())
            .map_err(|error| error.to_string())?;
        Ok(palace_png::encode_rgba(&frame))
    };
    let pngs = [
        encode(&slices.planes[0])?,
        encode(&slices.planes[1])?,
        encode(&slices.planes[2])?,
    ];
    Ok((pngs, slices))
}

/// Sample raw channel values along an XY line while reading only the chunks crossed by it.
/// The endpoints and Z coordinate use level-zero voxel coordinates; `level` selects the pyramid
/// that supplies the samples, normally the level currently displayed by the browser.
pub fn portable_plane_line_profile(
    session: &LocalSession,
    plane: OrthogonalPlane,
    level: u32,
    from: [f64; 2],
    to: [f64; 2],
    cut: f64,
    channels: &[usize],
    maximum_samples: usize,
) -> Result<LineProfile, String> {
    if from
        .iter()
        .chain(&to)
        .chain(std::iter::once(&cut))
        .any(|value| !value.is_finite())
    {
        return Err("profile coordinates must be finite".into());
    }
    if channels.is_empty() {
        return Err("profile needs at least one channel".into());
    }
    if maximum_samples < 2 {
        return Err("profile sample limit must be at least two".into());
    }
    let limits = LayerRenderLimits::new(4, 4);
    let request = session
        .local_layer_render_requests_at_level(limits, level)
        .map_err(|error| error.to_string())?
        .into_iter()
        .next()
        .ok_or_else(|| "no image layer to sample".to_owned())?;
    let scalar_type =
        portable_scalar_type(&request.source.dtype).map_err(|error| error.to_string())?;
    let shape: [u64; 3] = std::array::from_fn(|axis| request.source.spatial_shape(axis).max(1));
    let shape0: [u64; 3] = session
        .local_layer_render_requests_at_level(limits, 0)
        .map_err(|error| error.to_string())?
        .into_iter()
        .next()
        .map(|request| std::array::from_fn(|axis| request.source.spatial_shape(axis).max(1)))
        .ok_or_else(|| "no level-zero image layer to sample".to_owned())?;
    let frame = plane.frame();
    let (h_axis, v_axis, cut_axis) = frame.axis_indices();
    let source_point = |point: [f64; 2]| {
        [
            (point[0] * shape[h_axis] as f64 / shape0[h_axis] as f64)
                .clamp(0.0, shape[h_axis].saturating_sub(1) as f64),
            (point[1] * shape[v_axis] as f64 / shape0[v_axis] as f64)
                .clamp(0.0, shape[v_axis].saturating_sub(1) as f64),
        ]
    };
    let source_from = source_point(from);
    let source_to = source_point(to);
    let source_length = (source_to[0] - source_from[0]).hypot(source_to[1] - source_from[1]);
    let count = ((source_length.ceil() as usize).saturating_add(1)).clamp(2, maximum_samples);
    let source_cut = (cut * shape[cut_axis] as f64 / shape0[cut_axis] as f64)
        .floor()
        .clamp(0.0, shape[cut_axis].saturating_sub(1) as f64) as u64;
    let coordinates = (0..count)
        .map(|sample| {
            let t = sample as f64 / (count - 1) as f64;
            frame.plane_to_xyz(
                [
                    (source_from[0] + (source_to[0] - source_from[0]) * t).round() as u64,
                    (source_from[1] + (source_to[1] - source_from[1]) * t).round() as u64,
                ],
                source_cut,
            )
        })
        .collect::<Vec<_>>();
    let chunk_shape: [u64; 3] =
        std::array::from_fn(|axis| request.source.spatial_chunk_shape(axis).max(1));
    let chunk_counts: [u64; 3] =
        std::array::from_fn(|axis| shape[axis].div_ceil(chunk_shape[axis]));
    let chunk_index = |coordinate: [u64; 3]| {
        let chunk: [u64; 3] = std::array::from_fn(|axis| coordinate[axis] / chunk_shape[axis]);
        u32::try_from(chunk[0] + chunk_counts[0] * (chunk[1] + chunk_counts[1] * chunk[2]))
            .map_err(|_| "profile chunk index exceeds u32".to_owned())
    };
    let mut indices = coordinates
        .iter()
        .copied()
        .map(chunk_index)
        .collect::<Result<Vec<_>, _>>()?;
    indices.sort_unstable();
    indices.dedup();
    let line_length = (to[0] - from[0]).hypot(to[1] - from[1]);
    let from_xyz = frame.plane_to_xyz(from, cut);
    let to_xyz = frame.plane_to_xyz(to, cut);
    let physical_length = session
        .voxel_point_physical_f64(from_xyz)
        .and_then(|start| {
            session.voxel_point_physical_f64(to_xyz).map(|end| {
                end.iter()
                    .zip(start)
                    .map(|(end, start)| (end - start).powi(2))
                    .sum::<f64>()
                    .sqrt()
            })
        })
        .ok()
        .filter(|length| length.is_finite());
    let physical_unit = session
        .portable_layer_plane_unit(request.layer.layer_id, h_axis, v_axis)
        .ok()
        .flatten();
    let samples = (0..count)
        .map(|sample| {
            let t = sample as f64 / (count - 1) as f64;
            let uv = [
                (from[0] + (to[0] - from[0]) * t) as f32,
                (from[1] + (to[1] - from[1]) * t) as f32,
            ];
            ProfileSample {
                distance: (line_length * t) as f32,
                x: uv[0],
                y: uv[1],
                xyz: frame.plane_to_xyz(uv, cut as f32),
            }
        })
        .collect::<Vec<_>>();
    let channels = channels
        .iter()
        .map(|&channel| {
            if !request
                .layer
                .channels
                .iter()
                .any(|item| item.source_index as usize == channel)
            {
                return Err(format!("profile channel {channel} is outside the image"));
            }
            let source_channel = u32::try_from(channel)
                .map_err(|_| format!("profile channel {channel} exceeds u32"))?;
            let words = session
                .layer_chunk_words_cached(
                    limits,
                    request.layer.layer_id,
                    level,
                    source_channel,
                    &indices,
                )
                .map_err(|error| error.to_string())?;
            let values = coordinates
                .iter()
                .copied()
                .map(|coordinate| {
                    let chunk: [u64; 3] =
                        std::array::from_fn(|axis| coordinate[axis] / chunk_shape[axis]);
                    let index = chunk_index(coordinate)?;
                    let position = indices
                        .binary_search(&index)
                        .expect("profile planned every sampled chunk");
                    let local: [u64; 3] = std::array::from_fn(|axis| {
                        coordinate[axis] - chunk[axis] * chunk_shape[axis]
                    });
                    let logical: [u64; 3] = std::array::from_fn(|axis| {
                        (shape[axis] - chunk[axis] * chunk_shape[axis]).min(chunk_shape[axis])
                    });
                    let offset =
                        (local[0] + logical[0] * (local[1] + logical[1] * local[2])) as usize;
                    Ok(portable_scalar_value(scalar_type, words[position][offset]))
                })
                .collect::<Result<Vec<_>, String>>()?;
            Ok(ProfileChannel {
                index: channel,
                values,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(LineProfile {
        level,
        plane,
        cut: cut.clamp(0.0, shape0[cut_axis].saturating_sub(1) as f64) as u32,
        z: from_xyz[2].clamp(0.0, shape0[2].saturating_sub(1) as f64) as u32,
        pixel_length: line_length,
        physical_length,
        physical_unit,
        samples,
        channels,
    })
}

/// Compatibility wrapper for callers that have not migrated from the XY-only API.
pub fn portable_xy_line_profile(
    session: &LocalSession,
    level: u32,
    from: [f64; 2],
    to: [f64; 2],
    z: f64,
    channels: &[usize],
    maximum_samples: usize,
) -> Result<LineProfile, String> {
    portable_plane_line_profile(
        session,
        OrthogonalPlane::Xy,
        level,
        from,
        to,
        z,
        channels,
        maximum_samples,
    )
}

pub fn portable_pyramid_shapes_xyz(session: &LocalSession) -> Result<Vec<[u32; 3]>, String> {
    let primary = session
        .layer_channels()
        .into_iter()
        .find(|l| l.instance_id == "primary")
        .ok_or("image stack has no primary reference")?;
    let (levels, _) = session
        .layer_storage(newvolim_scene::LayerId(primary.layer_id))
        .map_err(|e| e.to_string())?;
    levels
        .into_iter()
        .map(|l| {
            l.shape_xyz
                .map(u32::try_from)
                .into_iter()
                .collect::<Result<Vec<_>, _>>()
                .map(|s| [s[0], s[1], s[2]])
                .map_err(|_| "reference pyramid shape exceeds u32".into())
        })
        .collect()
}

/// One native-resolution, source-aligned tile for an orthogonal browser cache. `cut` is expressed
/// in level-zero voxels so a pyramid change does not move the selected slice.
pub fn portable_plane_tile_png(
    session: &LocalSession,
    plane: OrthogonalPlane,
    level: u32,
    cut: u32,
    tile_u: u32,
    tile_v: u32,
    tile_edge: u32,
    window_overrides: &[(usize, [f64; 2])],
) -> Result<(Vec<u8>, [u32; 2]), String> {
    if crate::comparison_slice::needs_common_frame(session) {
        return crate::comparison_slice::tile(
            session,
            plane,
            level,
            cut,
            tile_u,
            tile_v,
            tile_edge,
            window_overrides,
        );
    }
    let limits = LayerRenderLimits::new(4, 4);
    let request = session
        .local_layer_render_requests_at_level(limits, level)
        .map_err(|error| error.to_string())?
        .into_iter()
        .next()
        .ok_or_else(|| "no image layer to tile".to_owned())?;
    let scalar_type =
        portable_scalar_type(&request.source.dtype).map_err(|error| error.to_string())?;
    let shape: [u64; 3] = std::array::from_fn(|axis| request.source.spatial_shape(axis));
    let shape0: [u64; 3] = session
        .local_layer_render_requests_at_level(limits, 0)
        .map_err(|error| error.to_string())?
        .into_iter()
        .find(|base| base.layer.layer_id == request.layer.layer_id)
        .map(|base| std::array::from_fn(|axis| base.source.spatial_shape(axis)))
        .ok_or_else(|| "image layer has no level-zero source".to_owned())?;
    let frame = plane.frame();
    let (h_axis, v_axis, cut_axis) = frame.axis_indices();
    let origin = [
        u64::from(tile_u) * u64::from(tile_edge),
        u64::from(tile_v) * u64::from(tile_edge),
    ];
    if origin[0] >= shape[h_axis] || origin[1] >= shape[v_axis] {
        return Err(format!(
            "{} tile is outside the pyramid level",
            plane.label()
        ));
    }
    let extent = [
        u32::try_from((shape[h_axis] - origin[0]).min(u64::from(tile_edge))).unwrap(),
        u32::try_from((shape[v_axis] - origin[1]).min(u64::from(tile_edge))).unwrap(),
    ];
    let chunk_shape: [u64; 3] =
        std::array::from_fn(|axis| request.source.spatial_chunk_shape(axis).max(1));
    let counts: [u64; 3] = std::array::from_fn(|axis| shape[axis].div_ceil(chunk_shape[axis]));
    let chunk_min = [
        origin[0] / chunk_shape[h_axis],
        origin[1] / chunk_shape[v_axis],
    ];
    let chunk_max = [
        (origin[0] + u64::from(extent[0]) - 1) / chunk_shape[h_axis],
        (origin[1] + u64::from(extent[1]) - 1) / chunk_shape[v_axis],
    ];
    let source_cut = (u64::from(cut) * shape[cut_axis] / shape0[cut_axis].max(1))
        .min(shape[cut_axis].saturating_sub(1));
    let cut_chunk = source_cut / chunk_shape[cut_axis];
    let mut indices = Vec::new();
    for v in chunk_min[1]..=chunk_max[1] {
        for u in chunk_min[0]..=chunk_max[0] {
            let chunk = frame.plane_to_xyz([u, v], cut_chunk);
            indices.push(
                u32::try_from(chunk[0] + counts[0] * (chunk[1] + counts[1] * chunk[2]))
                    .map_err(|_| "orthogonal tile chunk index exceeds u32")?,
            );
        }
    }
    indices.sort_unstable();
    indices.dedup();
    let words = request
        .layer
        .channels
        .iter()
        .map(|channel| {
            session
                .layer_chunk_words_cached(
                    limits,
                    request.layer.layer_id,
                    level,
                    channel.source_index,
                    &indices,
                )
                .map_err(|error| error.to_string())
        })
        .collect::<Result<Vec<_>, _>>()?;
    let transfers = request
        .layer
        .channels
        .iter()
        .map(|channel| {
            let mut transfer = newvolim_render::PortableChannelTransfer::from(channel);
            if let Some((_, [start, end])) = window_overrides
                .iter()
                .find(|(source_index, _)| *source_index == channel.source_index as usize)
            {
                if !start.is_finite() || !end.is_finite() || start >= end {
                    return Err(format!(
                        "invalid 2D window {start}..{end} for channel {}",
                        channel.source_index
                    ));
                }
                transfer.window_start = *start;
                transfer.window_end = *end;
            }
            Ok(transfer)
        })
        .collect::<Result<Vec<_>, String>>()?;
    let pixel_count = usize::try_from(u64::from(extent[0]) * u64::from(extent[1])).unwrap();
    let mut rgba = Vec::with_capacity(pixel_count * 4);
    // Reuse one sample array for the complete tile. Allocating a Vec for every pixel made a
    // 512×512 two-channel tile perform more than 262,000 heap allocations after its chunks were
    // already cached, which dominated interactive plane changes.
    let mut samples = vec![0.0; words.len()];
    for pixel in 0..pixel_count {
        let coordinate = frame.plane_to_xyz(
            [
                origin[0] + pixel as u64 % u64::from(extent[0]),
                origin[1] + pixel as u64 / u64::from(extent[0]),
            ],
            source_cut,
        );
        let chunk: [u64; 3] = std::array::from_fn(|axis| coordinate[axis] / chunk_shape[axis]);
        let index = (chunk[0] + counts[0] * (chunk[1] + counts[1] * chunk[2])) as u32;
        let position = indices
            .binary_search(&index)
            .expect("tile planned its pixel chunk");
        let local: [u64; 3] =
            std::array::from_fn(|axis| coordinate[axis] - chunk[axis] * chunk_shape[axis]);
        let logical: [u64; 3] = std::array::from_fn(|axis| {
            (shape[axis] - chunk[axis] * chunk_shape[axis]).min(chunk_shape[axis])
        });
        let offset = (local[0] + logical[0] * (local[1] + logical[1] * local[2])) as usize;
        for (sample, channel) in samples.iter_mut().zip(&words) {
            *sample = f64::from(portable_scalar_value(
                scalar_type,
                channel[position][offset],
            ));
        }
        let linear = newvolim_render::composite_portable_scene_samples(&[(&transfers, &samples)])
            .expect("orthogonal tile channel samples match transfers");
        rgba.extend_from_slice(&portable_linear_premultiplied_to_srgb8(linear));
    }
    let frame = palace_png::RgbaFrame::new(extent[0], extent[1], rgba)
        .map_err(|error| error.to_string())?;
    Ok((palace_png::encode_rgba(&frame), extent))
}

/// Compatibility wrapper for the former two-dimensional XY tile route.
pub fn portable_xy_tile_png(
    session: &LocalSession,
    level: u32,
    tile_x: u32,
    tile_y: u32,
    tile_edge: u32,
    window_overrides: &[(usize, [f64; 2])],
) -> Result<(Vec<u8>, [u32; 2]), String> {
    portable_plane_tile_png(
        session,
        OrthogonalPlane::Xy,
        level,
        0,
        tile_x,
        tile_y,
        tile_edge,
        window_overrides,
    )
}

/// Composite straight-alpha sRGB pixels over black for models that accept opaque RGB input.
/// Slice rendering stores channel intensity partly in alpha (for example, a white grayscale
/// channel is `[255, 255, 255, intensity]`), so simply dropping alpha destroys the image.
pub fn rgba_over_black_rgb(rgba: &[u8]) -> Vec<u8> {
    rgba.chunks_exact(4)
        .flat_map(|pixel| {
            let alpha = u16::from(pixel[3]);
            [
                ((u16::from(pixel[0]) * alpha + 127) / 255) as u8,
                ((u16::from(pixel[1]) * alpha + 127) / 255) as u8,
                ((u16::from(pixel[2]) * alpha + 127) / 255) as u8,
            ]
        })
        .collect()
}

pub fn portable_xy_crop_rgba(
    session: &LocalSession,
    z: u32,
    bounds: [f64; 4],
    maximum_side: u32,
) -> Result<PortableXyCrop, String> {
    portable_plane_crop_rgba(session, 2, z, bounds, maximum_side)
}

/// A bounded crop of any orthogonal plane. `cut_axis` is an XYZ axis; bounds use the plane's
/// horizontal and vertical level-zero axes (XY, XZ, or YZ respectively).
pub fn portable_plane_crop_rgba(
    session: &LocalSession,
    cut_axis: usize,
    cut_index: u32,
    bounds: [f64; 4],
    maximum_side: u32,
) -> Result<PortableXyCrop, String> {
    let (h_axis, v_axis, plane_index) = match cut_axis {
        2 => (0, 1, 0),
        1 => (0, 2, 1),
        0 => (1, 2, 2),
        _ => return Err("orthogonal crop cut axis is outside XYZ".into()),
    };
    let limits = LayerRenderLimits::new(4, 4);
    let base = session
        .local_layer_render_requests(limits)
        .map_err(|error| error.to_string())?
        .into_iter()
        .next()
        .ok_or_else(|| "no image layer to crop".to_owned())?;
    let shape0: [u64; 3] = std::array::from_fn(|axis| base.source.spatial_shape(axis));
    let voxel_shape_xyz = shape0.map(|extent| u32::try_from(extent).unwrap_or(u32::MAX));
    let x0 = bounds[0].min(bounds[2]).clamp(0.0, shape0[h_axis] as f64);
    let y0 = bounds[1].min(bounds[3]).clamp(0.0, shape0[v_axis] as f64);
    let x1 = bounds[0].max(bounds[2]).clamp(0.0, shape0[h_axis] as f64);
    let y1 = bounds[1].max(bounds[3]).clamp(0.0, shape0[v_axis] as f64);
    let extent_xy = [(x1 - x0).max(1.0), (y1 - y0).max(1.0)];
    let output_scale = (maximum_side.max(1) as f64 / extent_xy[0].max(extent_xy[1])).min(1.0);
    let pane_size = [
        (extent_xy[0] * output_scale).round().max(1.0) as u32,
        (extent_xy[1] * output_scale).round().max(1.0) as u32,
    ];
    let fit = (pane_size[0] as f64 / shape0[h_axis].max(1) as f64)
        .min(pane_size[1] as f64 / shape0[v_axis].max(1) as f64);
    let zoom = (pane_size[0] as f64 / extent_xy[0] / fit).max(0.01);
    let mut focus = [0.0; 3];
    focus[h_axis] = (x0 + x1) * 0.5;
    focus[v_axis] = (y0 + y1) * 0.5;
    focus[cut_axis] = cut_index as f64;
    let mut crosshair = std::array::from_fn(|axis| focus[axis].round() as u32);
    crosshair[cut_axis] = cut_index.min(voxel_shape_xyz[cut_axis].saturating_sub(1));
    let ((width, height, rgba), level) = portable_orthogonal_view_plane(
        session,
        &base,
        shape0,
        crosshair,
        focus,
        pane_size,
        zoom,
        plane_index,
    )?;
    Ok(PortableXyCrop {
        width,
        height,
        rgba,
        level,
        origin_xy: [x0, y0],
        extent_xy,
        voxel_shape_xyz,
        z: crosshair[cut_axis],
    })
}

/// View-aware counterpart used by the socket 2D viewer. Each plane independently chooses a
/// level from its own zoom and renders exactly the pixels visible in the pane.
pub fn portable_orthogonal_slice_pngs_for_view(
    session: &LocalSession,
    crosshair_xyz: Option<[u32; 3]>,
    pane_size: [u32; 2],
    zooms: [f64; 3],
    focus_normalized_xyz: Option<[f32; 3]>,
) -> Result<([Vec<u8>; 3], PortableOrthogonalViewSlices), String> {
    if !session.has_visible_image_layer() {
        return hidden_orthogonal_slices(session, crosshair_xyz, pane_size);
    }
    if crate::comparison_slice::needs_common_frame(session) {
        let shape = session
            .summary()
            .voxel_shape_xyz
            .ok_or("reference image has no shape")?
            .map(|n| u32::try_from(n).unwrap_or(u32::MAX));
        let crosshair = crosshair_xyz.unwrap_or(shape.map(|n| n / 2)).map(|n| n);
        let crosshair = std::array::from_fn(|d| crosshair[d].min(shape[d].saturating_sub(1)));
        let focus = focus_normalized_xyz
            .map(|p| std::array::from_fn(|d| f64::from(p[d]) * f64::from(shape[d])))
            .unwrap_or(crosshair.map(|n| f64::from(n) + 0.5));
        let definitions = [
            (OrthogonalPlane::Xy, 2),
            (OrthogonalPlane::Xz, 1),
            (OrthogonalPlane::Yz, 0),
        ];
        let mut rendered = Vec::new();
        for (i, (plane, axis)) in definitions.into_iter().enumerate() {
            rendered.push(crate::comparison_slice::viewport(
                session,
                plane,
                crosshair[axis],
                focus,
                pane_size,
                zooms[i],
            )?);
        }
        let planes: [(u32, u32, Vec<u8>); 3] =
            rendered.try_into().map_err(|_| "comparison plane count")?;
        let pngs = planes
            .iter()
            .map(|p| {
                palace_png::RgbaFrame::new(p.0, p.1, p.2.clone())
                    .map(|image| palace_png::encode_rgba(&image))
                    .map_err(|e| e.to_string())
            })
            .collect::<Result<Vec<_>, _>>()?
            .try_into()
            .map_err(|_| "comparison plane count")?;
        return Ok((
            pngs,
            PortableOrthogonalViewSlices {
                planes,
                levels: [0; 3],
                voxel_shape_xyz: shape,
                crosshair_xyz: crosshair,
                pyramid_shapes_xyz: portable_pyramid_shapes_xyz(session)?,
            },
        ));
    }
    let limits = LayerRenderLimits::new(4, 4);
    let base = session
        .local_layer_render_requests(limits)
        .map_err(|error| error.to_string())?
        .into_iter()
        .next()
        .ok_or_else(|| "no image layer to slice".to_owned())?;
    let shape0: [u64; 3] = std::array::from_fn(|axis| base.source.spatial_shape(axis));
    let voxel_shape_xyz: [u32; 3] =
        std::array::from_fn(|axis| u32::try_from(shape0[axis]).unwrap_or(u32::MAX));
    let requested = crosshair_xyz.unwrap_or(std::array::from_fn(|axis| voxel_shape_xyz[axis] / 2));
    let crosshair_xyz: [u32; 3] =
        std::array::from_fn(|axis| requested[axis].min(voxel_shape_xyz[axis].saturating_sub(1)));
    let focus_xyz: [f64; 3] = focus_normalized_xyz
        .map(|focus| std::array::from_fn(|axis| f64::from(focus[axis]) * shape0[axis] as f64))
        .unwrap_or_else(|| crosshair_xyz.map(|value| value as f64 + 0.5));
    let plans = plan_orthogonal_views_within_budget(
        session,
        &base,
        shape0,
        crosshair_xyz,
        focus_xyz,
        pane_size,
        &[(0, zooms[0]), (1, zooms[1]), (2, zooms[2])],
    )?;
    let rendered = plans
        .iter()
        .map(|plan| render_orthogonal_view_plane(session, plan))
        .collect::<Result<Vec<_>, _>>()?;
    let levels: [u32; 3] = std::array::from_fn(|plane| rendered[plane].1);
    let planes: [(u32, u32, Vec<u8>); 3] = std::array::from_fn(|plane| rendered[plane].0.clone());
    let encode = |plane: &(u32, u32, Vec<u8>)| -> Result<Vec<u8>, String> {
        let frame = palace_png::RgbaFrame::new(plane.0, plane.1, plane.2.clone())
            .map_err(|error| error.to_string())?;
        Ok(palace_png::encode_rgba(&frame))
    };
    let pngs = [
        encode(&planes[0])?,
        encode(&planes[1])?,
        encode(&planes[2])?,
    ];
    let slices = PortableOrthogonalViewSlices {
        planes,
        levels,
        voxel_shape_xyz,
        crosshair_xyz,
        pyramid_shapes_xyz: portable_pyramid_shapes_xyz(session)?,
    };
    Ok((pngs, slices))
}

/// The orthogonal reply with every image layer hidden: the same geometry (level-zero shape,
/// clamped crosshair, pyramid shapes of the dataset) and transparent pane-sized slices, so the
/// panes keep their placement and draw overlays on the background alone. Nothing is read.
fn hidden_orthogonal_slices(
    session: &LocalSession,
    crosshair_xyz: Option<[u32; 3]>,
    pane_size: [u32; 2],
) -> Result<([Vec<u8>; 3], PortableOrthogonalViewSlices), String> {
    let shape0 = session
        .summary()
        .voxel_shape_xyz
        .ok_or("no image layer to slice")?;
    let voxel_shape_xyz: [u32; 3] =
        std::array::from_fn(|axis| u32::try_from(shape0[axis]).unwrap_or(u32::MAX));
    let requested = crosshair_xyz.unwrap_or(std::array::from_fn(|axis| voxel_shape_xyz[axis] / 2));
    let crosshair_xyz: [u32; 3] =
        std::array::from_fn(|axis| requested[axis].min(voxel_shape_xyz[axis].saturating_sub(1)));
    let pyramid_shapes_xyz = session
        .layer_channels()
        .first()
        .and_then(|layer| {
            session
                .layer_storage(newvolim_scene::LayerId(layer.layer_id))
                .ok()
        })
        .map(|(levels, _)| {
            levels
                .iter()
                .map(|level| {
                    level
                        .shape_xyz
                        .map(|value| u32::try_from(value).unwrap_or(u32::MAX))
                })
                .collect()
        })
        .unwrap_or_else(|| vec![voxel_shape_xyz]);
    let [width, height] = pane_size.map(|value| value.max(1));
    let blank = vec![0_u8; width as usize * height as usize * 4];
    let frame = palace_png::RgbaFrame::new(width, height, blank.clone())
        .map_err(|error| error.to_string())?;
    let png = palace_png::encode_rgba(&frame);
    Ok((
        [png.clone(), png.clone(), png],
        PortableOrthogonalViewSlices {
            planes: std::array::from_fn(|_| (width, height, blank.clone())),
            levels: [0; 3],
            voxel_shape_xyz,
            crosshair_xyz,
            pyramid_shapes_xyz,
        },
    ))
}
