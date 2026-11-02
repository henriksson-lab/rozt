//! Declarative contracts for every built-in job form.
//!
//! Keep form identity, server definition ownership and the common input/output contract here.
//! Rendering code may choose different controls, but must not rediscover these rules with
//! definition-id string comparisons.

use crate::ui_capabilities::JobFormCapability;
use serde::Serialize;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DatasetCardinality {
    None,
    ExactlyOne,
    OneOrMoreIndependent,
    OneOrMoreConfigured,
    TwoOrMoreOrdered,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JobFormFieldGroup {
    Input,
    Output,
    Upload,
    Parameters,
    Model,
    ReviewQueue,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JobOutputPolicy {
    None,
    OptionalSeparateDataset,
    RequiredSeparateDataset,
    /// A root is required, but an empty relative directory means the root itself.
    RequiredOptionalDirectory,
    RequiredDirectory,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct JobOutputPresentation {
    pub description: &'static str,
    pub name_label: &'static str,
    pub placeholder: &'static str,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct JobFormAdapter {
    pub capability: JobFormCapability,
    pub definition_ids: &'static [&'static str],
    pub fields: &'static [JobFormFieldGroup],
    pub datasets: DatasetCardinality,
    pub output: JobOutputPolicy,
    pub output_presentation: Option<JobOutputPresentation>,
    pub default_output_name: Option<&'static str>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct JobFormValidationInput<'a> {
    pub datasets: &'a [String],
    pub output_root: &'a str,
    pub output_name: &'a str,
    /// Form-specific controls report whether their required text/model fields are populated.
    pub required_fields_valid: bool,
    /// Form-specific controls report whether their numeric ranges are valid.
    pub numeric_fields_valid: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RegisteredJobSubmission {
    pub definition_id: &'static str,
    pub datasets: Vec<String>,
    pub payload: serde_json::Value,
}

impl JobFormAdapter {
    pub const fn key(self) -> &'static str {
        self.capability.key()
    }

    pub const fn has_field(self, field: JobFormFieldGroup) -> bool {
        let mut index = 0;
        while index < self.fields.len() {
            if self.fields[index] as u8 == field as u8 {
                return true;
            }
            index += 1;
        }
        false
    }

    pub const fn accepts_multiple_datasets(self) -> bool {
        matches!(self.datasets, DatasetCardinality::OneOrMoreIndependent)
    }

    pub const fn requires_output_root(self) -> bool {
        matches!(
            self.output,
            JobOutputPolicy::RequiredSeparateDataset
                | JobOutputPolicy::RequiredOptionalDirectory
                | JobOutputPolicy::RequiredDirectory
        )
    }

    pub fn validate(self, input: &JobFormValidationInput<'_>) -> Result<(), &'static str> {
        let populated = input
            .datasets
            .iter()
            .filter(|dataset| !dataset.trim().is_empty())
            .count();
        match self.datasets {
            DatasetCardinality::None => {}
            DatasetCardinality::ExactlyOne if populated != 1 => {
                return Err("select exactly one input image")
            }
            DatasetCardinality::OneOrMoreIndependent | DatasetCardinality::OneOrMoreConfigured
                if populated == 0 =>
            {
                return Err("select at least one input image")
            }
            DatasetCardinality::TwoOrMoreOrdered if populated < 2 => {
                return Err("select at least two ordered input images")
            }
            _ => {}
        }
        if self.requires_output_root() && input.output_root.trim().is_empty() {
            return Err("select an output location");
        }
        if !matches!(
            self.output,
            JobOutputPolicy::None | JobOutputPolicy::RequiredOptionalDirectory
        ) && !input.output_root.trim().is_empty()
            && input.output_name.trim().is_empty()
        {
            return Err("enter an output name");
        }
        if !input.required_fields_valid {
            return Err("complete the required form fields");
        }
        if !input.numeric_fields_valid {
            return Err("enter values within the allowed ranges");
        }
        Ok(())
    }

    /// Create the transport-neutral submission used by independent one-input jobs.
    /// Definitions with bespoke coordinators still use their typed protocol payload directly.
    pub fn prepare_submission<P: Serialize>(
        self,
        datasets: Vec<String>,
        payload: &P,
    ) -> Result<RegisteredJobSubmission, String> {
        let definition_id = match self.definition_ids {
            [definition_id] => *definition_id,
            [] => return Err(format!("{} is not a submitted job form", self.key())),
            _ => {
                return Err(format!(
                    "{} requires an explicit job definition",
                    self.key()
                ))
            }
        };
        self.validate(&JobFormValidationInput {
            datasets: &datasets,
            output_root: "",
            output_name: "",
            required_fields_valid: true,
            numeric_fields_valid: true,
        })?;
        serde_json::to_value(payload)
            .map(|payload| RegisteredJobSubmission {
                definition_id,
                datasets,
                payload,
            })
            .map_err(|error| format!("could not serialize {} job: {error}", self.key()))
    }
}

const INPUT_PARAMETERS: &[JobFormFieldGroup] =
    &[JobFormFieldGroup::Input, JobFormFieldGroup::Parameters];
const INPUT_OUTPUT_PARAMETERS: &[JobFormFieldGroup] = &[
    JobFormFieldGroup::Input,
    JobFormFieldGroup::Output,
    JobFormFieldGroup::Parameters,
];
const CONVERT_FIELDS: &[JobFormFieldGroup] = &[
    JobFormFieldGroup::Upload,
    JobFormFieldGroup::Output,
    JobFormFieldGroup::Parameters,
];
const MODEL_FIELDS: &[JobFormFieldGroup] = &[JobFormFieldGroup::Model];
const REVIEW_FIELDS: &[JobFormFieldGroup] = &[JobFormFieldGroup::ReviewQueue];

const OPTIONAL_DATASET_OUTPUT: Option<JobOutputPresentation> = Some(JobOutputPresentation {
    description: "Store the result with the input image, or create a separate dataset copy.",
    name_label: "Dataset name",
    placeholder: "result.ome.zarr",
});
const REQUIRED_DATASET_OUTPUT: Option<JobOutputPresentation> = Some(JobOutputPresentation {
    description: "A merged image is always written as a new dataset.",
    name_label: "Dataset name",
    placeholder: "result.ome.zarr",
});
const COLLECTION_OUTPUT: Option<JobOutputPresentation> = Some(JobOutputPresentation {
    description: "The analysis is published as a separate portable collection.",
    name_label: "Collection directory",
    placeholder: "analysis.rozt-analysis",
});
const CONVERT_OUTPUT: Option<JobOutputPresentation> = Some(JobOutputPresentation {
    description: "The converted image is atomically published as a new OME-Zarr dataset.",
    name_label: "Directory beneath output",
    placeholder: "optional, e.g. incoming/nedal",
});

pub const fn definition_ids(form: JobFormCapability) -> &'static [&'static str] {
    match form {
        JobFormCapability::Convert => &["image.convert-omezarr"],
        JobFormCapability::Sam => &["sam.whole-image"],
        JobFormCapability::Cellpose => &["cellpose.segment"],
        JobFormCapability::Stardist => &["stardist.segment"],
        JobFormCapability::Beads => &["analysis.bead-layer-distance"],
        JobFormCapability::Measure => &["labels.measure"],
        JobFormCapability::Register => &["dataset.register-merge"],
        JobFormCapability::Collection => &["analysis.build-collection"],
        JobFormCapability::Train => &["model.train-sam-decoder", "model.train-sam2-decoder"],
        JobFormCapability::Models | JobFormCapability::Review => &[],
    }
}

pub static JOB_FORM_ADAPTERS: &[JobFormAdapter] = &[
    JobFormAdapter {
        capability: JobFormCapability::Convert,
        definition_ids: definition_ids(JobFormCapability::Convert),
        fields: CONVERT_FIELDS,
        datasets: DatasetCardinality::None,
        output: JobOutputPolicy::RequiredOptionalDirectory,
        output_presentation: CONVERT_OUTPUT,
        default_output_name: Some(""),
    },
    JobFormAdapter {
        capability: JobFormCapability::Sam,
        definition_ids: definition_ids(JobFormCapability::Sam),
        fields: INPUT_OUTPUT_PARAMETERS,
        datasets: DatasetCardinality::ExactlyOne,
        output: JobOutputPolicy::OptionalSeparateDataset,
        output_presentation: OPTIONAL_DATASET_OUTPUT,
        default_output_name: None,
    },
    JobFormAdapter {
        capability: JobFormCapability::Cellpose,
        definition_ids: definition_ids(JobFormCapability::Cellpose),
        fields: INPUT_OUTPUT_PARAMETERS,
        datasets: DatasetCardinality::ExactlyOne,
        output: JobOutputPolicy::OptionalSeparateDataset,
        output_presentation: OPTIONAL_DATASET_OUTPUT,
        default_output_name: None,
    },
    JobFormAdapter {
        capability: JobFormCapability::Stardist,
        definition_ids: definition_ids(JobFormCapability::Stardist),
        fields: INPUT_OUTPUT_PARAMETERS,
        datasets: DatasetCardinality::ExactlyOne,
        output: JobOutputPolicy::OptionalSeparateDataset,
        output_presentation: OPTIONAL_DATASET_OUTPUT,
        default_output_name: None,
    },
    JobFormAdapter {
        capability: JobFormCapability::Beads,
        definition_ids: definition_ids(JobFormCapability::Beads),
        fields: INPUT_PARAMETERS,
        datasets: DatasetCardinality::OneOrMoreIndependent,
        output: JobOutputPolicy::None,
        output_presentation: None,
        default_output_name: Some("bead-analysis.ome.zarr"),
    },
    JobFormAdapter {
        capability: JobFormCapability::Measure,
        definition_ids: definition_ids(JobFormCapability::Measure),
        fields: INPUT_PARAMETERS,
        datasets: DatasetCardinality::OneOrMoreIndependent,
        output: JobOutputPolicy::None,
        output_presentation: None,
        default_output_name: None,
    },
    JobFormAdapter {
        capability: JobFormCapability::Register,
        definition_ids: definition_ids(JobFormCapability::Register),
        fields: INPUT_OUTPUT_PARAMETERS,
        datasets: DatasetCardinality::TwoOrMoreOrdered,
        output: JobOutputPolicy::RequiredSeparateDataset,
        output_presentation: REQUIRED_DATASET_OUTPUT,
        default_output_name: Some("merged_registered.ome.zarr"),
    },
    JobFormAdapter {
        capability: JobFormCapability::Collection,
        definition_ids: definition_ids(JobFormCapability::Collection),
        fields: INPUT_OUTPUT_PARAMETERS,
        datasets: DatasetCardinality::OneOrMoreConfigured,
        output: JobOutputPolicy::RequiredDirectory,
        output_presentation: COLLECTION_OUTPUT,
        default_output_name: None,
    },
    JobFormAdapter {
        capability: JobFormCapability::Train,
        definition_ids: definition_ids(JobFormCapability::Train),
        fields: &[
            JobFormFieldGroup::Input,
            JobFormFieldGroup::Model,
            JobFormFieldGroup::Parameters,
        ],
        datasets: DatasetCardinality::ExactlyOne,
        output: JobOutputPolicy::None,
        output_presentation: None,
        default_output_name: None,
    },
    JobFormAdapter {
        capability: JobFormCapability::Models,
        definition_ids: definition_ids(JobFormCapability::Models),
        fields: MODEL_FIELDS,
        datasets: DatasetCardinality::None,
        output: JobOutputPolicy::None,
        output_presentation: None,
        default_output_name: None,
    },
    JobFormAdapter {
        capability: JobFormCapability::Review,
        definition_ids: definition_ids(JobFormCapability::Review),
        fields: REVIEW_FIELDS,
        datasets: DatasetCardinality::None,
        output: JobOutputPolicy::None,
        output_presentation: None,
        default_output_name: None,
    },
];

pub fn job_form_adapter(capability: JobFormCapability) -> &'static JobFormAdapter {
    JOB_FORM_ADAPTERS
        .iter()
        .find(|adapter| adapter.capability == capability)
        .expect("every job form capability has a registered adapter")
}

pub fn job_form_adapter_for_key(key: &str) -> Option<&'static JobFormAdapter> {
    JOB_FORM_ADAPTERS
        .iter()
        .find(|adapter| adapter.key() == key)
}

pub fn job_form_adapter_for_definition(definition_id: &str) -> Option<&'static JobFormAdapter> {
    JOB_FORM_ADAPTERS
        .iter()
        .find(|adapter| adapter.definition_ids.contains(&definition_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn validation_input<'a>(
        datasets: &'a [String],
        root: &'a str,
        name: &'a str,
    ) -> JobFormValidationInput<'a> {
        JobFormValidationInput {
            datasets,
            output_root: root,
            output_name: name,
            required_fields_valid: true,
            numeric_fields_valid: true,
        }
    }

    #[test]
    fn adapters_have_unique_keys_capabilities_and_definitions() {
        let mut keys = HashSet::new();
        let mut capabilities = HashSet::new();
        let mut definitions = HashSet::new();
        for adapter in JOB_FORM_ADAPTERS {
            assert!(
                keys.insert(adapter.key()),
                "duplicate form key {}",
                adapter.key()
            );
            assert!(
                capabilities.insert(adapter.capability),
                "duplicate adapter for {:?}",
                adapter.capability
            );
            for definition in adapter.definition_ids {
                assert!(
                    definitions.insert(*definition),
                    "definition {definition} has multiple form owners"
                );
            }
        }
    }

    #[test]
    fn adapters_cover_the_capability_inventory() {
        let registered = JOB_FORM_ADAPTERS
            .iter()
            .map(|adapter| adapter.capability)
            .collect::<HashSet<_>>();
        let inventory = crate::ui_capabilities::capabilities(
            crate::ui_capabilities::UiCapabilityClass::JobForm,
        )
        .map(|entry| match entry.capability {
            crate::ui_capabilities::UiCapability::JobForm(form) => form,
            _ => unreachable!(),
        })
        .collect::<HashSet<_>>();
        assert_eq!(registered, inventory);
        assert!(job_form_adapter_for_definition("vendor.unknown-job").is_none());
        assert!(job_form_adapter_for_key("unknown-form").is_none());
    }

    #[test]
    fn cardinality_and_output_validation_are_owned_by_adapter() {
        let empty = Vec::new();
        let one = vec!["one".to_owned()];
        let two = vec!["one".to_owned(), "two".to_owned()];
        assert!(job_form_adapter(JobFormCapability::Measure)
            .validate(&validation_input(&empty, "", ""))
            .is_err());
        assert!(job_form_adapter(JobFormCapability::Measure)
            .validate(&validation_input(&one, "", ""))
            .is_ok());
        assert!(job_form_adapter(JobFormCapability::Register)
            .validate(&validation_input(&one, "root", "out"))
            .is_err());
        assert!(job_form_adapter(JobFormCapability::Register)
            .validate(&validation_input(&two, "", "out"))
            .is_err());
        assert!(job_form_adapter(JobFormCapability::Register)
            .validate(&validation_input(&two, "root", "out"))
            .is_ok());
    }

    #[test]
    fn job_form_controller_does_not_reintroduce_definition_switches() {
        let source = include_str!("app/features/jobs/components.rs");
        for definition in JOB_FORM_ADAPTERS
            .iter()
            .flat_map(|adapter| adapter.definition_ids)
        {
            assert!(
                !source.contains(&format!("definition.id == \"{definition}\"")),
                "form controller branches directly on adapter-owned definition {definition}"
            );
        }
    }
}
