//! Narrow durable-store capabilities required by admission orchestration.

use std::sync::{Arc, Mutex};

use newvolim_protocol::{JobArtifact, JobDefinitionSummary, JobResources};

use crate::{
    batch_backend::ComputeBackendRegistry,
    jobs::{
        application::store_service::JobApplicationStore,
        definitions::{model::JobDefinitionDescriptor, registry::DefinitionRegistry},
        execution::service::JobExecution,
        repository::{domain::ResolvedJobInput, owner::JobRepository},
        store::owner::JobStore,
    },
};

#[derive(Clone)]
pub(crate) struct AdmissionStorePort {
    store: JobStore,
}

impl AdmissionStorePort {
    pub(crate) fn new(store: JobStore) -> Self {
        Self { store }
    }

    pub(crate) fn repository(&self) -> &JobRepository {
        &self.store.repository
    }

    pub(crate) fn application(&self) -> JobApplicationStore {
        crate::jobs::application::store_service::JobApplicationStore::new(self.store.clone())
    }

    pub(crate) fn registry(&self) -> &'static DefinitionRegistry {
        self.store.definitions.registry
    }

    pub(crate) fn backends(&self) -> &ComputeBackendRegistry {
        &self.store.execution.backends
    }

    pub(crate) fn definitions(&self) -> Vec<JobDefinitionSummary> {
        self.store.definitions()
    }

    pub(crate) fn resources_for(&self, descriptor: JobDefinitionDescriptor) -> JobResources {
        self.store.resources_for(descriptor)
    }

    pub(crate) fn artifact_for(
        &self,
        descriptor: JobDefinitionDescriptor,
    ) -> Result<JobArtifact, String> {
        self.store.artifact_for(descriptor)
    }

    pub(crate) fn implementation_artifact_for_definition(
        &self,
        descriptor: JobDefinitionDescriptor,
    ) -> Result<Option<JobArtifact>, String> {
        self.store
            .implementation_artifact_for_definition(descriptor)
    }

    pub(crate) fn model_artifacts_for_definition(
        &self,
        descriptor: JobDefinitionDescriptor,
        payload: &serde_json::Value,
    ) -> Result<(Option<JobArtifact>, Option<JobArtifact>), String> {
        self.store
            .model_artifacts_for_definition(descriptor, payload)
    }

    pub(crate) fn capacity_claims(&self) -> &Arc<Mutex<std::collections::HashMap<String, String>>> {
        &self.store.admission_resources.batch_capacity_claims
    }

    pub(crate) fn admission_lock(&self) -> &Arc<Mutex<()>> {
        &self.store.admission_resources.lock
    }

    pub(crate) fn spawn_run(&self, id: String, input: ResolvedJobInput) {
        let store = self.store.clone();
        tokio::spawn(async move { JobExecution::run_job(&store, id, input).await });
    }
}
