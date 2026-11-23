use super::{
    application::AnnotationApplication, error::AnnotationError, model::AnnotationLayerResponse,
};
use crate::dataset::context::DatasetAnnotationRouteState;
use crate::http::{error::CanonicalApiError, response::BinaryRouteResponse};
use axum::{
    extract::{Path as AxumPath, Query, State},
    http::{header, HeaderValue, StatusCode},
    Json,
};
use newvolim_api_contracts::endpoints::{
    self, AnnotationVisibility, InstanceAnnotationQuery, InstanceAnnotationSources,
};
use newvolim_api_contracts::endpoints::{PhysicalObjectDisplayEdit, PhysicalObjectDocument};
use newvolim_protocol::{
    AnnotationLayerCreateRequest, AnnotationPropertyPatchRequest, AnnotationPropertyPatchResponse,
    AnnotationSaveTarget, AnnotationSceneQuery,
};
use newvolim_protocol::{AnnotationSaveReport, RoiSaveReport, RoiTableSummary};
use newvolim_scene::authoring::Annotation as AuthoredAnnotation;
use std::{collections::HashMap, path::PathBuf};
pub(crate) fn annotation_dataset(
    state: &DatasetAnnotationRouteState,
    dataset: &str,
) -> Result<PathBuf, CanonicalApiError> {
    // Review data belongs to the overlay, not to its immutable source image.
    Ok(state.resolver.resolve_features(dataset)?)
}

fn annotation_application(state: &DatasetAnnotationRouteState) -> AnnotationApplication {
    AnnotationApplication::new(state.annotations.clone(), state.resolver.sessions())
}

fn annotation_error(error: AnnotationError) -> CanonicalApiError {
    let status = match error {
        AnnotationError::BadRequest(_) => StatusCode::BAD_REQUEST,
        AnnotationError::Conflict(_) => StatusCode::CONFLICT,
        AnnotationError::NotFound(_) => StatusCode::NOT_FOUND,
        AnnotationError::Unprocessable(_) => StatusCode::UNPROCESSABLE_ENTITY,
        AnnotationError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
    };
    CanonicalApiError::new(status, error.message().to_owned())
}

pub(crate) async fn patch_annotation_properties(
    State(state): State<DatasetAnnotationRouteState>,
    AxumPath(endpoints::DatasetLayerPath { dataset, layer }): AxumPath<endpoints::DatasetLayerPath>,
    Json(body): Json<AnnotationPropertyPatchRequest>,
) -> Result<Json<AnnotationPropertyPatchResponse>, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    annotation_application(&state)
        .patch_properties(&dataset, &root, layer, body)
        .map(Json)
        .map_err(annotation_error)
}

pub(crate) async fn annotation_layers(
    State(state): State<DatasetAnnotationRouteState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
) -> Result<Json<Vec<AnnotationLayerResponse>>, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    annotation_application(&state)
        .layers(&dataset, &root)
        .map(Json)
        .map_err(annotation_error)
}

pub(crate) async fn create_annotation_layer(
    State(state): State<DatasetAnnotationRouteState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Json(body): Json<AnnotationLayerCreateRequest>,
) -> Result<Json<AnnotationLayerResponse>, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    let application = annotation_application(&state);
    let source_root = state.resolver.resolve_dataset(&dataset)?;
    let source_revision = application
        .source_revision(&dataset, &source_root)
        .map_err(annotation_error)?;
    application
        .create_layer(&dataset, &root, source_revision, body)
        .map(Json)
        .map_err(annotation_error)
}

pub(crate) async fn annotation_layer(
    State(state): State<DatasetAnnotationRouteState>,
    AxumPath(endpoints::DatasetLayerPath { dataset, layer }): AxumPath<endpoints::DatasetLayerPath>,
) -> Result<Json<AnnotationLayerResponse>, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    annotation_application(&state)
        .layer(&dataset, &root, layer)
        .map(Json)
        .map_err(annotation_error)
}

pub(crate) async fn delete_annotation_layer(
    State(state): State<DatasetAnnotationRouteState>,
    AxumPath(endpoints::DatasetLayerPath { dataset, layer }): AxumPath<endpoints::DatasetLayerPath>,
) -> Result<StatusCode, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    annotation_application(&state)
        .delete_layer(&dataset, &root, layer)
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(annotation_error)
}

pub(crate) async fn physical_objects(
    State(state): State<DatasetAnnotationRouteState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
) -> Result<Json<PhysicalObjectDocument>, CanonicalApiError> {
    let root = state.resolver.resolve_dataset(&dataset)?;
    let application = annotation_application(&state);
    let session = application
        .session(&dataset, &root)
        .map_err(annotation_error)?;
    application
        .physical_objects(&root, &session)
        .map(Json)
        .map_err(annotation_error)
}

pub(crate) async fn import_physical_objects(
    State(state): State<DatasetAnnotationRouteState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Json(document): Json<PhysicalObjectDocument>,
) -> Result<Json<PhysicalObjectDocument>, CanonicalApiError> {
    let root = state.resolver.resolve_dataset(&dataset)?;
    let application = annotation_application(&state);
    let session = application
        .session(&dataset, &root)
        .map_err(annotation_error)?;
    application
        .import_physical_objects(&root, &session, document)
        .map(Json)
        .map_err(annotation_error)
}

pub(crate) async fn group_physical_objects(
    State(state):State<DatasetAnnotationRouteState>,
    AxumPath(endpoints::DatasetPath {dataset}):AxumPath<endpoints::DatasetPath>,
    Json(request):Json<endpoints::PhysicalObjectGroupRequest>,
)->Result<Json<PhysicalObjectDocument>,CanonicalApiError> {
    let root=state.resolver.resolve_dataset(&dataset)?;let application=annotation_application(&state);
    let session=application.session(&dataset,&root).map_err(annotation_error)?;
    application.group_physical_objects(&root,&session,request).map(Json).map_err(annotation_error)
}

pub(crate) async fn clear_physical_objects(
    State(state): State<DatasetAnnotationRouteState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
) -> Result<Json<PhysicalObjectDocument>, CanonicalApiError> {
    let root = state.resolver.resolve_dataset(&dataset)?;
    let application = annotation_application(&state);
    let session = application
        .session(&dataset, &root)
        .map_err(annotation_error)?;
    application
        .clear_physical_objects(&root, &session)
        .map(Json)
        .map_err(annotation_error)
}

pub(crate) async fn edit_physical_object(
    State(state): State<DatasetAnnotationRouteState>,
    AxumPath(endpoints::DatasetObjectIdPath { dataset, id }): AxumPath<
        endpoints::DatasetObjectIdPath,
    >,
    Json(edit): Json<PhysicalObjectDisplayEdit>,
) -> Result<Json<PhysicalObjectDocument>, CanonicalApiError> {
    let root = state.resolver.resolve_dataset(&dataset)?;
    let application = annotation_application(&state);
    let session = application
        .session(&dataset, &root)
        .map_err(annotation_error)?;
    application
        .edit_physical_object(&root, &session, id, edit)
        .map(Json)
        .map_err(annotation_error)
}

pub(crate) async fn remove_physical_object(
    State(state): State<DatasetAnnotationRouteState>,
    AxumPath(endpoints::DatasetObjectIdPath { dataset, id }): AxumPath<
        endpoints::DatasetObjectIdPath,
    >,
) -> Result<Json<PhysicalObjectDocument>, CanonicalApiError> {
    let root = state.resolver.resolve_dataset(&dataset)?;
    let application = annotation_application(&state);
    let session = application
        .session(&dataset, &root)
        .map_err(annotation_error)?;
    application
        .remove_physical_object(&root, &session, id)
        .map(Json)
        .map_err(annotation_error)
}

pub(crate) async fn set_annotation_visibility(
    State(state): State<DatasetAnnotationRouteState>,
    AxumPath(endpoints::DatasetLayerPath { dataset, layer }): AxumPath<endpoints::DatasetLayerPath>,
    Json(body): Json<AnnotationVisibility>,
) -> Result<Json<AnnotationLayerResponse>, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    annotation_application(&state)
        .set_visibility(&dataset, &root, layer, body.visible)
        .map(Json)
        .map_err(annotation_error)
}

pub(crate) async fn add_annotation(
    State(state): State<DatasetAnnotationRouteState>,
    AxumPath(endpoints::DatasetLayerPath { dataset, layer }): AxumPath<endpoints::DatasetLayerPath>,
    Json(body): Json<AuthoredAnnotation>,
) -> Result<Json<AuthoredAnnotation>, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    annotation_application(&state)
        .add(&dataset, &root, layer, body)
        .map(Json)
        .map_err(annotation_error)
}

pub(crate) async fn update_annotation(
    State(state): State<DatasetAnnotationRouteState>,
    AxumPath(endpoints::DatasetAnnotationPath { dataset, layer, id }): AxumPath<
        endpoints::DatasetAnnotationPath,
    >,
    Json(body): Json<AuthoredAnnotation>,
) -> Result<Json<AuthoredAnnotation>, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    annotation_application(&state)
        .update(&dataset, &root, layer, id, body)
        .map(Json)
        .map_err(annotation_error)
}

pub(crate) async fn delete_annotation(
    State(state): State<DatasetAnnotationRouteState>,
    AxumPath(endpoints::DatasetAnnotationPath { dataset, layer, id }): AxumPath<
        endpoints::DatasetAnnotationPath,
    >,
) -> Result<StatusCode, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    annotation_application(&state)
        .delete(&dataset, &root, layer, id)
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(annotation_error)
}

pub(crate) async fn detach_annotation(
    State(state): State<DatasetAnnotationRouteState>,
    AxumPath(endpoints::DatasetAnnotationPath { dataset, layer, id }): AxumPath<
        endpoints::DatasetAnnotationPath,
    >,
) -> Result<StatusCode, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    annotation_application(&state)
        .detach(&dataset, &root, layer, id)
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(annotation_error)
}

pub(crate) async fn renest_annotation_layer(
    State(state): State<DatasetAnnotationRouteState>,
    AxumPath(endpoints::DatasetLayerPath { dataset, layer }): AxumPath<endpoints::DatasetLayerPath>,
) -> Result<StatusCode, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    annotation_application(&state)
        .renest(&dataset, &root, layer)
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(annotation_error)
}

pub(crate) async fn save_annotation_layer(
    State(state): State<DatasetAnnotationRouteState>,
    AxumPath(endpoints::DatasetLayerPath { dataset, layer }): AxumPath<endpoints::DatasetLayerPath>,
) -> Result<Json<String>, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    annotation_application(&state)
        .save(&dataset, &root, layer)
        .map(Json)
        .map_err(annotation_error)
}

pub(crate) async fn save_annotation_to(
    State(state): State<DatasetAnnotationRouteState>,
    AxumPath(endpoints::DatasetLayerPath { dataset, layer }): AxumPath<endpoints::DatasetLayerPath>,
    Json(body): Json<AnnotationSaveTarget>,
) -> Result<Json<AnnotationSaveReport>, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    let application = annotation_application(&state);
    let source_root = state.resolver.resolve_dataset(&dataset)?;
    let session = application
        .session(&dataset, &source_root)
        .map_err(annotation_error)?;
    application
        .save_to(&dataset, &root, layer, &session, &body.target)
        .map(Json)
        .map_err(annotation_error)
}

pub(crate) async fn save_annotation_roi(
    State(state): State<DatasetAnnotationRouteState>,
    AxumPath(endpoints::DatasetLayerPath { dataset, layer }): AxumPath<endpoints::DatasetLayerPath>,
) -> Result<Json<RoiSaveReport>, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    let application = annotation_application(&state);
    let source_root = state.resolver.resolve_dataset(&dataset)?;
    let session = application
        .session(&dataset, &source_root)
        .map_err(annotation_error)?;
    application
        .save_roi(&dataset, &root, layer, &session)
        .map(Json)
        .map_err(annotation_error)
}

pub(crate) async fn annotation_roi_tables(
    State(state): State<DatasetAnnotationRouteState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
) -> Result<Json<Vec<RoiTableSummary>>, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    AnnotationApplication::roi_tables(&root)
        .map(Json)
        .map_err(annotation_error)
}

pub(crate) async fn import_annotation_roi(
    State(state): State<DatasetAnnotationRouteState>,
    AxumPath(endpoints::DatasetNamePath { dataset, name }): AxumPath<endpoints::DatasetNamePath>,
) -> Result<Json<AnnotationLayerResponse>, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    let application = annotation_application(&state);
    let source_root = state.resolver.resolve_dataset(&dataset)?;
    let session = application
        .session(&dataset, &source_root)
        .map_err(annotation_error)?;
    application
        .import_roi(&dataset, &root, &session, &name)
        .map(Json)
        .map_err(annotation_error)
}

pub(crate) async fn export_annotation_geojson(
    State(state): State<DatasetAnnotationRouteState>,
    AxumPath(endpoints::DatasetLayerPath { dataset, layer }): AxumPath<endpoints::DatasetLayerPath>,
) -> Result<BinaryRouteResponse<endpoints::AnnotationsGeojsonExport>, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    let bytes = annotation_application(&state)
        .export_geojson(&dataset, &root, layer)
        .map_err(annotation_error)?;
    BinaryRouteResponse::<endpoints::AnnotationsGeojsonExport>::from_parts(
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/geo+json"),
        )],
        bytes,
    )
}

pub(crate) async fn import_annotation_geojson(
    State(state): State<DatasetAnnotationRouteState>,
    AxumPath(endpoints::DatasetLayerPath { dataset, layer }): AxumPath<endpoints::DatasetLayerPath>,
    body: axum::body::Bytes,
) -> Result<Json<AnnotationLayerResponse>, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    annotation_application(&state)
        .import_geojson(&dataset, &root, layer, &body)
        .map(Json)
        .map_err(annotation_error)
}

pub(crate) async fn replace_annotation_state(
    State(state): State<DatasetAnnotationRouteState>,
    AxumPath(endpoints::DatasetLayerPath { dataset, layer }): AxumPath<endpoints::DatasetLayerPath>,
    Json(items): Json<Vec<AuthoredAnnotation>>,
) -> Result<Json<AnnotationLayerResponse>, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    annotation_application(&state)
        .replace_state(&dataset, &root, layer, items)
        .map(Json)
        .map_err(annotation_error)
}

/// Native annotations are transferred once per source, not copied into a comparison dataset.
/// Native annotations are transferred once per source, not copied into a comparison dataset.
pub(crate) async fn instance_annotation_layers(
    State(state): State<DatasetAnnotationRouteState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
) -> Result<Json<InstanceAnnotationSources>, CanonicalApiError> {
    let root = state.resolver.resolve_dataset(&dataset)?;
    let application = annotation_application(&state);
    let session = application
        .session(&dataset, &root)
        .map_err(annotation_error)?;
    let mut annotation_roots = HashMap::new();
    for image in session.layer_channels() {
        if !annotation_roots.contains_key(&image.dataset_id) {
            annotation_roots.insert(
                image.dataset_id.clone(),
                annotation_dataset(&state, &image.dataset_id)?,
            );
        }
    }
    application
        .instance_layers(&session, &annotation_roots)
        .map(Json)
        .map_err(annotation_error)
}

pub(crate) async fn instance_annotation_owners(
    State(state): State<DatasetAnnotationRouteState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Query(query): Query<InstanceAnnotationQuery>,
) -> Result<Json<Vec<(u64, newvolim_protocol::ImageAnnotationOwner)>>, CanonicalApiError> {
    let root = state.resolver.resolve_dataset(&dataset)?;
    let application = annotation_application(&state);
    let mut session = application
        .session(&dataset, &root)
        .map_err(annotation_error)?;
    let visibility = query.annotation_visibility.as_ref().map(|value| &value.0);
    let roots = state.resolver.catalog_snapshot()?.overlays.clone();
    application
        .instance_owners(
            &mut session,
            &roots,
            query.recipe.as_ref().map(|value| &value.0),
            visibility.map(Vec::as_slice),
        )
        .map(Json)
        .map_err(annotation_error)
}

pub(crate) async fn annotation_projection(
    State(state): State<DatasetAnnotationRouteState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Query(query): Query<AnnotationSceneQuery>,
) -> Result<Json<Vec<u32>>, CanonicalApiError> {
    let root = state.resolver.resolve_dataset(&dataset)?;
    let roots = state.resolver.catalog_snapshot()?.overlays.clone();
    annotation_application(&state)
        .project_annotations(&roots, &dataset, &root, query)
        .map(Json)
        .map_err(annotation_error)
}
pub(crate) async fn landmark_surface_pick(
    State(state): State<DatasetAnnotationRouteState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Json(request): Json<newvolim_protocol::LandmarkSurfacePickRequest>,
) -> Result<Json<newvolim_protocol::LandmarkSurfacePickResponse>, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    annotation_application(&state)
        .pick_surface(dataset, root, request)
        .await
        .map(Json)
        .map_err(annotation_error)
}

pub(crate) async fn scene_objects_surface_pick(
    State(state):State<DatasetAnnotationRouteState>,
    AxumPath(endpoints::DatasetPath {dataset}):AxumPath<endpoints::DatasetPath>,
    Json(request):Json<endpoints::SceneObjectPickRequest>,
)->Result<Json<endpoints::SceneObjectSurfacePickResponse>,CanonicalApiError> {
    let root=state.resolver.resolve_dataset(&dataset)?;
    let session=annotation_application(&state).session(&dataset,&root).map_err(annotation_error)?;
    super::scene_pick::pick_surfaces(session,request).map(Json).map_err(annotation_error)
}

pub(crate) async fn scene_objects_pick(
    State(state): State<DatasetAnnotationRouteState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Json(request): Json<endpoints::SceneObjectPickRequest>,
) -> Result<Json<endpoints::SceneObjectPickResponse>, CanonicalApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    annotation_application(&state)
        .pick_scene_objects(dataset, root, request)
        .await
        .map(Json)
        .map_err(annotation_error)
}

pub(crate) async fn annotation_handles_project(
    State(state): State<DatasetAnnotationRouteState>,
    AxumPath(endpoints::DatasetPath {dataset}): AxumPath<endpoints::DatasetPath>,
    Query(query): Query<AnnotationSceneQuery>,
    Json(points): Json<Vec<[f64;3]>>,
) -> Result<Json<Vec<Option<[f64;3]>>>,CanonicalApiError> {
    crate::render::validation::validate_render_extent(query.width,query.height,newvolim_protocol::RenderView::Volume).map_err(|e|annotation_error(super::error::AnnotationError::BadRequest(e)))?;
    let root=state.resolver.resolve_dataset(&dataset)?;
    let mut session=annotation_application(&state).session(&dataset,&root).map_err(annotation_error)?;
    crate::dataset::imaging::apply_tile_recipe(&mut session,query.recipe.as_ref().map(|v|&v.0)).map_err(|e|annotation_error(super::error::AnnotationError::BadRequest(e)))?;
    let size=palace_frame::FrameSize::new(query.width,query.height).map_err(|e|annotation_error(super::error::AnnotationError::BadRequest(e.to_string())))?;
    let controls=palace_frame::CameraControls{orbit_delta:[query.orbit_x,query.orbit_y],zoom:query.zoom,orientation:query.orientation.map(|v|v.0),focus_xyz:query.focus_xyz.map(|v|v.0)}.validate().map_err(|e|annotation_error(super::error::AnnotationError::BadRequest(e.to_string())))?;
    newvolim_portable::render::overlays::project_authoring_points(&session,size,controls,&points).map(Json).map_err(|e|annotation_error(super::error::AnnotationError::BadRequest(e)))
}
