//! Definition metadata shared by the registry, admission and execution layers.

use std::{ffi::OsString, future::Future, path::Path, pin::Pin};

use newvolim_protocol::{
    BuiltinJobDefinition, CleanupContract, DatasetAccess, DatasetCompatibility, JobArtifact,
    JobBatchMode, JobInputContract, JobManifest, JobOutputContract, JobOutputTarget,
    JobResultDocument, PublicationMode,
};
use serde_json::Value;

use super::model::{ModelJobConfig, OwnedArtifactInventory, ResolvedJobInput};

/// Immutable runtime inputs exposed to definition callbacks during admission. Keeping this record
/// below the registry prevents a definition from acquiring storage or lifecycle authority merely
/// because it needs one configured executable or model path.
pub(crate) struct DefinitionRuntime<'a> {
    pub(super) job_root: &'a Path,
    pub(super) sam_checkpoint: Option<&'a Path>,
    pub(super) sam2_small_checkpoint: Option<&'a Path>,
    pub(super) sam2_base_plus_checkpoint: Option<&'a Path>,
    pub(super) sam2_large_checkpoint: Option<&'a Path>,
    pub(super) sam1_checkpoint: Option<&'a Path>,
    pub(super) cellpose: Option<&'a ModelJobConfig>,
    pub(super) stardist: Option<&'a ModelJobConfig>,
    pub(super) registration_executable: Option<&'a Path>,
    pub(super) bead_executable: Option<&'a Path>,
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

pub(super) type ValidationCallback = fn(Value) -> Result<Value, String>;
pub(super) type LaunchValidationCallback = fn(&str, Value) -> Result<Value, String>;
pub(super) type ContractCallback =
    fn(
        JobDefinitionDescriptor,
    ) -> Result<(JobInputContract, JobOutputContract, JobBatchMode), String>;
pub(super) type ArtifactCallback = fn(&JobManifest) -> Result<OwnedArtifactInventory, String>;
pub(super) type ResultDecoderCallback = fn(Value) -> Result<JobResultDocument, String>;
pub(super) type EnvironmentCallback = fn(
    &DefinitionRuntime<'_>,
    &JobManifest,
    &ResolvedJobInput,
    &mut Vec<(OsString, OsString)>,
) -> Result<(), String>;
pub(super) type ResolvePayloadCallback =
    fn(Value, &[DatasetCompatibility]) -> Result<Value, String>;
pub(super) type ModelArtifactCallback =
    fn(
        &DefinitionRuntime<'_>,
        &Value,
    ) -> Result<(Option<JobArtifact>, Option<JobArtifact>), String>;
pub(super) type PayloadBindingsCallback = fn(&Value) -> Result<PayloadBindingHints, String>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum JobExecutionClass {
    Embedded,
    Batch,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum JobAvailability {
    Always,
    BeadExecutable,
    RegistrationExecutable,
    SamAutomatic,
    SamTraining,
    Cellpose,
    Stardist,
    LegacyOnly,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum JobResourcePolicy {
    Default,
    EmbeddedShort,
    BeadCpu,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum JobImplementationPolicy {
    None,
    Bead,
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
    pub(super) const fn new(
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
    pub(super) execution: JobExecutionClass,
    pub(super) availability: JobAvailability,
    pub(super) resources: JobResourcePolicy,
    pub(super) implementation: JobImplementationPolicy,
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
    pub(super) fn access_for(self, output: &JobOutputTarget) -> DatasetAccess {
        self.mutation.access_for(output)
    }

    pub(super) fn mutates_input(self, output: &JobOutputTarget) -> bool {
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SubmissionPolicy {
    Standard,
    Movie,
    Training,
    Collection,
    Conversion,
    Registration,
}
