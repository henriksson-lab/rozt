use crate::app_state::CatalogRouteState;
use crate::catalog::directories::{catalog_directory, catalog_source_root, is_zarr_container};
use crate::catalog::lifecycle::context::CatalogContext;
use crate::catalog::lifecycle::scan::rescan_datasets_impl;
use crate::catalog::storage::{
    commit_catalog_move, finish_catalog_move_journal, prepare_catalog_move,
};
use crate::http::error::CanonicalApiError;
use crate::server_services::scoped_blocking;
use axum::{extract::State, http::StatusCode, Json};
use newvolim_protocol::{CatalogMoveDatasetsRequest, CatalogScanMode, DatasetList};
use std::{collections::HashSet, path::PathBuf};

fn spawn_catalog_move_reconciliation(
    state: CatalogRouteState,
    root: PathBuf,
    journal_path: PathBuf,
) {
    tokio::spawn(async move {
        let mut attempts = 0_u32;
        loop {
            match rescan_datasets_impl(
                CatalogContext::from_state(&state),
                true,
                false,
                CatalogScanMode::Publication,
            )
            .await
            {
                Ok(_) => {
                    let path = journal_path.clone();
                    let retained_root = root.clone();
                    match scoped_blocking(move || {
                        finish_catalog_move_journal(&retained_root, &path)
                    })
                    .await
                    {
                        Ok(Ok(())) => return,
                        Ok(Err(error)) => eprintln!(
                            "catalog move reconciled but journal retirement failed: {error}"
                        ),
                        Err(error) => {
                            eprintln!("catalog move journal retirement task failed: {error}")
                        }
                    }
                }
                Err(error) => eprintln!(
                    "catalog move reconciliation attempt {} failed: {}",
                    attempts.saturating_add(1),
                    error.into_message()
                ),
            }
            attempts = attempts.saturating_add(1);
            let delay_ms = 500_u64.saturating_mul(1_u64 << attempts.min(5)).min(10_000);
            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
        }
    });
}

pub(crate) async fn move_catalog_datasets(
    State(state): State<CatalogRouteState>,
    Json(request): Json<CatalogMoveDatasetsRequest>,
) -> Result<Json<DatasetList>, CanonicalApiError> {
    move_catalog_datasets_transaction(state, request)
        .await
        .map(Json)
}

pub(super) async fn move_catalog_datasets_transaction(
    state: CatalogRouteState,
    request: CatalogMoveDatasetsRequest,
) -> Result<DatasetList, CanonicalApiError> {
    if request.datasets.is_empty() || request.datasets.len() > 10_000 {
        return Err(CanonicalApiError::from((
            StatusCode::BAD_REQUEST,
            "select between one and 10,000 datasets".into(),
        )));
    }
    let root = catalog_source_root(&state, &request.source_id, true)?;
    let destination = catalog_directory(&root, &request.destination)?;
    let snapshot = state.catalog_snapshot()?;
    let entries = snapshot.entries.clone();
    let datasets = snapshot.datasets.clone();
    let mut sources = Vec::<PathBuf>::new();
    for name in &request.datasets {
        let entry = entries
            .iter()
            .find(|entry| &entry.name == name)
            .ok_or_else(|| (StatusCode::NOT_FOUND, format!("unknown dataset {name}")))?;
        if entry.source_id != request.source_id || entry.overlay_of.is_some() {
            return Err((
                StatusCode::BAD_REQUEST,
                format!("dataset {name} is not a movable image in this source"),
            )
                .into());
        }
        let source = datasets
            .get(name)
            .ok_or_else(|| {
                (
                    StatusCode::NOT_FOUND,
                    format!("dataset {name} is unavailable"),
                )
            })?
            .canonicalize()
            .map_err(|error| {
                CanonicalApiError::new(
                    StatusCode::BAD_REQUEST,
                    format!("open {name}: {error}").into(),
                )
            })?;
        if source == root || !source.starts_with(&root) {
            return Err((
                StatusCode::BAD_REQUEST,
                format!("dataset {name} is not contained by its catalog root"),
            )
                .into());
        }
        let mut ancestor = source.parent();
        while let Some(path) = ancestor {
            if path == root {
                break;
            }
            if is_zarr_container(path) {
                return Err((
                    StatusCode::BAD_REQUEST,
                    format!("dataset {name} is an image group inside another Zarr container"),
                )
                    .into());
            }
            ancestor = path.parent();
        }
        if !sources.contains(&source) {
            sources.push(source);
        }
    }
    for (index, left) in sources.iter().enumerate() {
        if sources
            .iter()
            .enumerate()
            .any(|(other, right)| index != other && right.starts_with(left))
        {
            return Err((
                StatusCode::BAD_REQUEST,
                "selection contains nested dataset directories".into(),
            )
                .into());
        }
        if destination.starts_with(left) {
            return Err((
                StatusCode::BAD_REQUEST,
                "cannot move a dataset into itself".into(),
            )
                .into());
        }
    }
    let mut targets = HashSet::new();
    let mut pairs = Vec::new();
    for source in sources {
        let file_name = source.file_name().ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                "dataset has no directory name".into(),
            )
        })?;
        let target = destination.join(file_name);
        if target == source {
            return Err((
                StatusCode::CONFLICT,
                "dataset is already in that directory".into(),
            )
                .into());
        }
        if target.exists() || !targets.insert(target.clone()) {
            return Err((
                StatusCode::CONFLICT,
                format!(
                    "destination already contains {}",
                    file_name.to_string_lossy()
                ),
            )
                .into());
        }
        pairs.push((source, target));
    }
    let mutation_gate = state.catalog_scan.gate.clone();
    let move_root = root.clone();
    let journal_path = scoped_blocking(move || {
        let _gate = mutation_gate
            .lock()
            .map_err(|_| "catalog mutation gate failed".to_owned())?;
        let (path, mut journal) = prepare_catalog_move(&move_root, &pairs)?;
        commit_catalog_move(&move_root, &pairs, &path, &mut journal)?;
        Ok::<_, String>(path)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "dataset move task failed".into(),
        )
    })?
    .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    if let Err(error) = rescan_datasets_impl(
        CatalogContext::from_state(&state),
        true,
        false,
        CatalogScanMode::Publication,
    )
    .await
    {
        spawn_catalog_move_reconciliation(state.clone(), root.clone(), journal_path.clone());
        return Err(CanonicalApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            format!(
                "dataset move committed; catalog reconciliation is pending and the move must not be retried: {}",
                error.into_message()
            ),
        ));
    }
    scoped_blocking(move || finish_catalog_move_journal(&root, &journal_path))
        .await
        .map_err(|message| {
            CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message.to_string())
        })?
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    state.dataset_list().map_err(Into::into)
}
