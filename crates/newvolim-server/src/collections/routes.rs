use crate::collections::{
    crop_application::{CollectionCropApplication, CollectionCropError, CollectionCropErrorKind},
    store::CollectionQueryEngine,
};
use crate::{
    app_state::CollectionRouteState,
    features::table_revision::object_table_revision,
    http::{error::CanonicalApiError, response::BinaryRouteResponse},
    server_services::scoped_blocking,
};
use axum::{
    extract::{Path as AxumPath, Query, State},
    http::{header, HeaderValue, StatusCode},
    Json,
};
use newvolim_api_contracts::domains::analysis as endpoints;

pub(crate) async fn list_collections(
    State(state): State<CollectionRouteState>,
) -> Result<Json<Vec<newvolim_protocol::CollectionSummary>>, CanonicalApiError> {
    state
        .collection_catalog()?
        .summaries()
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))
}

pub(crate) async fn get_collection(
    State(state): State<CollectionRouteState>,
    AxumPath(endpoints::CollectionPath { id }): AxumPath<endpoints::CollectionPath>,
) -> Result<Json<newvolim_protocol::CollectionManifest>, CanonicalApiError> {
    state
        .collection_catalog()?
        .manifest(&newvolim_protocol::CollectionId(id))
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?
        .map(Json)
        .ok_or_else(|| CanonicalApiError::new(StatusCode::NOT_FOUND, "collection not found".into()))
}

pub(crate) async fn get_collection_embedding(
    State(state): State<CollectionRouteState>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::CollectionEmbeddingPath>,
    Query(query): Query<newvolim_api_contracts::endpoints::EmbeddingLimitQuery>,
) -> Result<Json<newvolim_protocol::EmbeddingSample>, CanonicalApiError> {
    let id = path.id;
    let embedding_id = path.embedding_id;
    let catalog = state.collection_catalog()?;
    scoped_blocking(move || {
        catalog.embedding_sample(
            &newvolim_protocol::CollectionId(id),
            &newvolim_protocol::EmbeddingId(embedding_id),
            query.limit,
        )
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "embedding query task failed".into(),
        )
    })?
    .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?
    .map(Json)
    .ok_or_else(|| CanonicalApiError::new(StatusCode::NOT_FOUND, "collection not found".into()))
}

pub(crate) async fn query_collection_embedding(
    State(state): State<CollectionRouteState>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::CollectionPath>,
    Json(request): Json<newvolim_protocol::CollectionEmbeddingQuery>,
) -> Result<Json<newvolim_protocol::EmbeddingSample>, CanonicalApiError> {
    let id = path.id;
    let catalog = state.collection_catalog()?;
    scoped_blocking(move || catalog.embedding(&newvolim_protocol::CollectionId(id), &request))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "collection query task failed".into(),
            )
        })?
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?
        .map(Json)
        .ok_or_else(|| CanonicalApiError::new(StatusCode::NOT_FOUND, "collection not found".into()))
}

pub(crate) async fn query_collection_embedding_columnar(
    State(state): State<CollectionRouteState>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::CollectionPath>,
    Json(request): Json<newvolim_protocol::CollectionEmbeddingQuery>,
) -> Result<BinaryRouteResponse<endpoints::CollectionsQueryEmbeddingColumnar>, CanonicalApiError> {
    let id = path.id;
    let catalog = state.collection_catalog()?;
    let sample =
        scoped_blocking(move || catalog.embedding(&newvolim_protocol::CollectionId(id), &request))
            .await
            .map_err(|_| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "collection query task failed".into(),
                )
            })?
            .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?
            .ok_or_else(|| {
                CanonicalApiError::new(StatusCode::NOT_FOUND, "collection not found".into())
            })?;
    let bytes = newvolim_protocol::encode_embedding_sample_columnar(&sample)
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    BinaryRouteResponse::<endpoints::CollectionsQueryEmbeddingColumnar>::from_parts(
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static(newvolim_protocol::EMBEDDING_COLUMNAR_CONTENT_TYPE),
        )],
        bytes,
    )
}

pub(crate) async fn query_collection_histogram(
    State(state): State<CollectionRouteState>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::CollectionPath>,
    Json(request): Json<newvolim_protocol::CollectionHistogramRequest>,
) -> Result<Json<newvolim_protocol::CollectionHistogram>, CanonicalApiError> {
    let id = path.id;
    let catalog = state.collection_catalog()?;
    scoped_blocking(move || catalog.histogram(&newvolim_protocol::CollectionId(id), &request))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "histogram query task failed".into(),
            )
        })?
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?
        .map(Json)
        .ok_or_else(|| CanonicalApiError::new(StatusCode::NOT_FOUND, "collection not found".into()))
}

pub(crate) async fn lookup_collection_objects(
    State(state): State<CollectionRouteState>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::CollectionPath>,
    Json(request): Json<newvolim_protocol::ObservationLookupRequest>,
) -> Result<Json<Vec<newvolim_protocol::LocatedObject>>, CanonicalApiError> {
    let id = path.id;
    if request.objects.len() > 1_000 {
        return Err(CanonicalApiError::from((
            StatusCode::PAYLOAD_TOO_LARGE,
            "at most 1000 objects may be resolved at once".into(),
        )));
    }
    let catalog = state.collection_catalog()?;
    let roots = request
        .objects
        .iter()
        .map(|object| {
            state
                .resolve_features(&object.dataset_id.0)
                .map(|root| (object.clone(), root))
        })
        .collect::<Result<Vec<_>, _>>()?;
    scoped_blocking(move || {
        let id = newvolim_protocol::CollectionId(id);
        roots
            .into_iter()
            .map(|(object, root)| {
                let mut located = catalog
                    .lookup(&id, &object)?
                    .ok_or_else(|| format!("object {} was not found", object.object_id))?;
                located.stale = object_table_revision(&root, &object.table_id.0)
                    .map(|revision| revision != located.source_revision)
                    .unwrap_or(true);
                Ok(located)
            })
            .collect::<Result<Vec<_>, String>>()
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "object lookup task failed".into(),
        )
    })?
    .map(Json)
    .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(crate) async fn get_collection_object_crop(
    State(state): State<CollectionRouteState>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::CollectionPath>,
    Query(query): Query<newvolim_api_contracts::endpoints::CollectionObjectCropQuery>,
) -> Result<BinaryRouteResponse<endpoints::CollectionsObjectCrop>, CanonicalApiError> {
    let catalog = state.collection_catalog()?;
    let dataset_root = state.resolve_dataset(&query.dataset_id)?;
    let png = CollectionCropApplication::new(catalog, state.sessions.clone())
        .render(
            newvolim_protocol::CollectionId(path.id),
            query,
            dataset_root,
        )
        .await
        .map_err(collection_crop_error_to_api)?;
    BinaryRouteResponse::<endpoints::CollectionsObjectCrop>::from_parts(
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("image/png")),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, max-age=86400"),
            ),
        ],
        png,
    )
}

fn collection_crop_error_to_api(error: CollectionCropError) -> CanonicalApiError {
    let status = match error.kind {
        CollectionCropErrorKind::BadRequest => StatusCode::BAD_REQUEST,
        CollectionCropErrorKind::Conflict => StatusCode::CONFLICT,
        CollectionCropErrorKind::NotFound => StatusCode::NOT_FOUND,
        CollectionCropErrorKind::Internal => StatusCode::INTERNAL_SERVER_ERROR,
    };
    CanonicalApiError::new(status, error.message)
}
