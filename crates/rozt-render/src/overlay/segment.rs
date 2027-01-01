//! Depth-tested track-segment rasterization.

use super::camera::ProjectionCamera;
use super::marker_model::MarkerSegment;
use super::math::dot;
use super::math::MAX_MARKER_RADIUS_PIXELS;

/// The most stamps one segment may take, so a segment crossing the camera plane cannot stall
/// a frame.
const MAX_SEGMENT_STAMPS: usize = 8192;

/// Splat trail segments into a finished frame as depth-tested lines.
///
/// The line is stamped once per screen pixel along its length. Each stamp is a 3-D point on the
/// segment, projected exactly, so its depth is correct under perspective. A stamp pixel is drawn
/// only in front of `depth`, blended by the segment's alpha, and lowers `depth` so markers
/// behind a line stay behind it. A segment partly behind the camera is clipped to the part in
/// front. Returns how many segments covered at least one pixel.
pub fn splat_segments(
    rgba: &mut [u8],
    depth: &mut [f32],
    width: u32,
    height: u32,
    camera: &ProjectionCamera,
    segments: &[MarkerSegment],
) -> Result<usize, String> {
    let pixels = width as usize * height as usize;
    if rgba.len() != pixels * 4 || depth.len() != pixels {
        return Err("segment splat needs matching colour and depth attachments".into());
    }
    let near = |point: [f32; 3]| {
        let relative = [
            point[0] - camera.origin[0],
            point[1] - camera.origin[1],
            point[2] - camera.origin[2],
        ];
        dot(relative, camera.forward)
    };
    let lerp = |a: [f32; 3], b: [f32; 3], s: f32| {
        [
            a[0] + (b[0] - a[0]) * s,
            a[1] + (b[1] - a[1]) * s,
            a[2] + (b[2] - a[2]) * s,
        ]
    };
    let mut drawn = 0_usize;
    for segment in segments {
        if segment.rgba[3] == 0 {
            continue;
        }
        // Clip to the part in front of the camera.
        let (mut a, mut b) = (segment.from_zyx, segment.to_zyx);
        let (da, db) = (near(a), near(b));
        let epsilon = 1e-3_f32;
        if !da.is_finite() || !db.is_finite() || (da <= epsilon && db <= epsilon) {
            continue;
        }
        if da <= epsilon {
            a = lerp(a, b, (epsilon - da) / (db - da));
        } else if db <= epsilon {
            b = lerp(a, b, (epsilon - da) / (db - da));
        }
        let (Some(pa), Some(pb)) = (
            camera.project(a, width, height),
            camera.project(b, width, height),
        ) else {
            continue;
        };
        let length =
            ((pb.pixel[0] - pa.pixel[0]).powi(2) + (pb.pixel[1] - pa.pixel[1]).powi(2)).sqrt();
        if !length.is_finite() {
            continue;
        }
        let stamps = (length.ceil() as usize + 1).min(MAX_SEGMENT_STAMPS);
        let radius = (segment.width_pixels.max(1.0) * 0.5).min(MAX_MARKER_RADIUS_PIXELS);
        let reach = radius.ceil() as i64;
        let alpha = f32::from(segment.rgba[3]) / 255.0;
        let mut any = false;
        for step in 0..=stamps {
            let s = step as f32 / stamps as f32;
            let Some(projection) = camera.project(lerp(a, b, s), width, height) else {
                continue;
            };
            let [cx, cy] = projection.pixel;
            let (px, py) = (cx.round() as i64, cy.round() as i64);
            for y in py - reach..=py + reach {
                if y < 0 || y >= i64::from(height) {
                    continue;
                }
                for x in px - reach..=px + reach {
                    if x < 0 || x >= i64::from(width) {
                        continue;
                    }
                    let (dx, dy) = (x as f32 - cx, y as f32 - cy);
                    if dx * dx + dy * dy > radius * radius + 0.25 {
                        continue;
                    }
                    let index = y as usize * width as usize + x as usize;
                    if projection.ray_distance >= depth[index] {
                        continue;
                    }
                    depth[index] = projection.ray_distance;
                    let out = &mut rgba[index * 4..index * 4 + 4];
                    for channel in 0..3 {
                        out[channel] = (f32::from(segment.rgba[channel]) * alpha
                            + f32::from(out[channel]) * (1.0 - alpha))
                            .round() as u8;
                    }
                    out[3] = (255.0 * alpha + f32::from(out[3]) * (1.0 - alpha)).round() as u8;
                    any = true;
                }
            }
        }
        drawn += usize::from(any);
    }
    Ok(drawn)
}
