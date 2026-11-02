use tokio::sync::{mpsc, oneshot};

use crate::render::model::RenderedFrame;

pub(crate) struct RenderedRefinement {
    pub(crate) render_ms: f64,
    pub(crate) renderer: &'static str,
    pub(crate) progress: &'static str,
    pub(crate) native_timings: palace_frame::PersistentRenderTimings,
    pub(crate) queue_ms: f64,
}

// Orthogonal movie/export work still uses the serialized render worker even though interactive
// panes use raw source chunks. Keep this internal result distinct from the removed legacy HTTP
// slice contract.
#[cfg(test)]
pub(crate) struct RenderedOrthogonal {
    pub(crate) png: [Vec<u8>; 3],
    pub(crate) render_ms: f64,
    pub(crate) voxel_shape_xyz: [u32; 3],
    pub(crate) crosshair_xyz: [u32; 3],
    pub(crate) viewport: bool,
}

pub(crate) enum RenderOutput {
    Volume(RenderedFrame),
    #[cfg(test)]
    Orthogonal(RenderedOrthogonal),
    Refinement(RenderedRefinement),
}

pub(crate) type RenderResult = Result<RenderOutput, String>;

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
