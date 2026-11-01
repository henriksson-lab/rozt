use super::{
    apply_tile_recipe, catalog_index, dataset_identity, demand_scene_plan_only,
    encode_source_chunks_binary, endpoints, finish_composition, header, image_group,
    is_unrenderable, movie_job, physical_object_store, planned_scene_route_frame,
    portable_pyramid_shapes_xyz, qupath_geojson, scoped_blocking, source_chunk_plan_only,
    source_chunk_service, validate_render_extent, AnnotationDatasetSource, AnnotationImageInstance,
    AnnotationLayer, AnnotationLayerCreateRequest, AnnotationSaveReport, AnnotationSaveTarget,
    AnnotationSceneQuery, AnnotationStore, AnnotationVisibility, AppState, Arc, AxumPath, BTreeMap,
    BinaryRouteResponse, BulkImageMetadataPatchRequest, BulkImageMetadataPatchResponse,
    CameraControls, CanonicalApiError, ChannelEdit, DatasetCatalogMetadata, DatasetImageDescriptor,
    DatasetListEntry, FeatureStore, FrameSize, HashMap, HashSet, HeaderMap, HeaderName,
    HeaderValue, ImageInstanceAddRequest, ImageInstanceDisplayStateRequest, ImageInstanceOrderEdit,
    ImageInstanceTransformEdit, ImageMetadataKeySummary, ImageMetadataPatchOperation,
    ImageMetadataPatchResult, ImageMetadataPatchStatus, InstanceAnnotationQuery,
    InstanceAnnotationSources, Instant, Json, LayerChannelSummary, LayerId, LayerVisibility,
    LocalSession, MarkerSet, Mutex, NativePortableDrawRequest, Ordering, Path, PathBuf,
    QuPathAnnotation, Query, RenderView, RoiSaveReport, RoiTableSummary, SceneChunksRequest,
    ScenePlanParameters, ScenePlanRequest, SceneSettings, SessionStore, SourceChunkScalar,
    SourcePlaneChunksRequest, State, StatusCode,
};
use crate::catalog_routes::persist_catalog_generation;

pub(super) fn annotation_dataset(
    state: &AppState,
    dataset: &str,
) -> Result<PathBuf, CanonicalApiError> {
    // Review data belongs to the overlay, not to its immutable source image.
    state.resolve_features(dataset)
}

pub(super) type AnnotationLayerResponse =
    newvolim_protocol::AnnotationLayerWire<Vec<QuPathAnnotation>>;

pub(super) async fn annotation_layers(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
) -> Result<Json<Vec<AnnotationLayerResponse>>, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    state
        .annotations
        .layers(&dataset, &root)
        .map(|layers| Json(layers.iter().map(AnnotationLayer::wire).collect()))
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(super) async fn create_annotation_layer(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Json(body): Json<AnnotationLayerCreateRequest>,
) -> Result<Json<AnnotationLayerResponse>, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    let source_revision = state
        .sessions
        .revision_for(&dataset, &state.resolve_dataset(&dataset)?)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    state
        .annotations
        .create(
            &dataset,
            &root,
            body.name,
            body.kind,
            source_revision,
            body.coordinate_system,
        )
        .map(|layer| Json(layer.wire()))
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(super) async fn annotation_layer(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetLayerPath { dataset, layer }): AxumPath<endpoints::DatasetLayerPath>,
) -> Result<Json<AnnotationLayerResponse>, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    state
        .annotations
        .edit(&dataset, &root, layer, |item| Ok(item.clone()))
        .map(|layer| Json(layer.wire()))
        .map_err(|message| CanonicalApiError::new(StatusCode::NOT_FOUND, message))
}

pub(super) async fn delete_annotation_layer(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetLayerPath { dataset, layer }): AxumPath<endpoints::DatasetLayerPath>,
) -> Result<StatusCode, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    state
        .annotations
        .remove_layer(&dataset, &root, layer)
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(|message| CanonicalApiError::new(StatusCode::NOT_FOUND, message))
}

pub(super) async fn physical_objects(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
) -> Result<Json<physical_object_store::Document>, CanonicalApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let session = state
        .sessions
        .session_for(&dataset, &root)
        .map_err(|e| CanonicalApiError::new(StatusCode::BAD_REQUEST, e))?;
    state
        .sessions
        .physical_objects
        .list(&root, &session)
        .map(Json)
        .map_err(|e| CanonicalApiError::new(StatusCode::BAD_REQUEST, e))
}

pub(super) async fn import_physical_objects(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Json(document): Json<physical_object_store::Document>,
) -> Result<Json<physical_object_store::Document>, CanonicalApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let session = state
        .sessions
        .session_for(&dataset, &root)
        .map_err(|e| CanonicalApiError::new(StatusCode::BAD_REQUEST, e))?;
    state
        .sessions
        .physical_objects
        .merge(&root, &session, document)
        .map(Json)
        .map_err(|e| CanonicalApiError::new(StatusCode::BAD_REQUEST, e))
}

pub(super) async fn clear_physical_objects(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
) -> Result<Json<physical_object_store::Document>, CanonicalApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let session = state
        .sessions
        .session_for(&dataset, &root)
        .map_err(|e| CanonicalApiError::new(StatusCode::BAD_REQUEST, e))?;
    state
        .sessions
        .physical_objects
        .clear(&root, &session)
        .map(Json)
        .map_err(|e| CanonicalApiError::new(StatusCode::BAD_REQUEST, e))
}

pub(super) async fn edit_physical_object(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetObjectIdPath { dataset, id }): AxumPath<
        endpoints::DatasetObjectIdPath,
    >,
    Json(edit): Json<physical_object_store::DisplayEdit>,
) -> Result<Json<physical_object_store::Document>, CanonicalApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let session = state
        .sessions
        .session_for(&dataset, &root)
        .map_err(|e| CanonicalApiError::new(StatusCode::BAD_REQUEST, e))?;
    state
        .sessions
        .physical_objects
        .edit(&root, &session, id, edit)
        .map(Json)
        .map_err(|e| CanonicalApiError::new(StatusCode::BAD_REQUEST, e))
}

pub(super) async fn remove_physical_object(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetObjectIdPath { dataset, id }): AxumPath<
        endpoints::DatasetObjectIdPath,
    >,
) -> Result<Json<physical_object_store::Document>, CanonicalApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let session = state
        .sessions
        .session_for(&dataset, &root)
        .map_err(|e| CanonicalApiError::new(StatusCode::BAD_REQUEST, e))?;
    state
        .sessions
        .physical_objects
        .remove(&root, &session, id)
        .map(Json)
        .map_err(|e| CanonicalApiError::new(StatusCode::BAD_REQUEST, e))
}

pub(super) async fn set_annotation_visibility(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetLayerPath { dataset, layer }): AxumPath<endpoints::DatasetLayerPath>,
    Json(body): Json<AnnotationVisibility>,
) -> Result<Json<AnnotationLayerResponse>, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    state
        .annotations
        .edit(&dataset, &root, layer, |item| {
            item.visible = body.visible;
            Ok(item.clone())
        })
        .map(|layer| Json(layer.wire()))
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(super) async fn add_annotation(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetLayerPath { dataset, layer }): AxumPath<endpoints::DatasetLayerPath>,
    Json(body): Json<QuPathAnnotation>,
) -> Result<Json<QuPathAnnotation>, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    state
        .annotations
        .edit(&dataset, &root, layer, |item| item.add(body))
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(super) async fn update_annotation(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetAnnotationPath { dataset, layer, id }): AxumPath<
        endpoints::DatasetAnnotationPath,
    >,
    Json(body): Json<QuPathAnnotation>,
) -> Result<Json<QuPathAnnotation>, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    state
        .annotations
        .edit(&dataset, &root, layer, |item| item.update(id, body))
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(super) async fn delete_annotation(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetAnnotationPath { dataset, layer, id }): AxumPath<
        endpoints::DatasetAnnotationPath,
    >,
) -> Result<StatusCode, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    state
        .annotations
        .edit(&dataset, &root, layer, |item| item.remove(id))
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(super) async fn detach_annotation(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetAnnotationPath { dataset, layer, id }): AxumPath<
        endpoints::DatasetAnnotationPath,
    >,
) -> Result<StatusCode, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    state
        .annotations
        .edit(&dataset, &root, layer, |item| item.detach(id))
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(super) async fn renest_annotation_layer(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetLayerPath { dataset, layer }): AxumPath<endpoints::DatasetLayerPath>,
) -> Result<StatusCode, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    state
        .annotations
        .edit(&dataset, &root, layer, |item| {
            item.renest();
            Ok(())
        })
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(super) async fn save_annotation_layer(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetLayerPath { dataset, layer }): AxumPath<endpoints::DatasetLayerPath>,
) -> Result<Json<String>, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    state
        .annotations
        .save(&dataset, &root, layer)
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(super) async fn save_annotation_to(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetLayerPath { dataset, layer }): AxumPath<endpoints::DatasetLayerPath>,
    Json(body): Json<AnnotationSaveTarget>,
) -> Result<Json<AnnotationSaveReport>, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    let session = state
        .sessions
        .session_for(&dataset, &state.resolve_dataset(&dataset)?)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    state
        .annotations
        .save_to(&dataset, &root, layer, &session, &body.target)
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(super) async fn save_annotation_roi(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetLayerPath { dataset, layer }): AxumPath<endpoints::DatasetLayerPath>,
) -> Result<Json<RoiSaveReport>, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    let session = state
        .sessions
        .session_for(&dataset, &state.resolve_dataset(&dataset)?)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    state
        .annotations
        .save_roi_csv(&dataset, &root, layer, &session)
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(super) async fn annotation_roi_tables(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
) -> Result<Json<Vec<RoiTableSummary>>, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    AnnotationStore::roi_tables(&root)
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(super) async fn import_annotation_roi(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetNamePath { dataset, name }): AxumPath<endpoints::DatasetNamePath>,
) -> Result<Json<AnnotationLayerResponse>, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    let session = state
        .sessions
        .session_for(&dataset, &state.resolve_dataset(&dataset)?)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    state
        .annotations
        .import_roi_table(&dataset, &root, &session, &name)
        .map(|layer| Json(layer.wire()))
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(super) async fn export_annotation_geojson(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetLayerPath { dataset, layer }): AxumPath<endpoints::DatasetLayerPath>,
) -> Result<BinaryRouteResponse<endpoints::LegacyAnnotationsGeojsonExport>, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    let bytes = state
        .annotations
        .edit(&dataset, &root, layer, |item| {
            qupath_geojson::write(&item.annotations).map_err(|error| error.to_string())
        })
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    BinaryRouteResponse::<endpoints::LegacyAnnotationsGeojsonExport>::from_parts(
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/geo+json"),
        )],
        bytes,
    )
}

pub(super) async fn import_annotation_geojson(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetLayerPath { dataset, layer }): AxumPath<endpoints::DatasetLayerPath>,
    body: axum::body::Bytes,
) -> Result<Json<AnnotationLayerResponse>, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    state
        .annotations
        .replace_from_geojson(&dataset, &root, layer, &body)
        .map(|layer| Json(layer.wire()))
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(super) async fn replace_annotation_state(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetLayerPath { dataset, layer }): AxumPath<endpoints::DatasetLayerPath>,
    Json(items): Json<Vec<QuPathAnnotation>>,
) -> Result<Json<AnnotationLayerResponse>, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    state
        .annotations
        .edit(&dataset, &root, layer, |current| {
            current.replace_items(items)?;
            Ok(current.clone())
        })
        .map(|layer| Json(layer.wire()))
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

/// Native annotations are transferred once per source, not copied into a comparison dataset.
pub(super) async fn instance_annotation_layers(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
) -> Result<Json<InstanceAnnotationSources>, CanonicalApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let session = state
        .sessions
        .session_for(&dataset, &root)
        .map_err(|e| CanonicalApiError::new(StatusCode::BAD_REQUEST, e))?;
    let mut seen = HashSet::new();
    let mut sources = Vec::new();
    let mut instances = Vec::new();
    for image in session.layer_channels() {
        if seen.insert(image.dataset_id.clone()) {
            let root = state.resolve_features(&image.dataset_id)?;
            let layers = state
                .annotations
                .layers(&image.dataset_id, &root)
                .map_err(|e| CanonicalApiError::new(StatusCode::BAD_REQUEST, e))?;
            sources.push(AnnotationDatasetSource {
                dataset_id: image.dataset_id.clone(),
                source_revision: image.source_revision.clone(),
                layers: layers.iter().map(AnnotationLayer::wire).collect(),
            });
        }
        instances.push(AnnotationImageInstance {
            layer_id: image.layer_id,
            instance_id: image.instance_id,
            dataset_id: image.dataset_id,
        });
    }
    Ok(Json(InstanceAnnotationSources { sources, instances }))
}

pub(super) async fn instance_annotation_owners(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Query(query): Query<InstanceAnnotationQuery>,
) -> Result<Json<Vec<(u64, newvolim_protocol::ImageAnnotationOwner)>>, CanonicalApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let mut session = state
        .sessions
        .session_for(&dataset, &root)
        .map_err(|e| CanonicalApiError::new(StatusCode::BAD_REQUEST, e))?;
    apply_tile_recipe(&mut session, query.recipe.as_ref().map(|value| &value.0))
        .map_err(|e| CanonicalApiError::new(StatusCode::BAD_REQUEST, e))?;
    let visibility = query.annotation_visibility.as_ref().map(|value| &value.0);
    let roots = state.catalog_snapshot()?.overlays.clone();
    bind_instance_annotations(
        &mut session,
        &state.sessions,
        &state.annotations,
        &roots,
        visibility.map(Vec::as_slice),
    )
    .map_err(|e| CanonicalApiError::new(StatusCode::BAD_REQUEST, e))?;
    let mut rows = session
        .instance_annotation_owners()
        .iter()
        .map(|(id, owner)| (id.0, owner.clone()))
        .collect::<Vec<_>>();
    rows.sort_by_key(|r| r.0);
    Ok(Json(rows))
}

/// Build ephemeral display geometry for every loaded image instance while all
/// native annotations remain in their owning dataset's coordinate system/store.
fn scene_layer_transform(
    value: newvolim_protocol::LayerTransformValue,
) -> newvolim_scene::LayerTransform {
    newvolim_scene::LayerTransform {
        scale: value.scale,
        translation: value.translation,
        placement: value.placement,
    }
}

pub(super) fn bind_instance_annotations(
    session: &mut LocalSession,
    sessions: &SessionStore,
    annotations: &AnnotationStore,
    roots: &HashMap<String, PathBuf>,
    scene_layers: Option<&[newvolim_protocol::MovieLayerState]>,
) -> Result<(), String> {
    let binding_started = Instant::now();
    let images = session.layer_channels();
    let mut revisions = Vec::new();
    for image in images.iter().filter(|image| image.visible) {
        let image_root = PathBuf::from(&image.source_path);
        let annotation_root = roots.get(&image.dataset_id).unwrap_or(&image_root);
        revisions.push((
            image.dataset_id.clone(),
            annotation_root.to_string_lossy().into_owned(),
            annotations.revision(&image.dataset_id, annotation_root)?,
        ));
    }
    let binding_key = serde_json::to_vec(&(&images, &revisions, scene_layers.unwrap_or_default()))
        .map_err(|error| format!("annotation binding cache key: {error}"))?;
    let revisions_ms = binding_started.elapsed().as_secs_f64() * 1_000.0;
    if let Some(prepared) = annotations.cached_prepared_binding(&binding_key) {
        session.install_prepared_annotation_binding(&prepared);
        return Ok(());
    }
    if let Some(display) = annotations.cached_binding(&binding_key) {
        // The common image-only interaction must not clone and rebuild the complete Scene just
        // to install an already-known empty annotation list. Registered physical surfaces use
        // the high ID namespace and are intentionally ignored by this check.
        if display.is_empty()
            && session
                .annotations()
                .iter()
                .all(|annotation| annotation.id.0 >= (1_u64 << 31))
        {
            return Ok(());
        }
        session
            .set_instance_annotation_display(display.as_ref().clone())
            .map_err(|error| error.to_string())?;
        annotations.cache_prepared_binding(binding_key, session.clone());
        return Ok(());
    }

    let mut display = Vec::new();
    for image in images {
        if !image.visible {
            continue;
        }
        let image_root = PathBuf::from(&image.source_path);
        let annotation_root = roots.get(&image.dataset_id).unwrap_or(&image_root);
        let layers_started = Instant::now();
        let layers = annotations.layers(&image.dataset_id, annotation_root)?;
        let layers_ms = layers_started.elapsed().as_secs_f64() * 1_000.0;
        let mut native = sessions.session_for(&image.dataset_id, &image_root)?;
        // Source calibration and fallback channel colour belong to the image instance, not to
        // individual graph primitives. `layer_channels()` also computes storage diagnostics;
        // doing that inside the primitive loop made a 37k-segment cold binding take 45 seconds.
        let source_transform = native
            .layer_channels()
            .into_iter()
            .find(|summary| summary.layer_id == 0)
            .ok_or("annotation source calibration is absent")?
            .source_transform;
        let fallback_color = image
            .channels
            .first()
            .filter(|channel| channel.color_srgb != [255; 3])
            .map(|channel| channel.color_srgb);
        for layer in layers {
            let key = format!("annotation:{}:{}", image.instance_id, layer.id);
            let visible = scene_layers
                .and_then(|layers| {
                    layers.iter().find(|s| {
                        s.stable_key == key
                            || (image.instance_id == "primary"
                                && s.stable_key == format!("annotation:{}", layer.id))
                    })
                })
                .map_or(layer.visible, |state| state.visible);
            if !visible {
                continue;
            }
            for item in layer.annotations.iter() {
                if let Some(newvolim_protocol::AnnotationSemantic::Graph(graph)) = &item.semantic {
                    if graph.coordinate_system.dataset_id != image.dataset_id
                        || graph.coordinate_system.source_revision != image.source_revision
                    {
                        return Err(
                            "trace graph belongs to a different source image revision".into()
                        );
                    }
                }
            }
            let layer_started = Instant::now();
            native
                .set_qupath_annotations(&layer.annotations)
                .map_err(|e| e.to_string())?;
            let geometry_ms = layer_started.elapsed().as_secs_f64() * 1_000.0;
            let copy_started = Instant::now();
            let implicit_color_ids = layer
                .annotations
                .iter()
                .filter(|annotation| annotation.effective_color().is_none())
                .map(|annotation| annotation.id)
                .collect::<HashSet<_>>();
            for original in native
                .annotations()
                .iter()
                .filter(|a| a.id.0 < (1u64 << 31))
            {
                let Some(source_id) = native.source_annotation_id(original.id) else {
                    continue;
                };
                let landmark = native.is_landmark_annotation(original.id);
                let mut annotation = original.clone();
                annotation.geometry = annotation.geometry.mapped_between_images(
                    scene_layer_transform(source_transform),
                    scene_layer_transform(image.transform),
                );
                if implicit_color_ids.contains(&source_id) {
                    if let Some(color) = fallback_color {
                        annotation.color_srgb = color;
                    }
                }
                let owner = newvolim_protocol::ImageAnnotationOwner {
                    instance_id: image.instance_id.clone(),
                    image_layer_id: image.layer_id,
                    dataset_id: image.dataset_id.clone(),
                    source_revision: image.source_revision.clone(),
                    annotation_layer_id: layer.id,
                    annotation_id: source_id,
                };
                let through_volume = native.graph_volume_mode(original.id);
                display.push((annotation, landmark, through_volume, owner));
            }
            let copy_ms = copy_started.elapsed().as_secs_f64() * 1_000.0;
            if geometry_ms + copy_ms >= 100.0 {
                eprintln!(
                    "annotation cold binding layer={} geometry={geometry_ms:.1}ms copy={copy_ms:.1}ms output={}",
                    layer.name,
                    display.len()
                );
            }
        }
        if layers_ms >= 100.0 {
            eprintln!(
                "annotation cold binding dataset={} load={layers_ms:.1}ms layers",
                image.dataset_id
            );
        }
    }
    let display = Arc::new(display);
    annotations.cache_binding(binding_key.clone(), display.clone());
    if display.is_empty()
        && session
            .annotations()
            .iter()
            .all(|annotation| annotation.id.0 >= (1_u64 << 31))
    {
        return Ok(());
    }
    let install_started = Instant::now();
    session
        .set_instance_annotation_display(display.as_ref().clone())
        .map_err(|e| e.to_string())?;
    let install_ms = install_started.elapsed().as_secs_f64() * 1_000.0;
    let total_ms = binding_started.elapsed().as_secs_f64() * 1_000.0;
    if total_ms >= 100.0 {
        eprintln!(
            "annotation cold binding complete revisions={revisions_ms:.1}ms install={install_ms:.1}ms total={total_ms:.1}ms annotations={}",
            display.len()
        );
    }
    annotations.cache_prepared_binding(binding_key, session.clone());
    Ok(())
}

pub(super) async fn annotation_projection(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Query(query): Query<AnnotationSceneQuery>,
) -> Result<Json<Vec<u32>>, CanonicalApiError> {
    let root = state.resolve_dataset(&dataset)?;
    validate_render_extent(query.width, query.height, RenderView::Volume)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    let size = FrameSize::new(query.width, query.height)
        .map_err(|error| CanonicalApiError::new(StatusCode::BAD_REQUEST, error.to_string()))?;
    let controls = CameraControls {
        orbit_delta: [query.orbit_x, query.orbit_y],
        zoom: query.zoom,
        orientation: query.orientation.map(|value| value.0),
        focus_xyz: query.focus_xyz.map(|value| value.0),
    }
    .validate()
    .map_err(|error| CanonicalApiError::new(StatusCode::BAD_REQUEST, error.to_string()))?;
    let mut session = state
        .sessions
        .session_for(&dataset, &root)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    apply_tile_recipe(&mut session, query.recipe.as_ref().map(|value| &value.0))
        .map_err(|e| CanonicalApiError::new(StatusCode::BAD_REQUEST, e))?;
    let roots = state.catalog_snapshot()?.overlays.clone();
    let visibility = query.annotation_visibility.as_ref().map(|value| &value.0);
    bind_instance_annotations(
        &mut session,
        &state.sessions,
        &state.annotations,
        &roots,
        visibility.map(Vec::as_slice),
    )
    .map_err(|e| CanonicalApiError::new(StatusCode::BAD_REQUEST, e))?;
    newvolim_portable::routes::project_session_annotation_words(&session, &root, size, controls)
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(super) async fn landmark_surface_pick(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Json(request): Json<newvolim_protocol::LandmarkSurfacePickRequest>,
) -> Result<Json<newvolim_protocol::LandmarkSurfacePickResponse>, CanonicalApiError> {
    validate_render_extent(request.width, request.height, RenderView::Volume)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    if request.pixel[0] >= request.width || request.pixel[1] >= request.height {
        return Err(CanonicalApiError::from((
            StatusCode::BAD_REQUEST,
            "pick pixel is outside the frame".into(),
        )));
    }
    if request.targets.is_empty() || request.targets.len() > 4 {
        return Err(CanonicalApiError::from((
            StatusCode::BAD_REQUEST,
            "surface pick requires between one and four displayed isosurfaces".into(),
        )));
    }
    let mut unique_targets = HashSet::new();
    if request.targets.iter().any(|target| {
        !target.isosurface_value.is_finite()
            || !unique_targets.insert((target.layer_id, target.channel))
    }) {
        return Err(CanonicalApiError::from((
            StatusCode::BAD_REQUEST,
            "surface pick targets must be unique and have finite values".into(),
        )));
    }
    let size = FrameSize::new(request.width, request.height)
        .map_err(|error| CanonicalApiError::new(StatusCode::BAD_REQUEST, error.to_string()))?;
    let controls = CameraControls {
        orbit_delta: [0, 0],
        zoom: request.zoom,
        orientation: Some(request.orientation),
        focus_xyz: request.focus_xyz,
    }
    .validate()
    .map_err(|error| CanonicalApiError::new(StatusCode::BAD_REQUEST, error.to_string()))?;
    let root = annotation_dataset(&state, &dataset)?;
    let session = state
        .sessions
        .session_for(&dataset, &root)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    let result = scoped_blocking(move || {
        let draw = NativePortableDrawRequest {
            orientation: controls.orientation,
            focus_xyz: controls.focus_xyz,
            origin_xyz: [0; 3],
            extent_xyz: [1; 3],
            width: size.width,
            height: size.height,
            orbit_x: controls.orbit_delta[0],
            orbit_y: controls.orbit_delta[1],
            zoom: controls.zoom,
        };
        let index = request.pixel[1] as usize * request.width as usize + request.pixel[0] as usize;
        let mut nearest = None;
        let mut failures = Vec::new();
        for target in &request.targets {
            let mut candidate = session.clone();
            if let Err(error) = candidate.retain_isosurface_target(
                LayerId(target.layer_id),
                target.channel,
                target.isosurface_value,
            ) {
                failures.push(error.to_string());
                continue;
            }
            let markers = MarkerSet::default();
            let (plan, mut frame) =
                match planned_scene_route_frame(&candidate, draw, &markers, true, false) {
                    Ok(frame) => frame,
                    Err(error) => {
                        failures.push(error);
                        continue;
                    }
                };
            let composition = plan.composition_for(&frame.backend_composition);
            finish_composition(&composition, &mut frame.backend_composition)
                .map_err(|error| format!("composition receipt failed: {error:?}"))?;
            let Some(&distance) = frame.attachments.first_opacity_distance.get(index) else {
                failures.push("renderer omitted the selected pixel depth".into());
                continue;
            };
            if !distance.is_finite()
                || nearest
                    .as_ref()
                    .is_some_and(|(held, _, _)| distance >= *held)
            {
                continue;
            }
            let Some(ray) = frame.rays.get(index) else {
                failures.push("renderer omitted the selected pixel ray".into());
                continue;
            };
            nearest = Some((distance, *ray, *target));
        }
        let Some((distance, ray, target)) = nearest else {
            return Err(if failures.len() == request.targets.len() {
                format!(
                    "could not test displayed isosurfaces: {}",
                    failures.join("; ")
                )
            } else {
                "the selected pixel does not hit a displayed isosurface".into()
            });
        };
        let physical_xyz = std::array::from_fn(|axis| {
            ray.origin[axis] + ray.direction[axis] * f64::from(distance)
        });
        let picked_image = session
            .layer_channels()
            .into_iter()
            .find(|layer| layer.layer_id == target.layer_id)
            .ok_or("picked image instance is absent")?;
        let voxel_xyz = scene_layer_transform(picked_image.transform).world_to_voxel(physical_xyz);
        Ok(newvolim_protocol::LandmarkSurfacePickResponse {
            request_id: request.request_id,
            physical_xyz,
            voxel_xyz,
            layer_id: target.layer_id,
            channel: target.channel,
            isosurface_value: target.isosurface_value,
        })
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "landmark surface picker stopped unexpectedly".into(),
        )
    })?
    .map_err(|message| CanonicalApiError::new(StatusCode::UNPROCESSABLE_ENTITY, message))?;
    Ok(Json(result))
}

/// Every image layer's channels of a dataset's portable session, as the desktop's
/// `layer_channels` command reports them.
pub(super) async fn dataset_channels(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
) -> Result<Json<Vec<LayerChannelSummary>>, CanonicalApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let session = scoped_blocking(move || state.sessions.session_for(&dataset, &root))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "session task failed".to_owned(),
            )
        })?
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    Ok(Json(session.layer_channels()))
}

pub(super) async fn dataset_image_descriptor(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
) -> Result<Json<DatasetImageDescriptor>, CanonicalApiError> {
    let (dataset_id, _, root) = state.resolve_canonical_dataset_record(&dataset)?;
    let source_id = if let Some((source_id, _)) = dataset.split_once("::") {
        source_id.to_owned()
    } else {
        let snapshot = state.catalog_snapshot()?;
        let mut sources = snapshot
            .entries
            .iter()
            .filter(|entry| entry.dataset_id == dataset_id)
            .map(|entry| entry.source_id.clone());
        let source = sources.next().ok_or_else(|| {
            CanonicalApiError::new(
                StatusCode::NOT_FOUND,
                "dataset has no catalogue source authority".into(),
            )
        })?;
        if sources.any(|candidate| candidate != source) {
            return Err(CanonicalApiError::new(
                StatusCode::CONFLICT,
                "dataset source is ambiguous; use a source-qualified route".into(),
            ));
        }
        source
    };
    let publication = state
        .sessions
        .dataset_versions
        .version(dataset_id.as_str())
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?
        .try_into()
        .map_err(|message: &'static str| {
            CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message.to_owned())
        })?;
    let sessions = state.sessions.clone();
    scoped_blocking(move || {
        let session = sessions.session_for(&dataset, &root)?;
        let source_revision = sessions.revision_for(&dataset, &root)?;
        let shape = session
            .summary()
            .voxel_shape_xyz
            .ok_or_else(|| "dataset has no spatial shape".to_owned())?;
        let voxel_shape_xyz = shape.map(|value| {
            u32::try_from(value).map_err(|_| "dataset spatial shape exceeds u32".to_owned())
        });
        let voxel_shape_xyz = [
            voxel_shape_xyz[0].clone()?,
            voxel_shape_xyz[1].clone()?,
            voxel_shape_xyz[2].clone()?,
        ];
        let (voxel_spacing_xyz, spatial_units_xyz) = session
            .spatial_calibration()
            .map_err(|error| error.to_string())?;
        Ok(DatasetImageDescriptor {
            source_id,
            dataset_id: dataset_id.as_str().to_owned(),
            publication,
            source_revision,
            voxel_shape_xyz,
            pyramid_shapes_xyz: portable_pyramid_shapes_xyz(&session)?,
            voxel_spacing_xyz,
            spatial_units_xyz,
            timepoint_count: session.timepoint_count(),
            layers: session.layer_channels(),
        })
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "image descriptor task failed".to_owned(),
        )
    })?
    .map(Json)
    .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

fn protocol_metadata_property(
    value: blockflow::image_metadata::ImageMetadataProperty,
) -> newvolim_protocol::ImageMetadataProperty {
    use blockflow::image_metadata::ImageMetadataProperty as B;
    use newvolim_protocol::ImageMetadataProperty as P;
    match value {
        B::Categorical {
            value,
            display_name,
            unit,
            description,
        } => P::Categorical {
            value,
            display_name,
            unit,
            description,
        },
        B::String {
            value,
            display_name,
            unit,
            description,
        } => P::String {
            value,
            display_name,
            unit,
            description,
        },
        B::Boolean {
            value,
            display_name,
            unit,
            description,
        } => P::Boolean {
            value,
            display_name,
            unit,
            description,
        },
        B::Integer {
            value,
            display_name,
            unit,
            description,
        } => P::Integer {
            value,
            display_name,
            unit,
            description,
        },
        B::Float {
            value,
            display_name,
            unit,
            description,
        } => P::Float {
            value,
            display_name,
            unit,
            description,
        },
    }
}

fn blockflow_metadata_document(
    value: newvolim_protocol::ImageMetadataDocument,
) -> Result<blockflow::image_metadata::ImageMetadataDocument, String> {
    serde_json::from_value(serde_json::to_value(value).map_err(|error| error.to_string())?)
        .map_err(|error| error.to_string())
}

pub(super) fn protocol_metadata_document(
    value: blockflow::image_metadata::ImageMetadataDocument,
) -> newvolim_protocol::ImageMetadataDocument {
    newvolim_protocol::ImageMetadataDocument {
        schema_version: value.schema_version,
        properties: value
            .properties
            .into_iter()
            .map(|(key, value)| (key, protocol_metadata_property(value)))
            .collect(),
        provenance: value
            .provenance
            .map(|value| newvolim_protocol::ImageMetadataProvenance {
                writer: value.writer,
                updated_at_ms: value.updated_at_ms,
            }),
    }
}

pub(super) fn resolved_image_group(root: &Path) -> Result<PathBuf, String> {
    blockflow::ome_zarr::resolve_ome_image_group(root).map_err(|error| error.to_string())
}

pub(super) fn catalog_metadata(root: &Path) -> DatasetCatalogMetadata {
    let loaded = (|| -> Result<DatasetCatalogMetadata, String> {
        let image_group = resolved_image_group(root)?;
        let snapshot = blockflow::image_metadata::read_image_metadata(&image_group)
            .map_err(|error| error.to_string())?;
        let metadata_path = if image_group.join("zarr.json").is_file() {
            image_group.join("zarr.json")
        } else {
            image_group.join(".zattrs")
        };
        let writable = std::fs::metadata(metadata_path)
            .map(|metadata| !metadata.permissions().readonly())
            .unwrap_or(false);
        Ok(DatasetCatalogMetadata {
            revision: snapshot.revision,
            writable,
            properties: protocol_metadata_document(snapshot.document).properties,
            error: None,
        })
    })();
    loaded.unwrap_or_else(|error| DatasetCatalogMetadata {
        revision: String::new(),
        writable: false,
        properties: BTreeMap::new(),
        error: Some(error),
    })
}

fn commit_catalog_metadata_updates(
    state: &AppState,
    updates: impl IntoIterator<Item = (String, DatasetCatalogMetadata)>,
) -> Result<u64, CanonicalApiError> {
    let _gate = state.catalog_scan.gate.lock().map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "catalog gate failed".to_owned(),
        )
    })?;
    let current = state.catalog_snapshot()?;
    let mut next = (*current).clone();
    let mut changed = false;
    for (dataset, metadata) in updates {
        let entry = next
            .entries
            .iter_mut()
            .find(|entry| entry.name == dataset)
            .ok_or_else(|| (StatusCode::NOT_FOUND, format!("unknown dataset {dataset}")))?;
        if entry.metadata.as_ref() == Some(&metadata) {
            continue;
        }
        let root = next.datasets.get(&dataset).ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                format!("dataset {dataset} has no image root"),
            )
        })?;
        let signature = catalog_index::metadata_signature(root).map_err(|message| {
            CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message)
        })?;
        state
            .registry_config
            .catalog_index
            .save_metadata(root, &signature, &metadata)
            .map_err(|message| {
                CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message)
            })?;
        entry.metadata = Some(metadata);
        changed = true;
    }
    if !changed {
        return Ok(current.revision);
    }
    next.revision = current.revision.saturating_add(1);
    persist_catalog_generation(state, &next)
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    state.install_catalog(next)?;
    if let Ok(mut status) = state.catalog_scan.status.write() {
        status.catalog_revision = current.revision.saturating_add(1);
    }
    Ok(current.revision.saturating_add(1))
}

fn refresh_catalog_entry(
    state: &AppState,
    dataset: &str,
    metadata: DatasetCatalogMetadata,
) -> Result<u64, CanonicalApiError> {
    commit_catalog_metadata_updates(state, [(dataset.to_owned(), metadata)])
}

fn metadata_property_kind(property: &newvolim_protocol::ImageMetadataProperty) -> &'static str {
    use newvolim_protocol::ImageMetadataProperty::*;
    match property {
        Categorical { .. } => "categorical",
        String { .. } => "string",
        Boolean { .. } => "boolean",
        Integer { .. } => "integer",
        Float { .. } => "float",
    }
}

fn metadata_property_value(property: &newvolim_protocol::ImageMetadataProperty) -> String {
    use newvolim_protocol::ImageMetadataProperty::*;
    match property {
        Categorical { value, .. } | String { value, .. } => value.clone(),
        Boolean { value, .. } => value.to_string(),
        Integer { value, .. } => value.to_string(),
        Float { value, .. } => value.to_string(),
    }
}

pub(super) fn metadata_key_summaries(entries: &[DatasetListEntry]) -> Vec<ImageMetadataKeySummary> {
    let mut summaries = BTreeMap::<String, (String, usize, HashSet<String>, bool)>::new();
    for metadata in entries.iter().filter_map(|entry| entry.metadata.as_ref()) {
        for (key, property) in &metadata.properties {
            let kind = metadata_property_kind(property).to_owned();
            let value = metadata_property_value(property);
            let summary = summaries
                .entry(key.clone())
                .or_insert_with(|| (kind.clone(), 0, HashSet::new(), false));
            summary.1 += 1;
            summary.3 |= summary.0 != kind;
            if summary.2.len() < 128 {
                summary.2.insert(value);
            }
        }
    }
    summaries
        .into_iter()
        .map(
            |(key, (property_type, present, values, inconsistent_type))| {
                let mut values = values.into_iter().collect::<Vec<_>>();
                values.sort();
                ImageMetadataKeySummary {
                    key,
                    property_type,
                    present,
                    values,
                    inconsistent_type,
                }
            },
        )
        .collect()
}

pub(super) async fn dataset_image_metadata(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
) -> Result<Json<newvolim_protocol::DatasetImageMetadata>, CanonicalApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let update_state = state.clone();
    let update_dataset = dataset.clone();
    let response = scoped_blocking(move || {
        let image_group = resolved_image_group(&root)?;
        let snapshot = blockflow::image_metadata::read_image_metadata(&image_group)
            .map_err(|error| error.to_string())?;
        let writable = std::fs::metadata(if image_group.join("zarr.json").is_file() {
            image_group.join("zarr.json")
        } else {
            image_group.join(".zattrs")
        })
        .map(|metadata| !metadata.permissions().readonly())
        .unwrap_or(false);
        Ok(newvolim_protocol::DatasetImageMetadata {
            dataset_id: dataset,
            revision: snapshot.revision,
            writable,
            document: protocol_metadata_document(snapshot.document),
            standard_fields: Default::default(),
        })
    })
    .await
    .map_err(|error| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?
    .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    refresh_catalog_entry(
        &update_state,
        &update_dataset,
        DatasetCatalogMetadata {
            revision: response.revision.clone(),
            writable: response.writable,
            properties: response.document.properties.clone(),
            error: None,
        },
    )?;
    Ok(Json(response))
}

pub(super) async fn replace_dataset_image_metadata(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Json(request): Json<newvolim_protocol::ReplaceImageMetadataRequest>,
) -> Result<Json<newvolim_protocol::DatasetImageMetadata>, CanonicalApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let update_state = state.clone();
    let update_dataset = dataset.clone();
    let response = scoped_blocking(move || {
        let image_group = resolved_image_group(&root)?;
        let replacement = blockflow_metadata_document(request.document)?;
        let snapshot = blockflow::image_metadata::replace_image_metadata(
            &image_group,
            Some(&request.expected_revision),
            &replacement,
        )
        .map_err(|error| error.to_string())?;
        Ok(newvolim_protocol::DatasetImageMetadata {
            dataset_id: dataset,
            revision: snapshot.revision,
            writable: true,
            document: protocol_metadata_document(snapshot.document),
            standard_fields: Default::default(),
        })
    })
    .await
    .map_err(|error| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?
    .map_err(|message: String| {
        let status = if message.contains("revision conflict") {
            StatusCode::CONFLICT
        } else {
            StatusCode::BAD_REQUEST
        };
        (status, message)
    })?;
    refresh_catalog_entry(
        &update_state,
        &update_dataset,
        DatasetCatalogMetadata {
            revision: response.revision.clone(),
            writable: response.writable,
            properties: response.document.properties.clone(),
            error: None,
        },
    )?;
    Ok(Json(response))
}

pub(super) async fn patch_dataset_metadata(
    State(state): State<AppState>,
    Json(request): Json<BulkImageMetadataPatchRequest>,
) -> Result<Json<BulkImageMetadataPatchResponse>, CanonicalApiError> {
    if request.dataset_ids.is_empty() || request.dataset_ids.len() > 10_000 {
        return Err(CanonicalApiError::from((
            StatusCode::BAD_REQUEST,
            "bulk metadata edit needs 1 to 10000 datasets".into(),
        )));
    }
    let unique = request.dataset_ids.iter().collect::<HashSet<_>>();
    if unique.len() != request.dataset_ids.len() {
        return Err(CanonicalApiError::new(
            StatusCode::BAD_REQUEST,
            "duplicate dataset ID".into(),
        ));
    }
    let operation_key = match &request.operation {
        ImageMetadataPatchOperation::Set { key, .. }
        | ImageMetadataPatchOperation::Remove { key } => key,
    };
    let valid_key = !operation_key.is_empty()
        && operation_key.as_bytes()[0].is_ascii_lowercase()
        && operation_key.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'.' | b'-')
        });
    if !valid_key {
        return Err(CanonicalApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid metadata key".into(),
        ));
    }

    let worker_state = state.clone();
    let results = scoped_blocking(move || {
        let dataset_ids = request.dataset_ids;
        let next = std::sync::atomic::AtomicUsize::new(0);
        let collected = Mutex::new(Vec::with_capacity(dataset_ids.len()));
        let workers = dataset_ids.len().min(8).max(1);
        std::thread::scope(|scope| {
            for _ in 0..workers {
                let dataset_ids = &dataset_ids;
                let next = &next;
                let collected = &collected;
                let expected = &request.expected_revisions;
                let operation = &request.operation;
                let worker_state = &worker_state;
                scope.spawn(move || loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(dataset_id) = dataset_ids.get(index) else {
                        break;
                    };
                    let result = patch_one_dataset_metadata(
                        worker_state,
                        dataset_id.clone(),
                        expected.get(dataset_id),
                        operation,
                    );
                    if let Ok(mut collected) = collected.lock() {
                        collected.push((index, result));
                    }
                });
            }
        });
        let mut collected = collected.into_inner().unwrap_or_default();
        collected.sort_by_key(|(index, _)| *index);
        collected
            .into_iter()
            .map(|(_, result)| result)
            .collect::<Vec<ImageMetadataPatchResult>>()
    })
    .await
    .map_err(|error| {
        CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
    })?;
    let updates = results
        .iter()
        .filter_map(|result| {
            result
                .metadata
                .clone()
                .map(|metadata| (result.dataset_id.clone(), metadata))
        })
        .collect::<Vec<_>>();
    if !updates.is_empty() {
        commit_catalog_metadata_updates(&state, updates)?;
    }
    Ok(Json(BulkImageMetadataPatchResponse { results }))
}

fn patch_one_dataset_metadata(
    state: &AppState,
    dataset_id: String,
    expected: Option<&String>,
    operation: &ImageMetadataPatchOperation,
) -> ImageMetadataPatchResult {
    let fail = |status, message| ImageMetadataPatchResult {
        dataset_id: dataset_id.clone(),
        status,
        metadata: None,
        message: Some(message),
    };
    let Some(expected) = expected else {
        return fail(
            ImageMetadataPatchStatus::Error,
            "missing expected revision".into(),
        );
    };
    let root = match state.resolve_dataset(&dataset_id) {
        Ok(root) => root,
        Err(error) => return fail(ImageMetadataPatchStatus::Error, error.into_message()),
    };
    let image_group = match resolved_image_group(&root) {
        Ok(root) => root,
        Err(message) => return fail(ImageMetadataPatchStatus::Error, message),
    };
    let current = match blockflow::image_metadata::read_image_metadata(&image_group) {
        Ok(snapshot) => snapshot,
        Err(error) => return fail(ImageMetadataPatchStatus::Error, error.to_string()),
    };
    if &current.revision != expected {
        return fail(
            ImageMetadataPatchStatus::Conflict,
            format!("revision conflict: current {}", current.revision),
        );
    }
    let mut document = protocol_metadata_document(current.document);
    match operation {
        ImageMetadataPatchOperation::Set { key, property } => {
            document.properties.insert(key.clone(), property.clone());
        }
        ImageMetadataPatchOperation::Remove { key } => {
            document.properties.remove(key);
        }
    }
    let replacement = match blockflow_metadata_document(document) {
        Ok(document) => document,
        Err(message) => return fail(ImageMetadataPatchStatus::Error, message),
    };
    let next = match blockflow::image_metadata::replace_image_metadata(
        &image_group,
        Some(expected),
        &replacement,
    ) {
        Ok(snapshot) => snapshot,
        Err(error) => {
            let message = error.to_string();
            let status = if message.contains("revision conflict") {
                ImageMetadataPatchStatus::Conflict
            } else if message.contains("Permission denied") || message.contains("read-only") {
                ImageMetadataPatchStatus::ReadOnly
            } else {
                ImageMetadataPatchStatus::Error
            };
            return fail(status, message);
        }
    };
    let status = if next.revision == current.revision {
        ImageMetadataPatchStatus::Unchanged
    } else {
        ImageMetadataPatchStatus::Updated
    };
    let protocol = protocol_metadata_document(next.document);
    ImageMetadataPatchResult {
        dataset_id,
        status,
        metadata: Some(DatasetCatalogMetadata {
            revision: next.revision,
            writable: true,
            properties: protocol.properties,
            error: None,
        }),
        message: None,
    }
}

pub(super) fn scene_settings(session: &LocalSession) -> SceneSettings {
    SceneSettings {
        depth_scale: session.depth_scale(),
        timepoint: session.timepoint(),
        timepoint_count: session.timepoint_count(),
        time_selection_policy: session.time_selection_policy(),
    }
}

pub(super) async fn dataset_settings(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
) -> Result<Json<SceneSettings>, CanonicalApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let session = scoped_blocking(move || state.sessions.session_for(&dataset, &root))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "session task failed".to_owned(),
            )
        })?
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    Ok(Json(scene_settings(&session)))
}

pub(super) async fn set_dataset_settings(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Json(settings): Json<SceneSettings>,
) -> Result<Json<SceneSettings>, CanonicalApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let sessions = state.sessions.clone();
    scoped_blocking(move || sessions.set_settings(&dataset, &root, settings))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "settings task failed".to_owned(),
            )
        })?
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
        .map(Json)
        .map_err(Into::into)
}

fn validate_plan_authorities(
    session: &LocalSession,
    expected: &[newvolim_protocol::LayerSourceAuthority],
) -> Result<(), String> {
    let actual = session
        .layer_channels()
        .into_iter()
        .filter(|layer| layer.visible)
        .map(|layer| {
            Ok(newvolim_protocol::LayerSourceAuthority {
                layer_id: layer.layer_id,
                source: session
                    .source_identity(newvolim_scene::LayerId(layer.layer_id), session.timepoint())
                    .map_err(|error| error.to_string())?,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    if actual == expected {
        Ok(())
    } else {
        Err("scene layer authority changed; refresh the dataset before planning".into())
    }
}

/// Client residency, step one: the plan for a camera — layers, channels, tags, owners,
/// transfers, step, the levels chosen (or those given as `levels=a,b`) — without pages or rays.
pub(super) async fn browser_scene_plan(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Json(body): Json<ScenePlanRequest>,
) -> Result<(HeaderMap, Json<newvolim_residency::ScenePlan>), CanonicalApiError> {
    body.validate_hash()
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    let request_hash = body.request_hash;
    let query = body.parameters;
    let (request, levels, excluded_channels, isosurfaces) = scene_plan_request(&query)?;
    let root = state.resolve_dataset(&dataset)?;
    let expected_authorities = query.authorities.clone();
    let _dataset_read_leases = state
        .jobs
        .acquire_dataset_reads(expected_authorities.iter().map(|authority| {
            newvolim_protocol::DatasetId(authority.source.dataset_id.as_str().to_owned())
        }))
        .await
        .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?;
    let sessions = state.sessions.clone();
    scoped_blocking(move || {
        let mut session = sessions.session_for(&dataset, &root)?;
        if let Some(timepoint) = query.timepoint {
            session
                .set_timepoint(timepoint)
                .map_err(|error| error.to_string())?;
        }
        apply_tile_recipe(&mut session, query.recipe.as_ref())?;
        exclude_volume_channels(&mut session, &excluded_channels)?;
        set_volume_isosurfaces(&mut session, &isosurfaces)?;
        validate_plan_authorities(&session, &expected_authorities)?;
        demand_scene_plan_only(&session, request, levels.as_deref())
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "plan task failed".to_owned(),
        )
    })?
    .map_err(|message| CanonicalApiError::new(scene_error_status(&message), message))
    .and_then(|plan| Ok((scene_plan_etag(&request_hash)?, Json(plan))))
}

pub(super) async fn browser_source_plan(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Json(body): Json<ScenePlanRequest>,
) -> Result<(HeaderMap, Json<newvolim_residency::SourcePlan>), CanonicalApiError> {
    body.validate_hash()
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    let request_hash = body.request_hash;
    let query = body.parameters;
    let (request, levels, excluded_channels, isosurfaces) = scene_plan_request(&query)?;
    let levels = levels.ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "source-plan requires one explicit pyramid level per visible image".to_owned(),
        )
    })?;
    let root = state.resolve_dataset(&dataset)?;
    let expected_authorities = query.authorities.clone();
    let _dataset_read_leases = state
        .jobs
        .acquire_dataset_reads(expected_authorities.iter().map(|authority| {
            newvolim_protocol::DatasetId(authority.source.dataset_id.as_str().to_owned())
        }))
        .await
        .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?;
    let sessions = state.sessions.clone();
    scoped_blocking(move || {
        let mut session = sessions.session_for(&dataset, &root)?;
        if let Some(timepoint) = query.timepoint {
            session
                .set_timepoint(timepoint)
                .map_err(|error| error.to_string())?;
        }
        apply_tile_recipe(&mut session, query.recipe.as_ref())?;
        exclude_volume_channels(&mut session, &excluded_channels)?;
        set_volume_isosurfaces(&mut session, &isosurfaces)?;
        validate_plan_authorities(&session, &expected_authorities)?;
        source_chunk_plan_only(&session, request, &levels)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "source plan task failed".to_owned(),
        )
    })?
    .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
    .and_then(|plan| Ok((scene_plan_etag(&request_hash)?, Json(plan))))
}

fn scene_plan_etag(request_hash: &str) -> Result<HeaderMap, CanonicalApiError> {
    let mut headers = HeaderMap::new();
    let value = HeaderValue::from_str(&format!("\"{request_hash}\""))
        .map_err(|error| CanonicalApiError::new(StatusCode::BAD_REQUEST, error.to_string()))?;
    headers.insert(header::ETAG, value);
    Ok(headers)
}

/// Client residency, step three: the words of the chunks the shader missed. The body names one
/// layer, level and source channel and the chunk grid coordinates; the reply is binary, in
/// request order: per chunk a `u32` word count, then the words, little-endian.
pub(super) async fn browser_scene_chunks(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Json(body): Json<SceneChunksRequest>,
) -> Result<BinaryRouteResponse<endpoints::LegacyPortableChunks>, CanonicalApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let _dataset_read_leases = state
        .jobs
        .acquire_dataset_reads([
            newvolim_protocol::DatasetId(dataset.clone()),
            newvolim_protocol::DatasetId(body.source.dataset_id.as_str().to_owned()),
        ])
        .await
        .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?;
    let sessions = state.sessions.clone();
    let batch = scoped_blocking(move || {
        let mut session = sessions.session_for(&dataset, &root)?;
        source_chunk_service::read_words(&mut session, &body)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "chunks task failed".to_owned(),
        )
    })?
    .map_err(source_chunk_api_error)?;
    let mut bytes = Vec::new();
    for words in &batch.value {
        bytes.extend_from_slice(&(words.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&words_le_bytes(words));
    }
    let body = batch.into_bytes(bytes).into_body();
    BinaryRouteResponse::<endpoints::LegacyPortableChunks>::from_body_parts(
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/octet-stream"),
        )],
        body,
    )
}

/// Native-width source chunks for the 2D compositor. One response has one scalar type and keeps
/// request order: `RZC1`, scalar tag, three reserved bytes, chunk count, then for every chunk an
/// element count followed by tightly packed little-endian elements.
pub(super) async fn browser_source_chunks(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Json(body): Json<SourcePlaneChunksRequest>,
) -> Result<BinaryRouteResponse<endpoints::LegacyPortableSourceChunks>, CanonicalApiError> {
    let started = Instant::now();
    let root = state.resolve_dataset(&dataset)?;
    let _dataset_read_leases = state
        .jobs
        .acquire_dataset_reads([
            newvolim_protocol::DatasetId(dataset.clone()),
            newvolim_protocol::DatasetId(body.source.dataset_id.as_str().to_owned()),
        ])
        .await
        .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?;
    let sessions = state.sessions.clone();
    let batch = scoped_blocking(move || {
        let mut session = sessions.session_for(&dataset, &root)?;
        source_chunk_service::read_plane(&mut session, &body)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "source chunks task failed".to_owned(),
        )
    })?
    .map_err(source_chunk_api_error)?;
    let source_ms = started.elapsed().as_secs_f64() * 1_000.0;

    let encode_started = Instant::now();
    let scalar = SourceChunkScalar::try_from(batch.value.0 as u8)
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    let bytes = encode_source_chunks_binary(scalar, &batch.value.1)
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    let encode_ms = encode_started.elapsed().as_secs_f64() * 1_000.0;
    let server_timing = HeaderValue::try_from(format!(
        "source;dur={source_ms:.3}, encode;dur={encode_ms:.3}, chunks;desc=\"{}\"",
        batch.value.1.len()
    ))
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not encode source timing header".to_owned(),
        )
    })?;
    let body = batch.into_bytes(bytes).into_body();
    BinaryRouteResponse::<endpoints::LegacyPortableSourceChunks>::from_body_parts(
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/octet-stream"),
            ),
            (HeaderName::from_static("server-timing"), server_timing),
        ],
        body,
    )
}

fn source_chunk_api_error(error: source_chunk_service::SourceChunkError) -> CanonicalApiError {
    let status = match &error {
        source_chunk_service::SourceChunkError::Invalid(_) => StatusCode::BAD_REQUEST,
        source_chunk_service::SourceChunkError::Superseded => StatusCode::CONFLICT,
        source_chunk_service::SourceChunkError::Overloaded(_) => StatusCode::TOO_MANY_REQUESTS,
        source_chunk_service::SourceChunkError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
    };
    CanonicalApiError::new(status, error.message().to_owned())
}

pub(super) async fn retire_source_stream(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Query(query): Query<newvolim_protocol::RenderStreamRetireQuery>,
) -> Result<StatusCode, CanonicalApiError> {
    state.resolve_dataset(&dataset)?;
    source_chunk_service::retire_stream(
        query.render_client,
        query.render_stream,
        query.through_generation,
    )
    .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok(StatusCode::NO_CONTENT)
}

/// A store that no route can draw is a property of the data, not of the request.
fn scene_error_status(message: &str) -> StatusCode {
    if is_unrenderable(message) {
        StatusCode::UNPROCESSABLE_ENTITY
    } else {
        StatusCode::BAD_REQUEST
    }
}

fn scene_plan_request(
    query: &ScenePlanParameters,
) -> Result<
    (
        NativePortableDrawRequest,
        Option<Vec<u32>>,
        Vec<(u64, usize)>,
        Vec<(u64, usize, f32)>,
    ),
    (StatusCode, String),
> {
    validate_render_extent(query.width, query.height, RenderView::Volume)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    let levels = query.levels.clone();
    let excluded_channels = query
        .excluded_channels
        .as_ref()
        .cloned()
        .unwrap_or_default();
    let isosurfaces = query.isosurfaces.as_ref().cloned().unwrap_or_default();
    if excluded_channels.len() > 1_024 {
        return Err((
            StatusCode::BAD_REQUEST,
            "excludedChannels has more than 1024 entries".to_owned(),
        ));
    }
    if isosurfaces.len() > 1_024 {
        return Err((
            StatusCode::BAD_REQUEST,
            "isosurfaces has more than 1024 entries".to_owned(),
        ));
    }
    if isosurfaces.iter().any(|(_, _, value)| !value.is_finite()) {
        return Err((
            StatusCode::BAD_REQUEST,
            "isosurface values must be finite".to_owned(),
        ));
    }
    Ok((
        NativePortableDrawRequest {
            origin_xyz: [0; 3],
            extent_xyz: [1; 3],
            width: query.width,
            height: query.height,
            orbit_x: query.orbit_x,
            orbit_y: query.orbit_y,
            zoom: query.zoom,
            orientation: query.orientation,
            focus_xyz: query.focus_xyz,
        },
        levels,
        excluded_channels,
        isosurfaces,
    ))
}

/// Apply a volume-only channel mask to a per-request session clone. Its scene is independent;
/// decoded chunks and packed pages remain shared with the dataset session.
fn exclude_volume_channels(
    session: &mut LocalSession,
    excluded: &[(u64, usize)],
) -> Result<(), String> {
    for &(layer_id, source_index) in excluded {
        let layers = session.layer_channels();
        let layer = layers
            .iter()
            .find(|layer| layer.layer_id == layer_id)
            .ok_or_else(|| format!("volume exclusion refers to absent layer {layer_id}"))?;
        let (channel_index, channel) = layer
            .channels
            .iter()
            .enumerate()
            .find(|(_, channel)| channel.source_index == source_index)
            .ok_or_else(|| {
                format!(
                    "volume exclusion refers to absent channel {source_index} in layer {layer_id}"
                )
            })?;
        session
            .set_channel_state(
                newvolim_scene::LayerId(layer_id),
                channel_index,
                newvolim_scene::ChannelState {
                    enabled: false,
                    color_srgb: channel.color_srgb,
                    window: newvolim_scene::ChannelWindow::new(
                        channel.window_start,
                        channel.window_end,
                    )
                    .map_err(|error| format!("excluded channel window: {error:?}"))?,
                    opacity: channel.opacity,
                    inverted: channel.inverted,
                    volume_mode: newvolim_scene::ChannelVolumeMode::Volume,
                    isosurface_value: ((channel.window_start + channel.window_end) * 0.5) as f32,
                },
            )
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn set_volume_isosurfaces(
    session: &mut LocalSession,
    isosurfaces: &[(u64, usize, f32)],
) -> Result<(), String> {
    for &(layer_id, source_index, isovalue) in isosurfaces {
        let layers = session.layer_channels();
        let layer = layers
            .iter()
            .find(|layer| layer.layer_id == layer_id)
            .ok_or_else(|| format!("isosurface refers to absent layer {layer_id}"))?;
        let (channel_index, channel) = layer
            .channels
            .iter()
            .enumerate()
            .find(|(_, channel)| channel.source_index == source_index)
            .ok_or_else(|| {
                format!("isosurface refers to absent channel {source_index} in layer {layer_id}")
            })?;
        session
            .set_channel_state(
                newvolim_scene::LayerId(layer_id),
                channel_index,
                newvolim_scene::ChannelState {
                    enabled: channel.enabled,
                    color_srgb: channel.color_srgb,
                    window: newvolim_scene::ChannelWindow::new(
                        channel.window_start,
                        channel.window_end,
                    )
                    .map_err(|error| format!("isosurface channel window: {error:?}"))?,
                    opacity: channel.opacity,
                    inverted: channel.inverted,
                    volume_mode: newvolim_scene::ChannelVolumeMode::Isosurface,
                    isosurface_value: isovalue,
                },
            )
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn parse_orientation_query(
    value: Option<&str>,
) -> Result<Option<[f32; 4]>, CanonicalApiError> {
    let Some(value) = value else { return Ok(None) };
    let components = value
        .split(',')
        .map(str::parse::<f32>)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| {
            (
                StatusCode::BAD_REQUEST,
                "orientation must be four finite XYZW numbers".to_owned(),
            )
        })?;
    let quaternion: [f32; 4] = components.try_into().map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            "orientation must have four XYZW components".to_owned(),
        )
    })?;
    if quaternion.iter().any(|component| !component.is_finite()) {
        return Err(CanonicalApiError::from((
            StatusCode::BAD_REQUEST,
            "orientation must be finite".to_owned(),
        )));
    }
    Ok(Some(quaternion))
}

#[cfg(test)]
pub(super) fn parse_focus_query(
    value: Option<&str>,
) -> Result<Option<[f32; 3]>, CanonicalApiError> {
    let Some(value) = value else { return Ok(None) };
    let components = value
        .split(',')
        .map(str::parse::<f32>)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| {
            (
                StatusCode::BAD_REQUEST,
                "focusXyz must be three normalized XYZ numbers".to_owned(),
            )
        })?;
    let focus: [f32; 3] = components.try_into().map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            "focusXyz must have three XYZ components".to_owned(),
        )
    })?;
    if focus
        .iter()
        .any(|value| !value.is_finite() || !(0.0..=1.0).contains(value))
    {
        return Err(CanonicalApiError::from((
            StatusCode::BAD_REQUEST,
            "focusXyz must be within 0..=1".to_owned(),
        )));
    }
    Ok(Some(focus))
}

fn words_le_bytes(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|word| word.to_le_bytes()).collect()
}

/// Siblings share a container, not necessarily a field of view. Offer explicit selection;
/// never automatically overlay equal-shaped images from different sites.
pub(super) async fn dataset_image_group(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
) -> Result<Json<Vec<image_group::GroupImage>>, CanonicalApiError> {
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

pub(super) async fn add_dataset_layer(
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

pub(super) async fn remove_dataset_layer(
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

pub(super) async fn move_dataset_layer(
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

pub(super) async fn set_dataset_layer_transform(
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

fn physical_length_scale(unit: &str) -> Option<f64> {
    match unit.trim().to_ascii_lowercase().as_str() {
        "meter" | "metre" | "m" => Some(1.),
        "millimeter" | "millimetre" | "mm" => Some(1e-3),
        "micrometer" | "micrometre" | "um" | "µm" => Some(1e-6),
        "nanometer" | "nanometre" | "nm" => Some(1e-9),
        _ => None,
    }
}

pub(super) fn validated_image_placement(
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
pub(super) async fn restore_image_comparison(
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

pub(super) async fn set_dataset_layer_placement(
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
pub(super) async fn set_dataset_image_display_state(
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
pub(super) async fn set_dataset_channel(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Json(edit): Json<ChannelEdit>,
) -> Result<Json<Vec<LayerChannelSummary>>, CanonicalApiError> {
    apply_channel_edit(&state, dataset, edit).await.map(Json)
}

pub(super) async fn apply_channel_edit(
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
pub(super) async fn set_dataset_layer_visibility(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetLayerPath { dataset, layer }): AxumPath<endpoints::DatasetLayerPath>,
    Json(body): Json<LayerVisibility>,
) -> Result<Json<Vec<LayerChannelSummary>>, CanonicalApiError> {
    apply_layer_visibility(&state, dataset, layer, body.visible)
        .await
        .map(Json)
}

pub(super) async fn apply_layer_visibility(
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
pub(super) fn placed_instance_overlays(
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

pub(super) async fn dataset_instance_overlays(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Json(requests): Json<Vec<newvolim_protocol::ImageInstanceOverlays>>,
) -> Result<BinaryRouteResponse<endpoints::LegacyDisplayInstanceOverlays>, CanonicalApiError> {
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
    BinaryRouteResponse::<endpoints::LegacyDisplayInstanceOverlays>::from_parts(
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

pub(super) async fn dataset_object_markers(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Query(query): Query<newvolim_protocol::ObjectMarkersQuery>,
) -> Result<BinaryRouteResponse<endpoints::LegacyObjectsMarkers3d>, CanonicalApiError> {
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
    BinaryRouteResponse::<endpoints::LegacyObjectsMarkers3d>::from_parts(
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

pub(super) async fn health() -> Json<newvolim_protocol::HealthResponse> {
    Json(newvolim_protocol::HealthResponse {
        status: "ok".into(),
    })
}
