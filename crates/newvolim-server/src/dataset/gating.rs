use crate::dataset::context::DatasetGatingRouteState;
use crate::http::{error::CanonicalApiError, response::BinaryRouteResponse};
use crate::server_services::scoped_blocking;
use axum::response::IntoResponse;
use axum::{
    extract::{Path as AxumPath, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    Json,
};
use newvolim_api_contracts::endpoints;
use newvolim_protocol as features;

pub(crate) async fn dataset_object_gate_plot(
    State(state): State<DatasetGatingRouteState>,
    AxumPath(endpoints::DatasetObjectsPath { dataset, objects }): AxumPath<
        endpoints::DatasetObjectsPath,
    >,
    Json(request): Json<features::GatePlotRequest>,
) -> Result<Json<features::GatePlotResponse>, CanonicalApiError> {
    let root = state.resolver.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.reviews().gate_plot(&root, &objects, request))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "gate plot task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(crate) async fn dataset_object_gate_evaluate(
    State(state): State<DatasetGatingRouteState>,
    AxumPath(endpoints::DatasetObjectsPath { dataset, objects }): AxumPath<
        endpoints::DatasetObjectsPath,
    >,
    Json(request): Json<features::GateEvaluateRequest>,
) -> Result<Json<features::GateEvaluateResponse>, CanonicalApiError> {
    let root = state.resolver.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.reviews().evaluate_gate(&root, &objects, request))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "gate evaluation task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(crate) async fn dataset_object_export(
    State(state): State<DatasetGatingRouteState>,
    AxumPath(endpoints::DatasetObjectsPath { dataset, objects }): AxumPath<
        endpoints::DatasetObjectsPath,
    >,
    Json(request): Json<features::ExportRequest>,
) -> Result<BinaryRouteResponse<endpoints::ObjectExport>, CanonicalApiError> {
    let root = state.resolver.resolve_features(&dataset)?;
    let features = state.features.clone();
    let filename = format!("{}-objects.csv", objects.replace(['\"', '\\'], "_"));
    let bytes =
        scoped_blocking(move || features.reviews().export_objects(&root, &objects, request))
            .await
            .map_err(|_| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "object export task failed".into(),
                )
            })?
            .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/csv; charset=utf-8"),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!("attachment; filename=\"{filename}\"")).map_err(
            |error| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
        )?,
    );
    BinaryRouteResponse::<endpoints::ObjectExport>::from_response((headers, bytes).into_response())
}

pub(crate) async fn mutate_dataset_object_review_from_gate(
    State(state): State<DatasetGatingRouteState>,
    AxumPath(endpoints::DatasetObjectsPath { dataset, objects }): AxumPath<
        endpoints::DatasetObjectsPath,
    >,
    Json(mutation): Json<features::GateReviewMutation>,
) -> Result<Json<features::ReviewSummary>, CanonicalApiError> {
    let (dataset_id, _, _) = state.resolver.resolve_canonical_dataset_record(&dataset)?;
    let root = state.resolver.resolve_features(&dataset)?;
    let features = state.features.clone();
    let changed_layer = objects.clone();
    let result = scoped_blocking(move || {
        features
            .reviews()
            .mutate_review_from_gate(&root, &objects, mutation)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "gate review task failed".into(),
        )
    })?;
    let summary = result.map_err(|error| {
        let status = match error.kind() {
            crate::features::FeatureMutationErrorKind::Conflict => StatusCode::CONFLICT,
            crate::features::FeatureMutationErrorKind::Invalid => StatusCode::BAD_REQUEST,
        };
        CanonicalApiError::from((status, error.into_message()))
    })?;
    state
        .dataset_changes
        .publish(newvolim_protocol::DatasetChangeEvent {
            dataset_id,
            kind: newvolim_protocol::DatasetChangeKind::ObjectReview,
            layer: Some(changed_layer),
        })
        .map_err(|error| {
            CanonicalApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("publish dataset change: {error}"),
            )
        })?;
    Ok(Json(summary))
}

pub(crate) async fn trash_dataset_segmentation(
    State(state): State<DatasetGatingRouteState>,
    AxumPath((dataset, name)): AxumPath<(String, String)>,
) -> Result<Json<features::TrashEntry>, CanonicalApiError> {
    let root = state.resolver.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.trash().trash_segmentation(&root, &name))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "segmentation trash task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(crate) async fn dataset_segmentation_trash(
    State(state): State<DatasetGatingRouteState>,
    AxumPath(dataset): AxumPath<String>,
) -> Result<Json<Vec<features::TrashEntry>>, CanonicalApiError> {
    let root = state.resolver.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.trash().trash_entries(&root))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "segmentation trash listing failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(crate) async fn restore_dataset_segmentation(
    State(state): State<DatasetGatingRouteState>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
) -> Result<Json<features::TrashEntry>, CanonicalApiError> {
    let root = state.resolver.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.trash().restore_segmentation(&root, &id))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "segmentation restore task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(crate) async fn dataset_region_counts(
    State(state): State<DatasetGatingRouteState>,
    AxumPath(dataset): AxumPath<String>,
    Query(query): Query<endpoints::RegionQuery>,
) -> Result<Json<Vec<features::RegionCount>>, CanonicalApiError> {
    let root = state.resolver.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || {
        features
            .tracking()
            .region_counts(&root, &query.label, &query.objects)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "region count task failed".into(),
        )
    })?
    .map(Json)
    .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}
