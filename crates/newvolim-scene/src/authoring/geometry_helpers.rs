// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use super::*;

/// A ring with its first point repeated at the end, for stroking.
pub(super) fn closed(ring: &[Point]) -> Vec<Point> {
    let mut out = ring.to_vec();
    match (out.first().copied(), out.last().copied()) {
        (Some(first), Some(last)) if first != last => out.push(first),
        _ => {}
    }
    out
}

pub(super) fn ring_area(ring: &[Point]) -> f64 {
    let mut sum = 0.0;
    for i in 0..ring.len() {
        let a = ring[i];
        let b = ring[(i + 1) % ring.len()];
        sum += a[0] * b[1] - b[0] * a[1];
    }
    sum / 2.0
}

/// Even-odd point-in-polygon over every ring, so a hole excludes.
pub(super) fn inside(rings: &[Ring], x: f64, y: f64) -> bool {
    let mut within = false;
    for ring in rings {
        let mut crossings = false;
        for i in 0..ring.len() {
            let a = ring[i];
            let b = ring[(i + 1) % ring.len()];
            if (a[1] > y) != (b[1] > y) {
                let at = (b[0] - a[0]) * (y - a[1]) / (b[1] - a[1]) + a[0];
                if x < at {
                    crossings = !crossings;
                }
            }
        }
        // Exterior and holes alike flip the answer, which is exactly the
        // even-odd rule: inside the outer ring and inside a hole is outside.
        within ^= crossings;
    }
    within
}

pub(super) fn distance_to_segment(x: f64, y: f64, a: Point, b: Point) -> f64 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let length = dx * dx + dy * dy;
    let t = if length > 0.0 {
        (((x - a[0]) * dx + (y - a[1]) * dy) / length).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let (cx, cy) = (a[0] + t * dx, a[1] + t * dy);
    ((x - cx).powi(2) + (y - cy).powi(2)).sqrt()
}
