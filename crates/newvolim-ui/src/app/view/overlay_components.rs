//! SAM mask raster and outline views.
use crate::app::core::sam_mask_raster::rasterize_label_brush;
use crate::app::features::measurements::gating_state::point_in_polygon as ui_point_in_polygon;
use leptos::prelude::*;
use newvolim_protocol::{
    SamMaskMode, SamMaskShape, SamMaskStroke, SamMaskTilePlanes, SamPromptSet, SamRleMask,
    SAM_MASK_TILE_SIDE,
};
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
