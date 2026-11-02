//! Minimal durable capabilities required by cleanup orchestration.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, MutexGuard},
};

use newvolim_protocol::{DatasetId, JobDetail, JobEvent, JobManifest, JobSummary};

use crate::batch_backend::{BackendHandle, BatchBackend};
use crate::jobs::store::legacy_result::LegacyDefinitionAuthority;
use crate::jobs::store::model::{DatasetPublication, JobOutputRoot, ResolvedSeparateOutput};

use super::repository_model::StoredJob;

pub(super) trait CleanupPort: Clone + Send + Sync + 'static {
    fn root(&self) -> &Path;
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
    fn notify(&self);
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
