//! Shared job-store value types. This module contains data only; orchestration belongs to the
//! repository, publication and execution owners that consume these records.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use newvolim_protocol::{DatasetId, DatasetVersion, JobLifecycleState, JobOutputConflictPolicy};
use serde::{Deserialize, Serialize};

#[derive(Clone)]
pub struct ModelJobConfig {
    pub executable: PathBuf,
    pub model: PathBuf,
    pub weights: Option<PathBuf>,
}

#[derive(Clone, Debug)]
pub struct JobOutputRoot {
    pub id: String,
    pub path: PathBuf,
    pub allow_symlinks: bool,
}

pub type DatasetChangeHook = Arc<dyn Fn(&DatasetId, &Path) -> Result<(), String> + Send + Sync>;

pub type DatasetVersionValidator =
    Arc<dyn Fn(&DatasetId, DatasetVersion) -> Result<(), String> + Send + Sync>;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetPublication {
    pub publication_id: String,
    pub job_id: String,
    pub dataset_name: String,
    pub root: PathBuf,
    #[serde(default)]
    pub conflict_policy: JobOutputConflictPolicy,
    #[serde(default)]
    pub phase: DatasetPublicationPhase,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DatasetPublicationPhase {
    Prepared,
    Installed,
    Ready,
}

impl Default for DatasetPublicationPhase {
    fn default() -> Self {
        Self::Installed
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct PublicationFinalization {
    pub(super) publication: DatasetPublication,
    pub(super) acknowledged_at_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ResolvedJobInput {
    pub(super) input_root: PathBuf,
    #[serde(default)]
    pub(super) feature_root: PathBuf,
    #[serde(default)]
    pub(super) additional_input_roots: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) movie_annotations: Option<Vec<crate::annotation_store::AnnotationLayer>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) separate_output: Option<ResolvedSeparateOutput>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ResolvedSeparateOutput {
    pub(super) configured_root_id: String,
    pub(super) staging_root: PathBuf,
    pub(super) destination_root: PathBuf,
    pub(super) backup_root: PathBuf,
    pub(super) dataset_name: String,
    pub(super) conflict_policy: JobOutputConflictPolicy,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct OwnedArtifactInventory {
    pub(super) schema_version: u32,
    pub(super) job_id: String,
    pub(super) artifacts: Vec<OwnedArtifact>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct FailureCleanupIntent {
    pub(super) message: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct BackendCancellationIntent {
    pub(super) attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) last_error: Option<String>,
    pub(super) updated_at_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct DurableClearIntent {
    pub(super) id: String,
    pub(super) job_ids: Vec<String>,
    pub(super) created_at_ms: u64,
    #[serde(default)]
    pub(super) phase: DurableClearPhase,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum DurableClearPhase {
    Prepared,
    #[default]
    Tombstoned,
    Retired,
    Purged,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub(super) enum OwnedArtifact {
    JobFile { relative_path: String },
    JobDirectory { relative_path: String },
    SeparateDatasetAttempt { configured_root_id: String },
    SamLabelAttempt { result_name: String },
    SamObjectTableAttempt { result_name: String },
    ObjectTableAttempt { result_name: String },
    ModelSegmentationAttempt { result_name: String },
    ModelTrainingAttempt { model_id: String },
    PyramidLevelsAttempt,
}

impl OwnedArtifact {
    pub(super) fn display_name(&self) -> String {
        match self {
            Self::JobFile { relative_path } => format!("job:{relative_path}"),
            Self::JobDirectory { relative_path } => format!("job-directory:{relative_path}"),
            Self::SeparateDatasetAttempt { configured_root_id } => {
                format!("separate-dataset:{configured_root_id}")
            }
            Self::SamLabelAttempt { result_name } => format!("label:{result_name}"),
            Self::SamObjectTableAttempt { result_name } => format!("table:{result_name}"),
            Self::ObjectTableAttempt { result_name } => format!("table:{result_name}"),
            Self::ModelSegmentationAttempt { result_name } => {
                format!("model-segmentation:{result_name}")
            }
            Self::ModelTrainingAttempt { model_id } => format!("trained-model:{model_id}"),
            Self::PyramidLevelsAttempt => "pyramid-levels".into(),
        }
    }
}

pub(super) fn lifecycle_state_name(state: JobLifecycleState) -> &'static str {
    match state {
        JobLifecycleState::Accepted => "accepted",
        JobLifecycleState::Starting => "starting",
        JobLifecycleState::Running => "running",
        JobLifecycleState::Paused => "paused",
        JobLifecycleState::AwaitingReview => "awaiting review",
        JobLifecycleState::Cancelling => "cancelling",
        JobLifecycleState::Cleaning => "cleaning",
        JobLifecycleState::CleanupFailed => "cleanup failed",
        JobLifecycleState::Cancelled => "cancelled",
        JobLifecycleState::Succeeded => "succeeded",
        JobLifecycleState::Failed => "failed",
        JobLifecycleState::Lost => "lost",
    }
}
