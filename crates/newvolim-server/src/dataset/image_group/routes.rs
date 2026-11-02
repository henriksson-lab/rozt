use crate::app_state::AppState;
use crate::dataset::image_group::application::restore_comparison;
use crate::dataset::image_group::overlays::placed_instance_overlays;
use crate::http::{error::CanonicalApiError, response::BinaryRouteResponse};
use crate::image_group;
use crate::server_services::scoped_blocking;
use axum::{
    extract::{Path as AxumPath, Query, State},
    http::{header, HeaderValue, StatusCode},
    Json,
};
use newvolim_api_contracts::endpoints;
use newvolim_portable::session::LayerChannelSummary;
use newvolim_protocol::{
    ChannelEdit, ImageInstanceAddRequest, ImageInstanceDisplayStateRequest, ImageInstanceOrderEdit,
    ImageInstanceTransformEdit, LayerVisibility,
};
use std::{collections::HashMap, time::Instant};

/// Siblings share a container, not necessarily a field of view. Offer explicit selection;
/// never automatically overlay equal-shaped images from different sites.
pub(crate) async fn dataset_image_group(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
) -> Result<Json<Vec<newvolim_protocol::GroupImage>>, CanonicalApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let registered = {
        let snapshot = state.catalog_snapshot()?;
        snapshot
            .datasets
            .iter()
            .filter(|(name, _)| !snapshot.overlays.contains_key(*name))
            .map(|(name, root)| (name.clone(), root.clone()))
            .collect()
    };
    scoped_blocking(move || image_group::sibling_images(&root, registered))
        .await
        .map(Json)
        .map_err(|_| {
            CanonicalApiError::from((
                StatusCode::INTERNAL_SERVER_ERROR,
                "image group task failed".to_owned(),
            ))
        })
}

pub(crate) async fn add_dataset_layer(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Json(layer): Json<ImageInstanceAddRequest>,
) -> Result<Json<Vec<LayerChannelSummary>>, CanonicalApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let layer_root = state.resolve_dataset(&layer.dataset_id)?;
    let source_revision = state
        .sessions
        .revision_for(&layer.dataset_id, &layer_root)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    let layer_dataset = layer.dataset_id;
    let instance_id = layer.instance_id;
    let sessions = state.sessions.clone();
    scoped_blocking(move || {
        sessions.add_layer(
            &dataset,
            &root,
            &layer_dataset,
            &layer_root,
            &source_revision,
            &instance_id,
        )
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "session task failed".to_owned(),
        )
    })?
    .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
    .map(Json)
}

pub(crate) async fn remove_dataset_layer(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetLayerPath { dataset, layer }): AxumPath<endpoints::DatasetLayerPath>,
) -> Result<Json<Vec<LayerChannelSummary>>, CanonicalApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let sessions = state.sessions.clone();
    scoped_blocking(move || sessions.remove_layer(&dataset, &root, layer))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "session task failed".into(),
            )
        })?
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
        .map(Json)
}

pub(crate) async fn move_dataset_layer(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetLayerPath { dataset, layer }): AxumPath<endpoints::DatasetLayerPath>,
    Json(edit): Json<ImageInstanceOrderEdit>,
) -> Result<Json<Vec<LayerChannelSummary>>, CanonicalApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let sessions = state.sessions.clone();
    scoped_blocking(move || sessions.move_layer(&dataset, &root, layer, edit.direction))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "session task failed".into(),
            )
        })?
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
        .map(Json)
}

pub(crate) async fn set_dataset_layer_transform(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetLayerPath { dataset, layer }): AxumPath<endpoints::DatasetLayerPath>,
    Json(edit): Json<ImageInstanceTransformEdit>,
) -> Result<Json<Vec<LayerChannelSummary>>, CanonicalApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let sessions = state.sessions.clone();
    scoped_blocking(move || {
        sessions.set_layer_translation(&dataset, &root, layer, edit.translation_xyz)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "session task failed".into(),
        )
    })?
    .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
    .map(Json)
}

/// Validate every source and reconstruct the complete stack on a clone before one commit.
pub(crate) async fn restore_image_comparison(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Json(snapshot): Json<newvolim_protocol::ViewerSnapshot>,
) -> Result<Json<Vec<LayerChannelSummary>>, CanonicalApiError> {
    snapshot
        .validate()
        .map_err(|e| CanonicalApiError::new(StatusCode::BAD_REQUEST, e))?;
    if snapshot.image_instances.is_empty() || snapshot.image_instances.len() > 4 {
        return Err(CanonicalApiError::from((
            StatusCode::BAD_REQUEST,
            "comparison must contain one to four source instances".into(),
        )));
    }
    let primary = snapshot
        .image_instances
        .iter()
        .find(|i| i.instance_id == "primary")
        .ok_or((
            StatusCode::BAD_REQUEST,
            "comparison has no primary image".into(),
        ))?;
    if primary.dataset_id != dataset {
        return Err(CanonicalApiError::from((
            StatusCode::BAD_REQUEST,
            "comparison primary dataset does not match".into(),
        )));
    }
    let root = state.resolve_dataset(&dataset)?;
    let mut sources = HashMap::new();
    for image in &snapshot.image_instances {
        let source = state.resolve_dataset(&image.dataset_id)?;
        let revision = state
            .sessions
            .revision_for(&image.dataset_id, &source)
            .map_err(|e| CanonicalApiError::new(StatusCode::BAD_REQUEST, e))?;
        if revision != image.source_revision {
            return Err(CanonicalApiError::from((
                StatusCode::CONFLICT,
                format!("source revision changed: {}", image.dataset_id),
            )));
        }
        sources.insert(image.dataset_id.clone(), source);
    }
    let sessions = state.sessions.clone();
    let layers = scoped_blocking(move || {
        restore_comparison(&sessions, &dataset, &root, &snapshot, &sources)
    })
    .await
    .map_err(|e| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| CanonicalApiError::new(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(layers))
}

pub(crate) async fn set_dataset_layer_placement(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetLayerPath { dataset, layer }): AxumPath<endpoints::DatasetLayerPath>,
    Json(edit): Json<newvolim_protocol::ImageInstancePlacementEdit>,
) -> Result<Json<Vec<LayerChannelSummary>>, CanonicalApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let snapshot = state
        .sessions
        .session_for(&dataset, &root)
        .map_err(|e| CanonicalApiError::new(StatusCode::BAD_REQUEST, e))?;
    let target = snapshot
        .layer_channels()
        .into_iter()
        .find(|l| l.layer_id == layer)
        .ok_or((StatusCode::NOT_FOUND, "image instance is absent".into()))?;
    let source = state.resolve_dataset(&target.dataset_id)?;
    let revision = state
        .sessions
        .revision_for(&target.dataset_id, &source)
        .map_err(|e| CanonicalApiError::new(StatusCode::BAD_REQUEST, e))?;
    if revision != edit.source_revision || revision != target.source_revision {
        return Err(CanonicalApiError::from((
            StatusCode::CONFLICT,
            "image source revision changed; refresh before applying a pose".into(),
        )));
    }
    let sessions = state.sessions.clone();
    scoped_blocking(move || sessions.set_layer_placement(&dataset, &root, layer, edit))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "placement task failed".into(),
            )
        })?
        .map_err(|e| CanonicalApiError::new(StatusCode::BAD_REQUEST, e))
        .map(Json)
}

/// Apply the identity-keyed state of the complete image stack as one validated transaction.
pub(crate) async fn set_dataset_image_display_state(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Json(display): Json<ImageInstanceDisplayStateRequest>,
) -> Result<Json<Vec<LayerChannelSummary>>, CanonicalApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let sessions = state.sessions.clone();
    scoped_blocking(move || sessions.set_image_display_state(&dataset, &root, display))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "session task failed".into(),
            )
        })?
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
        .map(Json)
}

/// Replace one channel's transfer state; every later frame of the dataset renders it.
pub(crate) async fn set_dataset_channel(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Json(edit): Json<ChannelEdit>,
) -> Result<Json<Vec<LayerChannelSummary>>, CanonicalApiError> {
    apply_channel_edit(&state, dataset, edit).await.map(Json)
}

pub(crate) async fn apply_channel_edit(
    state: &AppState,
    dataset: String,
    edit: ChannelEdit,
) -> Result<Vec<LayerChannelSummary>, CanonicalApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let sessions = state.sessions.clone();
    scoped_blocking(move || {
        sessions.set_channel_state(&dataset, &root, edit.layer_id, edit.channel, edit.state)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "session task failed".to_owned(),
        )
    })?
    .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

/// Show or hide one image layer; every later frame of the dataset follows. With every image
/// layer hidden, 3D frames are empty frames with the overlays and 2D slices are blank.
pub(crate) async fn set_dataset_layer_visibility(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetLayerPath { dataset, layer }): AxumPath<endpoints::DatasetLayerPath>,
    Json(body): Json<LayerVisibility>,
) -> Result<Json<Vec<LayerChannelSummary>>, CanonicalApiError> {
    apply_layer_visibility(&state, dataset, layer, body.visible)
        .await
        .map(Json)
}

pub(crate) async fn apply_layer_visibility(
    state: &AppState,
    dataset: String,
    layer_id: u64,
    visible: bool,
) -> Result<Vec<LayerChannelSummary>, CanonicalApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let sessions = state.sessions.clone();
    scoped_blocking(move || sessions.set_layer_visible(&dataset, &root, layer_id, visible))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "session task failed".to_owned(),
            )
        })?
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

/// Upper bound on markers one request may ask for.
const MAX_3D_OBJECT_BUDGET: usize = 2_000_000;

pub(crate) async fn dataset_instance_overlays(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Json(requests): Json<Vec<newvolim_protocol::ImageInstanceOverlays>>,
) -> Result<BinaryRouteResponse<endpoints::DisplayInstanceOverlays>, CanonicalApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let session = state
        .sessions
        .session_for(&dataset, &root)
        .map_err(|e| CanonicalApiError::new(StatusCode::BAD_REQUEST, e))?;
    let roots = state.catalog_snapshot()?.overlays.clone();
    let features = state.features.clone();
    let bytes = scoped_blocking(move || {
        placed_instance_overlays(&session, &features, &roots, &requests).map(|m| m.encode())
    })
    .await
    .map_err(|e| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| CanonicalApiError::new(StatusCode::BAD_REQUEST, e))?;
    BinaryRouteResponse::<endpoints::DisplayInstanceOverlays>::from_parts(
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/octet-stream"),
            ),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
        bytes,
    )
}

pub(crate) async fn dataset_object_markers(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Query(query): Query<newvolim_protocol::ObjectMarkersQuery>,
) -> Result<BinaryRouteResponse<endpoints::ObjectsMarkers3d>, CanonicalApiError> {
    let requests = query.overlays.0;
    let labels = query.labels.map(|labels| labels.0).unwrap_or_default();
    let budget = query
        .budget
        .unwrap_or(newvolim_protocol::DEFAULT_3D_OBJECT_BUDGET)
        .min(MAX_3D_OBJECT_BUDGET);
    let _ = query.v;
    let root = state.resolve_dataset(&dataset)?;
    let feature_root = state.resolve_features(&dataset)?;
    let sessions = state.sessions.clone();
    let features = state.features.clone();
    let started = Instant::now();
    let bytes = scoped_blocking(move || {
        let session = sessions.session_for(&dataset, &root)?;
        let spacing = session
            .portable_level_spacings()
            .map_err(|error| error.to_string())?
            .into_iter()
            .next()
            .ok_or("object markers need level-zero spacing")?;
        features
            .overlays()
            .scene_markers(
                &feature_root,
                &requests,
                &labels,
                spacing.map(f64::from),
                budget,
            )
            .map(|set| set.encode())
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "object marker task failed".to_owned(),
        )
    })?
    .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    let timing = HeaderValue::try_from(format!(
        "markers;dur={:.3}",
        started.elapsed().as_secs_f64() * 1_000.0
    ))
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not encode marker timing header".to_owned(),
        )
    })?;
    BinaryRouteResponse::<endpoints::ObjectsMarkers3d>::from_parts(
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/octet-stream"),
            ),
            (header::HeaderName::from_static("server-timing"), timing),
        ],
        bytes,
    )
}
