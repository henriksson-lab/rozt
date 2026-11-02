use crate::app_state::CatalogRouteState;
use crate::catalog::application::{CatalogCommandError, CatalogCommandErrorKind, CatalogService};
use crate::catalog::command_adapter::CatalogCommandAdapter;
use crate::catalog::lifecycle::context::CatalogContext;
use crate::http::error::CanonicalApiError;
use axum::{
    extract::{Path as AxumPath, Query, State},
    http::StatusCode,
    Json,
};
use newvolim_api_contracts::endpoints;
use newvolim_protocol::{
    CatalogScanStatus, DatasetList, DatasetVersion, PlateDetail, PlateListEntry,
};

pub(crate) fn catalog_command_error_to_api(error: CatalogCommandError) -> CanonicalApiError {
    let status = match error.kind() {
        CatalogCommandErrorKind::Invalid => StatusCode::BAD_REQUEST,
        CatalogCommandErrorKind::NotFound => StatusCode::NOT_FOUND,
        CatalogCommandErrorKind::Conflict => StatusCode::CONFLICT,
        CatalogCommandErrorKind::Internal => StatusCode::INTERNAL_SERVER_ERROR,
    };
    CanonicalApiError::new(status, error.into_message())
}

pub(crate) fn catalog_service(state: CatalogRouteState) -> CatalogService {
    CatalogCommandAdapter::service(CatalogContext::from_state(&state))
}

pub(crate) async fn list_datasets(
    State(state): State<CatalogRouteState>,
) -> Result<Json<DatasetList>, CanonicalApiError> {
    state.dataset_list().map(Json).map_err(Into::into)
}

pub(crate) async fn refresh_collection_metadata(
    State(state): State<CatalogRouteState>,
    AxumPath(endpoints::CollectionPath { id }): AxumPath<endpoints::CollectionPath>,
) -> Result<Json<newvolim_protocol::CollectionManifest>, CanonicalApiError> {
    catalog_service(state)
        .refresh_collection(newvolim_protocol::CollectionId(id))
        .await
        .map_err(catalog_command_error_to_api)?
        .map(Json)
        .ok_or_else(|| CanonicalApiError::new(StatusCode::NOT_FOUND, "collection not found".into()))
}

pub(crate) async fn rescan_collections(
    State(state): State<CatalogRouteState>,
) -> Result<Json<Vec<newvolim_protocol::CollectionSummary>>, CanonicalApiError> {
    catalog_service(state.clone())
        .rescan_now(false, true, newvolim_protocol::CatalogScanMode::FullAudit)
        .await
        .map_err(catalog_command_error_to_api)?;
    state
        .collection_catalog()?
        .summaries()
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))
}
/// Publication boundary for writers outside ROZT. NGFF metadata cannot reveal an in-place chunk
/// replacement, so external tools call this after atomically publishing pixel content.
pub(crate) async fn invalidate_dataset(
    State(state): State<CatalogRouteState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
) -> Result<Json<DatasetVersion>, CanonicalApiError> {
    catalog_service(state)
        .invalidate_dataset(dataset)
        .await
        .map(Json)
        .map_err(catalog_command_error_to_api)
}

pub(crate) async fn refresh_dataset_metadata_catalog(
    State(state): State<CatalogRouteState>,
) -> Result<Json<DatasetList>, CanonicalApiError> {
    catalog_service(state.clone())
        .refresh_dataset_metadata()
        .await
        .map_err(catalog_command_error_to_api)?;
    Ok(Json(state.dataset_list()?))
}

pub(crate) async fn list_plates(
    State(state): State<CatalogRouteState>,
) -> Result<Json<Vec<PlateListEntry>>, CanonicalApiError> {
    let snapshot = state.catalog_snapshot()?;
    Ok(Json(
        snapshot
            .plates
            .records
            .iter()
            .map(|record| record.summary.clone())
            .collect(),
    ))
}

pub(crate) async fn get_plate(
    State(state): State<CatalogRouteState>,
    AxumPath(endpoints::PlatePath { id }): AxumPath<endpoints::PlatePath>,
) -> Result<Json<PlateDetail>, CanonicalApiError> {
    catalog_service(state)
        .plate_detail(id)
        .await
        .map_err(catalog_command_error_to_api)?
        .map(Json)
        .ok_or_else(|| CanonicalApiError::new(StatusCode::NOT_FOUND, "unknown plate".into()))
}

pub(crate) async fn catalog_scan_status(
    State(state): State<CatalogRouteState>,
) -> Result<Json<CatalogScanStatus>, CanonicalApiError> {
    Ok(Json(state.catalog_scan.status()))
}

pub(crate) async fn rescan_datasets(
    State(state): State<CatalogRouteState>,
    Query(query): Query<newvolim_api_contracts::endpoints::CatalogRescanQuery>,
) -> Result<(StatusCode, Json<CatalogScanStatus>), CanonicalApiError> {
    let status = catalog_service(state)
        .schedule_rescan(query.full)
        .await
        .map_err(catalog_command_error_to_api)?;
    Ok((StatusCode::ACCEPTED, Json(status)))
}
