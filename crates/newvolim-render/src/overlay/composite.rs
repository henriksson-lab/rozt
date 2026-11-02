//! Render-owned composition of masks, track segments, and markers with volume frames.

use super::camera::{camera_ray, ProjectionCamera};
use super::marker::splat_markers;
use super::mask::{
    mask_normal, mask_ray_hit, mask_screen_bounds, mask_shade, raycast_masks,
    raycast_masks_with_volume_depth,
};
use super::segment::splat_segments;
use super::set::MarkerSet;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};

/// The colour of a frame pixel whose ray met nothing.
pub const EMPTY_FRAME_RGBA: [u8; 4] = [0, 0, 0, 0];

/// Backend-neutral CPU overlay record kind. Backend adapters convert this exhaustive render
/// contract into Palace/WGPU-specific packets; renderer-core never owns a backend packet type.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SceneOverlayPassKind {
    MaskSamples,
    OrderedLayers,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SceneOverlayPass {
    pub kind: SceneOverlayPassKind,
    pub words: Arc<[u32]>,
}

/// Camera-dependent CPU overlay fragments, reusable without a volume-frame readback.
#[derive(Clone, Debug, PartialEq)]
pub struct SceneOverlayFragments {
    pub id: u64,
    pub width: u32,
    pub height: u32,
    pub passes: Arc<[SceneOverlayPass]>,
}

impl SceneOverlayFragments {
    pub const MAX_BYTES: usize = 256 * 1024 * 1024;
}

/// An empty frame of the right size: transparent background and no first-opacity hit.
pub fn empty_frame(width: u32, height: u32) -> (Vec<u8>, Vec<f32>) {
    let pixels = width as usize * height as usize;
    (EMPTY_FRAME_RGBA.repeat(pixels), vec![f32::INFINITY; pixels])
}

/// Splat a whole marker set: masks first, then trail segments and markers.
pub fn splat_marker_set(
    rgba: &mut [u8],
    depth: &mut [f32],
    width: u32,
    height: u32,
    camera: &ProjectionCamera,
    set: &MarkerSet,
) -> Result<usize, String> {
    raycast_masks(rgba, depth, width, height, camera, &set.masks)?;
    splat_segments(rgba, depth, width, height, camera, &set.segments)?;
    splat_markers(rgba, depth, width, height, camera, &set.points)
}

/// Draw a marker set over a finished scene without letting the intensity volume hide objects.
///
/// The temporary depth attachment starts at infinity, so it orders trail segments and marker
/// spheres against each other while remaining independent of the volume's first-opacity
/// attachment. This is the public scene-overlay contract used by both rendering routes.
pub fn overlay_marker_set(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    camera: &ProjectionCamera,
    set: &MarkerSet,
) -> Result<usize, String> {
    let pixels = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| "marker overlay dimensions overflow usize".to_owned())?;
    if rgba.len() != pixels.saturating_mul(4) {
        return Err("marker overlay needs a matching colour attachment".into());
    }
    let mut marker_depth = vec![f32::INFINITY; pixels];
    splat_marker_set(rgba, &mut marker_depth, width, height, camera, set)
}

/// Sample independent overlay fragments before image rendering. No volume colour/depth
/// is needed: the GPU resolves these records against the original image attachments.
/// Mask-only passes retain every successively nearer mask in declaration order,
/// including transparent masks, so their legacy alpha/depth semantics remain exact.
pub fn prepare_scene_overlay_fragments(
    width: u32,
    height: u32,
    camera: &ProjectionCamera,
    set: &MarkerSet,
) -> Result<SceneOverlayFragments, String> {
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);
    let pixels = width
        .checked_mul(height)
        .filter(|n| *n > 0)
        .ok_or("invalid overlay frame dimensions")?;
    let mut passes = Vec::new();
    if set.points.is_empty() && set.segments.is_empty() {
        let mut total_bytes = 0usize;
        for mask in &set.masks {
            let Some([x0, y0, x1, y1]) = mask_screen_bounds(mask, camera, width, height) else {
                continue;
            };
            let mut words = Vec::new();
            for y in y0..y1 {
                for x in x0..x1 {
                    let ray = camera_ray(camera, x, y, width, height);
                    let Some((distance, voxel)) = mask_ray_hit(mask, camera.origin, ray) else {
                        continue;
                    };
                    let shade = if mask.shaded {
                        let n = mask_normal(mask, voxel[0], voxel[1], voxel[2]);
                        let r = mask
                            .placement
                            .rotate([n[2] as f64, n[1] as f64, n[0] as f64]);
                        mask_shade([r[2] as f32, r[1] as f32, r[0] as f32], ray)
                    } else {
                        1.
                    };
                    words.extend([
                        y * width + x,
                        distance.to_bits(),
                        u32::from_le_bytes(mask.color_at(voxel)),
                        shade.to_bits(),
                    ]);
                    if total_bytes.saturating_add(words.len() * 4)
                        > SceneOverlayFragments::MAX_BYTES
                    {
                        return Err("scene-overlay fragment budget exceeded".into());
                    }
                }
            }
            total_bytes += words.len() * 4;
            if !words.is_empty() {
                passes.push(SceneOverlayPass {
                    kind: SceneOverlayPassKind::MaskSamples,
                    words: words.into(),
                });
            }
        }
    } else {
        let (mut masks, mut mask_depth) = empty_frame(width, height);
        raycast_masks(
            &mut masks,
            &mut mask_depth,
            width,
            height,
            camera,
            &set.masks,
        )?;
        let (mut objects, mut object_depth) = empty_frame(width, height);
        splat_segments(
            &mut objects,
            &mut object_depth,
            width,
            height,
            camera,
            &set.segments,
        )?;
        splat_markers(
            &mut objects,
            &mut object_depth,
            width,
            height,
            camera,
            &set.points,
        )?;
        let mut words = Vec::new();
        for i in 0..pixels as usize {
            if mask_depth[i] == f32::INFINITY && object_depth[i] == f32::INFINITY {
                continue;
            }
            words.extend([
                i as u32,
                mask_depth[i].to_bits(),
                u32::from_le_bytes(masks[i * 4..i * 4 + 4].try_into().unwrap()),
                object_depth[i].to_bits(),
                u32::from_le_bytes(objects[i * 4..i * 4 + 4].try_into().unwrap()),
            ]);
            if words.len() * 4 > SceneOverlayFragments::MAX_BYTES {
                return Err("scene-overlay fragment budget exceeded".into());
            }
        }
        passes.push(SceneOverlayPass {
            kind: SceneOverlayPassKind::OrderedLayers,
            words: Arc::from(words),
        });
    }
    Ok(SceneOverlayFragments {
        id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        width,
        height,
        passes: passes.into(),
    })
}

/// Composite masks, points and trails with the image volume in ray-distance order.
pub fn overlay_marker_set_with_volume_depth(
    rgba: &mut [u8],
    volume_depth: &[f32],
    width: u32,
    height: u32,
    camera: &ProjectionCamera,
    set: &MarkerSet,
) -> Result<usize, String> {
    let pixels = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| "marker overlay dimensions overflow usize".to_owned())?;
    if rgba.len() != pixels.saturating_mul(4) || volume_depth.len() != pixels {
        return Err("marker overlay needs matching colour and volume-depth attachments".into());
    }
    if set.points.is_empty() && set.segments.is_empty() {
        let mut mask_depth = vec![f32::INFINITY; pixels];
        return raycast_masks_with_volume_depth(
            rgba,
            &mut mask_depth,
            Some(volume_depth),
            width,
            height,
            camera,
            &set.masks,
        );
    }
    if set.masks.is_empty() {
        let mut object_rgba = vec![0_u8; pixels * 4];
        let mut object_depth = vec![f32::INFINITY; pixels];
        let mut covered = splat_segments(
            &mut object_rgba,
            &mut object_depth,
            width,
            height,
            camera,
            &set.segments,
        )?;
        covered += splat_markers(
            &mut object_rgba,
            &mut object_depth,
            width,
            height,
            camera,
            &set.points,
        )?;
        for index in 0..pixels {
            let at = index * 4;
            let volume: [u8; 4] = rgba[at..at + 4].try_into().expect("RGBA pixel");
            let object: [u8; 4] = object_rgba[at..at + 4].try_into().expect("RGBA pixel");
            let mut resolved = [0_u8; 4];
            if object_depth[index] > volume_depth[index] {
                composite_rgba_over(&mut resolved, object);
                composite_rgba_over(&mut resolved, volume);
            } else {
                composite_rgba_over(&mut resolved, volume);
                composite_rgba_over(&mut resolved, object);
            }
            rgba[at..at + 4].copy_from_slice(&resolved);
        }
        return Ok(covered);
    }
    // Each overlay family first produces a colour and ray-distance attachment. Previously masks
    // were composited into the volume before points and trails used a fresh depth buffer, which
    // made every object appear above even a physically nearer mask.
    let mut mask_rgba = vec![0_u8; pixels * 4];
    let mut mask_depth = vec![f32::INFINITY; pixels];
    let mut covered = raycast_masks(
        &mut mask_rgba,
        &mut mask_depth,
        width,
        height,
        camera,
        &set.masks,
    )?;
    let mut object_rgba = vec![0_u8; pixels * 4];
    let mut object_depth = vec![f32::INFINITY; pixels];
    covered += splat_segments(
        &mut object_rgba,
        &mut object_depth,
        width,
        height,
        camera,
        &set.segments,
    )?;
    covered += splat_markers(
        &mut object_rgba,
        &mut object_depth,
        width,
        height,
        camera,
        &set.points,
    )?;
    for index in 0..pixels {
        let at = index * 4;
        let mut fragments = [
            (
                volume_depth[index],
                rgba[at..at + 4].try_into().expect("RGBA pixel"),
            ),
            (
                mask_depth[index],
                mask_rgba[at..at + 4].try_into().expect("RGBA pixel"),
            ),
            (
                object_depth[index],
                object_rgba[at..at + 4].try_into().expect("RGBA pixel"),
            ),
        ];
        fragments.sort_by(|left, right| {
            right
                .0
                .partial_cmp(&left.0)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let mut resolved = [0_u8; 4];
        for (_, fragment) in fragments {
            composite_rgba_over(&mut resolved, fragment);
        }
        rgba[at..at + 4].copy_from_slice(&resolved);
    }
    Ok(covered)
}

fn composite_rgba_over(destination: &mut [u8; 4], source: [u8; 4]) {
    if source[3] == 0 {
        return;
    }
    // Exact byte-domain source-over, also implemented by Palace's marker resolver. Besides
    // making CPU and Vulkan overlays identical, this avoids architecture/driver-dependent FMA
    // rounding while preserving round-to-nearest semantics.
    let inverse_source_alpha = 255_u32 - u32::from(source[3]);
    let alpha_numerator =
        u32::from(source[3]) * 255 + u32::from(destination[3]) * inverse_source_alpha;
    for channel in 0..3 {
        let numerator = u32::from(source[channel]) * u32::from(source[3]) * 255
            + u32::from(destination[channel]) * u32::from(destination[3]) * inverse_source_alpha;
        destination[channel] = ((numerator + alpha_numerator / 2) / alpha_numerator) as u8;
    }
    destination[3] = ((alpha_numerator + 127) / 255) as u8;
}
