use std::{
    collections::HashMap,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use newvolim_portable::session::LocalSession;
use newvolim_protocol::{
    FrameCodec, ObjectOverlayRequest, RenderView, SelectedLabel3dRequest, VolumeRenderIntent,
};
use newvolim_residency::points::MarkerSet;
use palace_frame::{CameraControls, FrameSize};
use tokio::sync::oneshot;

use crate::{
    annotation_store::AnnotationStore, features::store::FeatureStore, session_store::SessionStore,
};

/// Default orthogonal slice axis for socket clients which have not selected a plane yet.
pub(crate) const DEFAULT_SLICE_AXIS: u32 = 2;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
/// Scheduler ownership identity. The variant is part of equality, so a socket counter can never
/// alias a server-issued view UUID even if their numeric representations happen to match.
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

/// Scheduling and completion authority for one admitted frame. Keeping this separate from scene
/// data lets the newest-only queue reason about ordering without receiving dataset or renderer
/// capabilities.
pub(crate) struct FrameAdmission {
    pub(crate) admitted_at: Instant,
    /// Monotonic camera generation assigned by the client before concurrent scene preparation.
    /// Dispatcher ordering must use this value, never task/channel arrival order.
    pub(crate) request_generation: u64,
    pub(crate) session_id: SessionId,
    pub(crate) response: oneshot::Sender<RenderResult>,
}

/// Immutable dataset, overlay, and cache authority captured before a frame enters the renderer.
/// The owned leases deliberately share this lifetime so publication cannot replace inputs during
/// rendering even if the initiating socket task is cancelled.
pub(crate) struct FrameSceneAuthority {
    pub(crate) session_prepare_ms: f64,
    pub(crate) captured_session: Option<LocalSession>,
    /// Owned read authority shared with batch writers; lives until the renderer has completed and
    /// packaged this frame, even if the initiating socket task is cancelled.
    pub(crate) _dataset_read_leases: Vec<crate::jobs::store::DatasetLeaseGuard>,
    /// Socket scene state is prepared once per immutable scene revision. Camera-only requests
    /// share this cell, so annotation binding, marker extraction and instance placement never
    /// run in the high-frequency camera path.
    pub(crate) prepared_scene: Option<Arc<std::sync::OnceLock<PreparedScientificScene>>>,
    pub(crate) sessions: SessionStore,
    pub(crate) annotations: AnnotationStore,
    pub(crate) annotation_roots: HashMap<String, PathBuf>,
    pub(crate) features: FeatureStore,
    pub(crate) object_overlays: Vec<ObjectOverlayRequest>,
    pub(crate) selected_label_overlays: Vec<SelectedLabel3dRequest>,
    pub(crate) instance_overlays: Vec<newvolim_protocol::ImageInstanceOverlays>,
    pub(crate) movie_scene: Option<newvolim_protocol::SceneSnapshot>,
    pub(crate) root: PathBuf,
    /// Where the overlays' tables live: `root`, or an overlay dataset's own root.
    pub(crate) feature_root: PathBuf,
}

/// Camera and presentation request consumed by the renderer. This contains no service handles or
/// publication authority, so renderer request handling cannot mutate server state accidentally.
pub(crate) struct FrameRenderRequest {
    pub(crate) size: FrameSize,
    pub(crate) controls: CameraControls,
    pub(crate) render_work: VolumeRenderWork,
    pub(crate) wants_depth: bool,
    pub(crate) lossy_interactive: bool,
    pub(crate) view: RenderView,
    #[cfg(test)]
    pub(crate) crosshair: Option<[u32; 3]>,
    #[cfg(test)]
    pub(crate) slice_zooms: [f64; 3],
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

    pub(crate) fn reject(self, message: &'static str) {
        let _ = self.admission.response.send(Err(message.to_owned()));
    }
}

pub(crate) enum RenderDispatchCommand {
    Render(FrameJob),
    /// Drop a superseded job before it acquires the serialized GPU stage. Active Palace work is
    /// intentionally allowed to finish, but its abandoned response can never be presented.
    CancelPending(SessionId),
    Close(SessionId),
}

#[derive(Clone)]
pub(crate) struct PreparedScientificScene {
    pub(crate) session: Option<LocalSession>,
    pub(crate) markers: Arc<MarkerSet>,
}

#[derive(Clone)]
pub(crate) struct InstalledVolumeScene {
    pub(crate) scene: newvolim_protocol::VolumeScene,
    /// Only successful preparation is memoized. Transient IO/GPU failures leave this cell empty
    /// so the next camera request can recover without reinstalling an otherwise valid scene.
    pub(crate) prepared: Arc<std::sync::OnceLock<PreparedScientificScene>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum VolumeRenderWork {
    Present(VolumeRenderIntent),
    Refine,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum VolumeImageCodec {
    Png,
    LosslessWebp,
    LossyWebp,
}

impl VolumeImageCodec {
    pub(crate) const fn mime_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::LosslessWebp | Self::LossyWebp => "image/webp",
        }
    }

    pub(crate) const fn wire_codec(self) -> FrameCodec {
        match self {
            Self::Png => FrameCodec::Png,
            Self::LosslessWebp => FrameCodec::LosslessWebp,
            Self::LossyWebp => FrameCodec::LossyWebp,
        }
    }
}

pub(crate) struct RenderedFrame {
    pub(crate) payload: RenderedFramePayload,
    pub(crate) objects: RenderedObjectCounts,
    pub(crate) telemetry: RenderedFrameTelemetry,
    /// Which route produced the frame, for the `Server-Timing` header and the socket reply.
    pub(crate) renderer: &'static str,
    /// Palace may return a usable preview while its residency loop is still refining.
    pub(crate) progress: &'static str,
}

pub(crate) struct RenderedFramePayload {
    pub(crate) color: Vec<u8>,
    pub(crate) mime_type: &'static str,
    pub(crate) codec: FrameCodec,
    pub(crate) depth: Option<Vec<u8>>,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct RenderedObjectCounts {
    /// Detection markers drawn and the objects their overlays matched (before decimation).
    pub(crate) shown: u64,
    pub(crate) total: u64,
}

pub(crate) struct RenderedFrameTelemetry {
    pub(crate) render_ms: f64,
    pub(crate) prepare_ms: f64,
    pub(crate) annotation_projection_ms: f64,
    pub(crate) native_timings: Option<palace_frame::PersistentRenderTimings>,
    pub(crate) portable_gpu_ms: f64,
    pub(crate) attachment_ms: f64,
    pub(crate) overlay_ms: f64,
    pub(crate) encode_ms: f64,
    pub(crate) queue_ms: f64,
    pub(crate) session_prepare_ms: f64,
    pub(crate) cache: RenderCacheTelemetry,
    pub(crate) portable_phases: PortablePhaseTelemetry,
}

/// Result payloads produced by the renderer. They live with the frame model rather than the
/// completion channel so request admission and result types form a one-way dependency.
pub(crate) enum RenderOutput {
    Volume(RenderedFrame),
    #[cfg(test)]
    Orthogonal(RenderedOrthogonal),
    Refinement(RenderedRefinement),
}

pub(crate) type RenderResult = Result<RenderOutput, String>;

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

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct RenderCacheTelemetry {
    pub(crate) chunk_hits: u64,
    pub(crate) chunk_misses: u64,
    pub(crate) page_hits: u64,
    pub(crate) page_misses: u64,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct PortablePhaseTelemetry {
    pub(crate) pack_ms: f64,
    pub(crate) prepare_ms: f64,
    pub(crate) submit_wait_ms: f64,
    pub(crate) decode_ms: f64,
    pub(crate) passes: u64,
}

pub(crate) struct VolumeRenderFrame {
    pub(crate) png: Vec<u8>,
    pub(crate) mime_type: &'static str,
    pub(crate) codec: VolumeImageCodec,
    pub(crate) ray_distance_pfm: Option<Vec<u8>>,
    pub(crate) renderer: &'static str,
    pub(crate) native_timings: Option<palace_frame::PersistentRenderTimings>,
    pub(crate) portable_gpu_ms: f64,
    pub(crate) attachment_ms: f64,
    pub(crate) overlay_ms: f64,
    pub(crate) encode_ms: f64,
    pub(crate) annotation_projection_ms: f64,
    pub(crate) cache: RenderCacheTelemetry,
    pub(crate) portable_phases: PortablePhaseTelemetry,
}

// Keep moving-camera work below one 60 Hz browser interval. At 10 ms Palace's render/resolve,
// scene preparation and WebP encoding together took about 19--23 ms: slow pointer movement was
// smooth, but input arriving every animation frame crossed the service-rate boundary and made
// the newest-only queue skip sharply. The settled request restores full convergence immediately
// after input stops, so spending fewer samples on a transient frame is the correct trade-off.
#[cfg(feature = "renderer-native")]
pub(crate) const PALACE_INTERACTIVE_BUDGET: Duration = Duration::from_millis(5);
// Settled work begins only after the camera debounce. A full convergence-sized slice avoids
// repeatedly rebuilding and submitting the same persistent Palace frame across refinements.
#[cfg(feature = "renderer-native")]
pub(crate) const PALACE_SETTLED_BUDGET: Duration = Duration::from_millis(50);
/// Palace's deadline bounds a convergence slice, not an individual Vulkan dispatch. Very short
/// slices repeat setup and can turn a two-pass refinement into many long, non-preemptible passes.
/// Responsiveness instead comes from the idle delay, low-priority admission, and latest-only
/// pending camera state; once refinement is admitted, give it enough time to converge efficiently.
#[cfg(feature = "renderer-native")]
pub(crate) const PALACE_REFINEMENT_BUDGET: Duration = Duration::from_millis(50);
/// Do not start background convergence immediately after the useful settled preview. This timer
/// is owned by the socket request and is aborted when a newer camera arrives.
pub(crate) const PALACE_REFINEMENT_IDLE: Duration = Duration::from_millis(120);
