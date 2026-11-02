use crate::annotation_store::{AnnotationLayer, AnnotationStore};
use crate::app_state::AppState;
use crate::dataset::imaging::apply_tile_recipe;
use crate::http::{error::CanonicalApiError, response::BinaryRouteResponse};
use crate::render::validation::validate_render_extent;
use crate::server_services::scoped_blocking;
use crate::session_store::SessionStore;
use axum::{
    extract::{Path as AxumPath, Query, State},
    http::{header, HeaderValue, StatusCode},
    Json,
};
use newvolim_api_contracts::endpoints::{
    self, AnnotationDatasetSource, AnnotationImageInstance, AnnotationVisibility,
    InstanceAnnotationQuery, InstanceAnnotationSources,
};
use newvolim_api_contracts::endpoints::{PhysicalObjectDisplayEdit, PhysicalObjectDocument};
use newvolim_portable::{
    routes::{planned_scene_route_frame, NativePortableDrawRequest},
    session::LocalSession,
};
use newvolim_protocol::{
    AnnotationLayerCreateRequest, AnnotationSaveTarget, AnnotationSceneQuery, RenderView,
};
use newvolim_protocol::{AnnotationSaveReport, RoiSaveReport, RoiTableSummary};
use newvolim_render::planner::finish_composition;
use newvolim_residency::points::MarkerSet;
use newvolim_scene::{qupath::Annotation as QuPathAnnotation, qupath_geojson, LayerId};
use palace_frame::{CameraControls, FrameSize};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
    time::Instant,
};
pub(crate) fn annotation_dataset(
    state: &AppState,
    dataset: &str,
) -> Result<PathBuf, CanonicalApiError> {
    // Review data belongs to the overlay, not to its immutable source image.
    state.resolve_features(dataset)
}

pub(crate) type AnnotationLayerResponse =
    newvolim_protocol::AnnotationLayerWire<Vec<QuPathAnnotation>>;

pub(crate) async fn annotation_layers(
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

pub(crate) async fn create_annotation_layer(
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

pub(crate) async fn annotation_layer(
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

pub(crate) async fn delete_annotation_layer(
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

pub(crate) async fn physical_objects(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
) -> Result<Json<PhysicalObjectDocument>, CanonicalApiError> {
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

pub(crate) async fn import_physical_objects(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Json(document): Json<PhysicalObjectDocument>,
) -> Result<Json<PhysicalObjectDocument>, CanonicalApiError> {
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

pub(crate) async fn clear_physical_objects(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
) -> Result<Json<PhysicalObjectDocument>, CanonicalApiError> {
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

pub(crate) async fn edit_physical_object(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetObjectIdPath { dataset, id }): AxumPath<
        endpoints::DatasetObjectIdPath,
    >,
    Json(edit): Json<PhysicalObjectDisplayEdit>,
) -> Result<Json<PhysicalObjectDocument>, CanonicalApiError> {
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

pub(crate) async fn remove_physical_object(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetObjectIdPath { dataset, id }): AxumPath<
        endpoints::DatasetObjectIdPath,
    >,
) -> Result<Json<PhysicalObjectDocument>, CanonicalApiError> {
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

pub(crate) async fn set_annotation_visibility(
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

pub(crate) async fn add_annotation(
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

pub(crate) async fn update_annotation(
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

pub(crate) async fn delete_annotation(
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

pub(crate) async fn detach_annotation(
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

pub(crate) async fn renest_annotation_layer(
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

pub(crate) async fn save_annotation_layer(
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

pub(crate) async fn save_annotation_to(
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

pub(crate) async fn save_annotation_roi(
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

pub(crate) async fn annotation_roi_tables(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
) -> Result<Json<Vec<RoiTableSummary>>, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    AnnotationStore::roi_tables(&root)
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(crate) async fn import_annotation_roi(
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

pub(crate) async fn export_annotation_geojson(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetLayerPath { dataset, layer }): AxumPath<endpoints::DatasetLayerPath>,
) -> Result<BinaryRouteResponse<endpoints::AnnotationsGeojsonExport>, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    let bytes = state
        .annotations
        .edit(&dataset, &root, layer, |item| {
            qupath_geojson::write(&item.annotations).map_err(|error| error.to_string())
        })
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    BinaryRouteResponse::<endpoints::AnnotationsGeojsonExport>::from_parts(
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/geo+json"),
        )],
        bytes,
    )
}

pub(crate) async fn import_annotation_geojson(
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

pub(crate) async fn replace_annotation_state(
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
pub(crate) async fn instance_annotation_layers(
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

pub(crate) async fn instance_annotation_owners(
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

pub(crate) fn bind_instance_annotations(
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

pub(crate) async fn annotation_projection(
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

pub(crate) async fn landmark_surface_pick(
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
