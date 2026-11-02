use crate::app::services::render_store::{RenderCommand, RenderStore, VolumeRequestStart};
use newvolim_protocol::BinaryVolumeFrame;

pub(super) struct AdmittedBinaryFrame {
    pub(super) request_start: Option<VolumeRequestStart>,
    pub(super) latest_request: bool,
}

/// Sole monotonic admission boundary for binary server frames.
pub(super) struct BinaryFrameAdmission;

impl BinaryFrameAdmission {
    pub(super) fn admit(
        render: RenderStore,
        frame: &BinaryVolumeFrame,
    ) -> Option<AdmittedBinaryFrame> {
        let request_id = frame.request_id;
        let expected_scene = render
            .transport()
            .wire_scene()
            .map(|(revision, _)| revision);
        let request_start = render
            .transport()
            .request_start()
            .filter(|start| start.request_id == request_id);
        let latest_request = request_start.as_ref().is_some_and(|start| {
            !start.owner_token.cancelled()
                && render
                    .transport()
                    .lifecycle()
                    .accepts(start.lifecycle_token, &start.presentation_key)
        });
        if frame.view_generation != request_id
            || expected_scene != Some(frame.scene_revision)
            || request_id <= render.transport().last_presented_request()
        {
            render.apply(RenderCommand::SupersededFrameObserved);
            return None;
        }
        render.apply(RenderCommand::PresentedRequestAdvanced(request_id));
        Some(AdmittedBinaryFrame {
            request_start,
            latest_request,
        })
    }
}
