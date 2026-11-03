//! Render admission and immutable source-authority capture shared by HTTP and socket clients.

use std::{
    path::PathBuf,
    sync::{atomic::AtomicU64, Arc},
    time::Instant,
};

use newvolim_protocol::{FrameRequest, RenderView};
use palace_frame::{CameraControls, FrameSize};
use tokio::sync::{mpsc, oneshot};

use crate::{
    annotation_store::owner::AnnotationStore,
    catalog::{
        model::LiveCatalogSnapshot,
        service::{CatalogAccessError, CatalogQuery},
    },
    features::store::FeatureStore,
    jobs::dataset_capabilities::DatasetReadLeaseService,
    render::{
        dispatcher::model::{FrameAdmission, FrameJob, RenderDispatchCommand, SessionId},
        frame::model::{
            FrameRenderFailureKind, FrameRenderRequest, FrameSceneAuthority,
            PreparedScientificScene, RenderOutput, VolumeRenderWork,
        },
        validation::validate_render_extent,
    },
    session_store::SessionStore,
};
use newvolim_portable::session::LayerChannelSummary;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RenderAdmissionErrorKind {
    Invalid,
    NotFound,
    Conflict,
    Capacity,
    Unavailable,
    Unrenderable,
    Internal,
}

#[derive(Debug)]
pub(crate) struct RenderAdmissionError {
    pub(crate) kind: RenderAdmissionErrorKind,
    pub(crate) message: String,
}

impl RenderAdmissionError {
    pub(crate) fn new(kind: RenderAdmissionErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub(crate) fn invalid(message: impl Into<String>) -> Self {
        Self::new(RenderAdmissionErrorKind::Invalid, message)
    }
}

fn admission_kind_for_frame(kind: FrameRenderFailureKind) -> RenderAdmissionErrorKind {
    match kind {
        FrameRenderFailureKind::Invalid => RenderAdmissionErrorKind::Invalid,
        FrameRenderFailureKind::Conflict => RenderAdmissionErrorKind::Conflict,
        FrameRenderFailureKind::Capacity => RenderAdmissionErrorKind::Capacity,
        FrameRenderFailureKind::Unavailable => RenderAdmissionErrorKind::Unavailable,
        FrameRenderFailureKind::Unrenderable => RenderAdmissionErrorKind::Unrenderable,
        FrameRenderFailureKind::Internal => RenderAdmissionErrorKind::Internal,
    }
}

impl From<CatalogAccessError> for RenderAdmissionError {
    fn from(error: CatalogAccessError) -> Self {
        let kind = match error.kind {
            crate::catalog::service::CatalogAccessErrorKind::NotFound => {
                RenderAdmissionErrorKind::NotFound
            }
            crate::catalog::service::CatalogAccessErrorKind::Internal => {
                RenderAdmissionErrorKind::Internal
            }
        };
        Self::new(kind, error.message)
    }
}

/// Complete authority needed to admit render work, deliberately excluding unrelated HTTP,
/// upload, authentication, model-training, saved-view, and SAM state.
#[derive(Clone)]
pub(crate) struct RenderRouteState {
    pub(super) catalog_query: CatalogQuery,
    pub(super) sessions: SessionStore,
    pub(super) annotations: AnnotationStore,
    pub(super) features: FeatureStore,
    pub(super) extensions: Arc<newvolim_render::RenderExtensions>,
    pub(super) dataset_reads: DatasetReadLeaseService,
    pub(super) render_queue: mpsc::Sender<RenderDispatchCommand>,
    pub(super) next_session_id: Arc<AtomicU64>,
}

impl RenderRouteState {
    fn resolve_dataset(&self, locator: &str) -> Result<PathBuf, CatalogAccessError> {
        self.catalog_query.resolve_dataset(locator)
    }

    fn resolve_features(&self, locator: &str) -> Result<PathBuf, CatalogAccessError> {
        self.catalog_query.resolve_features(locator)
    }

    pub(super) fn resolve_canonical_dataset_record(
        &self,
        locator: &newvolim_protocol::CanonicalDatasetId,
    ) -> Result<(newvolim_protocol::CanonicalDatasetId, String, PathBuf), CatalogAccessError> {
        self.catalog_query
            .resolve_canonical_dataset_record(locator.as_str())
    }

    fn catalog_snapshot(&self) -> Result<Arc<LiveCatalogSnapshot>, CatalogAccessError> {
        self.catalog_query.snapshot()
    }

    pub(crate) fn next_socket_session_id(&self) -> u64 {
        use std::sync::atomic::Ordering;
        self.next_session_id.fetch_add(1, Ordering::Relaxed)
    }

    pub(crate) async fn apply_channel_edit(
        &self,
        dataset: String,
        edit: newvolim_protocol::ChannelEdit,
    ) -> Result<Vec<LayerChannelSummary>, RenderAdmissionError> {
        let root = self.resolve_dataset(&dataset)?;
        crate::dataset::image_group::application::ImageGroupApplication::new(
            self.sessions.clone(),
            self.features.clone(),
        )
        .set_channel(dataset, root, edit)
        .await
        .map_err(image_group_error)
    }

    pub(crate) async fn apply_layer_visibility(
        &self,
        dataset: String,
        layer_id: u64,
        visible: bool,
    ) -> Result<Vec<LayerChannelSummary>, RenderAdmissionError> {
        let root = self.resolve_dataset(&dataset)?;
        crate::dataset::image_group::application::ImageGroupApplication::new(
            self.sessions.clone(),
            self.features.clone(),
        )
        .set_layer_visible(dataset, root, layer_id, visible)
        .await
        .map_err(image_group_error)
    }
}

fn image_group_error(
    error: crate::dataset::image_group::application::ImageGroupError,
) -> RenderAdmissionError {
    let kind = match error.kind {
        crate::dataset::image_group::application::ImageGroupErrorKind::Invalid => {
            RenderAdmissionErrorKind::Invalid
        }
        crate::dataset::image_group::application::ImageGroupErrorKind::TaskFailed => {
            RenderAdmissionErrorKind::Internal
        }
    };
    RenderAdmissionError::new(kind, error.message)
}

/// Shares admission, extent, source authorization, and renderer controls across HTTP and
/// WebSocket transports. The dispatcher's response is final today; the protocol makes that
/// explicit so later preview/refining messages do not alter a client's frame contract.
pub(crate) async fn enqueue_render(
    state: &RenderRouteState,
    session_id: SessionId,
    request: FrameRequest,
) -> Result<RenderOutput, RenderAdmissionError> {
    let intent = request.render_intent;
    enqueue_render_work(
        state,
        session_id,
        request,
        VolumeRenderWork::Present(intent),
        None,
        None,
        None,
    )
    .await
}

pub(crate) async fn enqueue_render_work(
    state: &RenderRouteState,
    session_id: SessionId,
    request: FrameRequest,
    render_work: VolumeRenderWork,
    prepared_scene: Option<Arc<std::sync::OnceLock<PreparedScientificScene>>>,
    expected_sources: Option<&[newvolim_protocol::LayerSourceAuthority]>,
    captured_scene_session: Option<Arc<newvolim_portable::session::LocalSession>>,
) -> Result<RenderOutput, RenderAdmissionError> {
    let session_started = Instant::now();
    validate_render_extent(request.width, request.height, request.view)
        .map_err(RenderAdmissionError::invalid)?;
    if request.slice_axis > 2 {
        return Err(RenderAdmissionError::invalid(
            "sliceAxis must be 0, 1, or 2",
        ));
    }
    if request.interactive_quality != 0 && !(35..=90).contains(&request.interactive_quality) {
        return Err(RenderAdmissionError::invalid(
            "interactiveQuality must be zero or between 35 and 90",
        ));
    }
    if request.interactive_quality != 0 && !request.lossy_interactive {
        return Err(RenderAdmissionError::invalid(
            "interactiveQuality requires lossyInteractive",
        ));
    }
    if request.render_intent != newvolim_protocol::VolumeRenderIntent::Interactive
        && (request.lossy_interactive || request.interactive_quality != 0)
    {
        return Err(RenderAdmissionError::invalid(
            "settled/final requests cannot select an interactive codec",
        ));
    }
    let size = FrameSize::new(request.width, request.height)
        .map_err(|error| RenderAdmissionError::invalid(error.to_string()))?;
    let controls = CameraControls {
        orbit_delta: [request.orbit_x, request.orbit_y],
        zoom: request.zoom,
        orientation: request.orientation,
        focus_xyz: request.focus_xyz,
    };
    let slice_zooms = request.slice_zooms.unwrap_or([f64::from(request.zoom); 3]);
    let controls = match request.view {
        RenderView::Volume => controls
            .validate()
            .map_err(|error| RenderAdmissionError::invalid(error.to_string()))?,
        RenderView::Orthogonal => {
            if slice_zooms
                .iter()
                .any(|zoom| !zoom.is_finite() || *zoom < 0.25)
            {
                return Err(RenderAdmissionError::invalid(
                    "2D zoom must be finite and at least 0.25",
                ));
            }
            if controls.focus_xyz.is_some_and(|focus| {
                focus
                    .iter()
                    .any(|value| !value.is_finite() || !(0.0..=1.0).contains(value))
            }) {
                return Err(RenderAdmissionError::invalid(
                    "2D focus must be normalized to finite values in 0..=1",
                ));
            }
            controls
        }
    };
    #[cfg(test)]
    let crosshair = request_crosshair(&request).map_err(RenderAdmissionError::invalid)?;
    #[cfg(not(test))]
    request_crosshair(&request).map_err(RenderAdmissionError::invalid)?;
    let root = state.resolve_dataset(&request.dataset)?;
    let feature_root = state.resolve_features(&request.dataset)?;
    let mut dataset_read_leases = state
        .dataset_reads
        .acquire([newvolim_protocol::DatasetId(request.dataset.clone())])
        .await
        .map_err(|message| {
            RenderAdmissionError::new(RenderAdmissionErrorKind::Unavailable, message)
        })?;
    let captured = match captured_scene_session {
        Some(session) => session,
        None => Arc::new(
            state
                .sessions
                .session_for(&request.dataset, &root)
                .map_err(RenderAdmissionError::invalid)?,
        ),
    };
    // A socket scene already carries complete immutable source authority. Use it directly instead
    // of rebuilding every display-layer summary on each camera. HTTP compatibility requests have
    // no installed scene and retain the session-derived path.
    let compatibility_layers = expected_sources
        .is_none()
        .then(|| captured.layer_channels());
    let additional = if let Some(expected) = expected_sources {
        expected
            .iter()
            .map(|layer| newvolim_protocol::DatasetId(layer.source.dataset_id.as_str().to_owned()))
            .filter(|dataset| dataset.0 != request.dataset)
            .collect::<Vec<_>>()
    } else {
        compatibility_layers
            .as_ref()
            .expect("compatibility layers exist without scene authority")
            .iter()
            .map(|layer| newvolim_protocol::DatasetId(layer.dataset_id.clone()))
            .filter(|dataset| dataset.0 != request.dataset)
            .collect::<Vec<_>>()
    };
    dataset_read_leases.extend(state.dataset_reads.acquire(additional).await.map_err(
        |message| RenderAdmissionError::new(RenderAdmissionErrorKind::Unavailable, message),
    )?);
    if let Some(expected) = expected_sources {
        for layer in expected {
            let (dataset, _, layer_root) =
                state.resolve_canonical_dataset_record(&layer.source.dataset_id)?;
            let (publication, revision) = state
                .sessions
                .source_authority(dataset.as_str(), &layer_root)
                .map_err(|message| {
                    RenderAdmissionError::new(RenderAdmissionErrorKind::Internal, message)
                })?;
            let captured_source = captured
                .source_identity(
                    newvolim_scene::LayerId(layer.layer_id),
                    layer.source.timepoint,
                )
                .map_err(|error| {
                    RenderAdmissionError::new(RenderAdmissionErrorKind::Conflict, error.to_string())
                })?;
            if dataset != layer.source.dataset_id
                || publication != layer.source.publication
                || revision != layer.source.source_revision
                || captured_source != layer.source
            {
                return Err(RenderAdmissionError::new(
                    RenderAdmissionErrorKind::Conflict,
                    "volume scene layer publications changed before render admission",
                ));
            }
        }
    } else {
        // Compatibility requests do not carry immutable authority, so derive and validate every
        // layer only after the complete lease set is held.
        for layer in
            compatibility_layers.expect("compatibility layers exist without scene authority")
        {
            let canonical = newvolim_protocol::CanonicalDatasetId::new(layer.dataset_id.clone())
                .map_err(|message| {
                    RenderAdmissionError::new(RenderAdmissionErrorKind::Conflict, message)
                })?;
            let (dataset, _, layer_root) = state.resolve_canonical_dataset_record(&canonical)?;
            let (publication, revision) = state
                .sessions
                .source_authority(dataset.as_str(), &layer_root)
                .map_err(|message| {
                    RenderAdmissionError::new(RenderAdmissionErrorKind::Internal, message)
                })?;
            if publication != layer.publication || revision != layer.source_revision {
                return Err(RenderAdmissionError::new(
                    RenderAdmissionErrorKind::Conflict,
                    format!(
                        "image layer {} changed before render admission",
                        layer.instance_id
                    ),
                ));
            }
        }
    }
    let captured_session = Some(captured);
    let session_prepare_ms = session_started.elapsed().as_secs_f64() * 1_000.0;
    let (response, response_receiver) = oneshot::channel();
    state
        .render_queue
        .try_send(RenderDispatchCommand::Render(FrameJob {
            admission: FrameAdmission {
                admitted_at: Instant::now(),
                request_generation: request.request_id,
                session_id,
                response,
            },
            scene: FrameSceneAuthority {
                session_prepare_ms,
                captured_session,
                source_read_leases: Arc::new(dataset_read_leases),
                prepared_scene,
                sessions: state.sessions.clone(),
                annotations: state.annotations.clone(),
                annotation_roots: state.catalog_snapshot()?.overlays.clone(),
                features: state.features.clone(),
                extensions: state.extensions.clone(),
                object_overlays: request.object_overlays,
                selected_label_overlays: request.selected_label_overlays,
                instance_overlays: request.instance_overlays,
                movie_scene: request.movie_scene,
                root,
                feature_root,
            },
            request: FrameRenderRequest {
                size,
                controls,
                render_work,
                wants_depth: request.depth,
                lossy_interactive: request.lossy_interactive,
                interactive_quality: request.interactive_quality,
                view: request.view,
                #[cfg(test)]
                crosshair,
                #[cfg(test)]
                slice_zooms,
            },
        }))
        .map_err(|error| match error {
            mpsc::error::TrySendError::Full(_) => RenderAdmissionError::new(
                RenderAdmissionErrorKind::Capacity,
                "render admission queue is full; retry the newest view",
            ),
            mpsc::error::TrySendError::Closed(_) => RenderAdmissionError::new(
                RenderAdmissionErrorKind::Unavailable,
                "renderer is shutting down",
            ),
        })?;
    let rendered = response_receiver
        .await
        .map_err(|_| {
            RenderAdmissionError::new(
                RenderAdmissionErrorKind::Unavailable,
                "renderer stopped before completing the request",
            )
        })?
        .map_err(|error| {
            let kind = admission_kind_for_frame(error.kind);
            RenderAdmissionError::new(kind, error.message)
        })?;

    Ok(rendered)
}

#[cfg(test)]
mod typed_failure_tests {
    use super::*;

    #[test]
    fn frame_failure_kinds_map_without_inspecting_public_messages() {
        let cases = [
            (
                FrameRenderFailureKind::Invalid,
                RenderAdmissionErrorKind::Invalid,
            ),
            (
                FrameRenderFailureKind::Conflict,
                RenderAdmissionErrorKind::Conflict,
            ),
            (
                FrameRenderFailureKind::Capacity,
                RenderAdmissionErrorKind::Capacity,
            ),
            (
                FrameRenderFailureKind::Unavailable,
                RenderAdmissionErrorKind::Unavailable,
            ),
            (
                FrameRenderFailureKind::Unrenderable,
                RenderAdmissionErrorKind::Unrenderable,
            ),
            (
                FrameRenderFailureKind::Internal,
                RenderAdmissionErrorKind::Internal,
            ),
        ];
        for (source, expected) in cases {
            assert_eq!(admission_kind_for_frame(source), expected);
        }
    }
}

/// Crosshair coordinates are meaningful only for orthogonal views. Accepting a partial tuple
/// would silently substitute the centre slice for a user-selected location, so the wire format
/// is deliberately all-or-nothing.
pub(crate) fn request_crosshair(request: &FrameRequest) -> Result<Option<[u32; 3]>, String> {
    match (request.view, request.x, request.y, request.z) {
        (RenderView::Volume, None, None, None) => Ok(None),
        (RenderView::Volume, _, _, _) => {
            Err("volume frame requests must not include crosshair coordinates".to_owned())
        }
        (RenderView::Orthogonal, None, None, None) => Ok(None),
        (RenderView::Orthogonal, Some(x), Some(y), Some(z)) => Ok(Some([x, y, z])),
        (RenderView::Orthogonal, _, _, _) => Err(
            "orthogonal frame requests must provide all of x, y, and z or omit all three"
                .to_owned(),
        ),
    }
}
