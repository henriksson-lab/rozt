use std::time::Instant;

use tokio::sync::oneshot;

use crate::render::frame::model::{
    FrameRenderFailure, FrameRenderFailureKind, FrameRenderRequest, FrameSceneAuthority,
    RenderResult, VolumeRenderWork,
};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum SessionId {
    Socket(u64),
    View(
        u128,
        newvolim_protocol::RenderClientId,
        newvolim_protocol::RenderStreamId,
    ),
}

pub(crate) struct FrameJob {
    pub(crate) admission: FrameAdmission,
    pub(crate) scene: FrameSceneAuthority,
    pub(crate) request: FrameRenderRequest,
}

pub(crate) struct FrameAdmission {
    pub(crate) admitted_at: Instant,
    pub(crate) request_generation: u64,
    pub(crate) session_id: SessionId,
    pub(crate) response: oneshot::Sender<RenderResult>,
}

impl FrameJob {
    pub(crate) fn session_id(&self) -> SessionId {
        self.admission.session_id
    }
    pub(crate) fn request_generation(&self) -> u64 {
        self.admission.request_generation
    }
    pub(crate) fn render_work(&self) -> VolumeRenderWork {
        self.request.render_work
    }
    pub(crate) fn reject(self, kind: FrameRenderFailureKind, message: &'static str) {
        let _ = self
            .admission
            .response
            .send(Err(FrameRenderFailure::new(kind, message)));
    }
}

pub(crate) enum RenderDispatchCommand {
    Render(FrameJob),
    CancelPending(SessionId),
    Close(SessionId),
}
