//! Minimal durable capabilities required by cleanup orchestration.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, MutexGuard},
};

use newvolim_protocol::{DatasetId, JobDetail, JobEvent, JobManifest, JobSummary};

use crate::batch_backend::{BackendHandle, BatchBackend};
use crate::jobs::definitions::model::{JobPreviewPolicy, JobRetryPolicy};
use crate::jobs::definitions::registry::DefinitionRegistry;
use crate::jobs::repository::domain::{
    DatasetPublication, JobOutputRoot, OwnedArtifactInventory, ResolvedSeparateOutput,
};
use crate::jobs::repository::legacy_result::LegacyDefinitionAuthority;

use crate::jobs::repository::records::StoredJob;

#[derive(Clone, Copy)]
pub(crate) struct CleanupRetryDefinition {
    pub(crate) policy: JobRetryPolicy,
    pub(crate) definition_id: Option<&'static str>,
}

/// Installed-definition capabilities required by cleanup and cancellation. The authority exposes
/// cleanup policy only; lifecycle orchestration cannot reach the full composition registry.
#[derive(Clone, Copy)]
pub(crate) struct CleanupDefinitionAuthority {
    registry: &'static DefinitionRegistry,
}

impl CleanupDefinitionAuthority {
    pub(crate) const fn new(registry: &'static DefinitionRegistry) -> Self {
        Self { registry }
    }

    pub(crate) fn preview_policy(self, manifest: &JobManifest) -> Result<JobPreviewPolicy, String> {
        self.registry
            .persisted_descriptor(&manifest.definition_id, manifest.definition_version)
            .map(|descriptor| descriptor.preview)
    }

    pub(crate) fn retry_definition(
        self,
        manifest: &JobManifest,
    ) -> Result<CleanupRetryDefinition, String> {
        self.registry
            .persisted_descriptor(&manifest.definition_id, manifest.definition_version)
            .map(|descriptor| CleanupRetryDefinition {
                policy: descriptor.retry_policy,
                definition_id: descriptor.retry_definition,
            })
    }

    pub(crate) fn owned_artifacts(
        self,
        manifest: &JobManifest,
    ) -> Result<OwnedArtifactInventory, String> {
        self.registry
            .owned_artifacts(&manifest.definition_id, manifest)
    }

    pub(crate) fn owns_artifacts_directory(self, manifest: &JobManifest) -> Result<bool, String> {
        self.registry
            .persisted_descriptor(&manifest.definition_id, manifest.definition_version)
            .map(|descriptor| descriptor.owns_artifacts_directory)
    }
}

pub(crate) trait CleanupPort: Clone + Send + Sync + 'static {
    fn root(&self) -> &Path;
    fn cleanup_definitions(&self) -> CleanupDefinitionAuthority;
    fn legacy_definitions(&self) -> LegacyDefinitionAuthority;
    fn lock_jobs(&self) -> Result<MutexGuard<'_, HashMap<String, StoredJob>>, String>;
    fn commit_summary_change<R>(
        &self,
        id: &str,
        phase: Option<&str>,
        message: Option<&str>,
        actor: Option<&str>,
        mutate: impl FnOnce(&StoredJob, &mut JobSummary) -> Result<R, String>,
    ) -> Result<R, String>;
    fn update(
        &self,
        id: &str,
        event: JobEvent,
        phase: &str,
        completed: u64,
        total: u64,
        message: &str,
    ) -> Result<(), String>;
    fn detail(&self, id: &str) -> Result<JobDetail, String>;
    fn notify(&self) -> Result<(), String>;
    fn backend_for_handle(&self, handle: &BackendHandle) -> Result<Arc<dyn BatchBackend>, String>;
    fn backend_supports_pause(&self, manifest: &JobManifest) -> Result<bool, String>;
    fn notify_dataset_changed(&self, dataset: &DatasetId, root: &Path) -> Result<(), String>;
    fn schedule_cancellation(&self, id: String, handle: BackendHandle);
    fn persist_publication_intent(
        &self,
        id: &str,
        output: &ResolvedSeparateOutput,
    ) -> Result<DatasetPublication, String>;
    fn mark_publication_installed(
        &self,
        id: &str,
        publication: DatasetPublication,
    ) -> Result<DatasetPublication, String>;
    fn mark_publication_ready(
        &self,
        id: &str,
        publication: DatasetPublication,
    ) -> Result<DatasetPublication, String>;
    fn notify_publication(&self, publication: DatasetPublication);
    fn output_root_for(&self, output: &ResolvedSeparateOutput) -> Result<&JobOutputRoot, String>;
    fn release_output_reservation(&self, id: &str) -> Result<(), String>;
    fn model_registry_root(&self) -> PathBuf;
}
