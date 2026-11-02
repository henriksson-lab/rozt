use tokio::sync::{mpsc, oneshot};

use crate::render::frame::model::RenderResult;

pub(crate) struct RenderCompletion {
    pub(crate) dispatch_id: u64,
    pub(crate) response: oneshot::Sender<RenderResult>,
    pub(crate) result: RenderResult,
}

/// Signals that one job has finished all serialized GPU/Palace work. Its CPU overlay/encoding
/// tail may still be running, so the dispatcher can overlap that tail with the next GPU frame.
pub(crate) struct RenderStageRelease {
    pub(crate) dispatch_id: u64,
    pub(crate) sender: mpsc::UnboundedSender<u64>,
    pub(crate) released: bool,
}

impl RenderStageRelease {
    pub(crate) fn detached() -> Self {
        let (sender, _receiver) = mpsc::unbounded_channel();
        Self {
            dispatch_id: 0,
            sender,
            released: false,
        }
    }

    pub(crate) fn release(&mut self) {
        if !self.released {
            self.released = true;
            let _ = self.sender.send(self.dispatch_id);
        }
    }
}

impl Drop for RenderStageRelease {
    fn drop(&mut self) {
        self.release();
    }
}
