use crate::render::dispatcher::model::{FrameJob, SessionId};
use crate::render::frame::model::FrameRenderFailureKind;
use crate::render::frame::model::VolumeRenderWork;
use newvolim_protocol::VolumeRenderIntent;
use std::collections::{HashMap, VecDeque};

/// There is still only one non-cancellable Palace render at a time, but one noisy WebSocket
/// client must not evict another client's newest pending view. Bound the number of independently
/// retained sessions so this protection cannot become an unbounded queue.
pub(crate) const MAX_PENDING_SESSIONS: usize = 8;
pub(crate) const PENDING_SESSION_LIMIT_MESSAGE: &str =
    "render session queue is full; retry the newest view";
pub(crate) const SUPERSEDED_MESSAGE: &str = "superseded by a newer frame request";
pub(crate) const SESSION_CLOSED_MESSAGE: &str = "frame session closed";

#[derive(Default)]
pub(crate) struct PendingJobs {
    pub(crate) by_session: HashMap<SessionId, FrameJob>,
    pub(crate) order: VecDeque<SessionId>,
}

impl PendingJobs {
    /// Admit the newest frame for a session without letting one client monopolize the queue.
    pub(crate) fn admit(&mut self, job: FrameJob) {
        let session_id = job.session_id();
        if let Some(existing) = self.by_session.get(&session_id) {
            if job.request_generation() < existing.request_generation() {
                job.reject(FrameRenderFailureKind::Conflict, SUPERSEDED_MESSAGE);
                return;
            }
            if job.render_work() == VolumeRenderWork::Refine
                && existing.render_work() != VolumeRenderWork::Refine
            {
                job.reject(FrameRenderFailureKind::Conflict, SUPERSEDED_MESSAGE);
                return;
            }
        }
        if let Some(replaced) = self.by_session.remove(&session_id) {
            self.by_session.insert(session_id, job);
            replaced.reject(FrameRenderFailureKind::Conflict, SUPERSEDED_MESSAGE);
        } else if self.by_session.len() < MAX_PENDING_SESSIONS {
            self.by_session.insert(session_id, job);
            self.order.push_back(session_id);
        } else {
            job.reject(
                FrameRenderFailureKind::Capacity,
                PENDING_SESSION_LIMIT_MESSAGE,
            );
        }
    }

    pub(crate) fn close(&mut self, session_id: SessionId) {
        self.order.retain(|queued| *queued != session_id);
        if let Some(job) = self.by_session.remove(&session_id) {
            job.reject(FrameRenderFailureKind::Unavailable, SESSION_CLOSED_MESSAGE);
        }
    }

    pub(crate) fn cancel(&mut self, session_id: SessionId) {
        self.order.retain(|queued| *queued != session_id);
        if let Some(job) = self.by_session.remove(&session_id) {
            job.reject(FrameRenderFailureKind::Conflict, SUPERSEDED_MESSAGE);
        }
    }

    pub(crate) fn take_next(&mut self) -> Option<FrameJob> {
        let position = self
            .order
            .iter()
            .position(|session| {
                matches!(
                    self.by_session.get(session).map(FrameJob::render_work),
                    Some(VolumeRenderWork::Present(VolumeRenderIntent::Interactive))
                )
            })
            .or_else(|| {
                self.order.iter().position(|session| {
                    self.by_session
                        .get(session)
                        .is_some_and(|job| job.render_work() != VolumeRenderWork::Refine)
                })
            })
            .unwrap_or(0);
        let session_id = self.order.remove(position)?;
        self.by_session.remove(&session_id)
    }
}
