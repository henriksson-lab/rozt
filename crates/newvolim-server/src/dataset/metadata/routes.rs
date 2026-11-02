//! Thin Axum adapters for dataset image metadata commands and queries.

use axum::{
    extract::{Path as AxumPath, State},
    http::StatusCode,
    Json,
};
use newvolim_api_contracts::endpoints;
use newvolim_portable::session::LayerChannelSummary;
use newvolim_protocol::{
    BulkImageMetadataPatchRequest, BulkImageMetadataPatchResponse, DatasetImageDescriptor,
    DatasetImageMetadata, ReplaceImageMetadataRequest,
};

use crate::app_state::AppState;
use crate::{http::error::CanonicalApiError, server_services::scoped_blocking};

impl axum::extract::FromRef<AppState> for DatasetMetadataService {
    fn from_ref(state: &AppState) -> Self {
        DatasetMetadataService::new(
            state.catalog_query(),
            state.catalog.clone(),
            state.catalog_scan.clone(),
            state.registry_config.clone(),
            state.sessions.clone(),
        )
    }
}

use super::{
    error::{DatasetMetadataError, DatasetMetadataErrorKind},
    service::DatasetMetadataService,
};

fn adapt_error(error: DatasetMetadataError) -> CanonicalApiError {
    let status = match error.kind {
        DatasetMetadataErrorKind::Invalid => StatusCode::BAD_REQUEST,
        DatasetMetadataErrorKind::Conflict => StatusCode::CONFLICT,
        DatasetMetadataErrorKind::NotFound => StatusCode::NOT_FOUND,
        DatasetMetadataErrorKind::Internal => StatusCode::INTERNAL_SERVER_ERROR,
    };
    CanonicalApiError::new(status, error.message)
}

async fn execute<T, F>(
    service: DatasetMetadataService,
    operation: &'static str,
    work: F,
) -> Result<T, CanonicalApiError>
where
    T: Send + 'static,
    F: FnOnce(DatasetMetadataService) -> Result<T, super::error::DatasetMetadataError>
        + Send
        + 'static,
{
    scoped_blocking(move || work(service))
        .await
        .map_err(|_| {
            CanonicalApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("{operation} task failed"),
            )
        })?
        .map_err(adapt_error)
}

pub(crate) async fn dataset_channels(
    State(state): State<DatasetMetadataService>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
) -> Result<Json<Vec<LayerChannelSummary>>, CanonicalApiError> {
    execute(state, "session", move |service| service.channels(&dataset))
        .await
        .map(Json)
}

pub(crate) async fn dataset_image_descriptor(
    State(state): State<DatasetMetadataService>,
    AxumPath(dataset): AxumPath<String>,
) -> Result<Json<DatasetImageDescriptor>, CanonicalApiError> {
    execute(state, "image descriptor", move |service| {
        service.image_descriptor(&dataset)
    })
    .await
    .map(Json)
}

pub(crate) async fn dataset_image_metadata(
    State(state): State<DatasetMetadataService>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
) -> Result<Json<DatasetImageMetadata>, CanonicalApiError> {
    execute(state, "image metadata", move |service| {
        service.read(&dataset)
    })
    .await
    .map(Json)
}

pub(crate) async fn replace_dataset_image_metadata(
    State(state): State<DatasetMetadataService>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
    Json(request): Json<ReplaceImageMetadataRequest>,
) -> Result<Json<DatasetImageMetadata>, CanonicalApiError> {
    execute(state, "image metadata replacement", move |service| {
        service.replace(&dataset, request)
    })
    .await
    .map(Json)
}

pub(crate) async fn patch_dataset_metadata(
    State(state): State<DatasetMetadataService>,
    Json(request): Json<BulkImageMetadataPatchRequest>,
) -> Result<Json<BulkImageMetadataPatchResponse>, CanonicalApiError> {
    execute(state, "bulk image metadata", move |service| {
        service.patch_bulk(request)
    })
    .await
    .map(Json)
}
