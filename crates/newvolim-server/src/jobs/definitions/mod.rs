use std::ffi::OsString;

use newvolim_protocol::{
    BuiltinJobDefinition, ChannelRequirement, CountRange, DatasetCardinality, DatasetCompatibility,
    DatasetKind, DatasetRequirements, DatasetRoleContract, InputRole, JobArtifact, JobBatchMode,
    JobDefinition as TypedJobDefinition, JobDefinitionSummary, JobInputContract, JobManifest,
    JobOutputConflictPolicy, JobOutputContract, JobOutputTarget, JobResources, OutputTopology,
    PublicationMode, RoleSpec, TrainSamDecoderJobPayload,
};
use serde_json::Value;

pub(crate) mod catalog;
pub(crate) mod model;
pub(crate) mod registry;
pub(crate) mod resolution;

use crate::jobs::repository::{
    artifact_identity,
    artifact_ownership::common_owned_artifacts,
    domain::{OwnedArtifact, OwnedArtifactInventory, ResolvedJobInput},
};
use model::{
    ArtifactCallback, ContractCallback, DefinitionRuntime, EmbeddedExecution, EnvironmentCallback,
    ExternalExecution, JobDefinitionDescriptor, JobExecutionClass, JobResolutionCallbacks,
    LaunchValidationCallback, ModelArtifactCallback, PayloadBindingHints, PayloadBindingsCallback,
    ResolvePayloadCallback, ResultDecoderCallback, ValidationCallback,
};
use registry::{DefinitionRegistry, RegisteredDefinition};

const TRAIN_SAM_DECODER_DEFINITION: &str = BuiltinJobDefinition::TrainSamDecoder.id();
#[cfg(test)]
pub const CONVERT_OMEZARR_DEFINITION: &str = BuiltinJobDefinition::ConvertOmeZarr.id();
#[cfg(test)]
pub const BEAD_LAYER_DEFINITION: &str = BuiltinJobDefinition::BeadLayerDistance.id();

impl JobDefinitionDescriptor {
    #[cfg(test)]
    pub fn for_kind(kind: BuiltinJobDefinition) -> Self {
        DEFINITION_REGISTRY
            .entry_for_kind(kind)
            .expect("every built-in job definition is registered")
            .descriptor
    }
}

fn no_payload_bindings(_payload: &Value) -> Result<PayloadBindingHints, String> {
    Ok(PayloadBindingHints::default())
}

#[cfg(any(
    feature = "job-measure",
    feature = "job-sam",
    feature = "job-cellpose",
    feature = "job-stardist"
))]
mod measurement;
#[cfg(any(
    feature = "job-measure",
    feature = "job-sam",
    feature = "job-cellpose",
    feature = "job-stardist"
))]
use measurement::decode_labels;

#[cfg(feature = "job-sam")]
mod sam_training;

#[cfg(any(feature = "job-cellpose", feature = "job-stardist"))]
mod model_segmentation;

#[cfg(any(feature = "job-bead", feature = "job-registration"))]
mod bead_registration;

#[cfg(feature = "job-inspect")]
mod inspect;

#[cfg(any(
    feature = "job-collection",
    feature = "job-movie",
    feature = "job-pyramid"
))]
mod collection_movie_pyramid;

#[cfg(feature = "job-convert")]
mod conversion;

#[cfg(feature = "job-search")]
mod search;

fn no_definition_environment(
    _runtime: &DefinitionRuntime<'_>,
    _manifest: &JobManifest,
    _input: &ResolvedJobInput,
    _environment: &mut Vec<(OsString, OsString)>,
) -> Result<(), String> {
    Ok(())
}

fn identity_resolve_payload(
    payload: Value,
    _datasets: &[DatasetCompatibility],
) -> Result<Value, String> {
    Ok(payload)
}

fn default_launch_validation(id: &str, value: Value) -> Result<Value, String> {
    (DEFINITION_REGISTRY.entry(id)?.validate)(value)
}

fn contracts_registered<D: TypedJobDefinition>(
    descriptor: JobDefinitionDescriptor,
) -> Result<(JobInputContract, JobOutputContract, JobBatchMode), String> {
    debug_assert_eq!(descriptor.kind, D::KIND);
    let cardinality = DatasetCardinality::MapEach {
        selection: CountRange {
            minimum: 1,
            maximum: None,
        },
    };
    let input = dataset_input_contract(cardinality, false, false);
    contract_result(
        descriptor,
        input,
        OutputTopology::DerivedOverlayPerInput {
            suggested_suffix: "-analysis".into(),
        },
        PublicationMode::InPlace,
        JobBatchMode::MapEach,
    )
}

fn dataset_input_contract(
    cardinality: DatasetCardinality,
    writable: bool,
    ordered: bool,
) -> JobInputContract {
    JobInputContract::Datasets {
        cardinality,
        requirements: DatasetRequirements {
            allowed_kinds: [DatasetKind::Image, DatasetKind::ImageGroup]
                .into_iter()
                .collect(),
            required_axes: Default::default(),
            forbidden_axes: Default::default(),
            channel_requirement: ChannelRequirement::Any,
            required_features: Vec::new(),
            writable_source: writable,
        },
        roles: if ordered {
            DatasetRoleContract::Ordered {
                first: RoleSpec {
                    role: InputRole("fixed".into()),
                    display_name: "Fixed image".into(),
                },
                remaining: RoleSpec {
                    role: InputRole("moving".into()),
                    display_name: "Moving images".into(),
                },
            }
        } else {
            DatasetRoleContract::Homogeneous {
                role: InputRole("source".into()),
            }
        },
    }
}

fn contract_result(
    descriptor: JobDefinitionDescriptor,
    input: JobInputContract,
    topology: OutputTopology,
    publication: PublicationMode,
    mode: JobBatchMode,
) -> Result<(JobInputContract, JobOutputContract, JobBatchMode), String> {
    Ok((
        input,
        JobOutputContract {
            topology,
            publication,
            allowed_conflicts: vec![
                JobOutputConflictPolicy::Fail,
                JobOutputConflictPolicy::Replace,
            ],
            default_conflict: JobOutputConflictPolicy::Fail,
            cleanup: descriptor.mutation.cleanup,
        },
        mode,
    ))
}

fn artifacts_registered<D: TypedJobDefinition>(
    manifest: &JobManifest,
) -> Result<OwnedArtifactInventory, String> {
    common_owned_artifacts(manifest)
}

fn push_owned(
    manifest: &JobManifest,
    extra: Vec<OwnedArtifact>,
) -> Result<OwnedArtifactInventory, String> {
    let mut inventory = common_owned_artifacts(manifest)?;
    if !matches!(manifest.output, JobOutputTarget::SeparateDataset { .. }) {
        inventory.artifacts.extend(extra);
    }
    Ok(inventory)
}

fn no_model_artifacts(
    _runtime: &DefinitionRuntime<'_>,
    _payload: &Value,
) -> Result<(Option<JobArtifact>, Option<JobArtifact>), String> {
    Ok((None, None))
}

/// Server behavior owned by one typed protocol definition. Adding a built-in job requires one
/// implementation of this trait; registry construction never selects behavior by job kind.
pub(crate) trait ServerJobDefinition: TypedJobDefinition + Sized {
    const DESCRIPTOR: JobDefinitionDescriptor;
    /// Execute the already type-checked durable payload in the external worker. The erased
    /// catalogue callback is always generated from this method and `Self::Payload`, so a
    /// definition cannot be paired with another definition's decoder or implementation.
    fn execute_external(
        context: &crate::jobs::execution_contract::RunnerContext<'_>,
        payload: Self::Payload,
    ) -> Result<(), String>;
    const VALIDATE: ValidationCallback;
    const VALIDATE_LAUNCH: LaunchValidationCallback = default_launch_validation;
    const CONTRACTS: ContractCallback = contracts_registered::<Self>;
    const ARTIFACTS: ArtifactCallback = artifacts_registered::<Self>;
    const DECODE_RESULT: ResultDecoderCallback;
    const ENVIRONMENT: EnvironmentCallback = no_definition_environment;
    const EXECUTE_EMBEDDED: Option<EmbeddedExecution> = None;
    const CATALOG_ADVERTISED: bool = true;
    const RESOLVE_PAYLOAD: ResolvePayloadCallback = identity_resolve_payload;
    const RESOLUTION: JobResolutionCallbacks = resolution::STANDARD_RESOLUTION;
    const MODEL_ARTIFACTS: ModelArtifactCallback = no_model_artifacts;
    const PAYLOAD_BINDINGS: PayloadBindingsCallback = no_payload_bindings;
}

macro_rules! descriptor {
    ($kind:ident, $version:expr, $name:expr, $description:expr, $pause:expr,
     $execution:ident, $availability:ident, $resources:ident, $implementation:ident,
     $namespaces:expr, $pins:expr, $publishes:expr, $separate:expr, $suffix:expr,
     $staging:ident, $preview:ident, $retry:expr, $owns_artifacts:expr) => {
        JobDefinitionDescriptor {
            kind: BuiltinJobDefinition::$kind,
            version: $version,
            name: $name,
            description: $description,
            supports_pause: $pause,
            execution: JobExecutionClass::$execution,
            availability: JobAvailability::$availability,
            resources: JobResourcePolicy::$resources,
            implementation: JobImplementationPolicy::$implementation,
            mutation: MutationContract::new($namespaces, PublicationMode::AtomicRename),
            retry_policy: JobRetryPolicy::TerminalFailure,
            pins_catalog_input: $pins,
            publishes_viewer_output: $publishes,
            allows_separate_output: $separate,
            separate_output_suffix: $suffix,
            separate_output_staging: SeparateOutputStaging::$staging,
            preview: JobPreviewPolicy::$preview,
            retry_definition: $retry,
            owns_artifacts_directory: $owns_artifacts,
        }
    };
}

// Definition modules share the descriptor constructor through an explicit parent import.
// Re-exporting the macro keeps the declarative descriptor syntax owned by this catalogue module
// while allowing each concrete definition to live beside its execution/validation callbacks.
pub(crate) use descriptor;

pub(crate) const fn external_execution<D: ServerJobDefinition>() -> Option<ExternalExecution> {
    match D::DESCRIPTOR.execution {
        JobExecutionClass::Embedded => None,
        JobExecutionClass::Batch => Some(execute_definition::<D>),
    }
}

/// Worker-binary compatibility boundary. Selection is owned by the installed definition registry;
/// the store composition module exposes it only to the standalone runner entry point.
pub(crate) fn external_execution_for(id: &str) -> Result<Option<ExternalExecution>, String> {
    DEFINITION_REGISTRY.external_execution(id)
}

fn execute_definition<D: ServerJobDefinition>(
    context: &crate::jobs::execution_contract::RunnerContext<'_>,
) -> Result<(), String> {
    let payload: D::Payload = serde_json::from_value(context.manifest.payload.clone())
        .map_err(|error| format!("stored {} payload is invalid: {error}", D::KIND.id()))?;
    D::execute_external(context, payload)
}

fn typed_definition<D: TypedJobDefinition>(
    descriptor: JobDefinitionDescriptor,
    profile: JobResources,
    artifact: Option<JobArtifact>,
) -> JobDefinitionSummary {
    debug_assert_eq!(D::KIND, descriptor.kind);
    debug_assert_eq!(D::VERSION, descriptor.version);
    JobDefinitionSummary {
        id: D::KIND.id().into(),
        version: D::VERSION,
        name: descriptor.name.into(),
        description: descriptor.description.into(),
        payload_schema: artifact_identity::payload_schema::<D::Payload>(),
        profile,
        supports_pause: descriptor.supports_pause,
        artifact,
    }
}

const fn registered<D: ServerJobDefinition>() -> RegisteredDefinition {
    RegisteredDefinition {
        descriptor: D::DESCRIPTOR,
        summary: typed_definition::<D>,
        validate: D::VALIDATE,
        validate_launch: D::VALIDATE_LAUNCH,
        contracts: D::CONTRACTS,
        artifacts: D::ARTIFACTS,
        decode_result: D::DECODE_RESULT,
        environment: D::ENVIRONMENT,
        execute_embedded: D::EXECUTE_EMBEDDED,
        execute_external: external_execution::<D>(),
        catalog_advertised: D::CATALOG_ADVERTISED,
        resolve_payload: D::RESOLVE_PAYLOAD,
        resolution: D::RESOLUTION,
        model_artifacts: D::MODEL_ARTIFACTS,
        payload_bindings: D::PAYLOAD_BINDINGS,
    }
}

macro_rules! registered_definitions {
    ($( $(#[$attribute:meta])* $definition:ty),* $(,)?) => {
        &[$($(#[$attribute])* registered::<$definition>()),*]
    };
}

static REGISTERED_DEFINITIONS: &[RegisteredDefinition] =
    crate::jobs::definitions::catalog::for_each_job_definition!(registered_definitions);

pub(crate) static DEFINITION_REGISTRY: DefinitionRegistry = DefinitionRegistry {
    entries: REGISTERED_DEFINITIONS,
};

pub(crate) fn validate_definition_registry() -> Result<(), String> {
    DEFINITION_REGISTRY.validate()?;
    let mut installed = 0_usize;
    for descriptor in DEFINITION_REGISTRY.descriptors() {
        installed += 1;
        let id = descriptor.kind.id();
        let catalog = catalog::definition(id)?;
        if catalog.version != descriptor.version {
            return Err(format!(
                "worker/server dispatch mismatch for job plugin {id}@{}",
                descriptor.version
            ));
        }
    }
    if installed != catalog::JOB_DEFINITION_CATALOG.len() {
        return Err("installed job plugin registry and worker catalogue differ".into());
    }
    Ok(())
}

#[cfg(test)]
mod registry_integration_tests {
    use super::*;

    #[test]
    fn scientific_resolution_is_selected_by_registered_definitions() {
        validate_definition_registry().unwrap();
        for entry in DEFINITION_REGISTRY.entries {
            let installed = DEFINITION_REGISTRY
                .resolution(entry.descriptor.kind.id())
                .unwrap();
            assert_eq!(
                installed.hydrate as usize,
                entry.resolution.hydrate as usize
            );
            assert_eq!(
                installed.primary as usize,
                entry.resolution.primary as usize
            );
            assert_eq!(
                installed.additional as usize,
                entry.resolution.additional as usize
            );
        }
    }

    #[cfg(feature = "job-registration")]
    #[test]
    fn registration_definition_preserves_every_ordered_batch_input() {
        use newvolim_protocol::{DatasetId, DatasetInputRef, InputRole};

        let selected = ["fixed", "moving-a", "moving-b"]
            .into_iter()
            .enumerate()
            .map(|(ordinal, id)| DatasetInputRef {
                dataset_id: DatasetId(id.into()),
                expected_version: None,
                role: InputRole(if ordinal == 0 { "fixed" } else { "moving" }.into()),
                ordinal: ordinal as u32,
            })
            .collect::<Vec<_>>();
        let callback = DEFINITION_REGISTRY
            .reduce_batch_callback(BuiltinJobDefinition::RegisterMerge.id())
            .unwrap()
            .unwrap();
        let (primary, payload) = callback(serde_json::json!({}), &selected).unwrap();
        assert_eq!(primary.dataset_id.0, "fixed");
        assert_eq!(
            payload["movingDatasets"],
            serde_json::json!(["moving-a", "moving-b"])
        );
    }
}

fn canonical_payload<D: TypedJobDefinition>(value: Value) -> Result<Value, String> {
    let payload = decode_job_payload::<D>(D::KIND.id(), value)?;
    serde_json::to_value(payload).map_err(|error| error.to_string())
}

fn decode_job_payload<D: TypedJobDefinition>(
    definition: &str,
    value: Value,
) -> Result<D::Payload, String> {
    debug_assert_eq!(definition, D::KIND.id());
    serde_json::from_value(value).map_err(|error| format!("invalid {definition} payload: {error}"))
}

fn validate_training_payload<D>(definition: &str, value: Value) -> Result<Value, String>
where
    D: TypedJobDefinition<Payload = TrainSamDecoderJobPayload>,
{
    let payload = decode_job_payload::<D>(definition, value)?;
    let snapshot = payload
        .snapshot
        .as_ref()
        .ok_or("training payload was not hydrated from the server snapshot store")?;
    let safe_component = |value: &str| {
        !value.trim().is_empty()
            && !value.starts_with('.')
            && !value.contains('/')
            && !value.contains('\\')
    };
    if payload.snapshot_id != snapshot.snapshot_id
        || snapshot.schema_version < 3
        || !safe_component(&payload.output_model_id)
        || payload.output_display_name.trim().is_empty()
        || payload.base_model_revision_id.trim().is_empty()
        || !matches!(
            (
                payload.base_model_family.as_deref(),
                payload.base_runtime_id.as_deref()
            ),
            (Some("sam2.1-hiera"), Some("blockflow-sam2-rs-v1"))
                | (Some("sam2.1-hiera-small"), Some("blockflow-sam2-rs-v1"))
                | (Some("sam2.1-hiera-base-plus"), Some("blockflow-sam2-rs-v1"))
                | (Some("sam2.1-hiera-large"), Some("blockflow-sam2-rs-v1"))
                | (Some("sam1-vit"), Some("blockflow-sam1-candle-v1"))
        )
        || payload.epochs == 0
        || payload.epochs > 10_000
        || !payload.learning_rate.is_finite()
        || payload.learning_rate <= 0.0
        || !payload.weight_decay.is_finite()
        || payload.weight_decay < 0.0
        || snapshot.samples.is_empty()
        || snapshot.samples.iter().any(|sample| {
            sample.final_mask.is_none()
                || sample.prompts.is_none()
                || sample.image_rgb_sha256.is_none()
                || sample.class_name.trim().is_empty()
        })
    {
        return Err(format!(
            "invalid {definition} snapshot, model identity, or hyperparameters"
        ));
    }
    snapshot.label_schema.validate()?;
    serde_json::to_value(payload).map_err(|error| error.to_string())
}

fn validate_model_payload(
    definition: &str,
    result_name: &str,
    halo: u32,
    blocks: &[u32],
) -> Result<(), String> {
    let name = result_name.trim();
    if name.is_empty()
        || name.starts_with('.')
        || name.contains('/')
        || name.contains('\\')
        || blocks.is_empty()
        || blocks
            .iter()
            .any(|side| *side < 64 || *side <= halo.saturating_mul(2))
    {
        return Err(format!(
            "invalid {definition} result name, halo, or block sizes"
        ));
    }
    Ok(())
}
