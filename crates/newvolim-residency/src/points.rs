//! Detection markers in the 3D view.
//!
//! Object tables (cFos-scale cell lists: 10^5–10^6 rows) are drawn as sphere-shaded screen-space
//! discs splatted on the CPU into a finished volume frame. Scene compositors use
//! [`overlay_marker_set`] so objects inside an opaque volume remain visible; the lower-level
//! depth-tested routines remain available for ordering markers and track segments against each
//! other. The same code runs on the server and in the browser, so both paths draw identical
//! markers.
//!
//! Positions are Palace-local physical coordinates in ZYX order: the level-zero voxel position
//! times the level-zero spacing, without the NGFF translation — exactly what the fitted camera
//! basis (`palace_frame::CameraRayBasis`, the plan's [`crate::RayCamera`]) projects. The ray
//! distance of a projection supplies the private marker depth buffer used to order overlapping
//! objects and track segments.

use crate::RayCamera;

/// The fitted perspective camera, as the volume frame used it. All vectors are ZYX.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProjectionCamera {
    pub origin: [f32; 3],
    pub forward: [f32; 3],
    pub right: [f32; 3],
    pub up: [f32; 3],
    pub focal_scale: f32,
}

impl From<&RayCamera> for ProjectionCamera {
    fn from(camera: &RayCamera) -> Self {
        Self {
            origin: camera.origin_zyx,
            forward: camera.forward_zyx,
            right: camera.right_zyx,
            up: camera.up_zyx,
            focal_scale: camera.focal_scale,
        }
    }
}

/// One projected marker centre.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MarkerProjection {
    pub pixel: [f32; 2],
    /// Distance along the unit camera ray, comparable with the first-opacity attachment.
    pub ray_distance: f32,
    /// Distance along the camera's forward axis, which sets the perspective scale.
    pub forward_distance: f32,
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

impl ProjectionCamera {
    /// Project one ZYX point. This is `palace_frame::project_point_with_basis`, restated
    /// without its vector types so it also compiles for the browser.
    pub fn project(&self, point: [f32; 3], width: u32, height: u32) -> Option<MarkerProjection> {
        if point.iter().any(|value| !value.is_finite()) || width == 0 || height == 0 {
            return None;
        }
        let relative = [
            point[0] - self.origin[0],
            point[1] - self.origin[1],
            point[2] - self.origin[2],
        ];
        let forward_distance = dot(relative, self.forward);
        if !forward_distance.is_finite() || forward_distance <= f32::EPSILON {
            return None;
        }
        let aspect = width as f32 / height as f32;
        let horizontal = dot(relative, self.right) / (forward_distance * aspect * self.focal_scale);
        let vertical = dot(relative, self.up) / (forward_distance * self.focal_scale);
        let ray_distance = dot(relative, relative).sqrt();
        if !horizontal.is_finite() || !vertical.is_finite() || !ray_distance.is_finite() {
            return None;
        }
        Some(MarkerProjection {
            pixel: [
                ((horizontal + 1.0) * 0.5 * width as f32) - 0.5,
                ((1.0 - vertical) * 0.5 * height as f32) - 0.5,
            ],
            ray_distance,
            forward_distance,
        })
    }

    /// Screen pixels per physical unit at a forward distance.
    pub fn pixels_per_unit(&self, forward_distance: f32, height: u32) -> f32 {
        0.5 * height as f32 / (forward_distance * self.focal_scale)
    }
}

/// One marker: where, how big and what colour.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MarkerPoint {
    /// Palace-local physical ZYX position (level-zero voxel × level-zero spacing).
    pub position_zyx: [f32; 3],
    /// Physical sphere radius, or `0` for a marker of constant screen size.
    pub radius_world: f32,
    /// Minimum on-screen radius in frame pixels (the whole radius when `radius_world` is 0).
    pub radius_pixels: f32,
    pub rgba: [u8; 4],
}

/// How many of one overlay's matching objects a marker set carries.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MarkerLayerStats {
    /// Objects matching the overlay's filters (before decimation).
    pub total: u64,
    /// Objects actually carried (after deterministic decimation).
    pub shown: u64,
}

/// One straight piece of a track trail between two detections.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MarkerSegment {
    /// Palace-local physical ZYX end points, like [`MarkerPoint::position_zyx`].
    pub from_zyx: [f32; 3],
    pub to_zyx: [f32; 3],
    /// Line width in frame pixels.
    pub width_pixels: f32,
    /// Colour; alpha fades the line over whatever lies behind it.
    pub rgba: [u8; 4],
}

/// The markers of every visible object overlay plus per-overlay counts, and the trail
/// segments of overlays that asked for them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MarkerSet {
    pub layers: Vec<MarkerLayerStats>,
    pub points: Vec<MarkerPoint>,
    pub segments: Vec<MarkerSegment>,
}

/// Version 1 has no segment count and no segments; it is still decoded.
const MARKER_MAGIC_V1: &[u8; 8] = b"RZMARK01";
const MARKER_MAGIC: &[u8; 8] = b"RZMARK02";
const MARKER_BYTES: usize = 24;
const SEGMENT_BYTES: usize = 32;
/// The splat never draws a disc larger than this, whatever the camera distance.
pub const MAX_MARKER_RADIUS_PIXELS: f32 = 48.0;
/// Nor smaller: a sub-pixel cell still lights one pixel.
pub const MIN_MARKER_RADIUS_PIXELS: f32 = 0.6;

impl MarkerSet {
    pub fn shown(&self) -> u64 {
        self.layers.iter().map(|layer| layer.shown).sum()
    }

    pub fn total(&self) -> u64 {
        self.layers.iter().map(|layer| layer.total).sum()
    }

    /// Little-endian wire form: magic, layer count, point count, segment count, per layer
    /// (total, shown) as `u64`, then per point ZYX position, world radius, pixel radius as
    /// `f32` and RGBA, then per segment both ZYX end points and the width as `f32` and RGBA.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(
            20 + self.layers.len() * 16
                + self.points.len() * MARKER_BYTES
                + self.segments.len() * SEGMENT_BYTES,
        );
        out.extend_from_slice(MARKER_MAGIC);
        out.extend_from_slice(&(self.layers.len() as u32).to_le_bytes());
        out.extend_from_slice(&(self.points.len() as u32).to_le_bytes());
        out.extend_from_slice(&(self.segments.len() as u32).to_le_bytes());
        for layer in &self.layers {
            out.extend_from_slice(&layer.total.to_le_bytes());
            out.extend_from_slice(&layer.shown.to_le_bytes());
        }
        for point in &self.points {
            for value in point.position_zyx {
                out.extend_from_slice(&value.to_le_bytes());
            }
            out.extend_from_slice(&point.radius_world.to_le_bytes());
            out.extend_from_slice(&point.radius_pixels.to_le_bytes());
            out.extend_from_slice(&point.rgba);
        }
        for segment in &self.segments {
            for value in segment.from_zyx.into_iter().chain(segment.to_zyx) {
                out.extend_from_slice(&value.to_le_bytes());
            }
            out.extend_from_slice(&segment.width_pixels.to_le_bytes());
            out.extend_from_slice(&segment.rgba);
        }
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        let take = |at: usize, len: usize| -> Result<&[u8], String> {
            bytes
                .get(at..at.checked_add(len).ok_or("marker offset overflows")?)
                .ok_or_else(|| "marker set is truncated".to_owned())
        };
        let version_one = match take(0, 8)? {
            magic if magic == MARKER_MAGIC => false,
            magic if magic == MARKER_MAGIC_V1 => true,
            _ => return Err("not a marker set".into()),
        };
        let u32_at = |at: usize| -> Result<u32, String> {
            Ok(u32::from_le_bytes(
                take(at, 4)?.try_into().expect("four bytes"),
            ))
        };
        let u64_at = |at: usize| -> Result<u64, String> {
            Ok(u64::from_le_bytes(
                take(at, 8)?.try_into().expect("eight bytes"),
            ))
        };
        let f32_at = |at: usize| -> Result<f32, String> {
            Ok(f32::from_le_bytes(
                take(at, 4)?.try_into().expect("four bytes"),
            ))
        };
        let layer_count = u32_at(8)? as usize;
        let point_count = u32_at(12)? as usize;
        let (segment_count, header) = if version_one {
            (0, 16)
        } else {
            (u32_at(16)? as usize, 20)
        };
        let points_at = header + layer_count * 16;
        let segments_at = points_at
            .checked_add(
                point_count
                    .checked_mul(MARKER_BYTES)
                    .ok_or("too many markers")?,
            )
            .ok_or("too many markers")?;
        let expected = segments_at
            .checked_add(
                segment_count
                    .checked_mul(SEGMENT_BYTES)
                    .ok_or("too many segments")?,
            )
            .ok_or("too many segments")?;
        if bytes.len() != expected {
            return Err(format!(
                "marker set has {} bytes, expected {expected}",
                bytes.len()
            ));
        }
        let mut layers = Vec::with_capacity(layer_count);
        for index in 0..layer_count {
            let at = header + index * 16;
            layers.push(MarkerLayerStats {
                total: u64_at(at)?,
                shown: u64_at(at + 8)?,
            });
        }
        let mut points = Vec::with_capacity(point_count);
        for index in 0..point_count {
            let at = points_at + index * MARKER_BYTES;
            let rgba = take(at + 20, 4)?;
            points.push(MarkerPoint {
                position_zyx: [f32_at(at)?, f32_at(at + 4)?, f32_at(at + 8)?],
                radius_world: f32_at(at + 12)?,
                radius_pixels: f32_at(at + 16)?,
                rgba: [rgba[0], rgba[1], rgba[2], rgba[3]],
            });
        }
        let mut segments = Vec::with_capacity(segment_count);
        for index in 0..segment_count {
            let at = segments_at + index * SEGMENT_BYTES;
            let rgba = take(at + 28, 4)?;
            segments.push(MarkerSegment {
                from_zyx: [f32_at(at)?, f32_at(at + 4)?, f32_at(at + 8)?],
                to_zyx: [f32_at(at + 12)?, f32_at(at + 16)?, f32_at(at + 20)?],
                width_pixels: f32_at(at + 24)?,
                rgba: [rgba[0], rgba[1], rgba[2], rgba[3]],
            });
        }
        Ok(Self {
            layers,
            points,
            segments,
        })
    }
}

/// Splat a whole marker set: trail segments first, then markers over them.
pub fn splat_marker_set(
    rgba: &mut [u8],
    depth: &mut [f32],
    width: u32,
    height: u32,
    camera: &ProjectionCamera,
    set: &MarkerSet,
) -> Result<usize, String> {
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

/// The colour of a frame pixel whose ray met nothing (the raymarchers leave it transparent),
/// used for every pixel of a frame with no visible image layer.
pub const EMPTY_FRAME_RGBA: [u8; 4] = [0, 0, 0, 0];

/// An empty frame of the right size: background colour and no first-opacity hit anywhere.
pub fn empty_frame(width: u32, height: u32) -> (Vec<u8>, Vec<f32>) {
    let pixels = width as usize * height as usize;
    (EMPTY_FRAME_RGBA.repeat(pixels), vec![f32::INFINITY; pixels])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn camera() -> ProjectionCamera {
        // Looking down +Z (ZYX index 0) from z = -10, X to the right, Y up.
        ProjectionCamera {
            origin: [-10.0, 0.0, 0.0],
            forward: [1.0, 0.0, 0.0],
            right: [0.0, 0.0, 1.0],
            up: [0.0, 1.0, 0.0],
            focal_scale: 0.5,
        }
    }

    #[test]
    fn projection_matches_the_fitted_camera_convention() {
        let projection = camera().project([0.0, 0.0, 0.0], 64, 32).unwrap();
        assert_eq!(projection.pixel, [31.5, 15.5]);
        assert_eq!(projection.ray_distance, 10.0);
        assert!(camera().project([-20.0, 0.0, 0.0], 64, 32).is_none());
        // Up is screen-up: a positive Y lands on a smaller row.
        let above = camera().project([0.0, 1.0, 0.0], 64, 32).unwrap();
        assert!(above.pixel[1] < 15.5);
    }

    #[test]
    fn splat_respects_volume_depth_and_marker_order() {
        let (width, height) = (32_u32, 32_u32);
        let (mut rgba, mut depth) = empty_frame(width, height);
        let near = MarkerPoint {
            position_zyx: [0.0, 0.0, 0.0],
            radius_world: 0.0,
            radius_pixels: 3.0,
            rgba: [255, 0, 0, 255],
        };
        let far = MarkerPoint {
            position_zyx: [5.0, 0.0, 0.0],
            radius_pixels: 6.0,
            rgba: [0, 255, 0, 255],
            ..near
        };
        // Far drawn first, then near overwrites the centre.
        let drawn = splat_markers(
            &mut rgba,
            &mut depth,
            width,
            height,
            &camera(),
            &[far, near],
        )
        .unwrap();
        assert_eq!(drawn, 2);
        let centre = (16 * 32 + 16) * 4;
        assert!(
            rgba[centre] > 0 && rgba[centre + 1] == 0,
            "near marker wins at the centre"
        );
        // Far's rim, beyond near's radius, stays green.
        let rim = (16 * 32 + 21) * 4;
        assert!(rgba[rim + 1] > 0);
        // Reversed order: the z-buffer gives the same picture.
        let (mut rgba2, mut depth2) = empty_frame(width, height);
        splat_markers(
            &mut rgba2,
            &mut depth2,
            width,
            height,
            &camera(),
            &[near, far],
        )
        .unwrap();
        assert_eq!(rgba, rgba2);

        // An opaque volume surface in front of both hides them.
        let (mut rgba3, _) = empty_frame(width, height);
        let mut wall = vec![5.0_f32; (width * height) as usize];
        let drawn = splat_markers(
            &mut rgba3,
            &mut wall,
            width,
            height,
            &camera(),
            &[near, far],
        )
        .unwrap();
        assert_eq!(drawn, 0);
        assert!(rgba3.chunks(4).all(|pixel| pixel == EMPTY_FRAME_RGBA));
    }

    #[test]
    fn scene_overlay_draws_objects_over_an_opaque_volume_and_orders_them_by_depth() {
        let (width, height) = (32_u32, 32_u32);
        let mut rgba = [12, 34, 56, 255].repeat((width * height) as usize);
        let near = MarkerPoint {
            position_zyx: [0.0, 0.0, 0.0],
            radius_world: 0.0,
            radius_pixels: 3.0,
            rgba: [255, 0, 0, 255],
        };
        let far = MarkerPoint {
            position_zyx: [5.0, 0.0, 0.0],
            radius_pixels: 6.0,
            rgba: [0, 255, 0, 255],
            ..near
        };
        let set = MarkerSet {
            points: vec![far, near],
            ..MarkerSet::default()
        };

        assert_eq!(
            overlay_marker_set(&mut rgba, width, height, &camera(), &set).unwrap(),
            2
        );
        let centre = (16 * 32 + 16) * 4;
        assert!(rgba[centre] > 0 && rgba[centre + 1] == 0);
        let rim = (16 * 32 + 21) * 4;
        assert!(rgba[rim + 1] > 0);
    }

    #[test]
    fn world_radius_scales_with_distance_and_tiny_markers_light_a_pixel() {
        let cam = camera();
        let (width, height) = (64_u32, 64_u32);
        let count = |position: f32, radius_world: f32| {
            let (mut rgba, mut depth) = empty_frame(width, height);
            splat_markers(
                &mut rgba,
                &mut depth,
                width,
                height,
                &cam,
                &[MarkerPoint {
                    position_zyx: [position, 0.0, 0.0],
                    radius_world,
                    radius_pixels: 0.0,
                    rgba: [9, 9, 9, 255],
                }],
            )
            .unwrap();
            depth.iter().filter(|value| value.is_finite()).count()
        };
        assert!(count(0.0, 0.5) > count(20.0, 0.5));
        assert!((1..=4).contains(&count(1000.0, 0.001)));
    }

    #[test]
    fn marker_sets_round_trip_and_reject_truncation() {
        let set = MarkerSet {
            layers: vec![MarkerLayerStats {
                total: 500_000,
                shown: 2,
            }],
            points: vec![
                MarkerPoint {
                    position_zyx: [1.0, 2.0, 3.0],
                    radius_world: 1.5,
                    radius_pixels: 1.0,
                    rgba: [1, 2, 3, 4],
                },
                MarkerPoint {
                    position_zyx: [4.0, 5.0, 6.5],
                    radius_world: 0.0,
                    radius_pixels: 4.0,
                    rgba: [5, 6, 7, 255],
                },
            ],
            segments: vec![MarkerSegment {
                from_zyx: [1.0, 2.0, 3.0],
                to_zyx: [4.0, 5.0, 6.5],
                width_pixels: 2.0,
                rgba: [9, 8, 7, 200],
            }],
        };
        let bytes = set.encode();
        assert_eq!(MarkerSet::decode(&bytes).unwrap(), set);
        assert!(MarkerSet::decode(&bytes[..bytes.len() - 1]).is_err());
        assert_eq!(set.total(), 500_000);
        assert_eq!(set.shown(), 2);
    }

    #[test]
    fn version_one_marker_sets_still_decode() {
        let set = MarkerSet {
            layers: vec![MarkerLayerStats { total: 1, shown: 1 }],
            points: vec![MarkerPoint {
                position_zyx: [1.0, 2.0, 3.0],
                radius_world: 0.0,
                radius_pixels: 2.0,
                rgba: [1, 2, 3, 255],
            }],
            segments: Vec::new(),
        };
        let mut bytes = set.encode();
        bytes[..8].copy_from_slice(MARKER_MAGIC_V1);
        bytes.drain(16..20);
        assert_eq!(MarkerSet::decode(&bytes).unwrap(), set);
    }

    #[test]
    fn segments_are_depth_tested_blended_and_clipped_at_the_camera() {
        let (width, height) = (32_u32, 32_u32);
        let across = MarkerSegment {
            from_zyx: [0.0, 0.0, -3.0],
            to_zyx: [0.0, 0.0, 3.0],
            width_pixels: 2.0,
            rgba: [0, 0, 255, 255],
        };
        let (mut rgba, mut depth) = empty_frame(width, height);
        assert_eq!(
            splat_segments(&mut rgba, &mut depth, width, height, &camera(), &[across]).unwrap(),
            1
        );
        // A horizontal line through the centre row, exact depth 10 in the middle.
        let centre = 16 * 32 + 16;
        assert_eq!(rgba[centre * 4 + 2], 255);
        assert!((depth[centre] - 10.0).abs() < 0.05);
        assert_eq!(
            rgba[(4 * 32 + 16) * 4 + 2],
            0,
            "rows far from the line stay empty"
        );

        // A marker behind the line does not cover it.
        let behind = MarkerPoint {
            position_zyx: [5.0, 0.0, 0.0],
            radius_world: 0.0,
            radius_pixels: 4.0,
            rgba: [255, 0, 0, 255],
        };
        let set = MarkerSet {
            layers: Vec::new(),
            points: vec![behind],
            segments: vec![across],
        };
        let (mut rgba2, mut depth2) = empty_frame(width, height);
        splat_marker_set(&mut rgba2, &mut depth2, width, height, &camera(), &set).unwrap();
        assert_eq!(rgba2[centre * 4 + 2], 255);
        assert_eq!(rgba2[centre * 4], 0);

        // Half alpha over an empty frame gives half the colour.
        let faded = MarkerSegment {
            rgba: [0, 0, 200, 128],
            ..across
        };
        let (mut rgba3, mut depth3) = empty_frame(width, height);
        splat_segments(&mut rgba3, &mut depth3, width, height, &camera(), &[faded]).unwrap();
        assert!((99..=101).contains(&rgba3[centre * 4 + 2]));

        // Behind the camera: nothing; crossing it: only the front part.
        let hidden = MarkerSegment {
            from_zyx: [-20.0, 0.0, -1.0],
            to_zyx: [-15.0, 0.0, 1.0],
            ..across
        };
        let crossing = MarkerSegment {
            from_zyx: [-20.0, 0.0, 0.0],
            to_zyx: [0.0, 0.0, 0.0],
            ..across
        };
        let (mut rgba4, mut depth4) = empty_frame(width, height);
        assert_eq!(
            splat_segments(&mut rgba4, &mut depth4, width, height, &camera(), &[hidden]).unwrap(),
            0
        );
        splat_segments(
            &mut rgba4,
            &mut depth4,
            width,
            height,
            &camera(),
            &[crossing],
        )
        .unwrap();
        assert!(depth4.iter().all(|d| !d.is_finite() || *d > 0.0));
    }
}
