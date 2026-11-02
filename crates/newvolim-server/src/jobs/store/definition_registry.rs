use std::{collections::HashSet, ffi::OsString};

use newvolim_protocol::{
    BuiltinJobDefinition, DatasetCompatibility, JobArtifact, JobBatchMode, JobDefinitionSummary,
    JobDefinitionVersion, JobInputContract, JobManifest, JobOutputContract, JobResources,
    JobResultDocument,
};
use serde_json::Value;

use super::definition_model::{
    ArtifactCallback, ContractCallback, DefinitionRuntime, EmbeddedExecution, EnvironmentCallback,
    ExternalExecution, JobDefinitionDescriptor, JobExecutionClass, LaunchValidationCallback,
    ModelArtifactCallback, PayloadBindingHints, PayloadBindingsCallback, ResolvePayloadCallback,
    ResultDecoderCallback, SubmissionPolicy, ValidationCallback,
};
use super::model::{OwnedArtifactInventory, ResolvedJobInput};

#[derive(Clone, Copy, Debug)]
pub(super) struct RegisteredDefinition {
    pub(super) descriptor: JobDefinitionDescriptor,
    pub(super) summary:
        fn(JobDefinitionDescriptor, JobResources, Option<JobArtifact>) -> JobDefinitionSummary,
    pub(super) validate: ValidationCallback,
    pub(super) validate_launch: LaunchValidationCallback,
    pub(super) contracts: ContractCallback,
    pub(super) artifacts: ArtifactCallback,
    pub(super) decode_result: ResultDecoderCallback,
    pub(super) environment: EnvironmentCallback,
    pub(super) execute_embedded: Option<EmbeddedExecution>,
    pub(super) execute_external: Option<ExternalExecution>,
    pub(super) catalog_advertised: bool,
    pub(super) resolve_payload: ResolvePayloadCallback,
    pub(super) submission_policy: SubmissionPolicy,
    pub(super) model_artifacts: ModelArtifactCallback,
    pub(super) payload_bindings: PayloadBindingsCallback,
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
    pub(super) entries: &'static [RegisteredDefinition],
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

    pub(super) fn entry(self, id: &str) -> Result<&'static RegisteredDefinition, String> {
        self.entries
            .iter()
            .find(|entry| entry.descriptor.kind.id() == id)
            .ok_or_else(|| format!("unknown job definition {id}"))
    }

    pub(super) fn entry_for_kind(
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

    pub fn submission_policy(self, id: &str) -> Result<SubmissionPolicy, String> {
        Ok(self.entry(id)?.submission_policy)
    }

    pub(super) fn model_artifacts(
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

    pub(super) fn descriptors(self) -> impl Iterator<Item = JobDefinitionDescriptor> {
        self.entries.iter().map(|entry| entry.descriptor)
    }

    pub(super) fn summary(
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

    pub(super) fn owned_artifacts(
        self,
        id: &str,
        manifest: &JobManifest,
    ) -> Result<OwnedArtifactInventory, String> {
        (self.entry(id)?.artifacts)(manifest)
    }

    pub(super) fn decode_result(self, id: &str, value: Value) -> Result<JobResultDocument, String> {
        (self.entry(id)?.decode_result)(value)
    }

    pub(super) fn append_environment(
        self,
        runtime: &DefinitionRuntime<'_>,
        manifest: &JobManifest,
        input: &ResolvedJobInput,
        environment: &mut Vec<(OsString, OsString)>,
    ) -> Result<(), String> {
        (self.entry(&manifest.definition_id)?.environment)(runtime, manifest, input, environment)
    }

    pub(super) fn embedded_execution(self, id: &str) -> Result<Option<EmbeddedExecution>, String> {
        Ok(self.entry(id)?.execute_embedded)
    }

    pub(super) fn external_execution(self, id: &str) -> Result<Option<ExternalExecution>, String> {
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
}
