//! Infrastructure adapter for typed catalog application commands.

use std::{collections::HashSet, path::PathBuf, sync::Arc};

use newvolim_protocol::{
    CatalogScanMode, CatalogScanStatus, CollectionId, CollectionManifest, DatasetVersion,
    PlateDetail,
};

use super::{
    application::{
        CatalogCommandError, CatalogCommandErrorKind, CatalogCommandFuture, CatalogCommandPort,
        CatalogPublisher,
    },
    discovery::hydrate_dataset_metadata,
    lifecycle::{
        context::CatalogContext,
        publication::publish_catalog_path_transaction,
        scan::{invalidate_publication_authority, mark_catalog_scan_failed, rescan_datasets_impl},
        snapshot::persist_catalog_generation,
    },
};
use crate::{
    clock::unix_now_ms,
    dataset::metadata::document::{protocol_metadata_document, resolved_image_group},
    jobs::repository::domain::DatasetPublication,
    plates::detail::plate_detail,
    server_services::scoped_blocking,
    versioned_document::next_durable_revision,
};

#[derive(Clone)]
pub(crate) struct CatalogCommandAdapter {
    lifecycle: CatalogContext,
}

impl CatalogCommandAdapter {
    pub(crate) fn publisher(lifecycle: CatalogContext) -> CatalogPublisher {
        CatalogPublisher::new(Arc::new(Self { lifecycle }))
    }
}

fn internal(message: impl Into<String>) -> CatalogCommandError {
    CatalogCommandError::new(CatalogCommandErrorKind::Internal, message.into())
}

fn invalid(message: impl Into<String>) -> CatalogCommandError {
    CatalogCommandError::new(CatalogCommandErrorKind::Invalid, message.into())
}

fn dataset_root(context: &CatalogContext, locator: &str) -> Result<PathBuf, CatalogCommandError> {
    let snapshot = context.snapshot()?;
    let id = snapshot
        .identity
        .legacy_routes
        .get(locator)
        .cloned()
        .or_else(|| {
            newvolim_protocol::CanonicalDatasetId::new(locator.to_owned())
                .ok()
                .filter(|id| snapshot.identity.by_id.contains_key(id))
        })
        .ok_or_else(|| {
            CatalogCommandError::new(
                CatalogCommandErrorKind::NotFound,
                "unknown configured dataset identity or legacy name".into(),
            )
        })?;
    snapshot
        .identity
        .by_id
        .get(&id)
        .map(|(_, root, _)| root.clone())
        .ok_or_else(|| {
            CatalogCommandError::new(
                CatalogCommandErrorKind::NotFound,
                "unknown configured dataset identity or legacy name".into(),
            )
        })
}

impl CatalogCommandPort for CatalogCommandAdapter {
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

    fn invalidate_dataset(&self, dataset: String) -> CatalogCommandFuture<DatasetVersion> {
        let context = self.lifecycle.clone();
        Box::pin(async move {
            let root = dataset_root(&context, &dataset)?;
            let changed = HashSet::from([root.clone()]);
            invalidate_publication_authority(&context, &[(dataset, root)], &changed, true)?
                .pop()
                .map(|(_, version)| version)
                .ok_or_else(|| internal("catalog invalidation produced no dataset version"))
        })
    }

    fn refresh_dataset_metadata(&self) -> CatalogCommandFuture<()> {
        let context = self.lifecycle.clone();
        Box::pin(async move {
            scoped_blocking(move || {
                let _gate = context
                    .catalog_scan
                    .gate
                    .lock()
                    .map_err(|_| internal("catalog gate failed"))?;
                let current = context.snapshot()?;
                let mut entries = current.entries.clone();
                hydrate_dataset_metadata(
                    &mut entries,
                    &current.datasets,
                    &context.registry_config.catalog_index,
                    true,
                );
                let mut next = (*current).clone();
                next.entries = entries;
                let next_revision = next_durable_revision(current.revision)
                    .map_err(|error| internal(error.to_string()))?;
                next.revision = next_revision;
                persist_catalog_generation(&context, &next)
                    .map_err(|message| internal(format!("persist metadata catalog: {message}")))?;
                context.install(next)?;
                if let Ok(mut status) = context.catalog_scan.status.write() {
                    status.catalog_revision = next_revision;
                }
                Ok(())
            })
            .await
            .map_err(|error| internal(format!("metadata refresh worker stopped: {error}")))?
        })
    }

    fn plate_detail(&self, id: String) -> CatalogCommandFuture<Option<PlateDetail>> {
        let context = self.lifecycle.clone();
        Box::pin(async move {
            let current = context.snapshot()?;
            let Some(record) = current
                .plates
                .records
                .iter()
                .find(|record| record.summary.id == id)
                .cloned()
            else {
                return Ok(None);
            };
            if let Some(detail) = record.detail {
                return Ok(Some(detail));
            }
            let datasets = current.datasets.clone();
            let overlays = current.overlays.clone();
            let detail = scoped_blocking(move || plate_detail(&record, &datasets, &overlays))
                .await
                .map_err(|_| internal("plate detail task failed"))?;
            let _gate = context
                .catalog_scan
                .gate
                .lock()
                .map_err(|_| internal("catalog mutation gate failed"))?;
            let current = context.snapshot()?;
            let mut next = (*current).clone();
            if let Some(record) = next
                .plates
                .records
                .iter_mut()
                .find(|record| record.summary.id == id)
            {
                record.detail = Some(detail.clone());
            }
            context.install(next)?;
            Ok(Some(detail))
        })
    }

    fn schedule_rescan(&self, full: bool) -> CatalogCommandFuture<CatalogScanStatus> {
        let context = self.lifecycle.clone();
        Box::pin(async move {
            let now = unix_now_ms();
            let scheduled_full = context
                .catalog_scan
                .status()
                .next_full_audit_due_ms
                .is_none_or(|due| due <= now);
            let full_audit = full || scheduled_full;
            let mode = if full_audit {
                CatalogScanMode::FullAudit
            } else {
                CatalogScanMode::Incremental
            };
            {
                let mut status = context
                    .catalog_scan
                    .status
                    .write()
                    .map_err(|_| internal("catalog scan lock failed"))?;
                if status.running {
                    return Ok(status.clone());
                }
                status.running = true;
                status.mode = mode;
                status.phase = "queued".into();
                status.started_at_ms = Some(now);
                status.completed_at_ms = None;
                status.elapsed_ms = None;
                status.error = None;
            }
            let worker = context.clone();
            tokio::spawn(async move {
                if let Err(error) =
                    rescan_datasets_impl(worker.clone(), true, full_audit, mode).await
                {
                    mark_catalog_scan_failed(&worker, error.into_message());
                }
            });
            Ok(context.catalog_scan.status())
        })
    }

    fn refresh_collection(
        &self,
        id: CollectionId,
    ) -> CatalogCommandFuture<Option<CollectionManifest>> {
        let context = self.lifecycle.clone();
        Box::pin(async move {
            scoped_blocking(move || {
                let _gate = context
                    .catalog_scan
                    .gate
                    .lock()
                    .map_err(|_| invalid("catalog gate failed"))?;
                let current = context
                    .snapshot()
                    .map_err(|error| invalid(error.into_message()))?;
                let catalog = current.collections.detached_generation().map_err(invalid)?;
                let manifest = catalog
                    .refresh_image_metadata(&id, |dataset| {
                        let root = dataset_root(&context, dataset)
                            .map_err(CatalogCommandError::into_message)?;
                        let image_group = resolved_image_group(&root)?;
                        let snapshot = blockflow::image_metadata::read_image_metadata(&image_group)
                            .map_err(|error| error.to_string())?;
                        Ok((
                            snapshot.revision,
                            protocol_metadata_document(snapshot.document).properties,
                        ))
                    })
                    .map_err(invalid)?;
                let Some(manifest) = manifest else {
                    return Ok(None);
                };
                let mut next = (*current).clone();
                next.collections = catalog;
                let next_revision = next_durable_revision(current.revision)
                    .map_err(|error| invalid(error.to_string()))?;
                next.revision = next_revision;
                persist_catalog_generation(&context, &next).map_err(invalid)?;
                context
                    .install(next)
                    .map_err(|error| invalid(error.into_message()))?;
                if let Ok(mut status) = context.catalog_scan.status.write() {
                    status.catalog_revision = next_revision;
                }
                Ok(Some(manifest))
            })
            .await
            .map_err(|error| internal(format!("collection refresh worker stopped: {error}")))?
        })
    }
}
