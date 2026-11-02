//! Pure sizing and latency policy for interactive volume rendering.

pub(in crate::app) const MIN_VOLUME_ZOOM: f32 = 0.25;
const INTERACTION_SETTLE_MS: u32 = 110;
pub(in crate::app) const INTERACTION_TARGET_MS: f64 = 75.0;
pub(in crate::app) const INTERACTION_SCALE_RANGE: (f64, f64) = (0.20, 0.75);
const INTERACTION_SCALE_BUCKETS: [f64; 6] = [0.20, 0.25, 1.0 / 3.0, 0.50, 2.0 / 3.0, 0.75];

pub(in crate::app) fn scaled_preview_size(size: (u32, u32), scale: f64) -> (u32, u32) {
    let scale = scale.clamp(INTERACTION_SCALE_RANGE.0, INTERACTION_SCALE_RANGE.1);
    (
        (f64::from(size.0) * scale).ceil().max(1.0) as u32,
        (f64::from(size.1) * scale).ceil().max(1.0) as u32,
    )
}

pub(in crate::app) fn nearest_interaction_scale_bucket(scale: f64) -> f64 {
    INTERACTION_SCALE_BUCKETS
        .into_iter()
        .min_by(|left, right| (scale - left).abs().total_cmp(&(scale - right).abs()))
        .unwrap_or(INTERACTION_SCALE_BUCKETS[0])
}

pub(in crate::app) fn interaction_settle_delay_ms(last_settled_ms: Option<f64>) -> u32 {
    last_settled_ms
        .filter(|milliseconds| milliseconds.is_finite() && *milliseconds >= 0.0)
        .map(|milliseconds| (110.0 + milliseconds * 0.35).clamp(110.0, 450.0) as u32)
        .unwrap_or(INTERACTION_SETTLE_MS)
}

pub(in crate::app) fn fit_size_to_aspect(
    size: (u32, u32),
    aspect_width: u32,
    aspect_height: u32,
) -> (u32, u32) {
    let (width, height) = size;
    let aspect_width = u64::from(aspect_width.max(1));
    let aspect_height = u64::from(aspect_height.max(1));
    if u64::from(width) * aspect_height > u64::from(height) * aspect_width {
        (
            (u64::from(height) * aspect_width / aspect_height).max(1) as u32,
            height,
        )
    } else {
        (
            width,
            (u64::from(width) * aspect_height / aspect_width).max(1) as u32,
        )
    }
}
