//! Explicit authorities required while rebuilding durable job state after restart.

use std::{
    collections::HashMap,
    fs::File,
    path::{Path, PathBuf},
    sync::{Arc, MutexGuard},
};

use newvolim_protocol::{JobDetail, JobManifest, JobResources, JobSummary};

use crate::batch_backend::{BackendHandle, BatchBackend};
use crate::jobs::repository::domain::{
    DatasetChangeHook, DatasetPublication, DatasetVersionValidator, JobOutputRoot,
    ResolvedJobInput, ResolvedSeparateOutput,
};

use crate::jobs::repository::records::StoredJob;

pub(crate) trait RecoveryPort: Clone + Send + Sync + 'static {
    fn root(&self) -> &Path;
    fn profile(&self) -> JobResources;
    fn install_recovery_dependencies(
        &self,
        validator: DatasetVersionValidator,
        hooks: Vec<DatasetChangeHook>,
    ) -> Result<(), String>;
    fn lock_jobs(&self) -> Result<MutexGuard<'_, HashMap<String, StoredJob>>, String>;
    fn lock_batch_admission(&self) -> Result<File, String>;
    fn detail(&self, id: &str) -> Result<JobDetail, String>;
    fn notify(&self) -> Result<(), String>;

    fn backend_for_handle(&self, handle: &BackendHandle) -> Result<Arc<dyn BatchBackend>, String>;
    fn backend_is_embedded(&self, manifest: &JobManifest) -> bool;
    fn definition_is_registered(&self, id: &str) -> bool;
    fn schedule_job_restart(&self, id: String, input: ResolvedJobInput);

    fn output_reservation_root(&self) -> &Path;
    fn restore_output_reservation(&self, destination: PathBuf, id: String) -> Result<(), String>;
    fn release_batch_output_reservations(&self, ids: &[String]) -> Result<(), String>;
    fn release_batch_capacity(&self, ids: &[String]) -> Result<(), String>;
    fn output_root_for(&self, output: &ResolvedSeparateOutput) -> Result<&JobOutputRoot, String>;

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
    fn finalize_acknowledged_publication(&self, id: &str) -> Result<(), String>;

    fn cancel(&self, id: &str) -> Result<JobSummary, String>;
    fn resume_failed_cleanup(&self, id: &str) -> Result<(), String>;
    fn complete_cancellation(&self, id: &str) -> Result<(), String>;
    fn finish_succeeded_from_result(&self, id: &str) -> Result<(), String>;
    fn record_batch_cancellation_dispatched(
        &self,
        batch_id: &str,
        child_id: &str,
    ) -> Result<(), String>;
    fn start_output_reservation_reaper(&self);
}
