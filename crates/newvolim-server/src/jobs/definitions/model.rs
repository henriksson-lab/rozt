//! Definition metadata shared by the registry, admission and execution layers.

use std::{
    ffi::OsString,
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
};

use newvolim_protocol::{
    BuiltinJobDefinition, CleanupContract, DatasetAccess, DatasetCompatibility, JobArtifact,
    JobBatchMode, JobInputContract, JobManifest, JobOutputContract, JobOutputTarget,
    JobResultDocument, PublicationMode,
};
use serde_json::Value;

use crate::jobs::repository::domain::{ModelJobConfig, OwnedArtifactInventory, ResolvedJobInput};

/// Immutable runtime inputs exposed to definition callbacks during admission. Keeping this record
/// below the registry prevents a definition from acquiring storage or lifecycle authority merely
/// because it needs one configured executable or model path.
pub(crate) struct DefinitionRuntime<'a> {
    pub(crate) job_root: &'a Path,
    pub(crate) sam_checkpoint: Option<&'a Path>,
    pub(crate) sam2_small_checkpoint: Option<&'a Path>,
    pub(crate) sam2_base_plus_checkpoint: Option<&'a Path>,
    pub(crate) sam2_large_checkpoint: Option<&'a Path>,
    pub(crate) sam1_checkpoint: Option<&'a Path>,
    pub(crate) cellpose: Option<&'a ModelJobConfig>,
    pub(crate) stardist: Option<&'a ModelJobConfig>,
    pub(crate) registration_executable: Option<&'a Path>,
    pub(crate) bead_executable: Option<&'a Path>,
    pub(crate) search_executable: Option<&'a Path>,
}

pub(crate) type EmbeddedExecutionFuture<'a> =
    Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>>;

/// Capabilities available to embedded definition callbacks. This deliberately excludes durable
/// repository, admission, publication, and cleanup operations.
pub(crate) trait EmbeddedExecutionPort: Send + Sync {
    fn run_embedded_inspection<'a>(
        &'a self,
        id: &'a str,
        input_root: &'a Path,
    ) -> EmbeddedExecutionFuture<'a>;
    fn run_embedded_movie<'a>(
        &'a self,
        id: &'a str,
        input: &'a ResolvedJobInput,
    ) -> EmbeddedExecutionFuture<'a>;
    #[cfg(feature = "job-convert")]
    fn run_embedded_conversion<'a>(
        &'a self,
        id: &'a str,
        input: &'a ResolvedJobInput,
    ) -> EmbeddedExecutionFuture<'a>;
}

pub(crate) type EmbeddedExecution = for<'a> fn(
    &'a dyn EmbeddedExecutionPort,
    &'a str,
    &'a ResolvedJobInput,
) -> EmbeddedExecutionFuture<'a>;

pub(crate) type ExternalExecution =
    for<'a> fn(&crate::jobs::execution_contract::RunnerContext<'a>) -> Result<(), String>;

pub(crate) type ValidationCallback = fn(Value) -> Result<Value, String>;
pub(crate) type LaunchValidationCallback = fn(&str, Value) -> Result<Value, String>;
pub(crate) type ContractCallback =
    fn(
        JobDefinitionDescriptor,
    ) -> Result<(JobInputContract, JobOutputContract, JobBatchMode), String>;
pub(crate) type ArtifactCallback = fn(&JobManifest) -> Result<OwnedArtifactInventory, String>;
pub(crate) type ResultDecoderCallback = fn(Value) -> Result<JobResultDocument, String>;
pub(crate) type EnvironmentCallback = fn(
    &DefinitionRuntime<'_>,
    &JobManifest,
    &ResolvedJobInput,
    &mut Vec<(OsString, OsString)>,
) -> Result<(), String>;
pub(crate) type ResolvePayloadCallback =
    fn(Value, &[DatasetCompatibility]) -> Result<Value, String>;
pub(crate) type ModelArtifactCallback =
    fn(
        &DefinitionRuntime<'_>,
        &Value,
    ) -> Result<(Option<JobArtifact>, Option<JobArtifact>), String>;
pub(crate) type PayloadBindingsCallback = fn(&Value) -> Result<PayloadBindingHints, String>;

/// The read-only authority a definition may use while turning a launch request into scientific
/// inputs.  Durable job storage, leasing, publication and cleanup are deliberately absent.
pub(crate) trait DatasetResolutionPort: Send + Sync {
    fn dataset_list(
        &self,
    ) -> Result<newvolim_protocol::DatasetList, crate::catalog::service::CatalogAccessError>;
    fn resolve_canonical_dataset_record(
        &self,
        locator: &str,
    ) -> Result<
        (newvolim_protocol::CanonicalDatasetId, String, PathBuf),
        crate::catalog::service::CatalogAccessError,
    >;
    fn resolve_dataset_record(
        &self,
        locator: &str,
    ) -> Result<
        (newvolim_protocol::DatasetId, String, PathBuf),
        crate::catalog::service::CatalogAccessError,
    >;
    fn resolve_dataset(
        &self,
        locator: &str,
    ) -> Result<PathBuf, crate::catalog::service::CatalogAccessError>;
    fn resolve_features(
        &self,
        locator: &str,
    ) -> Result<PathBuf, crate::catalog::service::CatalogAccessError>;
    fn dataset_version(&self, dataset: &str) -> Result<newvolim_protocol::DatasetVersion, String>;
    fn source_revision(&self, dataset: &str, root: &Path) -> Result<String, String>;
    fn session_for(
        &self,
        dataset: &str,
        root: &Path,
    ) -> Result<newvolim_portable::session::LocalSession, String>;
}

pub(crate) trait ResolutionAnnotationPort: Send + Sync {
    fn annotation_layers(
        &self,
        dataset: &str,
        root: &Path,
    ) -> Result<Vec<crate::annotation_store::layer::AnnotationLayer>, String>;
}

pub(crate) trait JobResolutionPort: Send + Sync {
    fn datasets(&self) -> &dyn DatasetResolutionPort;
    fn compatibility(&self) -> &dyn ResolutionAnnotationPort;
    fn completed_upload_root(&self, id: &str, owner: &str) -> Result<PathBuf, String>;
    /// Catalog directory of a registered search status source.
    fn search_catalog_root(&self, id: &str) -> Result<PathBuf, String>;
    fn annotation_snapshot(
        &self,
        id: &str,
    ) -> Result<newvolim_protocol::AnnotationSnapshot, String>;
    fn model_revision(
        &self,
        id: &str,
    ) -> Result<Option<newvolim_protocol::SegmentationModelRevision>, String>;
    fn movie_project(
        &self,
        owner: &str,
        dataset: &str,
        id: &str,
    ) -> Result<newvolim_protocol::MovieProject, String>;
}

#[derive(Debug)]
pub(crate) struct ResolvedPrimaryInput {
    pub(crate) root: PathBuf,
    pub(crate) is_upload: bool,
    /// A directory that is not a catalogued dataset (e.g. a search catalog): no dataset inputs are pinned.
    pub(crate) external: bool,
}

#[derive(Debug, Default)]
pub(crate) struct ResolvedAdditionalInputs {
    pub(crate) roots: Vec<PathBuf>,
    pub(crate) dataset_ids: Vec<String>,
}

pub(crate) type HydrateSubmissionCallback =
    fn(
        &dyn JobResolutionPort,
        &str,
        &mut newvolim_protocol::JobSubmission,
    ) -> Result<(), crate::jobs::admission_error::JobAdmissionError>;
pub(crate) type ResolvePrimaryInputCallback =
    fn(
        &dyn JobResolutionPort,
        &str,
        &mut newvolim_protocol::JobSubmission,
    ) -> Result<ResolvedPrimaryInput, crate::jobs::admission_error::JobAdmissionError>;
pub(crate) type ResolveAdditionalInputsCallback =
    fn(
        &dyn JobResolutionPort,
        &mut newvolim_protocol::JobSubmission,
    ) -> Result<ResolvedAdditionalInputs, crate::jobs::admission_error::JobAdmissionError>;
pub(crate) type ResolveAnnotationsCallback = fn(
    &dyn JobResolutionPort,
    &newvolim_protocol::JobSubmission,
    &Path,
) -> Result<
    Option<Vec<crate::annotation_store::layer::AnnotationLayer>>,
    crate::jobs::admission_error::JobAdmissionError,
>;

/// Definition-owned scientific resolution callbacks.  The generic admission service invokes
/// this immutable bundle without matching on a definition id or scientific job category.
#[derive(Clone, Copy, Debug)]
pub(crate) struct JobResolutionCallbacks {
    pub(crate) hydrate: HydrateSubmissionCallback,
    pub(crate) primary: ResolvePrimaryInputCallback,
    pub(crate) additional: ResolveAdditionalInputsCallback,
    pub(crate) annotations: ResolveAnnotationsCallback,
    pub(crate) preview_output: fn() -> JobOutputTarget,
    pub(crate) reduce_batch: Option<ReduceBatchCallback>,
}

pub(crate) type ReduceBatchCallback =
    fn(
        Value,
        &[newvolim_protocol::DatasetInputRef],
    ) -> Result<(newvolim_protocol::DatasetInputRef, Value), String>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum JobExecutionClass {
    Embedded,
    Batch,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum JobAvailability {
    Always,
    BeadExecutable,
    RegistrationExecutable,
    SamAutomatic,
    SamTraining,
    Cellpose,
    Stardist,
    SearchExecutable,
    LegacyOnly,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum JobResourcePolicy {
    Default,
    EmbeddedShort,
    BeadCpu,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum JobImplementationPolicy {
    None,
    Bead,
    Search,
    Registration,
    Cellpose,
    Stardist,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JobRetryPolicy {
    Never,
    TerminalFailure,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MutationContract {
    pub in_place_namespaces: &'static [&'static str],
    pub separate_output_publication: PublicationMode,
    pub cleanup: CleanupContract,
}

impl MutationContract {
    pub(crate) const fn new(
        in_place_namespaces: &'static [&'static str],
        separate_output_publication: PublicationMode,
    ) -> Self {
        Self {
            in_place_namespaces,
            separate_output_publication,
            cleanup: CleanupContract::UnpublishedOwnedOutputs,
        }
    }

    fn access_for(self, output: &JobOutputTarget) -> DatasetAccess {
        if matches!(output, JobOutputTarget::InInputDataset { .. })
            && !self.in_place_namespaces.is_empty()
        {
            DatasetAccess::Write {
                namespaces: self
                    .in_place_namespaces
                    .iter()
                    .map(|namespace| (*namespace).to_owned())
                    .collect(),
            }
        } else {
            DatasetAccess::Read
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct JobDefinitionDescriptor {
    pub kind: BuiltinJobDefinition,
    pub version: u32,
    pub name: &'static str,
    pub description: &'static str,
    pub supports_pause: bool,
    pub(crate) execution: JobExecutionClass,
    pub(crate) availability: JobAvailability,
    pub(crate) resources: JobResourcePolicy,
    pub(crate) implementation: JobImplementationPolicy,
    pub mutation: MutationContract,
    pub retry_policy: JobRetryPolicy,
    pub pins_catalog_input: bool,
    pub publishes_viewer_output: bool,
    pub allows_separate_output: bool,
    pub separate_output_suffix: &'static str,
    pub separate_output_staging: SeparateOutputStaging,
    pub preview: JobPreviewPolicy,
    pub retry_definition: Option<&'static str>,
    pub owns_artifacts_directory: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SeparateOutputStaging {
    CloneInput,
    Empty,
    BeadOverlay,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JobPreviewPolicy {
    None,
    SamLabel,
}

impl JobDefinitionDescriptor {
    pub(crate) fn access_for(self, output: &JobOutputTarget) -> DatasetAccess {
        self.mutation.access_for(output)
    }

    pub(crate) fn mutates_input(self, output: &JobOutputTarget) -> bool {
        matches!(self.access_for(output), DatasetAccess::Write { .. })
    }
}

#[derive(Clone, Debug, Default)]
pub struct PayloadBindingHints {
    pub channel: Option<u32>,
    pub timepoint: Option<usize>,
    pub label: Option<String>,
    pub named_channel: Option<String>,
}
