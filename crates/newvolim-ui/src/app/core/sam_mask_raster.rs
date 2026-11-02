//! Pure SAM prompt rasterization shared by application requests and canvas presentation.

use newvolim_protocol::{
    SamMaskMode, SamMaskShape, SamMaskStroke, SamMaskTilePlanes, SamPromptSet, SAM_MASK_TILE_SIDE,
};
use std::collections::{HashMap, HashSet};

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
                            SamMaskShape::Polygon => point_in_polygon(point, &stroke.points),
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
        plane[byte] |= mask
    } else {
        plane[byte] &= !mask
    }
}

fn point_in_polygon(point: [f64; 2], vertices: &[[f64; 2]]) -> bool {
    if vertices.len() < 3 {
        return false;
    }
    let mut inside = false;
    let mut previous = vertices.len() - 1;
    for current in 0..vertices.len() {
        let a = vertices[current];
        let b = vertices[previous];
        if (a[1] > point[1]) != (b[1] > point[1])
            && point[0] < (b[0] - a[0]) * (point[1] - a[1]) / (b[1] - a[1]) + a[0]
        {
            inside = !inside;
        }
        previous = current;
    }
    inside
}

pub(in crate::app) fn sam_prompts_can_preview(prompts: &SamPromptSet) -> bool {
    prompts.points.iter().any(|point| point.positive)
        || !prompts.boxes.is_empty()
        || !prompts.mask_strokes.is_empty()
}

#[cfg(feature = "ui-label-edit")]
pub(in crate::app) fn rasterize_label_brush(
    shape: [u32; 2],
    points: Vec<[f64; 2]>,
    diameter: f64,
) -> Vec<[u32; 2]> {
    blockflow_label_edit::rasterize_brush(
        shape,
        &blockflow_label_edit::BrushStroke { points, diameter },
    )
}

#[cfg(not(feature = "ui-label-edit"))]
pub(in crate::app) fn rasterize_label_brush(
    _shape: [u32; 2],
    _points: Vec<[f64; 2]>,
    _diameter: f64,
) -> Vec<[u32; 2]> {
    Vec::new()
}
