use super::metadata_values::physical_length_scale;
use crate::features::store::FeatureStore;
use crate::{
    dataset_identity, endpoints, header, image_group, movie_job, scoped_blocking, AppState,
    AxumPath, BinaryRouteResponse, CanonicalApiError, ChannelEdit, HashMap, HeaderValue,
    ImageInstanceAddRequest, ImageInstanceDisplayStateRequest, ImageInstanceOrderEdit,
    ImageInstanceTransformEdit, Instant, Json, LayerChannelSummary, LayerVisibility, LocalSession,
    MarkerSet, PathBuf, Query, State, StatusCode,
};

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

pub(crate) fn validated_image_placement(
    session: &LocalSession,
    layer_id: u64,
    edit: &newvolim_protocol::ImageInstancePlacementEdit,
) -> Result<newvolim_scene::RigidPlacement, String> {
    let layers = session.layer_channels();
    let primary = layers
        .iter()
        .find(|l| l.instance_id == "primary")
        .ok_or("scene has no primary image reference")?;
    let target = layers
        .iter()
        .find(|l| l.layer_id == layer_id)
        .ok_or("image instance is absent")?;
    if target.instance_id == "primary" && !edit.placement.is_identity() {
        return Err("the primary image is the fixed placement reference".into());
    }
    let unit_for = |id| -> Result<f64, String> {
        let xy = session
            .portable_layer_plane_unit(newvolim_scene::LayerId(id), 0, 1)
            .map_err(|e| e.to_string())?
            .ok_or("image XY axes need known matching physical units")?;
        let xz = session
            .portable_layer_plane_unit(newvolim_scene::LayerId(id), 0, 2)
            .map_err(|e| e.to_string())?
            .ok_or("image XZ axes need known matching physical units")?;
        let scale = physical_length_scale(&xy).ok_or("image physical unit is unsupported")?;
        if Some(scale) != physical_length_scale(&xz) {
            return Err("image axes use inconsistent physical units".into());
        }
        Ok(scale)
    };
    let scene_unit = unit_for(primary.layer_id)?;
    let input_unit = physical_length_scale(&edit.physical_unit)
        .ok_or("placement requires an explicit supported physical length unit")?;
    let p = edit.placement.validated()?;
    newvolim_scene::RigidPlacement::new(
        p.rotation_xyzw,
        p.translation_xyz.map(|v| v * (input_unit / scene_unit)),
    )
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
    let layers = scoped_blocking(move || -> Result<Vec<LayerChannelSummary>, String> {
        let session_key = sessions.stable_session_key(&root)?;
        let mut prepared = sessions.session_for(&dataset, &root)?;
        for image in prepared
            .layer_channels()
            .into_iter()
            .filter(|l| l.layer_id != 0)
        {
            prepared
                .remove_image_layer(newvolim_scene::LayerId(image.layer_id))
                .map_err(|e| e.to_string())?;
        }
        for image in &snapshot.image_instances {
            let id = if image.instance_id == "primary" {
                newvolim_scene::LayerId(0)
            } else {
                let source_root = &sources[&image.dataset_id];
                let stable_source = dataset_identity::stable_dataset_id(source_root)?;
                let publication = sessions
                    .dataset_versions
                    .version(stable_source.as_str())?
                    .try_into()
                    .map_err(|message: &'static str| message.to_owned())?;
                prepared
                    .add_portable_image_layer_instance_with_publication(
                        source_root,
                        stable_source.into(),
                        publication,
                        image.source_revision.clone(),
                        image.instance_id.clone(),
                    )
                    .map_err(|e| e.to_string())?
            };
            let source = prepared
                .layer_channels()
                .into_iter()
                .find(|l| l.layer_id == id.0)
                .ok_or("restored source is absent")?;
            let pose = image.placement_for_source_origin(source.source_transform.translation)?;
            if id.0 == 0 && pose.rotation_xyzw != [0., 0., 0., 1.] {
                return Err("primary reference rotation is unsupported".into());
            }
            prepared
                .set_image_layer_placement(id, pose)
                .map_err(|e| e.to_string())?;
            prepared
                .set_layer_visible(id, image.visible)
                .map_err(|e| e.to_string())?;
        }
        for (target, image) in snapshot.image_instances.iter().enumerate() {
            let mut attempts = 0;
            loop {
                attempts += 1;
                if attempts > 16 {
                    return Err("could not restore image composite order".into());
                }
                let layers = prepared.layer_channels();
                let current = layers
                    .iter()
                    .position(|l| l.instance_id == image.instance_id)
                    .ok_or("restored instance is absent")?;
                if current == target {
                    break;
                }
                prepared
                    .move_image_layer(
                        newvolim_scene::LayerId(layers[current].layer_id),
                        if current > target { -1 } else { 1 },
                    )
                    .map_err(|e| e.to_string())?;
            }
        }
        movie_job::apply_scene(&mut prepared, &snapshot.scene)?;
        // Source visibility is canonical in the saved instance list, rather than inferred by position.
        for image in &snapshot.image_instances {
            let id = prepared
                .layer_channels()
                .into_iter()
                .find(|l| l.instance_id == image.instance_id)
                .ok_or("restored image missing")?
                .layer_id;
            prepared
                .set_layer_visible(newvolim_scene::LayerId(id), image.visible)
                .map_err(|e| e.to_string())?;
        }
        let result = prepared.layer_channels();
        sessions
            .sessions
            .lock()
            .map_err(|_| "session store lock failed")?
            .insert(session_key, prepared);
        Ok(result)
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

/// The 3D detection markers of the requested overlays as a binary `MarkerSet`
/// (`newvolim_residency::points`): Palace-local physical positions, radii and colours,
/// deterministically decimated to `budget`. The browser splats them itself after its volume
/// pass; server frames do the same internally.

/// Keep source feature arrays/objects native. Only transient display geometry is transformed.
pub(crate) fn placed_instance_overlays(
    session: &LocalSession,
    features: &FeatureStore,
    roots: &HashMap<String, PathBuf>,
    requests: &[newvolim_protocol::ImageInstanceOverlays],
) -> Result<MarkerSet, String> {
    if requests.len() > 4 {
        return Err("at most four image overlay recipes per frame".into());
    }
    if requests.iter().map(|r| r.labels.len()).sum::<usize>() > 4 {
        return Err("at most four categorical label previews per comparison".into());
    }
    let layers = session.layer_channels();
    let reference = layers
        .iter()
        .find(|l| l.layer_id == 0)
        .ok_or("reference image is absent")?;
    let mut display = MarkerSet::default();
    for request in requests {
        let image = layers
            .iter()
            .find(|l| l.instance_id == request.instance_id)
            .ok_or("overlay image instance is absent")?;
        if image.source_revision != request.source_revision {
            return Err("overlay source revision changed".into());
        }
        if !image.visible {
            continue;
        }
        if request.objects.len() > 16 || request.labels.len() > 4 {
            return Err("image overlay recipe exceeds the display budget".into());
        }
        let image_root = PathBuf::from(&image.source_path);
        let root = roots.get(&image.dataset_id).unwrap_or(&image_root);
        let native = features.scene_markers(
            root,
            &request.objects,
            &request.labels,
            image.source_transform.scale,
            newvolim_protocol::DEFAULT_3D_OBJECT_BUDGET / requests.len().max(1),
        )?;
        let shift = |t| newvolim_protocol::RigidPlacement::new([0., 0., 0., 1.], t);
        let placement = shift(image.source_transform.translation)?
            .then(request.placement)?
            .then(shift(reference.source_transform.translation.map(|x| -x))?)?;
        let placed = native.placed_by(placement)?;
        display.layers.extend(placed.layers);
        display.points.extend(placed.points);
        display.segments.extend(placed.segments);
        display.masks.extend(placed.masks);
    }
    Ok(display)
}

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
