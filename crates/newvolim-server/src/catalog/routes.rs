use crate::app_state::{CatalogQueryRouteState, CatalogRouteState};
use crate::catalog::application::{CatalogCommandError, CatalogCommandErrorKind, CatalogPublisher};
use crate::http::error::CanonicalApiError;
use axum::{
    extract::{Path as AxumPath, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use newvolim_api_contracts::endpoints;
use newvolim_protocol::{
    CatalogScanStatus, DatasetList, DatasetVersion, PlateDetail, PlateListEntry,
};
use sha2::{Digest, Sha256};

pub(crate) fn catalog_command_error_to_api(error: CatalogCommandError) -> CanonicalApiError {
    let status = match error.kind() {
        CatalogCommandErrorKind::Invalid => StatusCode::BAD_REQUEST,
        CatalogCommandErrorKind::NotFound => StatusCode::NOT_FOUND,
        CatalogCommandErrorKind::Conflict => StatusCode::CONFLICT,
        CatalogCommandErrorKind::Internal => StatusCode::INTERNAL_SERVER_ERROR,
    };
    CanonicalApiError::new(status, error.into_message())
}

pub(crate) fn catalog_publisher(state: CatalogRouteState) -> CatalogPublisher {
    state.publisher
}

pub(crate) async fn list_datasets(
    State(state): State<CatalogQueryRouteState>,
    request_headers: HeaderMap,
) -> Result<Response, CanonicalApiError> {
    let list = state.dataset_list()?;
    // Hash the exact representation, including volatile scan status. A revision-only validator
    // could otherwise return 304 while byte-visible progress fields changed.
    let body = serde_json::to_vec(&list).map_err(|error| {
        CanonicalApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("encode catalog response: {error}"),
        )
    })?;
    let etag = catalog_etag(&body);
    let mut response_headers = HeaderMap::new();
    response_headers.insert(
        header::ETAG,
        HeaderValue::from_str(&etag).map_err(|error| {
            CanonicalApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("catalog validator is invalid: {error}"),
            )
        })?,
    );
    response_headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    let matches = request_headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| etag_matches(value, &etag));
    if matches {
        Ok((StatusCode::NOT_MODIFIED, response_headers).into_response())
    } else {
        response_headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        Ok((response_headers, body).into_response())
    }
}

fn catalog_etag(body: &[u8]) -> String {
    // Compression negotiates identity/gzip/zstd representations from the same semantic catalog.
    // A weak validator deliberately spans those content codings without claiming byte identity.
    format!("W/\"rozt-catalog-{:x}\"", Sha256::digest(body))
}

fn etag_matches(header: &str, etag: &str) -> bool {
    header == "*" || header.split(',').any(|candidate| candidate.trim() == etag)
}

/// Resolve the one catalog identity needed by a direct dataset URL without transferring the
/// complete browser catalog. The full catalog remains lazy until the user opens the dataset page.
pub(crate) async fn resolve_dataset_catalog(
    State(state): State<CatalogQueryRouteState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
) -> Result<Json<DatasetList>, CanonicalApiError> {
    let mut list = state.dataset_list()?;
    let route_id = dataset
        .split_once("::")
        .map_or(dataset.as_str(), |(_, id)| id);
    let record_id = list
        .records
        .iter()
        .find(|record| {
            record.id.as_str() == route_id
                || record.legacy_names.iter().any(|name| name == &dataset)
        })
        .map(|record| record.id.clone())
        .or_else(|| {
            list.entries
                .iter()
                .find(|entry| entry.name == dataset)
                .map(|entry| entry.dataset_id.clone())
        })
        .ok_or_else(|| CanonicalApiError::new(StatusCode::NOT_FOUND, "dataset not found".into()))?;
    let source_id = list
        .records
        .iter()
        .find(|record| record.id == record_id)
        .map(|record| record.source_id.clone())
        .ok_or_else(|| CanonicalApiError::new(StatusCode::NOT_FOUND, "dataset not found".into()))?;
    list.records.retain(|record| record.id == record_id);
    list.entries.retain(|entry| entry.dataset_id == record_id);
    list.sources.retain(|source| source.id == source_id);
    if list
        .records
        .first()
        .is_some_and(|record| record.fingerprint.is_empty())
    {
        let revision_state = state.clone();
        let revision_dataset = dataset.clone();
        let source_revision = tokio::task::spawn_blocking(move || {
            revision_state.resolve_source_revision(&revision_dataset)
        })
        .await
        .map_err(|error| {
            CanonicalApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("source revision task failed: {error}"),
            )
        })??;
        let record = list.records.first_mut().expect("record retained above");
        let prefix = format!("dataset-v{};", record.publication_version.get());
        record.fingerprint = source_revision
            .strip_prefix(&prefix)
            .ok_or_else(|| {
                CanonicalApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "source revision does not match its publication version".into(),
                )
            })?
            .to_owned();
    }
    list.metadata_keys.clear();
    list.plates.clear();
    list.partial = true;
    Ok(Json(list))
}

#[cfg(test)]
mod bandwidth_tests {
    use super::{catalog_etag, etag_matches};

    #[test]
    fn catalog_revision_is_a_strong_revalidation_identity() {
        let etag = catalog_etag(br#"{"catalogRevision":41}"#);
        assert!(etag.starts_with("W/\"rozt-catalog-"));
        assert!(etag_matches(&format!("\"older\", {etag}"), &etag));
        assert!(etag_matches("*", &etag));
        assert!(etag_matches(&etag, &etag));
        assert_ne!(etag, catalog_etag(br#"{"catalogRevision":42}"#));
    }
}

pub(crate) async fn refresh_collection_metadata(
    State(state): State<CatalogRouteState>,
    AxumPath(endpoints::CollectionPath { id }): AxumPath<endpoints::CollectionPath>,
) -> Result<Json<newvolim_protocol::CollectionManifest>, CanonicalApiError> {
    catalog_publisher(state)
        .refresh_collection(newvolim_protocol::CollectionId(id))
        .await
        .map_err(catalog_command_error_to_api)?
        .map(Json)
        .ok_or_else(|| CanonicalApiError::new(StatusCode::NOT_FOUND, "collection not found".into()))
}

pub(crate) async fn rescan_collections(
    State(state): State<CatalogRouteState>,
) -> Result<Json<Vec<newvolim_protocol::CollectionSummary>>, CanonicalApiError> {
    catalog_publisher(state.clone())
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
    catalog_publisher(state)
        .invalidate_dataset(dataset)
        .await
        .map(Json)
        .map_err(catalog_command_error_to_api)
}

pub(crate) async fn refresh_dataset_metadata_catalog(
    State(state): State<CatalogRouteState>,
) -> Result<Json<DatasetList>, CanonicalApiError> {
    catalog_publisher(state.clone())
        .refresh_dataset_metadata()
        .await
        .map_err(catalog_command_error_to_api)?;
    Ok(Json(state.dataset_list()?))
}

pub(crate) async fn list_plates(
    State(state): State<CatalogQueryRouteState>,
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
    catalog_publisher(state)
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
    let status = catalog_publisher(state)
        .schedule_rescan(query.full)
        .await
        .map_err(catalog_command_error_to_api)?;
    Ok((StatusCode::ACCEPTED, Json(status)))
}
