//! Capability-oriented authority for job application services.

use std::{path::PathBuf, sync::Arc};

use crate::{
    annotation_snapshot_store::AnnotationSnapshotStore,
    annotation_store::owner::AnnotationStore,
    auth_store::{AuditEventStore, JobClearStore},
    catalog::{
        model::LiveCatalogSnapshot,
        service::{CatalogAccessError, CatalogQuery},
    },
    features::store::FeatureStore,
    jobs::store::owner::JobStore,
    model_catalog::ModelCatalog,
    movie_store::MovieStore,
    server_services::BlockingWorkLimiter,
    session_store::SessionStore,
    upload_store::UploadStore,
};

#[derive(Clone)]
pub(crate) struct DatasetResolverContext {
    query: CatalogQuery,
    sessions: SessionStore,
}

impl DatasetResolverContext {
    pub(crate) fn new(query: CatalogQuery, sessions: SessionStore) -> Self {
        Self { query, sessions }
    }

    pub(crate) fn catalog_snapshot(&self) -> Result<Arc<LiveCatalogSnapshot>, CatalogAccessError> {
        self.query.snapshot()
    }

    pub(crate) fn dataset_list(
        &self,
    ) -> Result<newvolim_protocol::DatasetList, CatalogAccessError> {
        self.query.dataset_list()
    }

    pub(crate) fn resolve_canonical_dataset_record(
        &self,
        locator: impl AsRef<str>,
    ) -> Result<(newvolim_protocol::CanonicalDatasetId, String, PathBuf), CatalogAccessError> {
        self.query.resolve_canonical_dataset_record(locator)
    }

    pub(crate) fn resolve_dataset_record(
        &self,
        locator: impl AsRef<str>,
    ) -> Result<(newvolim_protocol::DatasetId, String, PathBuf), CatalogAccessError> {
        self.query.resolve_dataset_record(locator)
    }

    pub(crate) fn resolve_dataset(
        &self,
        locator: impl AsRef<str>,
    ) -> Result<PathBuf, CatalogAccessError> {
        self.query.resolve_dataset(locator)
    }

    pub(crate) fn resolve_features(
        &self,
        locator: impl AsRef<str>,
    ) -> Result<PathBuf, CatalogAccessError> {
        self.query.resolve_features(locator)
    }

    pub(crate) fn session_for(
        &self,
        dataset: &str,
        root: &std::path::Path,
    ) -> Result<newvolim_portable::session::LocalSession, String> {
        self.sessions.session_for(dataset, root)
    }

    pub(crate) fn dataset_version(
        &self,
        dataset: &str,
    ) -> Result<newvolim_protocol::DatasetVersion, String> {
        self.sessions.dataset_versions.version(dataset)
    }

    pub(crate) fn dataset_versions<'a>(
        &self,
        datasets: impl IntoIterator<Item = &'a str>,
    ) -> Result<std::collections::BTreeMap<String, newvolim_protocol::DatasetVersion>, String> {
        self.sessions.dataset_versions.versions_for(datasets)
    }

    pub(crate) fn source_revision(
        &self,
        dataset: &str,
        root: &std::path::Path,
    ) -> Result<String, String> {
        self.sessions.revision_for(dataset, root)
    }
}

impl crate::jobs::definitions::model::DatasetResolutionPort for DatasetResolverContext {
    fn dataset_list(&self) -> Result<newvolim_protocol::DatasetList, CatalogAccessError> {
        self.dataset_list()
    }

    fn resolve_canonical_dataset_record(
        &self,
        locator: &str,
    ) -> Result<(newvolim_protocol::CanonicalDatasetId, String, PathBuf), CatalogAccessError> {
        self.resolve_canonical_dataset_record(locator)
    }

    fn resolve_dataset_record(
        &self,
        locator: &str,
    ) -> Result<(newvolim_protocol::DatasetId, String, PathBuf), CatalogAccessError> {
        self.resolve_dataset_record(locator)
    }

    fn resolve_dataset(&self, locator: &str) -> Result<PathBuf, CatalogAccessError> {
        self.resolve_dataset(locator)
    }

    fn resolve_features(&self, locator: &str) -> Result<PathBuf, CatalogAccessError> {
        self.resolve_features(locator)
    }

    fn dataset_version(&self, dataset: &str) -> Result<newvolim_protocol::DatasetVersion, String> {
        self.dataset_version(dataset)
    }

    fn source_revision(&self, dataset: &str, root: &std::path::Path) -> Result<String, String> {
        self.source_revision(dataset, root)
    }

    fn session_for(
        &self,
        dataset: &str,
        root: &std::path::Path,
    ) -> Result<newvolim_portable::session::LocalSession, String> {
        self.session_for(dataset, root)
    }
}

#[derive(Clone)]
pub(crate) struct JobCompatibilityContext {
    resolver: DatasetResolverContext,
    features: FeatureStore,
    annotations: AnnotationStore,
    jobs: JobStore,
}

impl JobCompatibilityContext {
    pub(crate) fn new(
        resolver: DatasetResolverContext,
        features: FeatureStore,
        annotations: AnnotationStore,
        jobs: JobStore,
    ) -> Self {
        Self {
            resolver,
            features,
            annotations,
            jobs,
        }
    }

    pub(crate) fn resolver(&self) -> &DatasetResolverContext {
        &self.resolver
    }
    pub(crate) fn feature_manifest(
        &self,
        root: &std::path::Path,
    ) -> Result<newvolim_protocol::FeatureManifest, String> {
        self.features.manifests().read(root)
    }
    pub(crate) fn annotation_layers(
        &self,
        dataset: &str,
        root: &std::path::Path,
    ) -> Result<Vec<crate::annotation_store::layer::AnnotationLayer>, String> {
        self.annotations.layers(dataset, root)
    }
    pub(crate) fn definitions(&self) -> Vec<newvolim_protocol::JobDefinitionSummary> {
        self.jobs.definitions()
    }
}

impl crate::jobs::definitions::model::ResolutionAnnotationPort for JobCompatibilityContext {
    fn annotation_layers(
        &self,
        dataset: &str,
        root: &std::path::Path,
    ) -> Result<Vec<crate::annotation_store::layer::AnnotationLayer>, String> {
        self.annotation_layers(dataset, root)
    }
}

/// Read-only scientific resolution authority. Durable job persistence and authentication are
/// deliberately absent, so compatibility previews cannot submit or mutate jobs by construction.
#[derive(Clone)]
pub(crate) struct JobResolutionContext {
    compatibility: JobCompatibilityContext,
    uploads: UploadStore,
    annotation_snapshots: AnnotationSnapshotStore,
    model_catalog: ModelCatalog,
    movies: MovieStore,
    search_status: crate::search_status::SearchStatusStore,
}

impl JobResolutionContext {
    pub(crate) fn new(
        compatibility: JobCompatibilityContext,
        uploads: UploadStore,
        annotation_snapshots: AnnotationSnapshotStore,
        model_catalog: ModelCatalog,
        movies: MovieStore,
        search_status: crate::search_status::SearchStatusStore,
    ) -> Self {
        Self {
            compatibility,
            uploads,
            annotation_snapshots,
            model_catalog,
            movies,
            search_status,
        }
    }

    pub(crate) fn compatibility(&self) -> &JobCompatibilityContext {
        &self.compatibility
    }
    pub(crate) fn resolver(&self) -> &DatasetResolverContext {
        self.compatibility.resolver()
    }
    pub(crate) fn completed_upload_root(&self, id: &str, owner: &str) -> Result<PathBuf, String> {
        self.uploads.completed_root(id, owner)
    }
    pub(crate) fn search_catalog_root(&self, id: &str) -> Result<PathBuf, String> {
        self.search_status
            .catalog_root(id)
            .map_err(|error| error.to_string())
    }
    pub(crate) fn annotation_snapshot(
        &self,
        id: &str,
    ) -> Result<newvolim_protocol::AnnotationSnapshot, String> {
        self.annotation_snapshots.get(id)
    }
    pub(crate) fn model_revision(
        &self,
        id: &str,
    ) -> Result<Option<newvolim_protocol::SegmentationModelRevision>, String> {
        self.model_catalog.get(id)
    }
    pub(crate) fn movie_project(
        &self,
        owner: &str,
        dataset: &str,
        id: &str,
    ) -> Result<newvolim_protocol::MovieProject, String> {
        self.movies.get(owner, dataset, id)
    }
}

/// Admission combines read-only resolution with the two durable authorities required to commit a
/// job. Unlike the old Deref chain, callers must explicitly consume this exact capability.
#[derive(Clone)]
pub(crate) struct JobAdmissionContext {
    resolution: JobResolutionContext,
    jobs: JobStore,
    audit: AuditEventStore,
    blocking_work: BlockingWorkLimiter,
}

impl JobAdmissionContext {
    pub(crate) fn new(
        resolution: JobResolutionContext,
        jobs: JobStore,
        audit: AuditEventStore,
        blocking_work: BlockingWorkLimiter,
    ) -> Self {
        Self {
            resolution,
            jobs,
            audit,
            blocking_work,
        }
    }

    pub(crate) fn resolution(&self) -> &JobResolutionContext {
        &self.resolution
    }
    pub(crate) fn into_parts(
        self,
    ) -> (
        JobResolutionContext,
        JobStore,
        AuditEventStore,
        BlockingWorkLimiter,
    ) {
        (self.resolution, self.jobs, self.audit, self.blocking_work)
    }
}

#[derive(Clone)]
pub(crate) struct JobBatchContext {
    resolution: JobResolutionContext,
    jobs: JobStore,
    audit: AuditEventStore,
    blocking_work: BlockingWorkLimiter,
}

impl JobBatchContext {
    pub(crate) fn new(
        resolution: JobResolutionContext,
        jobs: JobStore,
        audit: AuditEventStore,
        blocking_work: BlockingWorkLimiter,
    ) -> Self {
        Self {
            resolution,
            jobs,
            audit,
            blocking_work,
        }
    }

    pub(crate) fn resolution(&self) -> &JobResolutionContext {
        &self.resolution
    }
    pub(crate) fn compatibility(&self) -> &JobCompatibilityContext {
        self.resolution.compatibility()
    }
    pub(crate) fn jobs(&self) -> &JobStore {
        &self.jobs
    }
    pub(crate) fn blocking_work(&self) -> &BlockingWorkLimiter {
        &self.blocking_work
    }
    pub(crate) fn admission_context(&self) -> JobAdmissionContext {
        JobAdmissionContext::new(
            self.resolution.clone(),
            self.jobs.clone(),
            self.audit.clone(),
            self.blocking_work.clone(),
        )
    }
}

#[derive(Clone)]
pub(crate) struct JobRetryContext {
    resolution: JobResolutionContext,
    jobs: JobStore,
    audit: AuditEventStore,
    blocking_work: BlockingWorkLimiter,
}

impl JobRetryContext {
    pub(crate) fn new(
        resolution: JobResolutionContext,
        jobs: JobStore,
        audit: AuditEventStore,
        blocking_work: BlockingWorkLimiter,
    ) -> Self {
        Self {
            resolution,
            jobs,
            audit,
            blocking_work,
        }
    }

    pub(crate) fn resolution(&self) -> &JobResolutionContext {
        &self.resolution
    }
    pub(crate) fn jobs(&self) -> &JobStore {
        &self.jobs
    }
    pub(crate) fn audit(&self) -> &AuditEventStore {
        &self.audit
    }
    pub(crate) fn blocking_work(&self) -> &BlockingWorkLimiter {
        &self.blocking_work
    }
}

#[derive(Clone)]
pub(crate) struct JobDraftContext {
    resolution: JobResolutionContext,
    jobs: JobStore,
    blocking_work: BlockingWorkLimiter,
}

impl JobDraftContext {
    pub(crate) fn new(
        resolution: JobResolutionContext,
        jobs: JobStore,
        blocking_work: BlockingWorkLimiter,
    ) -> Self {
        Self {
            resolution,
            jobs,
            blocking_work,
        }
    }
    pub(crate) fn resolution(&self) -> &JobResolutionContext {
        &self.resolution
    }
    pub(crate) fn compatibility(&self) -> &JobCompatibilityContext {
        self.resolution.compatibility()
    }
    pub(crate) fn jobs(&self) -> &JobStore {
        &self.jobs
    }
    pub(crate) fn blocking_work(&self) -> &BlockingWorkLimiter {
        &self.blocking_work
    }
}

#[derive(Clone)]
pub(crate) struct JobDraftStoreContext {
    jobs: JobStore,
    blocking_work: BlockingWorkLimiter,
}

impl JobDraftStoreContext {
    pub(crate) fn new(jobs: JobStore, blocking_work: BlockingWorkLimiter) -> Self {
        Self {
            jobs,
            blocking_work,
        }
    }
    pub(crate) fn jobs(&self) -> &JobStore {
        &self.jobs
    }
    pub(crate) fn blocking_work(&self) -> &BlockingWorkLimiter {
        &self.blocking_work
    }
}

#[derive(Clone)]
pub(crate) struct JobControlContext {
    jobs: JobStore,
    audit: AuditEventStore,
    clears: JobClearStore,
    blocking_work: BlockingWorkLimiter,
}

impl JobControlContext {
    pub(crate) fn new(
        jobs: JobStore,
        audit: AuditEventStore,
        clears: JobClearStore,
        blocking_work: BlockingWorkLimiter,
    ) -> Self {
        Self {
            jobs,
            audit,
            clears,
            blocking_work,
        }
    }

    pub(in crate::jobs::application) fn jobs(&self) -> &JobStore {
        &self.jobs
    }

    pub(in crate::jobs::application) fn audit(&self) -> &AuditEventStore {
        &self.audit
    }

    pub(in crate::jobs::application) fn clears(&self) -> &JobClearStore {
        &self.clears
    }
    pub(in crate::jobs::application) fn blocking_work(&self) -> &BlockingWorkLimiter {
        &self.blocking_work
    }
}

#[derive(Clone)]
pub(crate) struct JobPreviewContext {
    jobs: JobStore,
    features: FeatureStore,
}

impl JobPreviewContext {
    pub(crate) fn new(jobs: JobStore, features: FeatureStore) -> Self {
        Self { jobs, features }
    }

    pub(in crate::jobs::application) fn jobs(&self) -> &JobStore {
        &self.jobs
    }

    pub(in crate::jobs::application) fn features(&self) -> &FeatureStore {
        &self.features
    }
}

#[derive(Clone)]
pub(crate) struct JobBatchControlContext {
    jobs: JobStore,
    blocking_work: BlockingWorkLimiter,
}

impl JobBatchControlContext {
    pub(crate) fn new(jobs: JobStore, blocking_work: BlockingWorkLimiter) -> Self {
        Self {
            jobs,
            blocking_work,
        }
    }

    pub(in crate::jobs::application) fn jobs(&self) -> &JobStore {
        &self.jobs
    }
    pub(in crate::jobs::application) fn blocking_work(&self) -> &BlockingWorkLimiter {
        &self.blocking_work
    }
}
