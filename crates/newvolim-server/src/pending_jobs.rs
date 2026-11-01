use super::{FrameJob, HashMap, SessionId, VecDeque, VolumeRenderIntent, VolumeRenderWork};

/// There is still only one non-cancellable Palace render at a time, but one noisy WebSocket
/// client must not evict another client's newest pending view. Bound the number of independently
/// retained sessions so this protection cannot become an unbounded queue.
pub(super) const MAX_PENDING_SESSIONS: usize = 8;
pub(super) const PENDING_SESSION_LIMIT_MESSAGE: &str =
    "render session queue is full; retry the newest view";
pub(super) const SUPERSEDED_MESSAGE: &str = "superseded by a newer frame request";
pub(super) const SESSION_CLOSED_MESSAGE: &str = "frame session closed";

#[derive(Default)]
pub(super) struct PendingJobs {
    pub(super) by_session: HashMap<SessionId, FrameJob>,
    pub(super) order: VecDeque<SessionId>,
}

impl PendingJobs {
    /// Admit the newest frame for a session without letting one client monopolize the queue.
    pub(super) fn admit(&mut self, job: FrameJob) {
        let session_id = job.session_id;
        if let Some(existing) = self.by_session.get(&session_id) {
            if job.request_generation < existing.request_generation {
                let _ = job.response.send(Err(SUPERSEDED_MESSAGE.to_owned()));
                return;
            }
            if job.render_work == VolumeRenderWork::Refine
                && existing.render_work != VolumeRenderWork::Refine
            {
                let _ = job.response.send(Err(SUPERSEDED_MESSAGE.to_owned()));
                return;
            }
        }
        if let Some(replaced) = self.by_session.remove(&session_id) {
            self.by_session.insert(session_id, job);
            let _ = replaced.response.send(Err(SUPERSEDED_MESSAGE.to_owned()));
        } else if self.by_session.len() < MAX_PENDING_SESSIONS {
            self.by_session.insert(session_id, job);
            self.order.push_back(session_id);
        } else {
            let _ = job
                .response
                .send(Err(PENDING_SESSION_LIMIT_MESSAGE.to_owned()));
        }
    }

    pub(super) fn close(&mut self, session_id: SessionId) {
        self.order.retain(|queued| *queued != session_id);
        if let Some(job) = self.by_session.remove(&session_id) {
            let _ = job.response.send(Err(SESSION_CLOSED_MESSAGE.to_owned()));
        }
    }

    pub(super) fn cancel(&mut self, session_id: SessionId) {
        self.order.retain(|queued| *queued != session_id);
        if let Some(job) = self.by_session.remove(&session_id) {
            let _ = job.response.send(Err(SUPERSEDED_MESSAGE.to_owned()));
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
