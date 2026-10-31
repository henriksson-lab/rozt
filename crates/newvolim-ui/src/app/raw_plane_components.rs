// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use super::*;

/// One slice pane as a 2-D camera: the slice image is placed so the session's focus sits at
/// the pane's centre at the pane's zoom; drag pans (moving the focus, hence the other panes'
/// cuts). Wheel zoom defaults to that shared centre and can optionally anchor at the pointer.
/// The crosshair is implicit — the centre — and not drawn.
pub(super) fn annotation_geometry(
    tool: AnnotationTool,
    points: &[[f64; 2]],
) -> Option<(Geometry, bool)> {
    let first = *points.first()?;
    let last = *points.last()?;
    match tool {
        AnnotationTool::Point => Some((Geometry::Point(first), false)),
        AnnotationTool::Rectangle => {
            Some((Geometry::rect(first[0], first[1], last[0], last[1]), false))
        }
        AnnotationTool::Ellipse => {
            let (cx, cy) = ((first[0] + last[0]) * 0.5, (first[1] + last[1]) * 0.5);
            let (rx, ry) = (
                (first[0] - last[0]).abs() * 0.5,
                (first[1] - last[1]).abs() * 0.5,
            );
            if rx < 0.01 || ry < 0.01 {
                return None;
            }
            let mut ring = (0..48)
                .map(|step| {
                    let a = std::f64::consts::TAU * step as f64 / 48.0;
                    [cx + rx * a.cos(), cy + ry * a.sin()]
                })
                .collect::<Vec<_>>();
            ring.push(ring[0]);
            Some((Geometry::Polygon(vec![ring]), true))
        }
        AnnotationTool::Polygon | AnnotationTool::FreehandRegion => {
            let mut ring = simplify_annotation_points(points);
            if ring.len() < 3 {
                return None;
            }
            if ring.first() != ring.last() {
                ring.push(ring[0]);
            }
            Some((Geometry::Polygon(vec![ring]), false))
        }
        AnnotationTool::Polyline | AnnotationTool::FreehandLine => {
            let path = simplify_annotation_points(points);
            (path.len() >= 2).then_some((Geometry::LineString(path), false))
        }
        AnnotationTool::Pan
        | AnnotationTool::Select
        | AnnotationTool::Profile
        | AnnotationTool::SamArea
        | AnnotationTool::SamPositive
        | AnnotationTool::SamNegative
        | AnnotationTool::SamBox
        | AnnotationTool::SamPolygon
        | AnnotationTool::SamBrushAdd
        | AnnotationTool::SamBrushSubtract
        | AnnotationTool::SamBrushErase
        | AnnotationTool::SamCorrectionAdd
        | AnnotationTool::SamCorrectionRemove
        | AnnotationTool::SamCorrectionPick
        | AnnotationTool::LandmarkPlace
        | AnnotationTool::LandmarkSelect
        | AnnotationTool::LandmarkRelocate => None,
    }
}

fn simplify_annotation_points(points: &[[f64; 2]]) -> Vec<[f64; 2]> {
    let mut out = Vec::new();
    for point in points {
        if out
            .last()
            .is_none_or(|last: &[f64; 2]| (point[0] - last[0]).hypot(point[1] - last[1]) >= 0.5)
        {
            out.push(*point);
        }
    }
    out
}

pub(super) fn annotation_svg_path(geometry: &Geometry, point_radius: f64) -> String {
    let mut result = String::new();
    for point in geometry.markers() {
        let (x, y, r) = (point[0], point[1], point_radius);
        result.push_str(&format!(
            "M {} {} a {r} {r} 0 1 0 {} 0 a {r} {r} 0 1 0 {} 0 ",
            x - r,
            y,
            2.0 * r,
            -2.0 * r
        ));
    }
    for path in geometry.outlines() {
        for (index, point) in path.iter().enumerate() {
            result.push_str(&format!(
                "{} {} {} ",
                if index == 0 { "M" } else { "L" },
                point[0],
                point[1]
            ));
        }
    }
    result
}

pub(super) fn annotation_z_fade(item: &Annotation, z: i32, slab: f64) -> f64 {
    let end = item.plane.z as i64 + item.z_extent as i64;
    let distance = if (z as i64) < item.plane.z as i64 {
        item.plane.z as i64 - z as i64
    } else if z as i64 > end {
        z as i64 - end
    } else {
        0
    };
    if slab > 0.0 {
        (1.0 - distance as f64 / slab).clamp(0.0, 1.0)
    } else {
        1.0
    }
}

/// The lineage layout treats the normal Pan tool as a click-or-pan gesture: a stationary click
/// inspects the cell beneath it, while crossing the existing drag threshold pans the XY view.
/// Explicit drawing/editing tools keep ownership of their clicks, and Space remains an
/// unconditional temporary pan modifier.
pub(super) fn implicitly_inspects_lineage(
    preset: PanePreset,
    plane: Plane,
    tool: AnnotationTool,
    temporary_pan: bool,
) -> bool {
    preset == PanePreset::TwoDLineage
        && plane == Plane::Xy
        && tool == AnnotationTool::Pan
        && !temporary_pan
}

pub(super) fn selected_handle(annotation: &Annotation, at: [f64; 2], pad: f64) -> AnnotationHandle {
    if annotation.is_ellipse || is_rectangle_annotation(annotation) {
        if let Some([x0, y0, x1, y1]) = annotation.bounds() {
            for (corner, opposite) in [
                ([x0, y0], [x1, y1]),
                ([x1, y0], [x0, y1]),
                ([x1, y1], [x0, y0]),
                ([x0, y1], [x1, y0]),
            ] {
                if (corner[0] - at[0]).hypot(corner[1] - at[1]) <= pad {
                    return AnnotationHandle::Corner(opposite);
                }
            }
        }
    } else {
        for (path_index, path) in annotation.geometry.outlines().iter().enumerate() {
            for (vertex_index, point) in path.iter().enumerate() {
                if (point[0] - at[0]).hypot(point[1] - at[1]) <= pad {
                    return AnnotationHandle::Vertex(path_index, vertex_index);
                }
            }
        }
    }
    AnnotationHandle::Body
}

pub(super) fn closest_annotation_edge(
    annotation: &Annotation,
    at: [f64; 2],
    pad: f64,
) -> Option<(usize, usize)> {
    let mut closest = None;
    let mut best = pad * pad;
    for (path_index, path) in annotation.geometry.outlines().iter().enumerate() {
        for (edge_index, pair) in path.windows(2).enumerate() {
            let (a, b) = (pair[0], pair[1]);
            let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
            let length = dx * dx + dy * dy;
            if length <= 0.0 {
                continue;
            }
            let t = (((at[0] - a[0]) * dx + (at[1] - a[1]) * dy) / length).clamp(0.0, 1.0);
            let distance = (at[0] - a[0] - t * dx).powi(2) + (at[1] - a[1] - t * dy).powi(2);
            if distance < best {
                best = distance;
                closest = Some((path_index, edge_index));
            }
        }
    }
    closest
}

pub(super) fn is_rectangle_annotation(annotation: &Annotation) -> bool {
    match &annotation.geometry {
        Geometry::Polygon(rings) if rings.len() == 1 && rings[0].len() == 5 => {
            let p = &rings[0];
            p[0] == p[4]
                && p[0][1] == p[1][1]
                && p[1][0] == p[2][0]
                && p[2][1] == p[3][1]
                && p[3][0] == p[0][0]
        }
        _ => false,
    }
}

pub(super) fn move_annotation_drag(drag: &AnnotationDrag, at: [f64; 2]) -> Annotation {
    let mut next = drag.original.clone();
    let dx = at[0] - drag.start[0];
    let dy = at[1] - drag.start[1];
    match drag.handle {
        AnnotationHandle::Body => next.geometry.translate(dx, dy),
        AnnotationHandle::Vertex(path, vertex) => {
            next.geometry.move_vertex(path, vertex, dx, dy);
        }
        AnnotationHandle::Corner(opposite) => {
            let sx = if (drag.start[0] - opposite[0]).abs() > 1e-6 {
                (at[0] - opposite[0]) / (drag.start[0] - opposite[0])
            } else {
                1.0
            };
            let sy = if (drag.start[1] - opposite[1]).abs() > 1e-6 {
                (at[1] - opposite[1]) / (drag.start[1] - opposite[1])
            } else {
                1.0
            };
            next.geometry
                .scale_about(opposite[0], opposite[1], sx.max(0.01), sy.max(0.01));
        }
    }
    next
}

pub(super) fn raw_plane_display_key(state: &RawPlaneState) -> String {
    let labels = state
        .labels
        .iter()
        .map(|layer| {
            let mut selected = layer.selected.iter().copied().collect::<Vec<_>>();
            selected.sort_unstable();
            let mut hovered = layer.hovered.iter().copied().collect::<Vec<_>>();
            hovered.sort_unstable();
            (
                &layer.summary.name,
                layer.opacity.to_bits(),
                layer.outline,
                layer.isolate,
                selected,
                hovered,
                &layer.color_domain,
                &layer.identity_generation,
            )
        })
        .collect::<Vec<_>>();
    serde_json::to_string(&(
        TileDisplayRecipe::from_layers(&state.layers, &state.windows),
        state.label_revision,
        labels,
    ))
    .expect("raw plane presentation identity is serializable")
}

#[component]
pub(super) fn RawPlaneCanvas(plane: Plane, cut: Signal<u32>) -> impl IntoView {
    let session = expect_context::<Session>();
    let cache = session.render.raw_chunk_cache.get_value();
    let source = Signal::derive_local(move || {
        // This is the semantic render input. Presentation/fetch lifecycle is owned by the shared
        // RawPlaneSurface used by both the main and analysis viewers.
        let dataset = session.dataset.get()?;
        let shape_xyz = session.workspace.voxel_shape.get()?;
        let current_label_layers = session.features.label_layers.get();
        let current_hovered_labels = session.features.hovered_labels.get();
        let _ = session.layout_tick.get();
        let batch_generation = session.tile_generation.get();
        Some((
            RawPlaneState {
                origin: session.origin.get(),
                dataset,
                source_revision: session.workspace.source_revision.get(),
                label_revision: session.measurements.feature_generation.get(),
                shape_xyz,
                pyramid_shapes_xyz: session.workspace.pyramid_shapes_xyz.get(),
                spacing_xyz: session.workspace.voxel_spacing.get(),
                layers: session.workspace.layers.get(),
                windows: session.workspace.slice_windows.get(),
                focus: session.workspace.focus.get(),
                zoom: *session.workspace.zoom_2d.get().get(plane),
                timepoint: session.workspace.timepoint.get(),
                batch_generation,
                cache: cache.clone(),
                labels: current_label_layers
                    .into_iter()
                    .filter(|layer| {
                        layer.visible && label_supports_plane(layer.summary.shape_xyz, plane)
                    })
                    .map(|layer| RawLabelLayer {
                        identity_generation: Session::identity_generation(&layer)
                            .and_then(|value| serde_json::to_string(value).ok()),
                        selected: layer.selections().map(|value| value.id).collect(),
                        hovered: current_hovered_labels
                            .iter()
                            .filter(|(name, _)| name == &layer.summary.name && layer.hover_outline)
                            .map(|(_, value)| value.id)
                            .filter(|id| *id != 0)
                            .collect(),
                        summary: layer.summary,
                        opacity: layer.opacity as f32,
                        outline: layer.outline,
                        isolate: layer.isolate,
                        color_domain: layer.color_domain,
                    })
                    .collect(),
                label_cache: session.render.label_tile_cache.get_value(),
                source_plan_cache: session.render.source_plan_cache.get_value(),
            },
            cut.get(),
        ))
    });
    view! { <RawPlaneSurface plane=plane source=source/> }
}

/// Until every preferred-level source chunk is ready, retain the previous complete intensity
/// image underneath the native tiles that have arrived. Labels are emitted only from the current
/// build so their alpha is never applied twice.
pub(super) fn progressive_raw_plane_tiles(
    fallback: Option<&[RawPlaneTile]>,
    preferred: &[RawPlaneTile],
    complete: bool,
) -> Vec<RawPlaneTile> {
    if complete || fallback.is_none() {
        return preferred.to_vec();
    }
    let mut output = fallback
        .unwrap()
        .iter()
        .filter(|tile| !matches!(tile.values, RawTextureValues::Label(_)))
        .cloned()
        .collect::<Vec<_>>();
    output.extend_from_slice(preferred);
    output
}

pub(super) fn present_raw_plane_tiles(
    canvas: &web_sys::HtmlCanvasElement,
    width: u32,
    height: u32,
    tiles: &[RawPlaneTile],
    upload: bool,
) -> Result<(), String> {
    let js_tiles = js_sys::Array::new();
    for tile in tiles {
        let object = js_sys::Object::new();
        let set = |name: &str, value: &JsValue| {
            js_sys::Reflect::set(&object, &JsValue::from_str(name), value)
                .expect("plain WebGL tile property is writable");
        };
        set("key", &JsValue::from_str(&tile.key));
        let needs_upload = upload && !plane_webgl_has_texture(canvas, &tile.key);
        match &tile.values {
            RawTextureValues::Source(values) => match values.as_ref() {
                SourceChunkValues::U8(values) => {
                    set("kind", &JsValue::from_str("intensity-u8"));
                    if needs_upload {
                        set("data", &js_sys::Uint8Array::from(values.as_slice()).into());
                    }
                }
                SourceChunkValues::U16(values) => {
                    set("kind", &JsValue::from_str("intensity-u16"));
                    if needs_upload {
                        set("data", &js_sys::Uint16Array::from(values.as_slice()).into());
                    }
                }
                SourceChunkValues::U32(values) => {
                    set("kind", &JsValue::from_str("intensity-u32"));
                    if needs_upload {
                        set("data", &js_sys::Uint32Array::from(values.as_slice()).into());
                    }
                }
                SourceChunkValues::F32(values) => {
                    set("kind", &JsValue::from_str("intensity-float"));
                    if needs_upload {
                        set(
                            "data",
                            &js_sys::Float32Array::from(values.as_slice()).into(),
                        );
                    }
                }
            },
            RawTextureValues::Label(values) => {
                set("kind", &JsValue::from_str("label"));
                if needs_upload {
                    if let Some(values) = values {
                        set("data", &js_sys::Uint32Array::from(values.as_ref()).into());
                    }
                }
            }
        }
        set("width", &JsValue::from_f64(f64::from(tile.width)));
        set("height", &JsValue::from_f64(f64::from(tile.height)));
        for (name, value) in ["originX", "originY", "uX", "uY", "vX", "vY"]
            .into_iter()
            .zip(tile.screen_frame)
        {
            set(name, &JsValue::from_f64(f64::from(value)));
        }
        set("black", &JsValue::from_f64(f64::from(tile.window[0])));
        set("white", &JsValue::from_f64(f64::from(tile.window[1])));
        for (name, value) in ["red", "green", "blue"].into_iter().zip(tile.color) {
            set(name, &JsValue::from_f64(f64::from(value)));
        }
        set("opacity", &JsValue::from_f64(f64::from(tile.opacity)));
        set("inverted", &JsValue::from_bool(tile.inverted));
        set("outline", &JsValue::from_bool(tile.outline));
        set(
            "uvRect",
            &js_sys::Float32Array::from(tile.uv_rect.as_slice()).into(),
        );
        js_tiles.push(&object);
    }
    plane_webgl_draw(canvas, width, height, js_tiles)
        .map(|_| ())
        .map_err(js_error)
}

pub(super) fn reproject_raw_plane_tiles(
    state: &RawPlaneState,
    plane: Plane,
    pane_size: [u32; 2],
    tiles: &mut [RawPlaneTile],
) {
    let (h_axis, v_axis, _) = plane.axes();
    let spacing = state.spacing_xyz;
    let fit = (f64::from(pane_size[0])
        / (f64::from(state.shape_xyz[h_axis].max(1)) * spacing[h_axis]))
        .min(
            f64::from(pane_size[1]) / (f64::from(state.shape_xyz[v_axis].max(1)) * spacing[v_axis]),
        );
    let scale = [
        fit * spacing[h_axis] * state.zoom,
        fit * spacing[v_axis] * state.zoom,
    ];
    for tile in tiles {
        tile.screen_frame = [
            f64::from(pane_size[0]) * 0.5 + (tile.world_frame[0] - state.focus[h_axis]) * scale[0],
            f64::from(pane_size[1]) * 0.5 + (tile.world_frame[1] - state.focus[v_axis]) * scale[1],
            tile.world_frame[2] * scale[0],
            tile.world_frame[3] * scale[1],
            tile.world_frame[4] * scale[0],
            tile.world_frame[5] * scale[1],
        ]
        .map(|value| value as f32);
    }
}

pub(super) async fn build_raw_plane_tiles(
    state: RawPlaneState,
    plane: Plane,
    cut: u32,
    canvas: &web_sys::HtmlCanvasElement,
    fetch_missing: bool,
    fetch_limit: Option<usize>,
    cancellation: &CancellationToken,
) -> Result<(u32, u32, Vec<RawPlaneTile>, Vec<RawChunkRequest>, bool), String> {
    cancellation.check()?;
    let dataset = state.dataset.clone();
    let shape0 = state.shape_xyz;
    let pyramid = state.pyramid_shapes_xyz.clone();
    if pyramid.is_empty() {
        return Err("image pyramid metadata is not loaded".into());
    }
    let (width, height) = physical_size(&canvas.clone().into());
    if width == 0 || height == 0 {
        return Err("image pane has no drawable extent".into());
    }
    let layers = state.layers.clone();
    let visible = layers
        .iter()
        .filter(|layer| layer.visible)
        .collect::<Vec<_>>();
    if visible.is_empty() {
        return Ok((width, height, Vec::new(), Vec::new(), true));
    }
    let zoom = state.zoom;
    let level = plane_tile_level(
        plane,
        shape0,
        &pyramid,
        [width, height],
        zoom,
        state.spacing_xyz,
    );
    let levels = visible
        .iter()
        .map(|layer| {
            level.min(
                layer
                    .storage
                    .as_ref()
                    .map_or(level, |value| value.levels.saturating_sub(1) as usize),
            ) as u32
        })
        .collect::<Vec<_>>();
    let source_selection = visible
        .iter()
        .map(|layer| {
            (
                layer.layer_id,
                &layer.dataset_id,
                &layer.source_revision,
                layer
                    .channels
                    .iter()
                    .map(|channel| channel.source_index)
                    .collect::<Vec<_>>(),
            )
        })
        .collect::<Vec<_>>();
    let plan_key = serde_json::to_string(&(
        &dataset,
        &state.source_revision,
        state.timepoint,
        &levels,
        source_selection,
    ))
    .map_err(|error| error.to_string())?;
    // End the RefCell borrow before a cache miss awaits the network. The three plane effects
    // start together; retaining the match scrutinee's temporary borrow across this `await` makes
    // the other panes panic even though JavaScript executes them on one thread.
    let cached_plan = {
        let mut cache = state.source_plan_cache.borrow_mut();
        cache.get(&plan_key)
    };
    let plan = match cached_plan {
        Some(plan) => plan,
        None => {
            let recipe = TileDisplayRecipe::from_layers(&layers, &state.windows);
            let fetched: newvolim_residency::SourcePlan = get_json(&with_image_recipe(
                source_plan_url(
                    &state.origin,
                    &dataset,
                    width,
                    height,
                    &levels,
                    state.timepoint,
                ),
                &recipe,
            ))
            .await?;
            cancellation.check()?;
            state
                .source_plan_cache
                .borrow_mut()
                .insert(plan_key, fetched)
        }
    };
    let (h_axis, v_axis, cut_axis) = plane.axes();
    let spacing = state.spacing_xyz;
    let fit = (f64::from(width) / (f64::from(shape0[h_axis].max(1)) * spacing[h_axis]))
        .min(f64::from(height) / (f64::from(shape0[v_axis].max(1)) * spacing[v_axis]));
    let scale = [fit * spacing[h_axis] * zoom, fit * spacing[v_axis] * zoom];
    let focus = state.focus;
    let world_bounds = [
        (focus[h_axis] - f64::from(width) * 0.5 / scale[0]).max(0.0),
        (focus[v_axis] - f64::from(height) * 0.5 / scale[1]).max(0.0),
        (focus[h_axis] + f64::from(width) * 0.5 / scale[0]).min(f64::from(shape0[h_axis])),
        (focus[v_axis] + f64::from(height) * 0.5 / scale[1]).min(f64::from(shape0[v_axis])),
    ];
    let cache = state.cache.clone();
    let reference_transform = layers
        .iter()
        .find(|layer| layer.instance_id == "primary" || layer.layer_id == 0)
        .or_else(|| layers.first())
        .map(|layer| layer.transform)
        .ok_or("source plan has no reference image")?;
    let mut mappings = HashMap::new();
    for layer in &plan.layers {
        let Some(display_layer) = layers.iter().find(|value| value.layer_id == layer.layer_id)
        else {
            continue;
        };
        let mapping = PlaneLayerMapping::new(reference_transform, layer.voxel_to_world)
            .ok_or_else(|| format!("image {} has a singular calibration", display_layer.name))?;
        let (source_bounds, source_cut) = mapping
            .source_plane_bounds(plane, world_bounds, f64::from(cut) + 0.5)
            .map_err(|message| format!("image {}: {message}", display_layer.name))?;
        mappings.insert(layer.layer_id, (mapping, source_bounds, source_cut));
    }
    let mut desired = Vec::<RawChunkRequest>::new();
    let mut needed = Vec::<RawChunkRequest>::new();
    for layer in &plan.layers {
        let Some((mapping, mapped_bounds, mapped_cut)) = mappings.get(&layer.layer_id).copied()
        else {
            continue;
        };
        let dims = layer.dimensions_xyz;
        let chunks = layer.chunk_shape_xyz;
        if mapped_cut < 0.0 || mapped_cut >= f64::from(dims[cut_axis]) {
            continue;
        }
        let source_cut = mapped_cut.floor() as u32;
        let source_bounds = [
            mapped_bounds[0].floor().clamp(0.0, f64::from(dims[h_axis])) as u32,
            mapped_bounds[1].floor().clamp(0.0, f64::from(dims[v_axis])) as u32,
            mapped_bounds[2].ceil().clamp(0.0, f64::from(dims[h_axis])) as u32,
            mapped_bounds[3].ceil().clamp(0.0, f64::from(dims[v_axis])) as u32,
        ];
        if source_bounds[2] <= source_bounds[0] || source_bounds[3] <= source_bounds[1] {
            continue;
        }
        let mut minimum = [0_u32; 3];
        let mut maximum = [0_u32; 3];
        minimum[h_axis] = source_bounds[0] / chunks[h_axis];
        minimum[v_axis] = source_bounds[1] / chunks[v_axis];
        minimum[cut_axis] = source_cut / chunks[cut_axis];
        maximum[h_axis] = source_bounds[2].saturating_sub(1) / chunks[h_axis];
        maximum[v_axis] = source_bounds[3].saturating_sub(1) / chunks[v_axis];
        maximum[cut_axis] = minimum[cut_axis];
        let counts = std::array::from_fn::<_, 3, _>(|axis| dims[axis].div_ceil(chunks[axis]));
        for z in minimum[2]..=maximum[2] {
            for y in minimum[1]..=maximum[1] {
                for x in minimum[0]..=maximum[0] {
                    let xyz = [x, y, z];
                    let chunk_index = x + counts[0] * (y + counts[1] * z);
                    for channel in &layer.channels {
                        if !raw_plane_channel_enabled(&layers, layer.layer_id, channel.source_index)
                        {
                            continue;
                        }
                        let request = RawChunkRequest {
                            source: newvolim_residency::ChunkRequest {
                                layer_id: layer.layer_id,
                                source: layer.source.clone(),
                                level: layer.level,
                                source_index: channel.source_index,
                                scalar_encoding: layer.scalar_encoding,
                                ordinal: channel.ordinal,
                                chunk_index,
                                chunk_xyz: newvolim_protocol::Xyz::from(xyz),
                            },
                            plane,
                            source_cut,
                            priority: {
                                let center_h = f64::from(xyz[h_axis] * chunks[h_axis])
                                    + f64::from(chunks[h_axis].min(
                                        dims[h_axis].saturating_sub(xyz[h_axis] * chunks[h_axis]),
                                    )) * 0.5;
                                let center_v = f64::from(xyz[v_axis] * chunks[v_axis])
                                    + f64::from(chunks[v_axis].min(
                                        dims[v_axis].saturating_sub(xyz[v_axis] * chunks[v_axis]),
                                    )) * 0.5;
                                let source_focus = mapping.reference_to_source(focus);
                                let focus_h = source_focus[h_axis];
                                let focus_v = source_focus[v_axis];
                                ((center_h - focus_h) / f64::from(chunks[h_axis].max(1))).powi(2)
                                    + ((center_v - focus_v) / f64::from(chunks[v_axis].max(1)))
                                        .powi(2)
                            },
                        };
                        desired.push(request.clone());
                        if !cache.contains(&request) {
                            needed.push(request);
                        }
                    }
                }
            }
        }
    }
    needed.sort_by(|left, right| left.priority.total_cmp(&right.priority));
    let intensity_complete = needed.is_empty();
    if fetch_missing {
        let count = fetch_limit.unwrap_or(needed.len()).min(needed.len());
        fetch_source_chunk_requests(
            &state.origin,
            &dataset,
            &cache,
            &needed[..count],
            state.batch_generation,
            cancellation,
        )
        .await?;
    }
    let windows = &state.windows;
    let mut output = Vec::new();
    for layer in &plan.layers {
        let Some(display_layer) = layers.iter().find(|value| value.layer_id == layer.layer_id)
        else {
            continue;
        };
        let dims = layer.dimensions_xyz;
        let chunks = layer.chunk_shape_xyz;
        let Some((mapping, _, mapped_cut)) = mappings.get(&layer.layer_id).copied() else {
            continue;
        };
        if mapped_cut < 0.0 || mapped_cut >= f64::from(dims[cut_axis]) {
            continue;
        }
        let source_cut = mapped_cut.floor() as u32;
        for channel in &layer.channels {
            let Some(display) = display_layer
                .channels
                .iter()
                .find(|value| value.source_index as u32 == channel.source_index && value.enabled)
            else {
                continue;
            };
            for request in desired.iter().filter(|request| {
                request.source.layer_id == layer.layer_id
                    && request.source.source_index == channel.source_index
                    && request.source.level == layer.level
            }) {
                let xyz = request.source.chunk_xyz;
                let origin = std::array::from_fn::<_, 3, _>(|axis| xyz.0[axis] * chunks[axis]);
                let extent = std::array::from_fn::<_, 3, _>(|axis| {
                    chunks[axis].min(dims[axis].saturating_sub(origin[axis]))
                });
                let source_point = |u: f64, v: f64| {
                    let mut point = [0.0; 3];
                    point[h_axis] = u;
                    point[v_axis] = v;
                    point[cut_axis] = f64::from(source_cut) + 0.5;
                    mapping.source_to_reference(point)
                };
                let p0 = source_point(f64::from(origin[h_axis]), f64::from(origin[v_axis]));
                let pu = source_point(
                    f64::from(origin[h_axis] + extent[h_axis]),
                    f64::from(origin[v_axis]),
                );
                let pv = source_point(
                    f64::from(origin[h_axis]),
                    f64::from(origin[v_axis] + extent[v_axis]),
                );
                let world_frame = [
                    p0[h_axis],
                    p0[v_axis],
                    pu[h_axis] - p0[h_axis],
                    pu[v_axis] - p0[v_axis],
                    pv[h_axis] - p0[h_axis],
                    pv[v_axis] - p0[v_axis],
                ];
                let screen_frame = [
                    f64::from(width) * 0.5 + (world_frame[0] - focus[h_axis]) * scale[0],
                    f64::from(height) * 0.5 + (world_frame[1] - focus[v_axis]) * scale[1],
                    world_frame[2] * scale[0],
                    world_frame[3] * scale[1],
                    world_frame[4] * scale[0],
                    world_frame[5] * scale[1],
                ];
                let screen_points = [
                    [screen_frame[0], screen_frame[1]],
                    [
                        screen_frame[0] + screen_frame[2],
                        screen_frame[1] + screen_frame[3],
                    ],
                    [
                        screen_frame[0] + screen_frame[4],
                        screen_frame[1] + screen_frame[5],
                    ],
                    [
                        screen_frame[0] + screen_frame[2] + screen_frame[4],
                        screen_frame[1] + screen_frame[3] + screen_frame[5],
                    ],
                ];
                let outside = screen_points.iter().all(|point| point[0] <= 0.0)
                    || screen_points.iter().all(|point| point[1] <= 0.0)
                    || screen_points
                        .iter()
                        .all(|point| point[0] >= f64::from(width))
                    || screen_points
                        .iter()
                        .all(|point| point[1] >= f64::from(height));
                if outside {
                    continue;
                }
                let Some(source_values) = cache.get(&request) else {
                    continue;
                };
                let chunk_index = request.source.chunk_index;
                let local_cut = source_cut - origin[cut_axis];
                let expected = extent[h_axis] as usize * extent[v_axis] as usize;
                if source_values.len() != expected {
                    return Err(format!(
                        "decoded plane chunk {chunk_index} has {} values, expected {expected}",
                        source_values.len()
                    ));
                }
                let values = RawTextureValues::Source(source_values);
                let window = windows
                    .get(&(layer.layer_id, display.source_index))
                    .copied()
                    .unwrap_or([display.window_start, display.window_end]);
                output.push(RawPlaneTile {
                    key: format!(
                        "{}:{}:{}:{}:{}:{}:{local_cut}",
                        layer.source.cache_key(),
                        layer.level,
                        channel.source_index,
                        layer.scalar_encoding,
                        chunk_index,
                        plane.route_token()
                    ),
                    values,
                    width: extent[h_axis],
                    height: extent[v_axis],
                    world_frame,
                    screen_frame: screen_frame.map(|value| value as f32),
                    window: [window[0] as f32, window[1] as f32],
                    color: display.color_srgb.map(|value| f32::from(value) / 255.0),
                    opacity: display.opacity,
                    inverted: display.inverted,
                    uv_rect: [0.0, 0.0, 1.0, 1.0],
                    outline: false,
                });
            }
        }
    }
    let (label_tiles, labels_complete) = build_raw_label_tiles(
        &state,
        plane,
        cut,
        [width, height],
        scale,
        focus,
        world_bounds,
        fetch_missing,
        canvas,
        cancellation,
    )
    .await?;
    output.extend(label_tiles);
    Ok((
        width,
        height,
        output,
        desired,
        (intensity_complete || needed.iter().all(|request| cache.contains(request)))
            && labels_complete,
    ))
}

async fn build_raw_label_tiles(
    state: &RawPlaneState,
    plane: Plane,
    cut: u32,
    pane_size: [u32; 2],
    scale: [f64; 2],
    focus: [f64; 3],
    world_bounds: [f64; 4],
    fetch_missing: bool,
    canvas: &web_sys::HtmlCanvasElement,
    cancellation: &CancellationToken,
) -> Result<(Vec<RawPlaneTile>, bool), String> {
    cancellation.check()?;
    const EDGE: u32 = 512;
    let (h_axis, v_axis, _) = plane.axes();
    let mut output = Vec::new();
    let mut complete = true;
    for layer in &state.labels {
        cancellation.check()?;
        if !label_supports_plane(layer.summary.shape_xyz, plane) || layer.summary.levels.is_empty()
        {
            continue;
        }
        let level = plane_tile_level(
            plane,
            layer.summary.shape_xyz,
            &layer.summary.levels,
            pane_size,
            state.zoom,
            state.spacing_xyz,
        );
        let level_shape = layer.summary.levels[level];
        let source_bounds = [
            (world_bounds[0] * f64::from(level_shape[h_axis])
                / f64::from(state.shape_xyz[h_axis].max(1)))
            .floor()
            .max(0.0) as u32,
            (world_bounds[1] * f64::from(level_shape[v_axis])
                / f64::from(state.shape_xyz[v_axis].max(1)))
            .floor()
            .max(0.0) as u32,
            (world_bounds[2] * f64::from(level_shape[h_axis])
                / f64::from(state.shape_xyz[h_axis].max(1)))
            .ceil()
            .min(f64::from(level_shape[h_axis])) as u32,
            (world_bounds[3] * f64::from(level_shape[v_axis])
                / f64::from(state.shape_xyz[v_axis].max(1)))
            .ceil()
            .min(f64::from(level_shape[v_axis])) as u32,
        ];
        if source_bounds[2] <= source_bounds[0] || source_bounds[3] <= source_bounds[1] {
            continue;
        }
        let minimum = [source_bounds[0] / EDGE, source_bounds[1] / EDGE];
        let maximum = [
            source_bounds[2].saturating_sub(1) / EDGE,
            source_bounds[3].saturating_sub(1) / EDGE,
        ];
        let mut selected = layer.selected.iter().copied().collect::<Vec<_>>();
        selected.sort_unstable();
        let selection_key = selected
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let mut hovered = layer.hovered.iter().copied().collect::<Vec<_>>();
        hovered.sort_unstable();
        let hover_key = hovered
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join(",");
        for tile_v in minimum[1]..=maximum[1] {
            for tile_u in minimum[0]..=maximum[0] {
                let url = raw_label_plane_tile_url(
                    &state.origin,
                    &state.dataset,
                    &layer.summary.name,
                    plane,
                    level as u32,
                    cut,
                    tile_u,
                    tile_v,
                    state.timepoint,
                    &state.source_revision,
                    state.label_revision,
                    layer.color_domain.as_ref(),
                    layer.identity_generation.as_deref(),
                );
                let cached = state.label_cache.borrow_mut().get(&url);
                let tile = match cached {
                    Some(tile) => tile,
                    None if !fetch_missing => {
                        complete = false;
                        continue;
                    }
                    None => {
                        let claim = RawLabelTileCache::claim_fetch(&state.label_cache, &url);
                        if let Some(_claim) = claim {
                            let bytes = match get_bytes(&url).await {
                                Ok(bytes) => bytes,
                                Err(error) => return Err(error),
                            };
                            cancellation.check()?;
                            let tile = match newvolim_protocol::BinaryLabelTile::decode(&bytes) {
                                Ok(tile) => tile,
                                Err(error) => return Err(error),
                            };
                            let tile = state.label_cache.borrow_mut().insert(url.clone(), tile);
                            tile
                        } else {
                            if !RawLabelTileCache::wait_for_fetch(&state.label_cache, &url).await {
                                return Err(format!(
                                    "shared label tile fetch ended without inserting {url}"
                                ));
                            }
                            cancellation.check()?;
                            let ready = state.label_cache.borrow_mut().get(&url);
                            ready.ok_or_else(|| {
                                format!("shared label tile notification omitted {url}")
                            })?
                        }
                    }
                };
                let texture_key = format!(
                    "{url}:selected={selection_key}:hovered={hover_key}:isolate={}",
                    layer.isolate
                );
                let words = if plane_webgl_has_texture(canvas, &texture_key) {
                    None
                } else {
                    let mut words = Vec::with_capacity(tile.ids.len() * 4);
                    for id in &tile.ids {
                        let visible_id = if layer.isolate && !layer.selected.contains(id) {
                            0
                        } else {
                            *id
                        };
                        words.push(visible_id as u32);
                        words.push((visible_id >> 32) as u32);
                        words.push(
                            u32::from(layer.selected.contains(id))
                                | (u32::from(layer.hovered.contains(id)) << 1),
                        );
                        words.push(0);
                    }
                    Some(words.into())
                };
                let source_x = tile_u * EDGE;
                let source_y = tile_v * EDGE;
                let base_h0 = f64::from(source_x) * f64::from(state.shape_xyz[h_axis])
                    / f64::from(level_shape[h_axis].max(1));
                let base_h1 = f64::from(source_x + tile.interior_width)
                    * f64::from(state.shape_xyz[h_axis])
                    / f64::from(level_shape[h_axis].max(1));
                let base_v0 = f64::from(source_y) * f64::from(state.shape_xyz[v_axis])
                    / f64::from(level_shape[v_axis].max(1));
                let base_v1 = f64::from(source_y + tile.interior_height)
                    * f64::from(state.shape_xyz[v_axis])
                    / f64::from(level_shape[v_axis].max(1));
                let rect = [
                    f64::from(pane_size[0]) * 0.5 + (base_h0 - focus[h_axis]) * scale[0],
                    f64::from(pane_size[1]) * 0.5 + (base_v0 - focus[v_axis]) * scale[1],
                    f64::from(pane_size[0]) * 0.5 + (base_h1 - focus[h_axis]) * scale[0],
                    f64::from(pane_size[1]) * 0.5 + (base_v1 - focus[v_axis]) * scale[1],
                ];
                let tw = tile.texture_width as f32;
                let th = tile.texture_height as f32;
                output.push(RawPlaneTile {
                    key: texture_key,
                    values: RawTextureValues::Label(words),
                    width: tile.texture_width,
                    height: tile.texture_height,
                    world_frame: [
                        base_h0,
                        base_v0,
                        base_h1 - base_h0,
                        0.0,
                        0.0,
                        base_v1 - base_v0,
                    ],
                    screen_frame: [
                        rect[0] as f32,
                        rect[1] as f32,
                        (rect[2] - rect[0]) as f32,
                        0.0,
                        0.0,
                        (rect[3] - rect[1]) as f32,
                    ],
                    window: [0.0, 1.0],
                    color: [1.0; 3],
                    opacity: layer.opacity,
                    inverted: false,
                    uv_rect: [
                        tile.interior_x as f32 / tw,
                        tile.interior_y as f32 / th,
                        (tile.interior_x + tile.interior_width) as f32 / tw,
                        (tile.interior_y + tile.interior_height) as f32 / th,
                    ],
                    outline: layer.outline,
                });
            }
        }
    }
    Ok((output, complete))
}

async fn fetch_source_chunk_requests(
    origin: &str,
    dataset: &str,
    cache: &RawChunkCache,
    missing: &[RawChunkRequest],
    batch_generation: u64,
    cancellation: &CancellationToken,
) -> Result<(), String> {
    cancellation.check()?;
    let mut owners = Vec::new();
    let mut owner_claims = Vec::new();
    let mut waiters = Vec::new();
    for request in missing {
        if cache.get(request).is_some() {
            continue;
        }
        if let Some(claim) = cache.claim_fetch(request) {
            owners.push(request.clone());
            owner_claims.push(claim);
        } else {
            waiters.push(request.clone());
        }
    }
    let mut groups =
        HashMap::<(u64, u32, u32, newvolim_protocol::SourceIdentity, Plane, u32), Vec<_>>::new();
    for request in &owners {
        groups
            .entry((
                request.source.layer_id,
                request.source.level,
                request.source.source_index,
                request.source.source.clone(),
                request.plane,
                request.source_cut,
            ))
            .or_default()
            .push(request.clone());
    }
    let url = source_chunks_url(origin, dataset);
    let fetches = groups.into_iter().map(
        |((layer_id, level, source_index, source, plane, cut), requests)| {
            let url = url.clone();
            let cache = cache.clone();
            let cancellation = cancellation.clone();
            async move {
                for batch in requests.chunks(CHUNKS_PER_REQUEST) {
                    cancellation.check()?;
                    let body = SourcePlaneChunksRequest {
                        batch_generation,
                        source: source.clone(),
                        layer_id,
                        level,
                        source_index,
                        plane,
                        cut,
                        chunks: batch
                            .iter()
                            .map(|request| request.source.chunk_xyz)
                            .collect(),
                    };
                    let bytes = post_bytes(&url, &body).await?;
                    cancellation.check()?;
                    let chunks = source_chunks_from_le_bytes(&bytes, batch.len())?;
                    for (request, values) in batch.iter().zip(chunks) {
                        cancellation.check()?;
                        cache.insert(request, values);
                    }
                }
                Ok::<(), String>(())
            }
        },
    );
    let outcomes = futures::stream::iter(fetches)
        .buffer_unordered(4)
        .collect::<Vec<_>>()
        .await;
    if let Some(error) = outcomes.into_iter().find_map(Result::err) {
        return Err(error);
    }
    drop(owner_claims);
    for request in waiters {
        cancellation.check()?;
        if !cache.wait_for_fetch(&request).await || cache.get(&request).is_none() {
            return Err(format!(
                "shared source chunk fetch ended without inserting chunk {}",
                request.source.chunk_index
            ));
        }
    }
    Ok(())
}

pub(super) async fn fetch_chunk_requests(
    origin: &str,
    dataset: &str,
    cache: &newvolim_residency::ChunkCache,
    missing: &[newvolim_residency::ChunkRequest],
    batch_generation: u64,
) -> Result<(), String> {
    let mut owners = Vec::new();
    let mut waiters = Vec::new();
    for request in missing {
        if cache.get(request).is_some() {
            continue;
        }
        if cache.claim_fetch(request) {
            owners.push(request.clone());
        } else {
            waiters.push(request.clone());
        }
    }
    let mut groups = HashMap::<(u64, u32, u32, newvolim_protocol::SourceIdentity), Vec<_>>::new();
    for request in &owners {
        groups
            .entry((
                request.layer_id,
                request.level,
                request.source_index,
                request.source.clone(),
            ))
            .or_default()
            .push(request.clone());
    }
    let url = scene_chunks_url(origin, dataset);
    let fetches = groups
        .into_iter()
        .map(|((layer_id, level, source_index, source), requests)| {
            let url = url.clone();
            let cache = cache.clone();
            async move {
                for batch in requests.chunks(CHUNKS_PER_REQUEST) {
                    let body = SceneChunksRequest {
                        batch_generation,
                        source: source.clone(),
                        layer_id,
                        level,
                        source_index,
                        chunks: batch.iter().map(|request| request.chunk_xyz).collect(),
                    };
                    let bytes = post_bytes(&url, &body).await?;
                    let chunks = chunks_from_le_bytes(&bytes, batch.len())?;
                    for (request, words) in batch.iter().zip(chunks) {
                        cache.insert(request, words);
                    }
                }
                Ok::<(), String>(())
            }
        });
    // Distinct channels and image layers have no cache dependency. Fetch a few together so a
    // three-colour image takes one network/decode round rather than three, without letting an
    // unusually large composite fan out unbounded work on the server.
    let outcomes = futures::stream::iter(fetches)
        .buffer_unordered(4)
        .collect::<Vec<_>>()
        .await;
    if let Some(error) = outcomes.into_iter().find_map(Result::err) {
        for request in &owners {
            cache.abandon_fetch(request);
        }
        return Err(error);
    }
    for request in waiters {
        if !cache.wait_fetch(&request).await || cache.get(&request).is_none() {
            return Err(format!(
                "shared chunk fetch ended without inserting chunk {}",
                request.chunk_index
            ));
        }
    }
    Ok(())
}
