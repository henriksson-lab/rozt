use std::{collections::HashMap, path::PathBuf, sync::Arc};

use newvolim_portable::session::LocalSession;
use newvolim_protocol::{
    ObjectOverlayRequest, RenderView, SelectedLabel3dRequest, VolumeRenderIntent,
};
use newvolim_render::overlay::MarkerSet;
use palace_frame::{CameraControls, FrameSize};

use crate::render::encoding::RenderedFrame;
use crate::{
    annotation_store::owner::AnnotationStore, features::store::FeatureStore,
    session_store::SessionStore,
};

pub(crate) struct FrameSceneAuthority {
    pub(crate) session_prepare_ms: f64,
    /// Immutable installed source snapshot. Camera requests share it; only cold scene preparation
    /// clones it into the mutable recipe that applies movie/overlay state.
    pub(crate) captured_session: Option<Arc<LocalSession>>,
    /// Retained by the completed frame through transport, so the source revision validated at
    /// admission cannot be replaced between rendering and presentation.
    pub(crate) source_read_leases: Arc<Vec<crate::jobs::admission::leases::DatasetLeaseGuard>>,
    pub(crate) prepared_scene: Option<Arc<std::sync::OnceLock<PreparedScientificScene>>>,
    pub(crate) sessions: SessionStore,
    pub(crate) annotations: AnnotationStore,
    pub(crate) annotation_roots: HashMap<String, PathBuf>,
    pub(crate) features: FeatureStore,
    /// Host-composed renderer/overlay authority captured with the immutable scene.
    pub(crate) extensions: Arc<newvolim_render::RenderExtensions>,
    pub(crate) object_overlays: Vec<ObjectOverlayRequest>,
    pub(crate) selected_label_overlays: Vec<SelectedLabel3dRequest>,
    pub(crate) instance_overlays: Vec<newvolim_protocol::ImageInstanceOverlays>,
    pub(crate) movie_scene: Option<newvolim_protocol::SceneSnapshot>,
    pub(crate) root: PathBuf,
    pub(crate) feature_root: PathBuf,
}

pub(crate) struct FrameRenderRequest {
    pub(crate) size: FrameSize,
    pub(crate) controls: CameraControls,
    pub(crate) render_work: VolumeRenderWork,
    pub(crate) wants_depth: bool,
    pub(crate) lossy_interactive: bool,
    pub(crate) interactive_quality: u8,
    pub(crate) view: RenderView,
    #[cfg(test)]
    pub(crate) crosshair: Option<[u32; 3]>,
    #[cfg(test)]
    pub(crate) slice_zooms: [f64; 3],
}

#[derive(Clone)]
pub(crate) struct PreparedScientificScene {
    pub(crate) session: Option<LocalSession>,
    pub(crate) markers: Arc<MarkerSet>,
    pub(crate) extensions: Arc<newvolim_render::RenderExtensions>,
    /// Complete backend/composition decisions for this immutable scene revision. Camera-only
    /// requests select the depth variant and never reconstruct the plan.
    pub(crate) render_plans: Option<[newvolim_render::planner::RenderPlan; 2]>,
    #[cfg(feature = "renderer-native")]
    pub(crate) native_volume: Option<crate::render::encoding::PreparedNativeVolume>,
    /// Immutable categorical geometry expanded once per scene revision. Camera renders clone
    /// only descriptors; the voxel and palette arrays remain shared.
    #[cfg(feature = "renderer-native")]
    pub(crate) native_masks: Arc<[palace_frame::NativeMaskVolume]>,
}

impl PreparedScientificScene {
    pub(crate) fn render_plan(
        &self,
        wants_depth: bool,
    ) -> Option<&newvolim_render::planner::RenderPlan> {
        self.render_plans
            .as_ref()
            .map(|plans| &plans[usize::from(wants_depth)])
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum VolumeRenderWork {
    Present(VolumeRenderIntent),
    Refine,
}

pub(crate) enum RenderOutput {
    Volume(RenderedFrame),
    #[cfg(test)]
    Orthogonal(RenderedOrthogonal),
    Refinement(RenderedRefinement),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FrameRenderFailureKind {
    Invalid,
    Conflict,
    Capacity,
    Unavailable,
    Unrenderable,
    Internal,
}

#[derive(Debug)]
pub(crate) struct FrameRenderFailure {
    pub(crate) kind: FrameRenderFailureKind,
    pub(crate) message: String,
}

impl FrameRenderFailure {
    pub(crate) fn new(kind: FrameRenderFailureKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub(crate) fn internal(message: impl Into<String>) -> Self {
        Self::new(FrameRenderFailureKind::Internal, message)
    }
}

impl std::fmt::Display for FrameRenderFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for FrameRenderFailure {}

impl From<String> for FrameRenderFailure {
    fn from(message: String) -> Self {
        Self::internal(message)
    }
}

impl From<&str> for FrameRenderFailure {
    fn from(message: &str) -> Self {
        Self::internal(message)
    }
}

impl From<FrameRenderFailure> for String {
    fn from(error: FrameRenderFailure) -> Self {
        error.message
    }
}

pub(crate) type RenderResult = Result<RenderOutput, FrameRenderFailure>;

pub(crate) struct RenderedRefinement {
    pub(crate) render_ms: f64,
    pub(crate) backend: crate::render::encoding::RenderBackendIdentity,
    pub(crate) convergence: crate::render::encoding::FrameConvergence,
    pub(crate) native_timings: palace_frame::PersistentRenderTimings,
    pub(crate) queue_ms: f64,
    pub(crate) _source_read_leases: Arc<Vec<crate::jobs::admission::leases::DatasetLeaseGuard>>,
}

#[cfg(test)]
pub(crate) struct RenderedOrthogonal {
    pub(crate) png: [Vec<u8>; 3],
    pub(crate) render_ms: f64,
    pub(crate) voxel_shape_xyz: [u32; 3],
    pub(crate) crosshair_xyz: [u32; 3],
    pub(crate) viewport: bool,
    pub(crate) _source_read_leases: Arc<Vec<crate::jobs::admission::leases::DatasetLeaseGuard>>,
}
