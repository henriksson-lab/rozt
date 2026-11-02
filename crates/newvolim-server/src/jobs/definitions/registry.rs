use std::{collections::HashSet, ffi::OsString};

use newvolim_protocol::{
    BuiltinJobDefinition, DatasetCompatibility, JobArtifact, JobBatchMode, JobDefinitionSummary,
    JobDefinitionVersion, JobInputContract, JobManifest, JobOutputContract, JobResources,
    JobResultDocument,
};
use serde_json::Value;

use super::model::{
    ArtifactCallback, ContractCallback, DefinitionRuntime, EmbeddedExecution, EnvironmentCallback,
    ExternalExecution, JobDefinitionDescriptor, JobExecutionClass, JobResolutionCallbacks,
    LaunchValidationCallback, ModelArtifactCallback, PayloadBindingHints, PayloadBindingsCallback,
    ResolvePayloadCallback, ResultDecoderCallback, ValidationCallback,
};
use crate::jobs::repository::domain::{OwnedArtifactInventory, ResolvedJobInput};

#[derive(Clone, Copy, Debug)]
pub(crate) struct RegisteredDefinition {
    pub(crate) descriptor: JobDefinitionDescriptor,
    pub(crate) summary:
        fn(JobDefinitionDescriptor, JobResources, Option<JobArtifact>) -> JobDefinitionSummary,
    pub(crate) validate: ValidationCallback,
    pub(crate) validate_launch: LaunchValidationCallback,
    pub(crate) contracts: ContractCallback,
    pub(crate) artifacts: ArtifactCallback,
    pub(crate) decode_result: ResultDecoderCallback,
    pub(crate) environment: EnvironmentCallback,
    pub(crate) execute_embedded: Option<EmbeddedExecution>,
    pub(crate) execute_external: Option<ExternalExecution>,
    pub(crate) catalog_advertised: bool,
    pub(crate) resolve_payload: ResolvePayloadCallback,
    pub(crate) resolution: JobResolutionCallbacks,
    pub(crate) model_artifacts: ModelArtifactCallback,
    pub(crate) payload_bindings: PayloadBindingsCallback,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UnavailableJobPlugin {
    pub persisted_id: String,
    pub persisted_version: u32,
}

pub enum JobPluginResolution {
    Installed(JobDefinitionDescriptor),
    Unavailable(UnavailableJobPlugin),
}

#[derive(Clone, Copy, Debug)]
pub struct DefinitionRegistry {
    pub(crate) entries: &'static [RegisteredDefinition],
}

impl DefinitionRegistry {
    pub fn validate(self) -> Result<(), String> {
        let mut ids = HashSet::new();
        let mut identities = HashSet::new();
        for entry in self.entries {
            let descriptor = entry.descriptor;
            let id = descriptor.kind.id();
            if !ids.insert(id) || !identities.insert((id, descriptor.version)) {
                return Err(format!(
                    "duplicate installed job plugin identity {id}@{}",
                    descriptor.version
                ));
            }
            let embedded = entry.execute_embedded.is_some();
            let external = entry.execute_external.is_some();
            match descriptor.execution {
                JobExecutionClass::Embedded if embedded && !external => {}
                JobExecutionClass::Batch if !embedded && external => {}
                _ => {
                    return Err(format!(
                        "advertised/dispatch mismatch for job plugin {id}@{}",
                        descriptor.version
                    ));
                }
            }
        }
        Ok(())
    }

    pub fn resolve_persisted(self, id: &str, version: u32) -> JobPluginResolution {
        match self.entry(id) {
            Ok(entry) if entry.descriptor.version == version => {
                JobPluginResolution::Installed(entry.descriptor)
            }
            _ => JobPluginResolution::Unavailable(UnavailableJobPlugin {
                persisted_id: id.to_owned(),
                persisted_version: version,
            }),
        }
    }

    pub fn persisted_descriptor(
        self,
        id: &str,
        version: u32,
    ) -> Result<JobDefinitionDescriptor, String> {
        match self.resolve_persisted(id, version) {
            JobPluginResolution::Installed(descriptor) => Ok(descriptor),
            JobPluginResolution::Unavailable(identity) => Err(format!(
                "persisted job plugin {}@{} is unavailable on this server",
                identity.persisted_id, identity.persisted_version
            )),
        }
    }

    pub(crate) fn entry(self, id: &str) -> Result<&'static RegisteredDefinition, String> {
        self.entries
            .iter()
            .find(|entry| entry.descriptor.kind.id() == id)
            .ok_or_else(|| format!("unknown job definition {id}"))
    }

    pub(crate) fn entry_for_kind(
        self,
        kind: BuiltinJobDefinition,
    ) -> Result<&'static RegisteredDefinition, String> {
        self.entries
            .iter()
            .find(|entry| entry.descriptor.kind == kind)
            .ok_or_else(|| format!("unregistered job definition {}", kind.id()))
    }

    pub fn descriptor(self, id: &str) -> Result<JobDefinitionDescriptor, String> {
        Ok(self.entry(id)?.descriptor)
    }

    pub fn catalog_advertised(self, id: &str) -> Result<bool, String> {
        Ok(self.entry(id)?.catalog_advertised)
    }

    pub(crate) fn resolution(self, id: &str) -> Result<JobResolutionCallbacks, String> {
        Ok(self.entry(id)?.resolution)
    }

    pub(crate) fn reduce_batch_callback(
        self,
        id: &str,
    ) -> Result<Option<super::model::ReduceBatchCallback>, String> {
        Ok(self.entry(id)?.resolution.reduce_batch)
    }

    pub(crate) fn model_artifacts(
        self,
        runtime: &DefinitionRuntime<'_>,
        id: &str,
        payload: &Value,
    ) -> Result<(Option<JobArtifact>, Option<JobArtifact>), String> {
        (self.entry(id)?.model_artifacts)(runtime, payload)
    }

    pub fn payload_bindings(
        self,
        id: &str,
        payload: &Value,
    ) -> Result<PayloadBindingHints, String> {
        (self.entry(id)?.payload_bindings)(payload)
    }

    pub fn resolve_submission_payload(
        self,
        id: &str,
        payload: Value,
        datasets: &[DatasetCompatibility],
    ) -> Result<Value, String> {
        (self.entry(id)?.resolve_payload)(payload, datasets)
    }

    pub(crate) fn descriptors(self) -> impl Iterator<Item = JobDefinitionDescriptor> {
        self.entries.iter().map(|entry| entry.descriptor)
    }

    pub(crate) fn summary(
        self,
        descriptor: JobDefinitionDescriptor,
        profile: JobResources,
        artifact: Option<JobArtifact>,
    ) -> JobDefinitionSummary {
        let entry = self
            .entry_for_kind(descriptor.kind)
            .expect("descriptor came from definition registry");
        (entry.summary)(descriptor, profile, artifact)
    }

    pub fn validate_payload(
        self,
        id: &str,
        version: JobDefinitionVersion,
        value: Value,
    ) -> Result<Value, String> {
        let entry = self.entry(id)?;
        let descriptor = entry.descriptor;
        if descriptor.version != version.0 {
            return Err(format!(
                "job definition version changed from {} to {}",
                version.0, descriptor.version
            ));
        }
        (entry.validate)(value)
    }

    /// Validate the client-owned launch payload. Fields derived from selected inputs (for
    /// example registration channel indices) are resolved by compatibility/admission and are not
    /// required to be forged by the browser.
    pub fn validate_launch_payload(
        self,
        id: &str,
        version: JobDefinitionVersion,
        value: Value,
    ) -> Result<Value, String> {
        let descriptor = self.descriptor(id)?;
        if descriptor.version != version.0 {
            return Err(format!(
                "job definition version changed from {} to {}",
                version.0, descriptor.version
            ));
        }
        (self.entry(id)?.validate_launch)(id, value)
    }

    pub fn contracts(
        self,
        id: &str,
    ) -> Result<(JobInputContract, JobOutputContract, JobBatchMode), String> {
        let entry = self.entry(id)?;
        (entry.contracts)(entry.descriptor)
    }

    pub(crate) fn owned_artifacts(
        self,
        id: &str,
        manifest: &JobManifest,
    ) -> Result<OwnedArtifactInventory, String> {
        (self.entry(id)?.artifacts)(manifest)
    }

    pub(crate) fn decode_result(self, id: &str, value: Value) -> Result<JobResultDocument, String> {
        (self.entry(id)?.decode_result)(value)
    }

    pub(crate) fn append_environment(
        self,
        runtime: &DefinitionRuntime<'_>,
        manifest: &JobManifest,
        input: &ResolvedJobInput,
        environment: &mut Vec<(OsString, OsString)>,
    ) -> Result<(), String> {
        (self.entry(&manifest.definition_id)?.environment)(runtime, manifest, input, environment)
    }

    pub(crate) fn embedded_execution(self, id: &str) -> Result<Option<EmbeddedExecution>, String> {
        Ok(self.entry(id)?.execute_embedded)
    }

    pub(crate) fn external_execution(self, id: &str) -> Result<Option<ExternalExecution>, String> {
        Ok(self.entry(id)?.execute_external)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_persisted_plugin_stays_explicitly_unavailable() {
        let registry = DefinitionRegistry { entries: &[] };
        match registry.resolve_persisted("plugin.removed", 7) {
            JobPluginResolution::Unavailable(identity) => {
                assert_eq!(identity.persisted_id, "plugin.removed");
                assert_eq!(identity.persisted_version, 7);
            }
            JobPluginResolution::Installed(_) => panic!("missing plugin was guessed"),
        }
    }

    #[test]
    fn scientific_resolution_is_selected_by_registered_definitions() {
        crate::jobs::definitions::validate_definition_registry().unwrap();
        for entry in crate::jobs::definitions::DEFINITION_REGISTRY.entries {
            let id = entry.descriptor.kind.id();
            let installed = crate::jobs::definitions::DEFINITION_REGISTRY
                .resolution(id)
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

    #[test]
    fn admission_orchestration_has_no_scientific_definition_switch() {
        let admission = include_str!("../admission/service.rs");
        let compatibility = include_str!("../application/resolution.rs");
        let batch = include_str!("../application/batch.rs");
        for source in [admission, compatibility, batch] {
            assert!(!source.contains("SubmissionPolicy"));
            assert!(!source.contains("BuiltinJobDefinition::"));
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
        let callback = crate::jobs::definitions::DEFINITION_REGISTRY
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
