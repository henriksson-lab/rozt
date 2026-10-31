//! Versioned contracts for capability-aware job launch, batching, and output publication.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{DatasetId, JobOutputConflictPolicy};

macro_rules! string_id {
    ($name:ident) => {
        #[derive(
            Clone, Debug, Deserialize, Eq, Hash, JsonSchema, Ord, PartialEq, PartialOrd, Serialize,
        )]
        #[serde(transparent)]
        pub struct $name(pub String);

        impl From<String> for $name {
            fn from(value: String) -> Self {
                Self(value)
            }
        }

        impl From<&str> for $name {
            fn from(value: &str) -> Self {
                Self(value.to_owned())
            }
        }
    };
}

string_id!(JobDefinitionId);
string_id!(JobLaunchDraftId);
string_id!(JobBatchId);
string_id!(JobId);
string_id!(UploadId);
string_id!(InputRole);
string_id!(AxisName);
string_id!(OutputRootId);

#[derive(
    Clone, Copy, Debug, Deserialize, Eq, Hash, JsonSchema, Ord, PartialEq, PartialOrd, Serialize,
)]
#[serde(transparent)]
pub struct JobDefinitionVersion(pub u32);

#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    Deserialize,
    Eq,
    Hash,
    JsonSchema,
    Ord,
    PartialEq,
    PartialOrd,
    Serialize,
)]
#[serde(transparent)]
/// Opaque monotonic publication version for a catalog dataset.
pub struct DatasetVersion(pub u64);

impl std::fmt::Display for DatasetVersion {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(formatter)
    }
}

/// A publication version captured for durable execution. Unlike the legacy request boundary this
/// can never represent the historical "resolve current version" sentinel `0`.
#[derive(Clone, Copy, Debug, Eq, Hash, JsonSchema, Ord, PartialEq, PartialOrd)]
pub struct PinnedDatasetVersion(NonZeroU64);

impl PinnedDatasetVersion {
    pub const fn new(value: NonZeroU64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

impl TryFrom<DatasetVersion> for PinnedDatasetVersion {
    type Error = &'static str;

    fn try_from(value: DatasetVersion) -> Result<Self, Self::Error> {
        NonZeroU64::new(value.0)
            .map(Self)
            .ok_or("dataset publication version must be nonzero")
    }
}

impl From<PinnedDatasetVersion> for DatasetVersion {
    fn from(value: PinnedDatasetVersion) -> Self {
        Self(value.get())
    }
}

impl Serialize for PinnedDatasetVersion {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u64(self.get())
    }
}

impl<'de> Deserialize<'de> for PinnedDatasetVersion {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = u64::deserialize(deserializer)?;
        NonZeroU64::new(value)
            .map(Self)
            .ok_or_else(|| serde::de::Error::custom("pinned dataset version must be nonzero"))
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CountRange {
    pub minimum: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maximum: Option<u32>,
}

impl CountRange {
    pub fn contains(self, count: usize) -> bool {
        let Ok(count) = u32::try_from(count) else {
            return false;
        };
        count >= self.minimum && self.maximum.is_none_or(|maximum| count <= maximum)
    }

    pub fn is_valid(self) -> bool {
        self.maximum.is_none_or(|maximum| maximum >= self.minimum)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(
    tag = "mode",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum DatasetCardinality {
    MapEach { selection: CountRange },
    Reduce { inputs: CountRange },
    CoupledMap { inputs: CountRange },
}

impl DatasetCardinality {
    pub fn count_range(&self) -> CountRange {
        match self {
            Self::MapEach { selection } => *selection,
            Self::Reduce { inputs } | Self::CoupledMap { inputs } => *inputs,
        }
    }
}

#[derive(
    Clone, Copy, Debug, Deserialize, Eq, JsonSchema, Ord, PartialEq, PartialOrd, Serialize,
)]
#[serde(rename_all = "camelCase")]
pub enum DatasetKind {
    Image,
    ImageGroup,
    Overlay,
    PlateField,
    Collection,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum ChannelRequirement {
    Any,
    AtLeast {
        count: u32,
    },
    Named {
        names: Vec<String>,
        #[serde(default)]
        allow_aliases: bool,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum FeatureRequirement {
    Label { name: Option<String> },
    ObjectTable { name: Option<String> },
    MeasurementTable { name: Option<String> },
    Tracking { name: Option<String> },
    AnnotationLayer { name: Option<String> },
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetRequirements {
    pub allowed_kinds: BTreeSet<DatasetKind>,
    #[serde(default)]
    pub required_axes: BTreeSet<AxisName>,
    #[serde(default)]
    pub forbidden_axes: BTreeSet<AxisName>,
    pub channel_requirement: ChannelRequirement,
    #[serde(default)]
    pub required_features: Vec<FeatureRequirement>,
    #[serde(default)]
    pub writable_source: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RoleSpec {
    pub role: InputRole,
    pub display_name: String,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum DatasetRoleContract {
    Homogeneous {
        role: InputRole,
    },
    Ordered {
        first: RoleSpec,
        remaining: RoleSpec,
    },
    Named {
        roles: Vec<RoleSpec>,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum JobInputContract {
    None,
    Datasets {
        cardinality: DatasetCardinality,
        requirements: DatasetRequirements,
        roles: DatasetRoleContract,
    },
    Uploads {
        cardinality: CountRange,
        #[serde(default)]
        accepted_media_types: Vec<String>,
        #[serde(default)]
        accepted_suffixes: Vec<String>,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetInputRef {
    pub dataset_id: DatasetId,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_legacy_optional_dataset_version"
    )]
    pub expected_version: Option<DatasetVersion>,
    pub role: InputRole,
    pub ordinal: u32,
}

fn deserialize_legacy_optional_dataset_version<'de, D>(
    deserializer: D,
) -> Result<Option<DatasetVersion>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<DatasetVersion>::deserialize(deserializer)?.filter(|version| version.0 != 0))
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UploadInputRef {
    pub upload_id: UploadId,
    pub expected_version: u64,
    pub file_name: String,
    pub ordinal: u32,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum JobInputSelection {
    None,
    Datasets { datasets: Vec<DatasetInputRef> },
    Uploads { uploads: Vec<UploadInputRef> },
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(
    tag = "code",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum CompatibilityIssue {
    MissingAxis {
        axis: AxisName,
    },
    UnsupportedAxis {
        axis: AxisName,
    },
    MissingNamedChannel {
        name: String,
    },
    AmbiguousChannel {
        requested: String,
        candidates: Vec<String>,
    },
    MissingFeature {
        feature: String,
    },
    IncompatibleGroup {
        message: String,
    },
    VersionChanged {
        expected: DatasetVersion,
        current: DatasetVersion,
    },
    AccessDenied,
    OutputUnavailable {
        message: String,
    },
}

#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResolvedDatasetBindings {
    #[serde(default)]
    pub channels: BTreeMap<String, u32>,
    #[serde(default)]
    pub features: BTreeMap<String, String>,
    #[serde(default)]
    pub axes: BTreeMap<AxisName, u32>,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetCompatibility {
    pub dataset_id: DatasetId,
    pub version: DatasetVersion,
    pub eligible: bool,
    #[serde(default)]
    pub issues: Vec<CompatibilityIssue>,
    pub resolved: ResolvedDatasetBindings,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobCompatibilityRequest {
    pub definition_id: JobDefinitionId,
    pub definition_version: JobDefinitionVersion,
    pub inputs: JobInputSelection,
    #[serde(default)]
    pub payload: serde_json::Value,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobCompatibilityResult {
    pub definition_id: JobDefinitionId,
    pub definition_version: JobDefinitionVersion,
    pub compatible: bool,
    #[serde(default)]
    pub datasets: Vec<DatasetCompatibility>,
    #[serde(default)]
    pub group_issues: Vec<CompatibilityIssue>,
    /// Digest of the definition/version, canonical payload, pinned input publications and the
    /// resolved semantic bindings above. Admission either consumes this value from a launch
    /// draft or recomputes the same evaluator result.
    #[serde(default)]
    pub compatibility_token: String,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum OutputTopology {
    None,
    DerivedOverlayPerInput { suggested_suffix: String },
    MutateInput { namespaces: Vec<String> },
    SeparateDatasetPerInput { suggested_suffix: String },
    AggregateDataset,
    Collection,
    ArtifactBundle,
    CoupledOutputsPerInput { suggested_suffix: String },
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PublicationMode {
    None,
    AtomicRename,
    InPlace,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CleanupContract {
    ScratchOnly,
    UnpublishedOwnedOutputs,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobOutputContract {
    pub topology: OutputTopology,
    pub publication: PublicationMode,
    pub allowed_conflicts: Vec<JobOutputConflictPolicy>,
    pub default_conflict: JobOutputConflictPolicy,
    pub cleanup: CleanupContract,
}

/// Definition-owned launch behavior exposed to catalog and Jobs-page clients. Parameter schemas
/// remain on the existing definition summary until the typed registry replaces it.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobDefinitionContractSummary {
    pub id: JobDefinitionId,
    pub version: JobDefinitionVersion,
    pub name: String,
    pub description: String,
    pub input: JobInputContract,
    pub output: JobOutputContract,
    #[serde(default)]
    pub catalog_advertised: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CompatibleJobDefinition {
    pub definition: JobDefinitionContractSummary,
    pub compatible: bool,
    #[serde(default)]
    pub issues: Vec<CompatibilityIssue>,
    /// Number of durable child jobs accepting this selection would create.
    pub child_job_count: u32,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CompatibleJobDefinitionsRequest {
    pub inputs: JobInputSelection,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CompatibleJobDefinitions {
    pub definitions: Vec<CompatibleJobDefinition>,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum RequestedOutputPlacement {
    DefinitionDefault,
    ConfiguredRoot {
        root_id: OutputRootId,
        relative_name_template: String,
        conflict_policy: JobOutputConflictPolicy,
    },
    InputDataset {
        namespace: String,
        conflict_policy: JobOutputConflictPolicy,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum JobLaunchSource {
    CatalogSelection,
    JobsPage,
    Upload,
    Retry { job_id: JobId },
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateJobLaunchDraftRequest {
    pub definition_id: JobDefinitionId,
    pub definition_version: JobDefinitionVersion,
    pub inputs: JobInputSelection,
    pub source: JobLaunchSource,
    #[serde(default)]
    pub payload: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<RequestedOutputPlacement>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PatchJobLaunchDraftRequest {
    pub expected_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inputs: Option<JobInputSelection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<RequestedOutputPlacement>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobLaunchDraft {
    pub id: JobLaunchDraftId,
    pub revision: u64,
    pub definition_id: JobDefinitionId,
    pub definition_version: JobDefinitionVersion,
    pub inputs: JobInputSelection,
    pub source: JobLaunchSource,
    pub payload: serde_json::Value,
    pub output: Option<RequestedOutputPlacement>,
    pub compatibility: JobCompatibilityResult,
    pub created_at_ms: u64,
    pub expires_at_ms: u64,
    pub submitted_batch_id: Option<JobBatchId>,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RequestedJobResources {
    pub profile_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maximum_memory_per_node: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobBatchSubmission {
    pub definition_id: JobDefinitionId,
    pub definition_version: JobDefinitionVersion,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_draft_id: Option<JobLaunchDraftId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_draft_revision: Option<u64>,
    pub inputs: JobInputSelection,
    #[serde(default)]
    pub payload: serde_json::Value,
    pub output: RequestedOutputPlacement,
    pub resources: RequestedJobResources,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum JobBatchMode {
    MapEach,
    Reduce,
    CoupledMap,
    Single,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobBatchChild {
    pub job_id: JobId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_dataset_id: Option<DatasetId>,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobBatchSubmissionResult {
    pub batch_id: JobBatchId,
    pub mode: JobBatchMode,
    pub jobs: Vec<JobBatchChild>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum JobBatchState {
    Accepted,
    Running,
    Succeeded,
    PartialFailure,
    Failed,
    Cancelling,
    Cancelled,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobBatchSummary {
    pub batch_id: JobBatchId,
    pub definition_id: JobDefinitionId,
    pub definition_version: JobDefinitionVersion,
    pub mode: JobBatchMode,
    pub state: JobBatchState,
    pub total: u32,
    pub queued: u32,
    pub running: u32,
    pub succeeded: u32,
    pub failed: u32,
    pub cancelled: u32,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn selected_dataset() -> DatasetInputRef {
        DatasetInputRef {
            dataset_id: DatasetId("cells".into()),
            expected_version: Some(DatasetVersion(7)),
            role: InputRole("source".into()),
            ordinal: 0,
        }
    }

    #[test]
    fn pinned_dataset_versions_reject_the_legacy_zero_sentinel() {
        assert!(serde_json::from_value::<PinnedDatasetVersion>(json!(0)).is_err());
        let pinned = serde_json::from_value::<PinnedDatasetVersion>(json!(7)).unwrap();
        assert_eq!(pinned.get(), 7);
        assert_eq!(serde_json::to_value(pinned).unwrap(), json!(7));
    }

    #[test]
    fn legacy_zero_input_version_decodes_only_at_the_launch_boundary() {
        let input: DatasetInputRef = serde_json::from_value(json!({
            "datasetId":"cells", "expectedVersion":0, "role":"source", "ordinal":0
        }))
        .unwrap();
        assert_eq!(input.expected_version, None);
        assert!(serde_json::to_value(input)
            .unwrap()
            .get("expectedVersion")
            .is_none());
    }

    #[test]
    fn launch_draft_contract_is_strict_camel_case() {
        let request = CreateJobLaunchDraftRequest {
            definition_id: "analysis.bead-layer-distance".into(),
            definition_version: JobDefinitionVersion(2),
            inputs: JobInputSelection::Datasets {
                datasets: vec![selected_dataset()],
            },
            source: JobLaunchSource::CatalogSelection,
            payload: json!({"distanceCapUm": 600.0}),
            output: None,
        };
        let wire = serde_json::to_value(&request).unwrap();
        assert_eq!(wire["definitionVersion"], 2);
        assert_eq!(wire["inputs"]["kind"], "datasets");
        assert_eq!(wire["inputs"]["datasets"][0]["expectedVersion"], 7);
        assert!(wire.get("definition_version").is_none());
        assert_eq!(
            serde_json::from_value::<CreateJobLaunchDraftRequest>(wire).unwrap(),
            request
        );
    }

    #[test]
    fn nested_unknown_fields_are_rejected() {
        let wire = json!({
            "definitionId": "analysis.bead-layer-distance",
            "definitionVersion": 2,
            "inputs": {
                "kind": "datasets",
                "datasets": [{
                    "datasetId": "cells",
                    "expectedVersion": 7,
                    "role": "source",
                    "ordinal": 0,
                    "toggledOnly": true
                }]
            },
            "source": {"kind": "catalogSelection"},
            "payload": {}
        });
        assert!(serde_json::from_value::<CreateJobLaunchDraftRequest>(wire).is_err());
    }

    #[test]
    fn cardinality_boundaries_are_explicit() {
        let range = CountRange {
            minimum: 2,
            maximum: Some(4),
        };
        assert!(range.is_valid());
        assert!(!range.contains(1));
        assert!(range.contains(2));
        assert!(range.contains(4));
        assert!(!range.contains(5));
        assert!(!CountRange {
            minimum: 2,
            maximum: Some(1)
        }
        .is_valid());
    }

    #[test]
    fn output_contract_schema_keeps_definition_owned_topology() {
        let contract = JobOutputContract {
            topology: OutputTopology::DerivedOverlayPerInput {
                suggested_suffix: ".bead-layer-distance.ome.zarr".into(),
            },
            publication: PublicationMode::AtomicRename,
            allowed_conflicts: vec![JobOutputConflictPolicy::Fail],
            default_conflict: JobOutputConflictPolicy::Fail,
            cleanup: CleanupContract::UnpublishedOwnedOutputs,
        };
        let wire = serde_json::to_value(contract).unwrap();
        assert_eq!(wire["topology"]["kind"], "derivedOverlayPerInput");
        assert_eq!(
            wire["topology"]["suggestedSuffix"],
            ".bead-layer-distance.ome.zarr"
        );
        assert!(wire["topology"].get("suggested_suffix").is_none());
        assert_eq!(wire["publication"], "atomicRename");
    }
}
