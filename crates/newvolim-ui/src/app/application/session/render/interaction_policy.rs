use crate::app::core::render_identity::VolumeProfileKey;
use crate::app::core::render_policy::{
    interactive_transport_decision, InteractiveTransportObservation, INTERACTION_SCALE_RANGE,
    VOLUME_FRAME_ENVELOPE_BYTES,
};
use crate::app::services::render_store::{
    RenderCommand, RenderStore, VolumeInteractionProfile, VolumeInteractionTelemetry,
    VolumeRequestStart,
};
use newvolim_protocol::{BinaryVolumeFrame, FrameProgress};

pub(super) struct FrameTimingSample {
    pub(super) render_ms: f64,
    pub(super) refinement_ms: f64,
    pub(super) queue_ms: f64,
    pub(super) server_ms: f64,
}

/// Owns latency sampling and adaptive interactive-resolution policy.
pub(super) struct VolumeInteractionPolicy;

impl VolumeInteractionPolicy {
    pub(super) fn observe(
        render: RenderStore,
        frame: &BinaryVolumeFrame,
        request_start: Option<&VolumeRequestStart>,
        received_ms: f64,
        preview_profile: Option<VolumeProfileKey>,
        lossy_allowed: bool,
    ) -> FrameTimingSample {
        let render_ms = f64::from(frame.timings.render_ms);
        let refinement_ms = f64::from(frame.timings.refinement_ms);
        let queue_ms = f64::from(frame.timings.queue_ms);
        let server_ms = (render_ms + refinement_ms + queue_ms).max(0.0);
        let interaction_sample = request_start
            .filter(|start| start.interactive)
            .map(|start| {
                let wall_ms = (received_ms - start.started_ms).max(0.1);
                (
                    start.profile_key.clone(),
                    start.scale,
                    wall_ms,
                    (wall_ms - server_ms).max(0.0),
                )
            })
            .or_else(|| {
                (frame.progress == FrameProgress::Preview).then(|| {
                    let profile_key = preview_profile
                        .expect("preview frames provide an interaction profile authority");
                    let scale = render
                        .interaction()
                        .profiles()
                        .get(&profile_key)
                        .map_or(INTERACTION_SCALE_RANGE.0, |profile| profile.scale);
                    (profile_key, scale, server_ms.max(0.1), 0.0)
                })
            });
        if let Some((profile_key, sample_scale, wall_ms, delivery_ms)) = interaction_sample {
            let old_profile = render.interaction().profiles().get(&profile_key).copied();
            let smoothed_wall = old_profile
                .and_then(|profile| profile.telemetry)
                .map(|old| old.wall_ms * 0.65 + wall_ms * 0.35)
                .unwrap_or(wall_ms);
            let wire_bytes = frame.color.len()
                + frame.depth.as_ref().map_or(0, Vec::len)
                + VOLUME_FRAME_ENVELOPE_BYTES
                + newvolim_protocol::VOLUME_HEADER_BYTES;
            let decision = interactive_transport_decision(InteractiveTransportObservation {
                sample_scale,
                smoothed_wall_ms: smoothed_wall,
                server_ms,
                delivery_ms,
                encode_ms: f64::from(frame.timings.encode_ms),
                wire_bytes: wire_bytes as u64,
                codec: frame.codec,
                lossy_allowed,
            });
            let telemetry = VolumeInteractionTelemetry {
                wall_ms: smoothed_wall,
                server_ms,
                delivery_ms,
                scale: sample_scale,
                wire_bytes: wire_bytes as u64,
                encode_ms: f64::from(frame.timings.encode_ms),
                throughput_mbps: decision.throughput_mbps,
                codec: frame.codec,
            };
            render.apply(RenderCommand::InteractionProfileSampled {
                key: profile_key,
                profile: VolumeInteractionProfile {
                    scale: decision.scale,
                    telemetry: Some(telemetry),
                    settled_ms: old_profile.and_then(|profile| profile.settled_ms),
                    lossy_quality: decision.lossy_quality,
                },
                scale: decision.scale,
                telemetry,
            });
        }
        FrameTimingSample {
            render_ms,
            refinement_ms,
            queue_ms,
            server_ms,
        }
    }
}
