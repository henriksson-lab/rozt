//! Headless job identity, lifecycle formatting, and diagnostics projection helpers.

use leptos::prelude::document;
use newvolim_protocol::{
    DatasetId, DatasetInputRef, InputRole, JobInputSelection, JobLifecycleState,
};
use wasm_bindgen::JsValue;

pub(in crate::app) const BUILD_PYRAMID_DEFINITION: &str = "dataset.build-pyramid";

pub(in crate::app) fn job_dataset_inputs(
    definition_id: &str,
    dataset_ids: &[String],
) -> JobInputSelection {
    let datasets = dataset_ids
        .iter()
        .enumerate()
        .map(|(ordinal, dataset_id)| DatasetInputRef {
            dataset_id: DatasetId(dataset_id.clone()),
            expected_version: None,
            role: InputRole(
                if definition_id == "dataset.register-merge" {
                    if ordinal == 0 {
                        "fixed"
                    } else {
                        "moving"
                    }
                } else {
                    "source"
                }
                .to_owned(),
            ),
            ordinal: ordinal as u32,
        })
        .collect();
    JobInputSelection::Datasets { datasets }
}

pub(in crate::app) fn dataset_ids_from_inputs(inputs: &JobInputSelection) -> Vec<String> {
    let JobInputSelection::Datasets { datasets } = inputs else {
        return Vec::new();
    };
    let mut datasets = datasets.clone();
    datasets.sort_by_key(|input| input.ordinal);
    datasets
        .into_iter()
        .map(|input| input.dataset_id.0)
        .collect()
}

pub(in crate::app) fn format_job_timestamp(milliseconds: u64) -> String {
    js_sys::Date::new(&JsValue::from_f64(milliseconds as f64))
        .to_locale_string("en-GB", &JsValue::UNDEFINED)
        .as_string()
        .unwrap_or_else(|| milliseconds.to_string())
}

pub(in crate::app) fn job_state_name(state: JobLifecycleState) -> &'static str {
    match state {
        JobLifecycleState::Accepted => "accepted",
        JobLifecycleState::Starting => "starting",
        JobLifecycleState::Running => "running",
        JobLifecycleState::Paused => "paused",
        JobLifecycleState::AwaitingReview => "awaiting-review",
        JobLifecycleState::Cancelling => "cancelling",
        JobLifecycleState::Cleaning => "cleaning",
        JobLifecycleState::CleanupFailed => "cleanup-failed",
        JobLifecycleState::Cancelled => "cancelled",
        JobLifecycleState::Succeeded => "succeeded",
        JobLifecycleState::Failed => "failed",
        JobLifecycleState::Lost => "lost",
    }
}

/// Clear native disclosure state when a different job becomes the diagnostic projection target.
pub(in crate::app) fn close_job_diagnostic_sections() {
    while let Ok(Some(element)) = document().query_selector(".job-detail details[open]") {
        let _ = element.remove_attribute("open");
    }
}
