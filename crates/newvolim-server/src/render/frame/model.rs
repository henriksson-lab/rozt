use std::{collections::HashMap, path::PathBuf, sync::Arc};

use newvolim_portable::session::LocalSession;
use newvolim_protocol::{
    ObjectOverlayRequest, RenderView, SelectedLabel3dRequest, VolumeRenderIntent,
};
use newvolim_residency::points::MarkerSet;
use palace_frame::{CameraControls, FrameSize};

use crate::render::encoding::RenderedFrame;
use crate::{
    annotation_store::AnnotationStore, features::store::FeatureStore, session_store::SessionStore,
};

pub(crate) struct FrameSceneAuthority {
    pub(crate) session_prepare_ms: f64,
    pub(crate) captured_session: Option<LocalSession>,
    pub(crate) _dataset_read_leases:
        Vec<crate::jobs::store::dataset_lease_manager::DatasetLeaseGuard>,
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
    pub(crate) feature_root: PathBuf,
}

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

#[derive(Clone)]
pub(crate) struct PreparedScientificScene {
    pub(crate) session: Option<LocalSession>,
    pub(crate) markers: Arc<MarkerSet>,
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

pub(crate) type RenderResult = Result<RenderOutput, String>;

pub(crate) struct RenderedRefinement {
    pub(crate) render_ms: f64,
    pub(crate) renderer: &'static str,
    pub(crate) progress: &'static str,
    pub(crate) native_timings: palace_frame::PersistentRenderTimings,
    pub(crate) queue_ms: f64,
}

#[cfg(test)]
pub(crate) struct RenderedOrthogonal {
    pub(crate) png: [Vec<u8>; 3],
    pub(crate) render_ms: f64,
    pub(crate) voxel_shape_xyz: [u32; 3],
    pub(crate) crosshair_xyz: [u32; 3],
    pub(crate) viewport: bool,
}
