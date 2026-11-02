//! Canvas overlay views.
use super::workspace_components::measurement_color;
use crate::api::{
    hashed_color, SamMaskMode, SamMaskShape, SamMaskStroke, SamMaskTilePlanes, SamPromptSet,
    SamRleMask, SAM_MASK_TILE_SIDE,
};
use crate::app::features::measurements::gating_state::{
    object_point_matches_gate, point_in_polygon as ui_point_in_polygon,
};
use crate::app::features::measurements::object_ui_state::{
    object_supports_cut, selected_object_id, ObjectUiState,
};
use crate::app::services::plane_viewport::PlaneViewport;
use crate::measurement_gate::{GateEditorState, ObjectDisplayMode};
use crate::tracking_state::TrackOverlay;
use leptos::prelude::*;
use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use wasm_bindgen::prelude::*;

/// Trace every exposed edge in the authoritative raster mask. This preserves concavities,
/// disconnected components, and holes; the old row-hull preview could show pixels that Accept
/// would never publish.
pub(in crate::app) fn sam_mask_svg_path(mask: &SamRleMask) -> Option<String> {
    type Point = (u32, u32);

    let width = mask.width as usize;
    let height = mask.height as usize;
    let pixels = width.checked_mul(height)?;
    if pixels == 0 {
        return None;
    }
    let mut foreground_pixels = vec![false; pixels];
    let mut cursor = 0usize;
    let mut foreground = false;
    for length in &mask.runs {
        let end = cursor.checked_add(*length as usize)?;
        if end > pixels {
            return None;
        }
        if foreground {
            foreground_pixels[cursor..end].fill(true);
        }
        cursor = end;
        foreground = !foreground;
    }
    if cursor != pixels {
        return None;
    }

    let at = |x: usize, y: usize| foreground_pixels[y * width + x];
    let mut edges = HashMap::<Point, Vec<Point>>::new();
    let mut add_edge = |from: Point, to: Point| edges.entry(from).or_default().push(to);
    for y in 0..height {
        for x in 0..width {
            if !at(x, y) {
                continue;
            }
            let x = x as u32;
            let y = y as u32;
            if y == 0 || !at(x as usize, y as usize - 1) {
                add_edge((x, y), (x + 1, y));
            }
            if x + 1 == mask.width || !at(x as usize + 1, y as usize) {
                add_edge((x + 1, y), (x + 1, y + 1));
            }
            if y + 1 == mask.height || !at(x as usize, y as usize + 1) {
                add_edge((x + 1, y + 1), (x, y + 1));
            }
            if x == 0 || !at(x as usize - 1, y as usize) {
                add_edge((x, y + 1), (x, y));
            }
        }
    }

    fn direction(from: Point, to: Point) -> u8 {
        match (to.0 as i64 - from.0 as i64, to.1 as i64 - from.1 as i64) {
            (1, 0) => 0,
            (0, 1) => 1,
            (-1, 0) => 2,
            (0, -1) => 3,
            _ => 4,
        }
    }
    fn turn_rank(incoming: u8, outgoing: u8) -> u8 {
        match (outgoing + 4 - incoming) % 4 {
            1 => 0, // keep diagonally touching components separate by turning right first
            0 => 1,
            3 => 2,
            _ => 3,
        }
    }
    fn scaled(mask: &SamRleMask, point: Point) -> [f64; 2] {
        [
            mask.origin_xy[0] + point.0 as f64 * mask.extent_xy[0] / mask.width as f64,
            mask.origin_xy[1] + point.1 as f64 * mask.extent_xy[1] / mask.height as f64,
        ]
    }

    let mut path = String::new();
    while let Some(start) = edges.keys().next().copied() {
        let mut points = vec![start];
        let mut previous = start;
        let mut current = {
            let next = edges.get_mut(&start)?.pop()?;
            if edges.get(&start).is_some_and(Vec::is_empty) {
                edges.remove(&start);
            }
            next
        };
        let mut guard = 0usize;
        while current != start {
            points.push(current);
            guard += 1;
            if guard > pixels.saturating_mul(4) {
                return None;
            }
            let incoming = direction(previous, current);
            let options = edges.get_mut(&current)?;
            let index = options
                .iter()
                .enumerate()
                .min_by_key(|(_, next)| turn_rank(incoming, direction(current, **next)))?
                .0;
            let next = options.swap_remove(index);
            if options.is_empty() {
                edges.remove(&current);
            }
            previous = current;
            current = next;
        }

        // Pixel staircases remain exact while long horizontal and vertical edges become one line.
        let mut compact = Vec::with_capacity(points.len());
        for point in points {
            while compact.len() >= 2 {
                let a: Point = compact[compact.len() - 2];
                let b: Point = compact[compact.len() - 1];
                if direction(a, b) == direction(b, point) {
                    compact.pop();
                } else {
                    break;
                }
            }
            compact.push(point);
        }
        let first = scaled(mask, compact[0]);
        let _ = write!(path, "M{} {}", first[0], first[1]);
        for point in compact.into_iter().skip(1) {
            let point = scaled(mask, point);
            let _ = write!(path, "L{} {}", point[0], point[1]);
        }
        path.push('Z');
    }
    (!path.is_empty()).then_some(path)
}

/// Compose direct mask edits for the live preview using the same level-zero brush geometry sent
/// to Accept. This makes the visible green mask the object being edited, rather than displaying
/// correction strokes as a second drawing over the model proposal.
pub(in crate::app) fn apply_sam_preview_corrections(
    mask: &SamRleMask,
    corrections: &[SamMaskStroke],
) -> Option<SamRleMask> {
    if corrections.is_empty() {
        return Some(mask.clone());
    }
    let width = mask.width as usize;
    let height = mask.height as usize;
    let pixels = width.checked_mul(height)?;
    let mut original = Vec::with_capacity(pixels);
    let mut foreground = false;
    for length in &mask.runs {
        let end = original.len().checked_add(*length as usize)?;
        if end > pixels {
            return None;
        }
        original.resize(end, foreground);
        foreground = !foreground;
    }
    if original.len() != pixels {
        return None;
    }
    let mut corrected = original.clone();
    for stroke in corrections {
        if stroke.points.is_empty() {
            continue;
        }
        let radius = if stroke.shape == SamMaskShape::Brush {
            stroke.radius_level_zero.max(0.0)
        } else {
            0.0
        };
        let bounds = stroke.points.iter().fold(
            [
                f64::INFINITY,
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
            ],
            |mut bounds, point| {
                bounds[0] = bounds[0].min(point[0]);
                bounds[1] = bounds[1].min(point[1]);
                bounds[2] = bounds[2].max(point[0]);
                bounds[3] = bounds[3].max(point[1]);
                bounds
            },
        );
        let to_x = |world: f64| {
            ((world - mask.origin_xy[0]) * f64::from(mask.width) / mask.extent_xy[0])
                .floor()
                .clamp(0.0, width as f64) as usize
        };
        let to_y = |world: f64| {
            ((world - mask.origin_xy[1]) * f64::from(mask.height) / mask.extent_xy[1])
                .floor()
                .clamp(0.0, height as f64) as usize
        };
        let x0 = to_x(bounds[0] - radius);
        let y0 = to_y(bounds[1] - radius);
        let x1 = (to_x(bounds[2] + radius) + 1).min(width);
        let y1 = (to_y(bounds[3] + radius) + 1).min(height);
        let brush_pixels = (stroke.shape == SamMaskShape::Brush).then(|| {
            let scale = [
                f64::from(mask.width) / mask.extent_xy[0],
                f64::from(mask.height) / mask.extent_xy[1],
            ];
            rasterize_label_brush(
                [mask.width, mask.height],
                stroke
                    .points
                    .iter()
                    .map(|point| {
                        [
                            (point[0] - mask.origin_xy[0]) * scale[0],
                            (point[1] - mask.origin_xy[1]) * scale[1],
                        ]
                    })
                    .collect(),
                stroke.radius_level_zero * 2.0 * scale[0].min(scale[1]),
            )
            .into_iter()
            .map(|point| (point[0], point[1]))
            .collect::<HashSet<_>>()
        });
        for y in y0..y1 {
            for x in x0..x1 {
                let point = [
                    mask.origin_xy[0]
                        + (x as f64 + 0.5) * mask.extent_xy[0] / f64::from(mask.width),
                    mask.origin_xy[1]
                        + (y as f64 + 0.5) * mask.extent_xy[1] / f64::from(mask.height),
                ];
                let covered = match stroke.shape {
                    SamMaskShape::Brush => brush_pixels
                        .as_ref()
                        .is_some_and(|pixels| pixels.contains(&(x as u32, y as u32))),
                    SamMaskShape::Polygon => ui_point_in_polygon(point, &stroke.points),
                };
                if covered {
                    let index = y * width + x;
                    corrected[index] = match stroke.mode {
                        SamMaskMode::Add => true,
                        SamMaskMode::Subtract => false,
                        SamMaskMode::Erase => original[index],
                    };
                }
            }
        }
    }
    let mut runs = Vec::new();
    let mut current = false;
    let mut length = 0_u32;
    for value in corrected {
        if value == current {
            length = length.checked_add(1)?;
        } else {
            runs.push(length);
            current = value;
            length = 1;
        }
    }
    runs.push(length);
    Some(SamRleMask {
        runs,
        ..mask.clone()
    })
}

/// Exact binary value under a level-zero point. This samples the authoritative RLE and ordered
/// correction geometry, never the colored preview canvas.
pub(in crate::app) fn sam_mask_value_at(
    mask: &SamRleMask,
    corrections: &[SamMaskStroke],
    point: [f64; 2],
) -> Option<bool> {
    if mask.width == 0
        || mask.height == 0
        || mask.extent_xy[0] <= 0.0
        || mask.extent_xy[1] <= 0.0
        || point[0] < mask.origin_xy[0]
        || point[1] < mask.origin_xy[1]
        || point[0] >= mask.origin_xy[0] + mask.extent_xy[0]
        || point[1] >= mask.origin_xy[1] + mask.extent_xy[1]
    {
        return None;
    }
    let x = (((point[0] - mask.origin_xy[0]) * f64::from(mask.width) / mask.extent_xy[0]).floor()
        as u32)
        .min(mask.width - 1);
    let y = (((point[1] - mask.origin_xy[1]) * f64::from(mask.height) / mask.extent_xy[1]).floor()
        as u32)
        .min(mask.height - 1);
    let wanted = u64::from(y) * u64::from(mask.width) + u64::from(x);
    let mut cursor = 0_u64;
    let mut foreground = false;
    let mut original = None;
    for length in &mask.runs {
        let end = cursor.checked_add(u64::from(*length))?;
        if wanted < end {
            original = Some(foreground);
            break;
        }
        cursor = end;
        foreground = !foreground;
    }
    let original = original?;
    let mut value = original;
    for stroke in corrections {
        let covered = match stroke.shape {
            SamMaskShape::Brush => {
                let scale = [
                    f64::from(mask.width) / mask.extent_xy[0],
                    f64::from(mask.height) / mask.extent_xy[1],
                ];
                rasterize_label_brush(
                    [mask.width, mask.height],
                    stroke
                        .points
                        .iter()
                        .map(|p| {
                            [
                                (p[0] - mask.origin_xy[0]) * scale[0],
                                (p[1] - mask.origin_xy[1]) * scale[1],
                            ]
                        })
                        .collect(),
                    stroke.radius_level_zero * 2.0 * scale[0].min(scale[1]),
                )
                .contains(&[x, y])
            }
            SamMaskShape::Polygon => ui_point_in_polygon(point, &stroke.points),
        };
        if covered {
            value = match stroke.mode {
                SamMaskMode::Add => true,
                SamMaskMode::Subtract => false,
                SamMaskMode::Erase => original,
            };
        }
    }
    Some(value)
}

/// Paint the authoritative mask pixels directly. Turning the mask into an SVG polygon made the
/// many one-pixel turns visible as unstable corners when the preview changed or was rescaled.
pub(in crate::app) fn draw_sam_mask_preview(
    canvas: &web_sys::HtmlCanvasElement,
    mask: &SamRleMask,
) {
    let width = mask.width as usize;
    let height = mask.height as usize;
    let Some(pixels) = width.checked_mul(height) else {
        return;
    };
    if pixels == 0 {
        return;
    }
    let mut foreground = vec![false; pixels];
    let mut cursor = 0usize;
    let mut value = false;
    for length in &mask.runs {
        let Some(end) = cursor.checked_add(*length as usize) else {
            return;
        };
        if end > pixels {
            return;
        }
        if value {
            foreground[cursor..end].fill(true);
        }
        cursor = end;
        value = !value;
    }
    if cursor != pixels {
        return;
    }

    let mut rgba = vec![0_u8; pixels * 4];
    for y in 0..height {
        for x in 0..width {
            let index = y * width + x;
            if !foreground[index] {
                continue;
            }
            let boundary = x == 0
                || y == 0
                || x + 1 == width
                || y + 1 == height
                || !foreground[index - 1]
                || !foreground[index + 1]
                || !foreground[index - width]
                || !foreground[index + width];
            rgba[index * 4..index * 4 + 4].copy_from_slice(&[
                82,
                227,
                140,
                if boundary { 220 } else { 56 },
            ]);
        }
    }

    canvas.set_width(mask.width);
    canvas.set_height(mask.height);
    let Some(context) = canvas
        .get_context("2d")
        .ok()
        .flatten()
        .and_then(|value| value.dyn_into::<web_sys::CanvasRenderingContext2d>().ok())
    else {
        return;
    };
    if let Ok(image) = web_sys::ImageData::new_with_u8_clamped_array_and_sh(
        wasm_bindgen::Clamped(&rgba),
        mask.width,
        mask.height,
    ) {
        let _ = context.put_image_data(&image, 0.0, 0.0);
    }
}

pub(in crate::app) fn rasterize_sam_mask_tiles(
    strokes: &[SamMaskStroke],
    image_size: [u32; 2],
) -> HashMap<(u32, u32), SamMaskTilePlanes> {
    let mut tiles = HashMap::new();
    if image_size[0] == 0 || image_size[1] == 0 {
        return tiles;
    }
    for stroke in strokes {
        if stroke.points.is_empty() {
            continue;
        }
        let radius = if stroke.shape == SamMaskShape::Brush {
            stroke.radius_level_zero.max(0.5)
        } else {
            0.0
        };
        let brush_pixels = (stroke.shape == SamMaskShape::Brush).then(|| {
            rasterize_label_brush(image_size, stroke.points.clone(), radius * 2.0)
                .into_iter()
                .map(|point| (point[0], point[1]))
                .collect::<HashSet<_>>()
        });
        let bounds = stroke.points.iter().fold(
            [
                f64::INFINITY,
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
            ],
            |mut bounds, point| {
                bounds[0] = bounds[0].min(point[0]);
                bounds[1] = bounds[1].min(point[1]);
                bounds[2] = bounds[2].max(point[0]);
                bounds[3] = bounds[3].max(point[1]);
                bounds
            },
        );
        let min_x = (bounds[0] - radius).floor().max(0.0) as u32;
        let min_y = (bounds[1] - radius).floor().max(0.0) as u32;
        let max_x = (bounds[2] + radius)
            .ceil()
            .max(0.0)
            .min(f64::from(image_size[0])) as u32;
        let max_y = (bounds[3] + radius)
            .ceil()
            .max(0.0)
            .min(f64::from(image_size[1])) as u32;
        if min_x >= max_x || min_y >= max_y {
            continue;
        }
        let first_tile = [min_x / SAM_MASK_TILE_SIDE, min_y / SAM_MASK_TILE_SIDE];
        let last_tile = [
            (max_x - 1) / SAM_MASK_TILE_SIDE,
            (max_y - 1) / SAM_MASK_TILE_SIDE,
        ];
        for tile_y in first_tile[1]..=last_tile[1] {
            for tile_x in first_tile[0]..=last_tile[0] {
                let origin_x = tile_x * SAM_MASK_TILE_SIDE;
                let origin_y = tile_y * SAM_MASK_TILE_SIDE;
                let width = image_size[0]
                    .saturating_sub(origin_x)
                    .min(SAM_MASK_TILE_SIDE);
                let height = image_size[1]
                    .saturating_sub(origin_y)
                    .min(SAM_MASK_TILE_SIDE);
                let bytes = ((u64::from(width) * u64::from(height) + 7) / 8) as usize;
                let planes = tiles
                    .entry((tile_x, tile_y))
                    .or_insert_with(|| SamMaskTilePlanes {
                        foreground: vec![0; bytes],
                        background: vec![0; bytes],
                    });
                let local_min_x = min_x.saturating_sub(origin_x).min(width);
                let local_min_y = min_y.saturating_sub(origin_y).min(height);
                let local_max_x = max_x.saturating_sub(origin_x).min(width);
                let local_max_y = max_y.saturating_sub(origin_y).min(height);
                for local_y in local_min_y..local_max_y {
                    for local_x in local_min_x..local_max_x {
                        let point = [
                            f64::from(origin_x + local_x) + 0.5,
                            f64::from(origin_y + local_y) + 0.5,
                        ];
                        let covered = match stroke.shape {
                            SamMaskShape::Polygon => ui_point_in_polygon(point, &stroke.points),
                            SamMaskShape::Brush => brush_pixels.as_ref().is_some_and(|pixels| {
                                pixels.contains(&(origin_x + local_x, origin_y + local_y))
                            }),
                        };
                        if !covered {
                            continue;
                        }
                        let index = u64::from(local_y) * u64::from(width) + u64::from(local_x);
                        match stroke.mode {
                            SamMaskMode::Add => {
                                set_packed_bit(&mut planes.foreground, index, true);
                                set_packed_bit(&mut planes.background, index, false);
                            }
                            SamMaskMode::Subtract => {
                                set_packed_bit(&mut planes.foreground, index, false);
                                set_packed_bit(&mut planes.background, index, true);
                            }
                            SamMaskMode::Erase => {
                                set_packed_bit(&mut planes.foreground, index, false);
                                set_packed_bit(&mut planes.background, index, false);
                            }
                        }
                    }
                }
            }
        }
    }
    tiles.retain(|_, planes| {
        planes.foreground.iter().any(|byte| *byte != 0)
            || planes.background.iter().any(|byte| *byte != 0)
    });
    tiles
}

fn set_packed_bit(plane: &mut [u8], index: u64, value: bool) {
    let byte = (index / 8) as usize;
    let mask = 1_u8 << (index % 8);
    if value {
        plane[byte] |= mask;
    } else {
        plane[byte] &= !mask;
    }
}

pub(in crate::app) fn sam_prompts_can_preview(prompts: &SamPromptSet) -> bool {
    prompts.points.iter().any(|point| point.positive)
        || !prompts.boxes.is_empty()
        || !prompts.mask_strokes.is_empty()
}

#[allow(clippy::too_many_arguments)]
pub(in crate::app) fn draw_object_overlay(
    canvas: &web_sys::HtmlCanvasElement,
    layers: &[ObjectUiState],
    viewport: PlaneViewport,
    gate: Option<&GateEditorState>,
    tracks: &TrackOverlay<'_>,
) -> HashMap<String, usize> {
    let plane = viewport.plane;
    let cut = f64::from(viewport.cut);
    let (h_axis, v_axis, cut_axis) = plane.axes();
    let mut drawn = HashMap::new();
    let pixel_ratio = window().device_pixel_ratio().max(0.5);
    let width = viewport.pane_size[0].max(1.0);
    let height = viewport.pane_size[1].max(1.0);
    let [backing_width, backing_height] = viewport.backing_size();
    if canvas.width() != backing_width || canvas.height() != backing_height {
        canvas.set_width(backing_width);
        canvas.set_height(backing_height);
    }
    let Some(context) = canvas
        .get_context("2d")
        .ok()
        .flatten()
        .and_then(|value| value.dyn_into::<web_sys::CanvasRenderingContext2d>().ok())
    else {
        return drawn;
    };
    let _ = context.set_transform(pixel_ratio, 0.0, 0.0, pixel_ratio, 0.0, 0.0);
    context.clear_rect(0.0, 0.0, width, height);

    // Trails under the markers, projected onto the pane: each track in its own (label-palette)
    // colour, fading with distance in time; gaps (between or inside tracks) dashed. Divisions
    // (amber diamonds) and merges (magenta squares) mark where a lineage branches.
    if !tracks.trails.segments.is_empty() || !tracks.trails.events.is_empty() {
        let screen = |p: &[f64; 4]| {
            let coordinates = [p[3], p[2], p[1]];
            let screen = viewport.voxel_to_screen([coordinates[h_axis], coordinates[v_axis]]);
            (screen[0], screen[1])
        };
        let fade = |times: &[f64]| {
            let distance = times
                .iter()
                .map(|time| (time - f64::from(tracks.now)).abs())
                .fold(0.0, f64::max);
            (1.0 - distance / f64::from(tracks.window + 1)).clamp(0.15, 1.0)
        };
        context.set_line_width(1.6);
        for segment in &tracks.trails.segments {
            let [r, g, b] = hashed_color(segment.track);
            context.set_stroke_style_str(&format!("rgb({r},{g},{b})"));
            let dash = js_sys::Array::new();
            if segment.kind == Some(3) {
                dash.push(&JsValue::from_f64(4.0));
                dash.push(&JsValue::from_f64(3.0));
            }
            let _ = context.set_line_dash(&dash);
            for pair in segment.points.windows(2) {
                context.set_global_alpha(fade(&[pair[0][0], pair[1][0]]));
                let (x0, y0) = screen(&pair[0]);
                let (x1, y1) = screen(&pair[1]);
                context.begin_path();
                context.move_to(x0, y0);
                context.line_to(x1, y1);
                context.stroke();
            }
        }
        let _ = context.set_line_dash(&js_sys::Array::new());
        context.set_line_width(1.2);
        context.set_stroke_style_str("white");
        for event in &tracks.trails.events {
            let (x, y) = screen(&event.at);
            let size = 5.0;
            if x + size < 0.0 || y + size < 0.0 || x - size > width || y - size > height {
                continue;
            }
            context.set_global_alpha(fade(&[event.at[0]]));
            context.begin_path();
            if event.kind == 2 {
                context.set_fill_style_str("rgb(255,80,220)");
                context.rect(x - size * 0.8, y - size * 0.8, size * 1.6, size * 1.6);
            } else {
                context.set_fill_style_str("rgb(255,200,40)");
                context.move_to(x, y - size);
                context.line_to(x + size, y);
                context.line_to(x, y + size);
                context.line_to(x - size, y);
                context.close_path();
            }
            context.fill();
            context.stroke();
        }
        context.set_global_alpha(1.0);
    }

    for layer in layers.iter().filter(|layer| layer.visible) {
        let mut layer_drawn = 0usize;
        let selected_row = layer
            .selected
            .as_ref()
            .and_then(|record| record.values.get("row"))
            .and_then(|value| value.as_u64())
            .map(|value| value as usize);
        let selected_id = selected_object_id(layer);
        let radius = layer.size * 0.5;
        let points = layer.plane_points.get(plane);
        // A table without Z has every object on plane 0: XY shows them all, the side panes
        // show them along the bottom edge without a fade.
        let fades = layer.slab > 0.0 && object_supports_cut(layer.summary.has_z, plane);
        for point in points {
            let gated = gate.is_some_and(|gate| object_point_matches_gate(layer, point, gate));
            if layer.display_mode == ObjectDisplayMode::Toggled && !point.toggled {
                continue;
            }
            if layer.display_mode == ObjectDisplayMode::Gated && !gated {
                continue;
            }
            if !layer.filters.iter().enumerate().all(|(column, filter)| {
                filter.is_none_or(|[lo, hi]| {
                    point
                        .values
                        .get(column)
                        .copied()
                        .flatten()
                        .is_some_and(|value| value >= lo && value <= hi)
                })
            }) {
                continue;
            }
            let coordinates = [point.x, point.y, point.z];
            let fade = if fades {
                (1.0 - (coordinates[cut_axis] - cut).abs() / layer.slab).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let alpha = (layer.opacity * fade).clamp(0.0, 1.0);
            if alpha <= 0.0 {
                continue;
            }
            let screen = viewport.voxel_to_screen([coordinates[h_axis], coordinates[v_axis]]);
            let [x, y] = screen;
            if x + radius < 0.0 || y + radius < 0.0 || x - radius > width || y - radius > height {
                continue;
            }
            let categorical = layer
                .categorical
                .then_some(layer.color_by)
                .flatten()
                .and_then(|column| point.values.get(column).copied().flatten())
                .filter(|value| value.is_finite() && *value >= 0.0)
                .map(|value| hashed_color(value as u64));
            let color = categorical
                .or_else(|| {
                    layer
                        .color_by
                        .and_then(|column| {
                            layer
                                .summary
                                .columns
                                .get(column)
                                .and_then(|metadata| metadata.range)
                                .zip(point.values.get(column).copied().flatten())
                        })
                        .map(|([lo, hi], value)| {
                            measurement_color(if hi > lo {
                                (value - lo) / (hi - lo)
                            } else {
                                0.5
                            })
                        })
                })
                .unwrap_or(layer.color);
            let paint = format!("rgb({},{},{})", color[0], color[1], color[2]);
            let in_track = tracks.highlight.is_some_and(|(name, ids)| {
                name == layer.summary.name && point.id.is_some_and(|id| ids.contains(&id))
            });
            if in_track {
                context.set_global_alpha(1.0);
                context.begin_path();
                let _ = context.arc(x, y, radius + 5.0, 0.0, std::f64::consts::TAU);
                context.set_stroke_style_str("#00e5ff");
                context.set_line_width(2.5);
                context.stroke();
            }
            let selected = selected_row == Some(point.row)
                || selected_id.is_some_and(|id| point.id == Some(id));
            context.set_global_alpha(alpha);
            context.begin_path();
            let _ = context.arc(x, y, radius, 0.0, std::f64::consts::TAU);
            context.set_fill_style_str(&paint);
            context.fill();
            if selected {
                context.set_global_alpha(1.0);
                context.begin_path();
                let _ = context.arc(x, y, radius + 3.0, 0.0, std::f64::consts::TAU);
                context.set_stroke_style_str("#111");
                context.set_line_width(5.0);
                context.stroke();
                context.begin_path();
                let _ = context.arc(x, y, radius + 3.0, 0.0, std::f64::consts::TAU);
                context.set_stroke_style_str("white");
                context.set_line_width(2.5);
                context.stroke();
                context.set_global_alpha(alpha);
            }
            if gated {
                context.begin_path();
                let _ = context.arc(x, y, radius + 2.5, 0.0, std::f64::consts::TAU);
                context.set_stroke_style_str("#ffcf4a");
                context.set_line_width(1.5);
                context.stroke();
            }
            layer_drawn += 1;
        }
        drawn.insert(layer.summary.name.clone(), layer_drawn);
    }
    context.set_global_alpha(1.0);
    drawn
}
#[cfg(feature = "ui-label-edit")]
fn rasterize_label_brush(shape: [u32; 2], points: Vec<[f64; 2]>, diameter: f64) -> Vec<[u32; 2]> {
    blockflow_label_edit::rasterize_brush(
        shape,
        &blockflow_label_edit::BrushStroke { points, diameter },
    )
}

#[cfg(not(feature = "ui-label-edit"))]
fn rasterize_label_brush(
    _shape: [u32; 2],
    _points: Vec<[f64; 2]>,
    _diameter: f64,
) -> Vec<[u32; 2]> {
    Vec::new()
}
