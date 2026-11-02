use crate::session::LocalSession;

/// Place a point annotation exactly on a physical world ray at `distance` from its origin
/// and return its id. The point is not rounded to a voxel: the pick tests reason about
/// distances of hundredths of a micron either side of a first-opacity surface, and the pick
/// itself compares the exact closest-approach distance against the frame's `f32` depth.
pub(in crate::routes::tests) fn place_on_ray(
    session: &mut LocalSession,
    label: &str,
    origin: [f64; 3],
    direction: [f64; 3],
    distance: f64,
) -> u64 {
    let physical = std::array::from_fn(|axis| origin[axis] + direction[axis] * distance);
    session
        .add_point_annotation_physical(label, physical)
        .unwrap()
        .id
        .0
}

/// Entry and exit distances of a physical world ray through the fixture's level-zero box:
/// 128x128x32 voxels at 0.26x0.26x0.29 um with no translation, voxel-centred (half a voxel
/// either side of the first and last voxel positions), as `layer_world_box` builds it.
pub(in crate::routes::tests) fn fixture_box_crossing(
    origin: [f64; 3],
    direction: [f64; 3],
) -> Option<(f64, f64)> {
    let spacing = [0.26, 0.26, 0.29];
    let minimum = spacing.map(|s| -0.5 * s);
    let maximum = [127.5 * 0.26, 127.5 * 0.26, 31.5 * 0.29];
    let mut near = 0.0_f64;
    let mut far = f64::INFINITY;
    for axis in 0..3 {
        if direction[axis].abs() < 1e-12 {
            if origin[axis] < minimum[axis] || origin[axis] > maximum[axis] {
                return None;
            }
            continue;
        }
        let first = (minimum[axis] - origin[axis]) / direction[axis];
        let second = (maximum[axis] - origin[axis]) / direction[axis];
        near = near.max(first.min(second));
        far = far.min(first.max(second));
    }
    (far >= near).then_some((near, far))
}

/// The pixel whose ray leaves the most room on both sides of the route's first-opacity
/// surface inside the fixture box, with that ray and its entry/surface/exit distances. The
/// annotations are placed exactly on the ray at half the room, so the margin against the
/// surface is half the room; 0.02 um of room keeps that margin three orders above the
/// `f32` depth's resolution at these distances. Little room is the fixture's nature: its
/// volume begins at the entry face on nearly every ray, so a route sampling every 0.13 um
/// puts its surface 0.065 um in, and the server's saturating transfer under a voxel.
pub(in crate::routes::tests) fn roomiest_pixel(
    pixels: usize,
    ray: impl Fn(usize) -> ([f64; 3], [f64; 3]),
    depth: impl Fn(usize) -> f64,
) -> (usize, [f64; 3], [f64; 3], f64, f64, f64) {
    let mut best: Option<(usize, [f64; 3], [f64; 3], f64, f64, f64, f64)> = None;
    for pixel in 0..pixels {
        let surface = depth(pixel);
        if !surface.is_finite() {
            continue;
        }
        let (origin, direction) = ray(pixel);
        let Some((near, far)) = fixture_box_crossing(origin, direction) else {
            continue;
        };
        let room = (surface - near).min(far - surface);
        if best.is_none_or(|current| room > current.6) {
            best = Some((pixel, origin, direction, near, surface, far, room));
        }
    }
    let (pixel, origin, direction, near, surface, far, room) =
        best.expect("the fixture camera must find volume on at least one ray");
    assert!(
        room >= 0.02,
        "no ray has 0.02 um of room on both sides of its surface (best {room})"
    );
    (pixel, origin, direction, near, surface, far)
}
