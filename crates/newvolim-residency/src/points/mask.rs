//! Selected-mask ray casting and mask-surface shading.

use super::camera::{camera_ray, ProjectionCamera};
use super::mask_model::MaskVolume;
use super::math::{dot, normalize};

pub(super) fn mask_normal(mask: &MaskVolume, x: i32, y: i32, z: i32) -> [f32; 3] {
    let weights = [1.0_f32, 2.0, 1.0];
    let mut xyz = [0.0_f32; 3];
    let class = mask.class_at(x, y, z);
    let same = |x, y, z| (mask.class_at(x, y, z) == class) as u8 as f32;
    for oz in -1..=1 {
        for oy in -1..=1 {
            let weight = weights[(oz + 1) as usize] * weights[(oy + 1) as usize];
            xyz[0] += weight * (same(x - 1, y + oy, z + oz) - same(x + 1, y + oy, z + oz));
        }
    }
    for oz in -1..=1 {
        for ox in -1..=1 {
            let weight = weights[(oz + 1) as usize] * weights[(ox + 1) as usize];
            xyz[1] += weight * (same(x + ox, y - 1, z + oz) - same(x + ox, y + 1, z + oz));
        }
    }
    for oy in -1..=1 {
        for ox in -1..=1 {
            let weight = weights[(oy + 1) as usize] * weights[(ox + 1) as usize];
            xyz[2] += weight * (same(x + ox, y + oy, z - 1) - same(x + ox, y + oy, z + 1));
        }
    }
    for axis in 0..3 {
        xyz[axis] /= mask.voxel_size_xyz[axis].max(f32::EPSILON);
    }
    normalize([xyz[2], xyz[1], xyz[0]]).unwrap_or([0.0; 3])
}

/// Selected masks are closed voxel boundaries, but surface-only masks can expose either side of
/// a boundary (and imperfect segmentations can contain sheets). Orient the normal toward the
/// camera for lighting so the same surface has the same brightness from either side.
pub(super) fn mask_shade(normal: [f32; 3], camera_ray: [f32; 3]) -> f32 {
    let facing = dot(normal, camera_ray.map(|value| -value)).abs().min(1.0);
    0.28 + 0.72 * facing
}

pub(super) fn mask_ray_hit(
    mask: &MaskVolume,
    origin_zyx: [f32; 3],
    direction_zyx: [f32; 3],
) -> Option<(f32, [i32; 3])> {
    if mask.dimensions_xyz.contains(&0)
        || (0..3).any(|axis| mask.occupied_min_xyz[axis] >= mask.occupied_max_xyz[axis])
        || mask
            .voxel_size_xyz
            .iter()
            .any(|value| *value <= 0.0 || !value.is_finite())
    {
        return None;
    }
    let native_origin = mask.placement.inverse_point([
        origin_zyx[2] as f64,
        origin_zyx[1] as f64,
        origin_zyx[0] as f64,
    ]);
    let native_direction = mask.placement.inverse_rotate([
        direction_zyx[2] as f64,
        direction_zyx[1] as f64,
        direction_zyx[0] as f64,
    ]);
    let origin =
        std::array::from_fn::<_, 3, _>(|d| native_origin[d] as f32 / mask.voxel_size_xyz[d]);
    let direction =
        std::array::from_fn::<_, 3, _>(|d| native_direction[d] as f32 / mask.voxel_size_xyz[d]);
    let mut enter = 0.0_f32;
    let mut exit = f32::INFINITY;
    for axis in 0..3 {
        let minimum = mask.occupied_min_xyz[axis] as f32;
        let maximum = mask.occupied_max_xyz[axis] as f32;
        if direction[axis].abs() <= f32::EPSILON {
            if origin[axis] < minimum || origin[axis] > maximum {
                return None;
            }
            continue;
        }
        let mut near = (minimum - origin[axis]) / direction[axis];
        let mut far = (maximum - origin[axis]) / direction[axis];
        if near > far {
            std::mem::swap(&mut near, &mut far);
        }
        enter = enter.max(near);
        exit = exit.min(far);
    }
    if enter > exit || exit < 0.0 {
        return None;
    }
    let mut distance = enter.max(0.0) + 1e-4;
    let start: [f32; 3] = std::array::from_fn(|axis| origin[axis] + direction[axis] * distance);
    let mut voxel: [i32; 3] = std::array::from_fn(|axis| {
        (start[axis].floor() as i32).clamp(
            mask.occupied_min_xyz[axis] as i32,
            mask.occupied_max_xyz[axis] as i32 - 1,
        )
    });
    let step: [i32; 3] = direction.map(|value| if value >= 0.0 { 1 } else { -1 });
    let delta: [f32; 3] = direction.map(|value| {
        if value.abs() <= f32::EPSILON {
            f32::INFINITY
        } else {
            1.0 / value.abs()
        }
    });
    let mut next: [f32; 3] = std::array::from_fn(|axis| {
        if direction[axis].abs() <= f32::EPSILON {
            f32::INFINITY
        } else {
            let boundary = if step[axis] > 0 {
                voxel[axis] as f32 + 1.0
            } else {
                voxel[axis] as f32
            };
            (boundary - origin[axis]) / direction[axis]
        }
    });
    while distance <= exit {
        if mask.included(voxel[0], voxel[1], voxel[2]) {
            return Some((distance, voxel));
        }
        let axis = if next[0] <= next[1] && next[0] <= next[2] {
            0
        } else if next[1] <= next[2] {
            1
        } else {
            2
        };
        distance = next[axis];
        next[axis] += delta[axis];
        voxel[axis] += step[axis];
        if voxel[axis] < mask.occupied_min_xyz[axis] as i32
            || voxel[axis] >= mask.occupied_max_xyz[axis] as i32
        {
            break;
        }
    }
    None
}

/// Ray cast selected masks as coherent voxel volumes. This shared CPU implementation keeps
/// server and browser frames identical; it can later become a compute pass without changing the
/// wire representation or selection contract.
fn composite_mask_pixel(out: &mut [u8], rgb: [f32; 3], alpha: f32, in_front: bool) {
    let destination_alpha = f32::from(out[3]) / 255.0;
    let output_alpha = if in_front {
        alpha + destination_alpha * (1.0 - alpha)
    } else {
        destination_alpha + alpha * (1.0 - destination_alpha)
    };
    for channel in 0..3 {
        let destination = f32::from(out[channel]);
        let premultiplied = if in_front {
            rgb[channel] * alpha + destination * destination_alpha * (1.0 - alpha)
        } else {
            destination * destination_alpha + rgb[channel] * alpha * (1.0 - destination_alpha)
        };
        out[channel] = if output_alpha <= f32::EPSILON {
            0
        } else {
            (premultiplied / output_alpha).round() as u8
        };
    }
    out[3] = (output_alpha * 255.0).round() as u8;
}

/// Conservative pixel rectangle of a mask's occupied voxel box. A box crossing the camera plane
/// falls back to the full frame; otherwise small selected masks avoid casting rays through pixels
/// they cannot cover.
pub(super) fn mask_screen_bounds(
    mask: &MaskVolume,
    camera: &ProjectionCamera,
    width: u32,
    height: u32,
) -> Option<[u32; 4]> {
    if width == 0
        || height == 0
        || (0..3).any(|axis| mask.occupied_min_xyz[axis] >= mask.occupied_max_xyz[axis])
    {
        return None;
    }
    let mut minimum = [f32::INFINITY; 2];
    let mut maximum = [f32::NEG_INFINITY; 2];
    for z in [mask.occupied_min_xyz[2], mask.occupied_max_xyz[2]] {
        for y in [mask.occupied_min_xyz[1], mask.occupied_max_xyz[1]] {
            for x in [mask.occupied_min_xyz[0], mask.occupied_max_xyz[0]] {
                let world = mask.placement.transform_point([
                    x as f64 * mask.voxel_size_xyz[0] as f64,
                    y as f64 * mask.voxel_size_xyz[1] as f64,
                    z as f64 * mask.voxel_size_xyz[2] as f64,
                ]);
                let point_zyx = [world[2] as f32, world[1] as f32, world[0] as f32];
                let Some(projected) = camera.project(point_zyx, width, height) else {
                    return Some([0, 0, width, height]);
                };
                for axis in 0..2 {
                    minimum[axis] = minimum[axis].min(projected.pixel[axis]);
                    maximum[axis] = maximum[axis].max(projected.pixel[axis]);
                }
            }
        }
    }
    let x0 = (minimum[0].floor() as i64 - 1).clamp(0, i64::from(width));
    let y0 = (minimum[1].floor() as i64 - 1).clamp(0, i64::from(height));
    let x1 = (maximum[0].ceil() as i64 + 2).clamp(0, i64::from(width));
    let y1 = (maximum[1].ceil() as i64 + 2).clamp(0, i64::from(height));
    (x0 < x1 && y0 < y1).then_some([x0 as u32, y0 as u32, x1 as u32, y1 as u32])
}

pub(super) fn raycast_masks_with_volume_depth(
    rgba: &mut [u8],
    depth: &mut [f32],
    volume_depth: Option<&[f32]>,
    width: u32,
    height: u32,
    camera: &ProjectionCamera,
    masks: &[MaskVolume],
) -> Result<usize, String> {
    let pixels = width as usize * height as usize;
    if rgba.len() != pixels * 4
        || depth.len() != pixels
        || volume_depth.is_some_and(|depth| depth.len() != pixels)
    {
        return Err("mask ray cast needs matching colour and depth attachments".into());
    }
    let mut covered = 0usize;
    for mask in masks {
        let Some([x0, y0, x1, y1]) = mask_screen_bounds(mask, camera, width, height) else {
            continue;
        };
        for y in y0..y1 {
            for x in x0..x1 {
                let ray = camera_ray(camera, x, y, width, height);
                let index = (y as usize * width as usize) + x as usize;
                let Some((distance, voxel)) = mask_ray_hit(mask, camera.origin, ray) else {
                    continue;
                };
                if distance >= depth[index] {
                    continue;
                }
                let shade = if mask.shaded {
                    let normal = mask_normal(mask, voxel[0], voxel[1], voxel[2]);
                    let rotated = mask.placement.rotate([
                        normal[2] as f64,
                        normal[1] as f64,
                        normal[0] as f64,
                    ]);
                    mask_shade(
                        [rotated[2] as f32, rotated[1] as f32, rotated[0] as f32],
                        ray,
                    )
                } else {
                    1.0
                };
                let color = mask.color_at(voxel);
                let alpha = f32::from(color[3]) / 255.0;
                let out = &mut rgba[index * 4..index * 4 + 4];
                let in_front = volume_depth.is_none_or(|depth| distance <= depth[index]);
                composite_mask_pixel(
                    out,
                    [
                        f32::from(color[0]) * shade,
                        f32::from(color[1]) * shade,
                        f32::from(color[2]) * shade,
                    ],
                    alpha,
                    in_front,
                );
                depth[index] = distance;
                covered += 1;
            }
        }
    }
    Ok(covered)
}

/// Ray cast masks into an empty/private depth attachment. This is retained for callers that do
/// not have a paired image-volume depth attachment.
pub fn raycast_masks(
    rgba: &mut [u8],
    depth: &mut [f32],
    width: u32,
    height: u32,
    camera: &ProjectionCamera,
    masks: &[MaskVolume],
) -> Result<usize, String> {
    raycast_masks_with_volume_depth(rgba, depth, None, width, height, camera, masks)
}
