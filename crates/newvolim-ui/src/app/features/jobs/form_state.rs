//! Typed ownership for the cross-form job draft state.

use crate::api::{JobOutputConflictPolicy, JobOutputRootSummary, JobOutputTarget};
use crate::ui_capabilities::JobFormCapability;
use leptos::prelude::*;

#[derive(Clone, Copy)]
pub(super) struct JobInputDraft {
    pub(super) selected_dataset: RwSignal<String>,
    pub(super) selected_inputs: RwSignal<Vec<String>>,
}

impl JobInputDraft {
    fn new(initial_dataset: String) -> Self {
        Self {
            selected_dataset: RwSignal::new(initial_dataset.clone()),
            selected_inputs: RwSignal::new(if initial_dataset.is_empty() {
                Vec::new()
            } else {
                vec![initial_dataset]
            }),
        }
    }

    pub(super) fn replace_from_launch(self, datasets: Vec<String>) {
        self.selected_dataset
            .set(datasets.first().cloned().unwrap_or_default());
        self.selected_inputs.set(datasets);
    }

    pub(super) fn select(self, dataset: String, multi: bool) {
        self.selected_dataset.set(dataset.clone());
        if multi && !dataset.is_empty() {
            self.selected_inputs.update(|inputs| {
                if !inputs.contains(&dataset) {
                    inputs.push(dataset);
                }
            });
        }
    }

    pub(super) fn remove(self, dataset: &str) {
        self.selected_inputs
            .update(|inputs| inputs.retain(|candidate| candidate != dataset));
        if self.selected_dataset.get_untracked() == dataset {
            self.selected_dataset.set(
                self.selected_inputs
                    .get_untracked()
                    .first()
                    .cloned()
                    .unwrap_or_default(),
            );
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct JobOutputDraft {
    pub(super) root: RwSignal<String>,
    pub(super) name: RwSignal<String>,
    pub(super) replace: RwSignal<bool>,
}

impl JobOutputDraft {
    fn new() -> Self {
        Self {
            root: RwSignal::new(String::new()),
            name: RwSignal::new(String::new()),
            replace: RwSignal::new(false),
        }
    }

    pub(super) fn ensure_root(self, roots: &[JobOutputRootSummary]) {
        if self.root.get_untracked().is_empty() {
            if let Some(root) = roots.first() {
                self.root.set(root.id.clone());
            }
        }
    }

    pub(super) fn target(self) -> JobOutputTarget {
        let configured_root_id = self.root.get_untracked();
        if configured_root_id.is_empty() {
            JobOutputTarget::default()
        } else {
            JobOutputTarget::SeparateDataset {
                configured_root_id,
                relative_name: self.name.get_untracked(),
                conflict_policy: if self.replace.get_untracked() {
                    JobOutputConflictPolicy::Replace
                } else {
                    JobOutputConflictPolicy::Fail
                },
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct ConversionDraft {
    pub(super) files: StoredValue<Vec<web_sys::File>, LocalStorage>,
    pub(super) file_names: RwSignal<Vec<String>>,
    pub(super) busy: RwSignal<bool>,
    pub(super) progress: RwSignal<String>,
}

impl ConversionDraft {
    fn new() -> Self {
        Self {
            files: StoredValue::new_local(Vec::new()),
            file_names: RwSignal::new(Vec::new()),
            busy: RwSignal::new(false),
            progress: RwSignal::new(String::new()),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct JobFormDraftState {
    pub(super) input: JobInputDraft,
    pub(super) output: JobOutputDraft,
    pub(super) conversion: ConversionDraft,
}

impl JobFormDraftState {
    pub(super) fn new(initial_dataset: String) -> Self {
        Self {
            input: JobInputDraft::new(initial_dataset),
            output: JobOutputDraft::new(),
            conversion: ConversionDraft::new(),
        }
    }

    pub(super) fn select_form(
        self,
        form: JobFormCapability,
        roots: &[JobOutputRootSummary],
        collection_id: &str,
    ) {
        if matches!(
            form,
            JobFormCapability::Beads
                | JobFormCapability::Register
                | JobFormCapability::Collection
                | JobFormCapability::Convert
        ) {
            self.output.ensure_root(roots);
        }
        match form {
            JobFormCapability::Beads => self.output.name.set("bead-analysis.ome.zarr".into()),
            JobFormCapability::Register if self.output.name.get_untracked().is_empty() => {
                self.output.name.set("merged_registered.ome.zarr".into())
            }
            JobFormCapability::Collection => self
                .output
                .name
                .set(format!("{collection_id}.rozt-analysis")),
            JobFormCapability::Convert => self.output.name.set(String::new()),
            _ => {}
        }
    }
}
