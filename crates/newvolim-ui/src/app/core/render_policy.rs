//! Pure sizing and latency policy for interactive volume rendering.

pub(in crate::app) const MIN_VOLUME_ZOOM: f32 = 0.02;
const INTERACTION_SETTLE_MS: u32 = 110;
// Keep server-rendered interaction below the point where remote input starts to feel discrete.
// Settled frames are full-resolution and do not use this budget; this controls only replaceable
// previews while the camera is moving.
pub(in crate::app) const INTERACTION_TARGET_MS: f64 = 50.0;
pub(in crate::app) const INTERACTION_SCALE_RANGE: (f64, f64) = (0.20, 0.75);
const INTERACTION_DELIVERY_TARGET_MS: f64 = 16.0;
pub(in crate::app) const VOLUME_FRAME_ENVELOPE_BYTES: usize = 16;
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

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::app) struct InteractiveTransportObservation {
    pub(in crate::app) sample_scale: f64,
    pub(in crate::app) smoothed_wall_ms: f64,
    pub(in crate::app) server_ms: f64,
    pub(in crate::app) delivery_ms: f64,
    pub(in crate::app) encode_ms: f64,
    pub(in crate::app) wire_bytes: u64,
    pub(in crate::app) codec: newvolim_protocol::FrameCodec,
    pub(in crate::app) lossy_allowed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::app) struct InteractiveTransportDecision {
    pub(in crate::app) scale: f64,
    pub(in crate::app) lossy_quality: Option<u8>,
    pub(in crate::app) throughput_mbps: f64,
}

/// Joint render/delivery controller for supersedable volume previews.
///
/// Resolution absorbs both renderer latency and measured transfer latency. Lossy WebP is selected
/// only when the measured delivery cost is large enough to repay encoding work; a lossy sample
/// whose encode cost consumes its delivery saving immediately falls back to lossless. Final frames
/// never call this policy and remain lossless by construction.
pub(in crate::app) fn interactive_transport_decision(
    observation: InteractiveTransportObservation,
) -> InteractiveTransportDecision {
    let wall_adjustment = (INTERACTION_TARGET_MS / observation.smoothed_wall_ms.max(0.1))
        .sqrt()
        .clamp(0.75, 1.25);
    let delivery_adjustment = if observation.delivery_ms > INTERACTION_DELIVERY_TARGET_MS {
        (INTERACTION_DELIVERY_TARGET_MS / observation.delivery_ms)
            .sqrt()
            .clamp(0.75, 1.0)
    } else {
        1.0
    };
    let scale = (observation.sample_scale * wall_adjustment * delivery_adjustment)
        .clamp(INTERACTION_SCALE_RANGE.0, INTERACTION_SCALE_RANGE.1);
    let throughput_mbps = if observation.delivery_ms >= 1.0 {
        observation.wire_bytes as f64 * 8.0 / observation.delivery_ms / 1_000.0
    } else {
        0.0
    };
    let encode_is_repaid = match observation.codec {
        newvolim_protocol::FrameCodec::LossyWebp => {
            observation.delivery_ms > observation.encode_ms * 1.25
        }
        // A lossless sample does not yet measure lossy CPU cost. Admit one trial only when the
        // link is clearly dominant; the next lossy sample either confirms or rejects it.
        newvolim_protocol::FrameCodec::Png | newvolim_protocol::FrameCodec::LosslessWebp => {
            observation.delivery_ms >= 30.0
        }
    };
    let lossy_worthwhile = observation.lossy_allowed
        && observation.delivery_ms >= 18.0
        && encode_is_repaid
        && observation.server_ms < INTERACTION_TARGET_MS * 1.5;
    let lossy_quality = lossy_worthwhile.then(|| {
        if observation.delivery_ms >= 55.0 {
            55
        } else if observation.delivery_ms >= 30.0 {
            65
        } else {
            75
        }
    });
    InteractiveTransportDecision {
        scale,
        lossy_quality,
        throughput_mbps,
    }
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

#[cfg(test)]
mod tests {
    use super::{interactive_transport_decision, InteractiveTransportObservation};
    use newvolim_protocol::FrameCodec;

    #[test]
    fn local_fast_frames_grow_without_paying_for_lossy_encoding() {
        let decision = interactive_transport_decision(InteractiveTransportObservation {
            sample_scale: 0.5,
            smoothed_wall_ms: 45.0,
            server_ms: 35.0,
            delivery_ms: 5.0,
            encode_ms: 2.0,
            wire_bytes: 80_000,
            codec: FrameCodec::LosslessWebp,
            lossy_allowed: true,
        });
        assert!(decision.scale > 0.5);
        assert_eq!(decision.lossy_quality, None);
    }

    #[test]
    fn network_bound_frames_reduce_scale_and_select_lower_quality() {
        let decision = interactive_transport_decision(InteractiveTransportObservation {
            sample_scale: 0.5,
            smoothed_wall_ms: 140.0,
            server_ms: 30.0,
            delivery_ms: 80.0,
            encode_ms: 3.0,
            wire_bytes: 500_000,
            codec: FrameCodec::LosslessWebp,
            lossy_allowed: true,
        });
        assert!(decision.scale < 0.5);
        assert_eq!(decision.lossy_quality, Some(55));
        assert!((decision.throughput_mbps - 50.0).abs() < 0.01);
    }

    #[test]
    fn expensive_lossy_encoding_falls_back_to_lossless() {
        let decision = interactive_transport_decision(InteractiveTransportObservation {
            sample_scale: 0.5,
            smoothed_wall_ms: 90.0,
            server_ms: 60.0,
            delivery_ms: 20.0,
            encode_ms: 19.0,
            wire_bytes: 40_000,
            codec: FrameCodec::LossyWebp,
            lossy_allowed: true,
        });
        assert_eq!(decision.lossy_quality, None);
    }
}
