//! Depth-tested marker-disc rasterization.

use super::camera::ProjectionCamera;
use super::marker_model::MarkerPoint;
use super::math::{MAX_MARKER_RADIUS_PIXELS, MIN_MARKER_RADIUS_PIXELS};

/// Splat markers into a finished frame.
///
/// `depth` holds the frame's first-opacity ray distance per pixel (`+∞` where the ray hit
/// nothing, and all `+∞` for an empty frame). A marker pixel is drawn only where its sphere
/// surface lies in front of both the volume and every marker drawn so far, and `depth` is
/// lowered to it — so a later pass (annotations) is occluded by markers too. Marker colour is
/// opaque and shaded as a sphere lit from the camera. Returns how many markers covered at least
/// one pixel.
pub fn splat_markers(
    rgba: &mut [u8],
    depth: &mut [f32],
    width: u32,
    height: u32,
    camera: &ProjectionCamera,
    points: &[MarkerPoint],
) -> Result<usize, String> {
    let pixels = width as usize * height as usize;
    if rgba.len() != pixels * 4 || depth.len() != pixels {
        return Err("marker splat needs matching colour and depth attachments".into());
    }
    let (w, h) = (width as f32, height as f32);
    let mut drawn = 0_usize;
    for point in points {
        let Some(projection) = camera.project(point.position_zyx, width, height) else {
            continue;
        };
        let scale = camera.pixels_per_unit(projection.forward_distance, height);
        let radius = (point.radius_world.max(0.0) * scale)
            .max(point.radius_pixels)
            .clamp(MIN_MARKER_RADIUS_PIXELS, MAX_MARKER_RADIUS_PIXELS);
        if !radius.is_finite() || !scale.is_finite() || scale <= 0.0 {
            continue;
        }
        let [cx, cy] = projection.pixel;
        if cx + radius < -0.5
            || cy + radius < -0.5
            || cx - radius > w - 0.5
            || cy - radius > h - 0.5
        {
            continue;
        }
        // The displayed disc's physical radius: sphere depth follows what is drawn.
        let depth_radius = radius / scale;
        let x0 = (cx - radius).round().max(0.0) as u32;
        let x1 = ((cx + radius).round().max(0.0) as u32).min(width - 1);
        let y0 = (cy - radius).round().max(0.0) as u32;
        let y1 = ((cy + radius).round().max(0.0) as u32).min(height - 1);
        let inverse = 1.0 / (radius * radius);
        let mut any = false;
        for y in y0..=y1 {
            let dy = y as f32 - cy;
            let row = y as usize * width as usize;
            for x in x0..=x1 {
                let dx = x as f32 - cx;
                let mut rho = (dx * dx + dy * dy) * inverse;
                if rho > 1.0 {
                    // A disc smaller than a pixel still lights the pixel nearest its centre.
                    if radius >= 1.0 || x != cx.round() as u32 || y != cy.round() as u32 {
                        continue;
                    }
                    rho = 0.0;
                }
                let bulge = (1.0 - rho).sqrt();
                let surface = projection.ray_distance - depth_radius * bulge;
                let index = row + x as usize;
                if surface >= depth[index] {
                    continue;
                }
                depth[index] = surface;
                let shade = 0.55 + 0.45 * bulge;
                let out = &mut rgba[index * 4..index * 4 + 4];
                out[0] = (point.rgba[0] as f32 * shade) as u8;
                out[1] = (point.rgba[1] as f32 * shade) as u8;
                out[2] = (point.rgba[2] as f32 * shade) as u8;
                out[3] = 255;
                any = true;
            }
        }
        drawn += usize::from(any);
    }
    Ok(drawn)
}
