//! Render admission and immutable source-authority capture shared by HTTP and socket clients.

use std::{
    path::PathBuf,
    sync::{atomic::AtomicU64, Arc},
    time::Instant,
};

use axum::http::StatusCode;
use newvolim_portable::render_budget::is_unrenderable;
use newvolim_protocol::{FrameRequest, RenderView};
use palace_frame::{CameraControls, FrameSize};
use tokio::sync::{mpsc, oneshot};

use crate::{
    annotation_store::owner::AnnotationStore,
    app_state::AppState,
    catalog::{
        config::RegistryConfig,
        coordinator::CatalogScanCoordinator,
        model::LiveCatalogSnapshot,
        service::{CatalogAccess, CatalogAccessError, CatalogSnapshotStore},
    },
    features::store::FeatureStore,
    http::error::CanonicalApiError,
    jobs::store::owner::JobStore,
    render::{
        dispatcher::{
            model::{FrameAdmission, FrameJob, RenderDispatchCommand, SessionId},
            pending::{PENDING_SESSION_LIMIT_MESSAGE, SUPERSEDED_MESSAGE},
        },
        frame::model::{
            FrameRenderRequest, FrameSceneAuthority, PreparedScientificScene, RenderOutput,
            VolumeRenderWork,
        },
        validation::validate_render_extent,
    },
    session_store::SessionStore,
};
use newvolim_portable::session::LayerChannelSummary;

/// Complete authority needed to admit render work, deliberately excluding unrelated HTTP,
/// upload, authentication, model-training, saved-view, and SAM state.
#[derive(Clone)]
pub(crate) struct RenderRouteState {
    catalog: CatalogSnapshotStore,
    catalog_scan: CatalogScanCoordinator,
    registry_config: RegistryConfig,
    pub(super) sessions: SessionStore,
    annotations: AnnotationStore,
    features: FeatureStore,
    pub(super) jobs: JobStore,
    pub(super) render_queue: mpsc::Sender<RenderDispatchCommand>,
    next_session_id: Arc<AtomicU64>,
}

impl axum::extract::FromRef<AppState> for RenderRouteState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            catalog: state.catalog.clone(),
            catalog_scan: state.catalog_scan.clone(),
            registry_config: state.registry_config.clone(),
            sessions: state.sessions.clone(),
            annotations: state.annotations.clone(),
            features: state.features.clone(),
            jobs: state.jobs.clone(),
            render_queue: state.render_queue.clone(),
            next_session_id: state.next_session_id.clone(),
        }
    }
}

impl RenderRouteState {
    fn catalog_access(&self) -> CatalogAccess<'_> {
        CatalogAccess::new(
            &self.catalog,
            &self.catalog_scan,
            &self.registry_config,
            &self.sessions,
        )
    }

    fn resolve_dataset(&self, locator: &str) -> Result<PathBuf, CatalogAccessError> {
        self.catalog_access().resolve_dataset(locator)
    }

    fn resolve_features(&self, locator: &str) -> Result<PathBuf, CatalogAccessError> {
        self.catalog_access().resolve_features(locator)
    }

    pub(super) fn resolve_canonical_dataset_record(
        &self,
        locator: &newvolim_protocol::CanonicalDatasetId,
    ) -> Result<(newvolim_protocol::CanonicalDatasetId, String, PathBuf), CatalogAccessError> {
        self.catalog_access()
            .resolve_canonical_dataset_record(locator.as_str())
    }

    fn catalog_snapshot(&self) -> Result<Arc<LiveCatalogSnapshot>, CatalogAccessError> {
        self.catalog_access().snapshot()
    }

    pub(crate) fn next_socket_session_id(&self) -> u64 {
        use std::sync::atomic::Ordering;
        self.next_session_id.fetch_add(1, Ordering::Relaxed)
    }

    pub(crate) async fn apply_channel_edit(
        &self,
        dataset: String,
        edit: newvolim_protocol::ChannelEdit,
    ) -> Result<Vec<LayerChannelSummary>, CanonicalApiError> {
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
    ) -> Result<Vec<LayerChannelSummary>, CanonicalApiError> {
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
) -> CanonicalApiError {
    let status = match error.kind {
        crate::dataset::image_group::application::ImageGroupErrorKind::Invalid => {
            StatusCode::BAD_REQUEST
        }
        crate::dataset::image_group::application::ImageGroupErrorKind::TaskFailed => {
            StatusCode::INTERNAL_SERVER_ERROR
        }
    };
    CanonicalApiError::new(status, error.message)
}

/// Shares admission, extent, source authorization, and renderer controls across HTTP and
/// WebSocket transports. The dispatcher's response is final today; the protocol makes that
/// explicit so later preview/refining messages do not alter a client's frame contract.
pub(crate) async fn enqueue_render(
    state: &RenderRouteState,
    session_id: SessionId,
    request: FrameRequest,
) -> Result<RenderOutput, CanonicalApiError> {
    let intent = request.render_intent;
    enqueue_render_work(
        state,
        session_id,
        request,
        VolumeRenderWork::Present(intent),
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
) -> Result<RenderOutput, CanonicalApiError> {
    let session_started = Instant::now();
    validate_render_extent(request.width, request.height, request.view)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    if request.slice_axis > 2 {
        return Err(CanonicalApiError::from((
            StatusCode::BAD_REQUEST,
            "sliceAxis must be 0, 1, or 2".to_owned(),
        )));
    }
    let size = FrameSize::new(request.width, request.height)
        .map_err(|error| CanonicalApiError::new(StatusCode::BAD_REQUEST, error.to_string()))?;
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
            .map_err(|error| CanonicalApiError::new(StatusCode::BAD_REQUEST, error.to_string()))?,
        RenderView::Orthogonal => {
            if slice_zooms
                .iter()
                .any(|zoom| !zoom.is_finite() || *zoom < 0.25)
            {
                return Err(CanonicalApiError::from((
                    StatusCode::BAD_REQUEST,
                    "2D zoom must be finite and at least 0.25".to_owned(),
                )));
            }
            if controls.focus_xyz.is_some_and(|focus| {
                focus
                    .iter()
                    .any(|value| !value.is_finite() || !(0.0..=1.0).contains(value))
            }) {
                return Err(CanonicalApiError::from((
                    StatusCode::BAD_REQUEST,
                    "2D focus must be normalized to finite values in 0..=1".to_owned(),
                )));
            }
            controls
        }
    };
    #[cfg(test)]
    let crosshair = request_crosshair(&request)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    #[cfg(not(test))]
    request_crosshair(&request)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    let root = state.resolve_dataset(&request.dataset)?;
    let feature_root = state.resolve_features(&request.dataset)?;
    let mut dataset_read_leases = state
        .jobs
        .acquire_dataset_reads([newvolim_protocol::DatasetId(request.dataset.clone())])
        .await
        .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?;
    let captured = state
        .sessions
        .session_for(&request.dataset, &root)
        .map_err(|e| CanonicalApiError::new(StatusCode::BAD_REQUEST, e))?;
    let layer_sources = captured.layer_channels();
    let additional = layer_sources
        .iter()
        .map(|layer| newvolim_protocol::DatasetId(layer.dataset_id.clone()))
        .filter(|dataset| dataset.0 != request.dataset)
        .collect::<Vec<_>>();
    dataset_read_leases.extend(
        state
            .jobs
            .acquire_dataset_reads(additional)
            .await
            .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?,
    );
    // The preliminary session snapshot tells us which secondary datasets need leases. A writer
    // may have completed while those leases were being acquired, so validate every captured layer
    // under the complete lease set before admitting any source IO.
    for layer in &layer_sources {
        let canonical = newvolim_protocol::CanonicalDatasetId::new(layer.dataset_id.clone())
            .map_err(|message| CanonicalApiError::new(StatusCode::CONFLICT, message.to_owned()))?;
        let (dataset, _, layer_root) = state.resolve_canonical_dataset_record(&canonical)?;
        let (publication, revision) = state
            .sessions
            .source_authority(dataset.as_str(), &layer_root)
            .map_err(|message| {
                CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message)
            })?;
        if publication != layer.publication || revision != layer.source_revision {
            return Err(CanonicalApiError::new(
                StatusCode::CONFLICT,
                format!(
                    "image layer {} changed before render admission",
                    layer.instance_id
                ),
            ));
        }
    }
    if let Some(expected) = expected_sources {
        let actual = layer_sources
            .iter()
            .filter(|layer| layer.visible)
            .map(|layer| {
                captured
                    .source_identity(
                        newvolim_scene::LayerId(layer.layer_id),
                        captured.timepoint(),
                    )
                    .map(|source| newvolim_protocol::LayerSourceAuthority {
                        layer_id: layer.layer_id,
                        source,
                    })
                    .map_err(|error| {
                        CanonicalApiError::new(StatusCode::CONFLICT, error.to_string())
                    })
            })
            .collect::<Result<Vec<_>, _>>()?;
        if actual != expected {
            return Err(CanonicalApiError::from((
                StatusCode::CONFLICT,
                "volume scene layer publications changed before render admission".to_owned(),
            )));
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
                _dataset_read_leases: dataset_read_leases,
                prepared_scene,
                sessions: state.sessions.clone(),
                annotations: state.annotations.clone(),
                annotation_roots: state.catalog_snapshot()?.overlays.clone(),
                features: state.features.clone(),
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
                view: request.view,
                #[cfg(test)]
                crosshair,
                #[cfg(test)]
                slice_zooms,
            },
        }))
        .map_err(|error| match error {
            mpsc::error::TrySendError::Full(_) => (
                StatusCode::TOO_MANY_REQUESTS,
                "render admission queue is full; retry the newest view".to_owned(),
            ),
            mpsc::error::TrySendError::Closed(_) => (
                StatusCode::SERVICE_UNAVAILABLE,
                "renderer is shutting down".to_owned(),
            ),
        })?;
    let rendered = response_receiver
        .await
        .map_err(|_| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "renderer stopped before completing the request".to_owned(),
            )
        })?
        .map_err(|error| {
            let status = if error == SUPERSEDED_MESSAGE {
                StatusCode::CONFLICT
            } else if error == PENDING_SESSION_LIMIT_MESSAGE {
                StatusCode::TOO_MANY_REQUESTS
            } else if is_unrenderable(&error) {
                StatusCode::UNPROCESSABLE_ENTITY
            } else {
                StatusCode::INTERNAL_SERVER_ERROR
            };
            (status, error)
        })?;

    Ok(rendered)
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
