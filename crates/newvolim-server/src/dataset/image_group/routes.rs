use crate::dataset::context::DatasetImageGroupRouteState;
use crate::dataset::image_group::application::{
    ImageGroupApplication, ImageGroupError, ImageGroupErrorKind,
};
use crate::http::{error::CanonicalApiError, response::BinaryRouteResponse};
use axum::{
    extract::{Path as AxumPath, Query, State},
    http::{header, HeaderValue, StatusCode},
    Json,
};
use newvolim_api_contracts::domains::render as endpoints;
use newvolim_portable::session::LayerChannelSummary;
use newvolim_protocol::{
    ChannelEdit, ImageInstanceAddRequest, ImageInstanceDisplayStateRequest, ImageInstanceOrderEdit,
    ImageInstanceTransformEdit, LayerVisibility,
};
use std::{collections::HashMap, time::Instant};

fn application(state: &DatasetImageGroupRouteState) -> ImageGroupApplication {
    ImageGroupApplication::new(state.resolver.sessions(), state.features.clone())
}

fn application_error(error: ImageGroupError) -> CanonicalApiError {
    let status = match error.kind {
        ImageGroupErrorKind::Invalid => StatusCode::BAD_REQUEST,
        ImageGroupErrorKind::TaskFailed => StatusCode::INTERNAL_SERVER_ERROR,
    };
    CanonicalApiError::new(status, error.message)
}

/// Siblings share a container, not necessarily a field of view. Offer explicit selection;
/// never automatically overlay equal-shaped images from different sites.
pub(crate) async fn dataset_image_group(
    State(state): State<DatasetImageGroupRouteState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
) -> Result<Json<Vec<newvolim_protocol::GroupImage>>, CanonicalApiError> {
    let root = state.resolver.resolve_dataset(&dataset)?;
    let registered = {
        let snapshot = state.resolver.catalog_snapshot()?;
        snapshot
            .datasets
            .iter()
            .filter(|(name, _)| !snapshot.overlays.contains_key(*name))
            .map(|(name, root)| (name.clone(), root.clone()))
            .collect()
    };
    application(&state)
        .siblings(root, registered)
        .await
        .map(Json)
        .map_err(application_error)
}

pub(crate) async fn add_dataset_layer(
    State(state): State<DatasetImageGroupRouteState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Json(layer): Json<ImageInstanceAddRequest>,
) -> Result<Json<Vec<LayerChannelSummary>>, CanonicalApiError> {
    let root = state.resolver.resolve_dataset(&dataset)?;
    let layer_root = state.resolver.resolve_dataset(&layer.dataset_id)?;
    let source_revision = state
        .resolver
        .sessions()
        .revision_for(&layer.dataset_id, &layer_root)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    let layer_dataset = layer.dataset_id;
    let instance_id = layer.instance_id;
    application(&state)
        .add_layer(
            dataset,
            root,
            layer_dataset,
            layer_root,
            source_revision,
            instance_id,
        )
        .await
        .map(Json)
        .map_err(application_error)
}

pub(crate) async fn remove_dataset_layer(
    State(state): State<DatasetImageGroupRouteState>,
    AxumPath(endpoints::DatasetLayerPath { dataset, layer }): AxumPath<endpoints::DatasetLayerPath>,
) -> Result<Json<Vec<LayerChannelSummary>>, CanonicalApiError> {
    let root = state.resolver.resolve_dataset(&dataset)?;
    application(&state)
        .remove_layer(dataset, root, layer)
        .await
        .map(Json)
        .map_err(application_error)
}

pub(crate) async fn move_dataset_layer(
    State(state): State<DatasetImageGroupRouteState>,
    AxumPath(endpoints::DatasetLayerPath { dataset, layer }): AxumPath<endpoints::DatasetLayerPath>,
    Json(edit): Json<ImageInstanceOrderEdit>,
) -> Result<Json<Vec<LayerChannelSummary>>, CanonicalApiError> {
    let root = state.resolver.resolve_dataset(&dataset)?;
    application(&state)
        .move_layer(dataset, root, layer, edit.direction)
        .await
        .map(Json)
        .map_err(application_error)
}

pub(crate) async fn set_dataset_layer_transform(
    State(state): State<DatasetImageGroupRouteState>,
    AxumPath(endpoints::DatasetLayerPath { dataset, layer }): AxumPath<endpoints::DatasetLayerPath>,
    Json(edit): Json<ImageInstanceTransformEdit>,
) -> Result<Json<Vec<LayerChannelSummary>>, CanonicalApiError> {
    let root = state.resolver.resolve_dataset(&dataset)?;
    application(&state)
        .set_layer_translation(dataset, root, layer, edit.translation_xyz)
        .await
        .map(Json)
        .map_err(application_error)
}

/// Validate every source and reconstruct the complete stack on a clone before one commit.
pub(crate) async fn restore_image_comparison(
    State(state): State<DatasetImageGroupRouteState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Json(snapshot): Json<newvolim_protocol::ViewerSnapshot>,
) -> Result<Json<Vec<LayerChannelSummary>>, CanonicalApiError> {
    snapshot
        .validate()
        .map_err(|e| CanonicalApiError::new(StatusCode::BAD_REQUEST, e))?;
    if snapshot.image_instances.is_empty()
        || snapshot.image_instances.len() > newvolim_protocol::MAX_IMAGE_INSTANCES
    {
        return Err(CanonicalApiError::from((
            StatusCode::BAD_REQUEST,
            format!(
                "comparison must contain one to {} source instances",
                newvolim_protocol::MAX_IMAGE_INSTANCES
            ),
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
    // The route and saved primary may use different names for the same source.
    // Resolve both at the catalog boundary before checking comparison ownership.
    let (dataset_id, _, root) = state.resolver.resolve_canonical_dataset_record(&dataset)?;
    let (primary_id, _, _) = state
        .resolver
        .resolve_canonical_dataset_record(&primary.dataset_id)?;
    if primary_id != dataset_id {
        return Err(CanonicalApiError::from((
            StatusCode::BAD_REQUEST,
            "comparison primary dataset does not match".into(),
        )));
    }
    let mut sources = HashMap::new();
    for image in &snapshot.image_instances {
        let source = state.resolver.resolve_dataset(&image.dataset_id)?;
        let revision = state
            .resolver
            .sessions()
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
    let layers = application(&state)
        .restore(dataset, root, snapshot, sources)
        .await
        .map_err(application_error)?;
    Ok(Json(layers))
}

pub(crate) async fn set_dataset_layer_placement(
    State(state): State<DatasetImageGroupRouteState>,
    AxumPath(endpoints::DatasetLayerPath { dataset, layer }): AxumPath<endpoints::DatasetLayerPath>,
    Json(edit): Json<newvolim_protocol::ImageInstancePlacementEdit>,
) -> Result<Json<Vec<LayerChannelSummary>>, CanonicalApiError> {
    let root = state.resolver.resolve_dataset(&dataset)?;
    let snapshot = state
        .resolver
        .sessions()
        .session_for(&dataset, &root)
        .map_err(|e| CanonicalApiError::new(StatusCode::BAD_REQUEST, e))?;
    let target = snapshot
        .layer_channels()
        .into_iter()
        .find(|l| l.layer_id == layer)
        .ok_or((StatusCode::NOT_FOUND, "image instance is absent".into()))?;
    let source = state.resolver.resolve_dataset(&target.dataset_id)?;
    let revision = state
        .resolver
        .sessions()
        .revision_for(&target.dataset_id, &source)
        .map_err(|e| CanonicalApiError::new(StatusCode::BAD_REQUEST, e))?;
    if revision != edit.source_revision || revision != target.source_revision {
        return Err(CanonicalApiError::from((
            StatusCode::CONFLICT,
            "image source revision changed; refresh before applying a pose".into(),
        )));
    }
    application(&state)
        .set_layer_placement(dataset, root, layer, edit)
        .await
        .map(Json)
        .map_err(application_error)
}

/// Replace one live image layer's B-spline displacement (`bspline_displacement_v1`).
///
/// The grid must respect the fold limit (`BSPLINE_MAX_JACOBIAN_ENTRY`): a single changed knot
/// beyond it is clamped (the response carries the admitted grid); other folding grids are
/// rejected with 400 unless the excess is unchanged from the live field or dataset sidecar.
pub(crate) async fn set_dataset_layer_deformation(
    State(state): State<DatasetImageGroupRouteState>,
    AxumPath(endpoints::DatasetLayerPath { dataset, layer }): AxumPath<endpoints::DatasetLayerPath>,
    Json(edit): Json<newvolim_protocol::LayerDeformationEdit>,
) -> Result<Json<Vec<LayerChannelSummary>>, CanonicalApiError> {
    if let Some(field) = edit.field.as_ref() {
        field
            .validate()
            .map_err(|e| CanonicalApiError::new(StatusCode::BAD_REQUEST, e))?;
    }
    let root = state.resolver.resolve_dataset(&dataset)?;
    let reason = edit.reason.clone();
    let layers = application(&state)
        .set_layer_deformation(dataset, root, layer, edit, false)
        .await
        .map_err(application_error)?;
    persist_deformation(&layers, layer, reason);
    Ok(Json(layers))
}

fn deformation_export(layer: &LayerChannelSummary) -> newvolim_protocol::LayerDeformationExport {
    newvolim_protocol::LayerDeformationExport {
        layer_id: layer.layer_id,
        instance_id: layer.instance_id.clone(),
        dataset_id: layer.dataset_id.clone(),
        source_path: layer.source_path.clone(),
        name: layer.name.clone(),
        deformation: layer.deformation.clone(),
        placement: Some(layer.canonical_placement()),
    }
}

/// Record the committed edit outside the caller's view scope so a pipeline can read it back.
fn persist_deformation(layers: &[LayerChannelSummary], layer_id: u64, reason: Option<String>) {
    let Some(primary) = layers.iter().find(|layer| layer.layer_id == 0) else {
        return;
    };
    let Some(target) = layers.iter().find(|layer| layer.layer_id == layer_id) else {
        return;
    };
    if let Err(error) =
        crate::deformation_store::save(&primary.dataset_id, deformation_export(target), reason)
    {
        eprintln!("could not persist the layer deformation: {error}");
    }
}

/// Discard live edits and reload the layer dataset's displacement sidecar.
pub(crate) async fn reload_dataset_layer_deformation(
    State(state): State<DatasetImageGroupRouteState>,
    AxumPath(endpoints::DatasetLayerPath { dataset, layer }): AxumPath<endpoints::DatasetLayerPath>,
) -> Result<Json<Vec<LayerChannelSummary>>, CanonicalApiError> {
    let root = state.resolver.resolve_dataset(&dataset)?;
    let edit = newvolim_protocol::LayerDeformationEdit {
        field: None,
        reason: None,
        placement: None,
    };
    let layers = application(&state)
        .set_layer_deformation(dataset, root, layer, edit, true)
        .await
        .map_err(application_error)?;
    persist_deformation(&layers, layer, Some("reset to sidecar".into()));
    Ok(Json(layers))
}

/// Pipeline export: the caller's live image layers plus every durable saved edit for views whose
/// primary image is this dataset.
pub(crate) async fn dataset_layer_deformations(
    State(state): State<DatasetImageGroupRouteState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
) -> Result<Json<newvolim_protocol::LayerDeformationsResponse>, CanonicalApiError> {
    let root = state.resolver.resolve_dataset(&dataset)?;
    let session = state
        .resolver
        .sessions()
        .session_for(&dataset, &root)
        .map_err(|e| CanonicalApiError::new(StatusCode::BAD_REQUEST, e))?;
    let layers = session.layer_channels();
    let primary = layers
        .iter()
        .find(|layer| layer.layer_id == 0)
        .map(|layer| layer.dataset_id.clone())
        .unwrap_or(dataset);
    Ok(Json(newvolim_protocol::LayerDeformationsResponse {
        live: layers.iter().map(deformation_export).collect(),
        saved: crate::deformation_store::list(&primary),
    }))
}

/// Apply the identity-keyed state of the complete image stack as one validated transaction.
pub(crate) async fn set_dataset_image_display_state(
    State(state): State<DatasetImageGroupRouteState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Json(display): Json<ImageInstanceDisplayStateRequest>,
) -> Result<Json<Vec<LayerChannelSummary>>, CanonicalApiError> {
    let root = state.resolver.resolve_dataset(&dataset)?;
    application(&state)
        .set_display_state(dataset, root, display)
        .await
        .map(Json)
        .map_err(application_error)
}

/// Replace the view session's on-top vector overlay: world segments projected with each 3D
/// frame's own camera and composited over the volume (e.g. fitting links). The client then
/// installs a volume scene carrying the same revision.
pub(crate) async fn set_dataset_top_overlay(
    State(state): State<DatasetImageGroupRouteState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Json(overlay): Json<newvolim_protocol::TopOverlay>,
) -> Result<Json<endpoints::TopOverlayReceipt>, CanonicalApiError> {
    let root = state.resolver.resolve_dataset(&dataset)?;
    let revision = overlay.revision;
    application(&state)
        .set_top_overlay(dataset, root, overlay)
        .await
        .map(|segments| Json(endpoints::TopOverlayReceipt { revision, segments }))
        .map_err(application_error)
}

/// Replace one channel's transfer state; every later frame of the dataset renders it.
pub(crate) async fn set_dataset_channel(
    State(state): State<DatasetImageGroupRouteState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Json(edit): Json<ChannelEdit>,
) -> Result<Json<Vec<LayerChannelSummary>>, CanonicalApiError> {
    apply_channel_edit(&state, dataset, edit).await.map(Json)
}

pub(crate) async fn apply_channel_edit(
    state: &DatasetImageGroupRouteState,
    dataset: String,
    edit: ChannelEdit,
) -> Result<Vec<LayerChannelSummary>, CanonicalApiError> {
    let root = state.resolver.resolve_dataset(&dataset)?;
    application(state)
        .set_channel(dataset, root, edit)
        .await
        .map_err(application_error)
}

/// Show or hide one image layer; every later frame of the dataset follows. With every image
/// layer hidden, 3D frames are empty frames with the overlays and 2D slices are blank.
pub(crate) async fn set_dataset_layer_visibility(
    State(state): State<DatasetImageGroupRouteState>,
    AxumPath(endpoints::DatasetLayerPath { dataset, layer }): AxumPath<endpoints::DatasetLayerPath>,
    Json(body): Json<LayerVisibility>,
) -> Result<Json<Vec<LayerChannelSummary>>, CanonicalApiError> {
    apply_layer_visibility(&state, dataset, layer, body.visible)
        .await
        .map(Json)
}

pub(crate) async fn apply_layer_visibility(
    state: &DatasetImageGroupRouteState,
    dataset: String,
    layer_id: u64,
    visible: bool,
) -> Result<Vec<LayerChannelSummary>, CanonicalApiError> {
    let root = state.resolver.resolve_dataset(&dataset)?;
    application(state)
        .set_layer_visible(dataset, root, layer_id, visible)
        .await
        .map_err(application_error)
}

/// Upper bound on markers one request may ask for.
const MAX_3D_OBJECT_BUDGET: u32 = 2_000_000;

pub(crate) async fn dataset_instance_overlays(
    State(state): State<DatasetImageGroupRouteState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Json(requests): Json<Vec<newvolim_protocol::ImageInstanceOverlays>>,
) -> Result<BinaryRouteResponse<endpoints::DisplayInstanceOverlays>, CanonicalApiError> {
    let root = state.resolver.resolve_dataset(&dataset)?;
    let roots = state.resolver.catalog_snapshot()?.overlays.clone();
    let bytes = application(&state)
        .instance_overlays(dataset, root, roots, requests)
        .await
        .map_err(application_error)?;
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
    State(state): State<DatasetImageGroupRouteState>,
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
    let root = state.resolver.resolve_dataset(&dataset)?;
    let feature_root = state.resolver.resolve_features(&dataset)?;
    let started = Instant::now();
    let bytes = application(&state)
        .object_markers(dataset, root, feature_root, requests, labels, budget)
        .await
        .map_err(application_error)?;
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
