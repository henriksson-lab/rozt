use crate::catalog::application::{
    CatalogCommandError, CatalogCommandErrorKind, CatalogCommandFuture, CatalogCommandPort,
    CatalogService,
};
use crate::catalog::directories::create_catalog_directory_transaction;
use crate::catalog::lifecycle::context::CatalogContext;
use crate::catalog::lifecycle::publication::publish_catalog_path_transaction;
use crate::catalog::lifecycle::scan::{
    invalidate_publication_authority, mark_catalog_scan_failed, rescan_datasets_impl,
};
use crate::catalog::lifecycle::snapshot::persist_catalog_generation;
use crate::catalog::move_transaction::move_catalog_datasets_transaction;
use crate::clock::unix_now_ms;
use crate::{
    endpoints, hydrate_dataset_metadata, scoped_blocking, AppState, AxumPath, CanonicalApiError,
    CatalogCreateDirectoryRequest, CatalogDirectoryList, CatalogMoveDatasetsRequest,
    CatalogScanMode, CatalogScanStatus, DatasetList, DatasetPublication, DatasetVersion, HashSet,
    Json, PlateDetail, PlateListEntry, Query, State, StatusCode,
};

#[derive(Clone)]
struct AxumCatalogCommandAdapter {
    state: AppState,
    lifecycle: CatalogContext,
}

fn catalog_command_error_from_api(error: CanonicalApiError) -> CatalogCommandError {
    let (status, message) = error.into_parts();
    let kind = match status {
        StatusCode::BAD_REQUEST => CatalogCommandErrorKind::Invalid,
        StatusCode::NOT_FOUND => CatalogCommandErrorKind::NotFound,
        StatusCode::CONFLICT => CatalogCommandErrorKind::Conflict,
        StatusCode::SERVICE_UNAVAILABLE => CatalogCommandErrorKind::Unavailable,
        _ => CatalogCommandErrorKind::Internal,
    };
    CatalogCommandError::new(kind, message)
}

pub(crate) fn catalog_command_error_to_api(error: CatalogCommandError) -> CanonicalApiError {
    let status = match error.kind() {
        CatalogCommandErrorKind::Invalid => StatusCode::BAD_REQUEST,
        CatalogCommandErrorKind::NotFound => StatusCode::NOT_FOUND,
        CatalogCommandErrorKind::Conflict => StatusCode::CONFLICT,
        CatalogCommandErrorKind::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        CatalogCommandErrorKind::Internal => StatusCode::INTERNAL_SERVER_ERROR,
    };
    CanonicalApiError::new(status, error.into_message())
}

impl CatalogCommandPort for AxumCatalogCommandAdapter {
    fn create_directory(
        &self,
        request: CatalogCreateDirectoryRequest,
    ) -> CatalogCommandFuture<CatalogDirectoryList> {
        let state = self.state.clone();
        Box::pin(async move {
            create_catalog_directory_transaction(state, request)
                .await
                .map_err(catalog_command_error_from_api)
        })
    }

    fn move_datasets(
        &self,
        request: CatalogMoveDatasetsRequest,
    ) -> CatalogCommandFuture<DatasetList> {
        let state = self.state.clone();
        Box::pin(async move {
            move_catalog_datasets_transaction(state, request)
                .await
                .map_err(catalog_command_error_from_api)
        })
    }

    fn rescan(
        &self,
        invalidate_features: bool,
        full_audit: bool,
        mode: CatalogScanMode,
    ) -> CatalogCommandFuture<CatalogScanStatus> {
        let context = self.lifecycle.clone();
        Box::pin(async move {
            rescan_datasets_impl(context, invalidate_features, full_audit, mode).await
        })
    }

    fn publish(&self, publication: DatasetPublication) -> CatalogCommandFuture<CatalogScanStatus> {
        let context = self.lifecycle.clone();
        Box::pin(async move { publish_catalog_path_transaction(context, publication).await })
    }
}

pub(crate) fn catalog_service(state: AppState) -> CatalogService {
    let lifecycle = CatalogContext::from_state(&state);
    CatalogService::new(std::sync::Arc::new(AxumCatalogCommandAdapter {
        state,
        lifecycle,
    }))
}

pub(crate) async fn list_datasets(
    State(state): State<AppState>,
) -> Result<Json<DatasetList>, CanonicalApiError> {
    state.dataset_list().map(Json).map_err(Into::into)
}
/// Publication boundary for writers outside ROZT. NGFF metadata cannot reveal an in-place chunk
/// replacement, so external tools call this after atomically publishing pixel content.
pub(crate) async fn invalidate_dataset(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
) -> Result<Json<DatasetVersion>, CanonicalApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let changed = HashSet::from([root.clone()]);
    let authorities = [(dataset.clone(), root)];
    let context = CatalogContext::from_state(&state);
    let version = invalidate_publication_authority(&context, &authorities, &changed, true)
        .map_err(catalog_command_error_to_api)?
        .pop()
        .expect("one invalidated dataset")
        .1;
    Ok(Json(version))
}

pub(crate) async fn refresh_dataset_metadata_catalog(
    State(state): State<AppState>,
) -> Result<Json<DatasetList>, CanonicalApiError> {
    let worker_state = state.clone();
    scoped_blocking(move || {
        let _gate = worker_state.catalog_scan.gate.lock().map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "catalog gate failed".into(),
            )
        })?;
        let current = worker_state.catalog_snapshot()?;
        let datasets = current.datasets.clone();
        let mut entries = current.entries.clone();
        hydrate_dataset_metadata(
            &mut entries,
            &datasets,
            &worker_state.registry_config.catalog_index,
            true,
        );
        let mut next = (*current).clone();
        next.entries = entries;
        next.revision = current.revision.saturating_add(1);
        persist_catalog_generation(&CatalogContext::from_state(&worker_state), &next).map_err(
            |message| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("persist metadata catalog: {message}"),
                )
            },
        )?;
        worker_state.install_catalog(next)?;
        if let Ok(mut status) = worker_state.catalog_scan.status.write() {
            status.catalog_revision = current.revision.saturating_add(1);
        }
        worker_state.dataset_list().map(Json)
    })
    .await
    .map_err(|error| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?
    .map_err(Into::into)
}

pub(crate) async fn list_plates(
    State(state): State<AppState>,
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
    State(state): State<AppState>,
    AxumPath(endpoints::PlatePath { id }): AxumPath<endpoints::PlatePath>,
) -> Result<Json<PlateDetail>, CanonicalApiError> {
    let snapshot = state.catalog_snapshot()?;
    let record = snapshot
        .plates
        .records
        .iter()
        .find(|record| record.summary.id == id)
        .cloned()
        .ok_or_else(|| {
            CanonicalApiError::from((StatusCode::NOT_FOUND, "unknown plate".to_owned()))
        })?;
    if let Some(detail) = record.detail {
        return Ok(Json(detail));
    }
    let datasets = snapshot.datasets.clone();
    let overlays = snapshot.overlays.clone();
    let computed = record.clone();
    let detail = scoped_blocking(move || plate_detail(&computed, &datasets, &overlays))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "plate detail task failed".to_owned(),
            )
        })?;
    let _gate = state.catalog_scan.gate.lock().map_err(|_| {
        CanonicalApiError::from((
            StatusCode::INTERNAL_SERVER_ERROR,
            "catalog mutation gate failed".to_owned(),
        ))
    })?;
    let current = state.catalog_snapshot()?;
    let mut next = (*current).clone();
    if let Some(record) = next
        .plates
        .records
        .iter_mut()
        .find(|record| record.summary.id == id)
    {
        record.detail = Some(detail.clone());
    }
    state.install_catalog(next)?;
    Ok(Json(detail))
}

use crate::plates::detail::plate_detail;

pub(crate) async fn catalog_scan_status(
    State(state): State<AppState>,
) -> Result<Json<CatalogScanStatus>, CanonicalApiError> {
    Ok(Json(state.catalog_scan.status()))
}

pub(crate) async fn rescan_datasets(
    State(state): State<AppState>,
    Query(query): Query<newvolim_api_contracts::endpoints::CatalogRescanQuery>,
) -> Result<(StatusCode, Json<CatalogScanStatus>), CanonicalApiError> {
    let now = unix_now_ms();
    let scheduled_full = state
        .catalog_scan
        .status()
        .next_full_audit_due_ms
        .is_none_or(|due| due <= now);
    let full_audit = query.full || scheduled_full;
    let mode = if full_audit {
        CatalogScanMode::FullAudit
    } else {
        CatalogScanMode::Incremental
    };
    {
        let mut status = state.catalog_scan.status.write().map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "catalog scan lock failed".into(),
            )
        })?;
        if status.running {
            return Ok((StatusCode::ACCEPTED, Json(status.clone())));
        }
        status.running = true;
        status.mode = mode;
        status.phase = "queued".into();
        status.started_at_ms = Some(now);
        status.completed_at_ms = None;
        status.elapsed_ms = None;
        status.error = None;
    }
    let worker = state.clone();
    tokio::spawn(async move {
        if let Err(error) = catalog_service(worker.clone())
            .rescan_now(true, full_audit, mode)
            .await
        {
            mark_catalog_scan_failed(&CatalogContext::from_state(&worker), error.into_message());
        }
    });
    Ok((StatusCode::ACCEPTED, Json(state.catalog_scan.status())))
}
