// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use super::*;

#[derive(Default)]
pub(super) struct PendingJobs {
    pub(super) by_session: HashMap<SessionId, FrameJob>,
    pub(super) order: VecDeque<SessionId>,
}

impl PendingJobs {
    pub(super) fn close(&mut self, session_id: SessionId) {
        self.order.retain(|queued| *queued != session_id);
        if let Some(job) = self.by_session.remove(&session_id) {
            let _ = job.response.send(Err(SESSION_CLOSED_MESSAGE.to_owned()));
        }
    }

    pub(super) fn take_next(&mut self) -> Option<FrameJob> {
        let position = self
            .order
            .iter()
            .position(|session| {
                matches!(
                    self.by_session.get(session).map(|job| job.render_work),
                    Some(VolumeRenderWork::Present(VolumeRenderIntent::Interactive))
                )
            })
            .or_else(|| {
                self.order.iter().position(|session| {
                    self.by_session
                        .get(session)
                        .is_some_and(|job| job.render_work != VolumeRenderWork::Refine)
                })
            })
            .unwrap_or(0);
        let session_id = self.order.remove(position)?;
        self.by_session.remove(&session_id)
    }
}
