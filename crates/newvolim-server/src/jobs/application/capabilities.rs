//! Narrow job capabilities exposed to transport adapters.
//!
//! These types deliberately keep [`JobStore`] private.  A route can therefore only perform the
//! query, projection, artifact, or discovery operation represented by its extracted type.

use std::path::PathBuf;

use newvolim_protocol::{
    JobDefinitionSummary, JobDetail, JobEventPage, JobLogSlice, JobOutputRootSummary,
    JobProjectionEvent, JobRunProgress, JobSummary,
};
use tokio::sync::broadcast;

use crate::jobs::{application::store_service::JobApplicationStore, store::owner::JobStore};

#[derive(Clone)]
pub(crate) struct JobQueryService {
    store: JobApplicationStore,
}

impl JobQueryService {
    pub(crate) fn new(jobs: JobStore) -> Self {
        Self {
            store: JobApplicationStore::new(jobs),
        }
    }

    pub(crate) fn list(&self) -> Result<Vec<JobSummary>, String> {
        self.store.list()
    }

    pub(crate) fn detail(&self, id: &str) -> Result<JobDetail, String> {
        self.store.detail(id)
    }

    pub(crate) fn progress(&self, id: &str) -> Result<Option<JobRunProgress>, String> {
        self.store.progress(id)
    }

    pub(crate) fn events(
        &self,
        id: &str,
        since: u64,
        limit: usize,
    ) -> Result<JobEventPage, String> {
        self.store.events(id, since, limit)
    }

    pub(crate) fn log(
        &self,
        id: &str,
        stream: &str,
        offset: u64,
        limit: usize,
    ) -> Result<JobLogSlice, String> {
        self.store.log(id, stream, offset, limit)
    }
}

#[derive(Clone)]
pub(crate) struct JobArtifactService {
    store: JobApplicationStore,
}

impl JobArtifactService {
    pub(crate) fn new(jobs: JobStore) -> Self {
        Self {
            store: JobApplicationStore::new(jobs),
        }
    }

    pub(crate) fn path(&self, id: &str, name: &str) -> Result<PathBuf, String> {
        self.store.artifact_path(id, name)
    }
}

#[derive(Clone)]
pub(crate) struct JobProjectionService {
    jobs: JobStore,
}

impl JobProjectionService {
    pub(crate) fn new(jobs: JobStore) -> Self {
        Self { jobs }
    }

    pub(crate) fn current(&self) -> Result<JobProjectionEvent, String> {
        self.jobs.job_projection()
    }

    pub(crate) fn subscribe(&self) -> broadcast::Receiver<JobProjectionEvent> {
        self.jobs.subscribe_projection()
    }
}

#[derive(Clone)]
pub(crate) struct JobDiscoveryService {
    jobs: JobStore,
}

impl JobDiscoveryService {
    pub(crate) fn new(jobs: JobStore) -> Self {
        Self { jobs }
    }

    pub(crate) fn definitions(&self) -> Vec<JobDefinitionSummary> {
        self.jobs.definitions()
    }

    pub(crate) fn output_roots(&self) -> Vec<JobOutputRootSummary> {
        self.jobs.output_roots()
    }
}
