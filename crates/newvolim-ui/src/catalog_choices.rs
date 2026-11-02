//! Reusable catalog-to-picker projections.
//!
//! Keep dataset identity separate from its human-facing path, and keep overlay-only entries out of
//! selectors for operations which consume complete images.

use std::collections::HashSet;

use crate::{
    catalog::CatalogDatasetKey,
    ui_capabilities::{capability, job_form_for_definition, JobFormCapability, UiCapability},
};
use newvolim_protocol::DatasetListEntry;

/// The Jobs page still has a compact UI key for each form. Keep this translation in one place so
/// catalog handoff, URL restoration, and the toolbar cannot drift apart.
pub fn job_kind_for_definition(definition_id: &str) -> Option<JobFormCapability> {
    job_form_for_definition(definition_id)
}

/// Definitions which consume catalog datasets and have a Jobs-page form. Upload and no-input
/// tasks intentionally do not qualify for the catalog bulk action.
pub fn catalog_job_definition(definition_id: &str) -> bool {
    job_form_for_definition(definition_id)
        .map(|form| capability(UiCapability::JobForm(form)).catalog_bulk_action)
        .unwrap_or(false)
}

pub fn selected_image_dataset_ids(
    entries: &[DatasetListEntry],
    selected: &HashSet<CatalogDatasetKey>,
) -> Vec<String> {
    let mut datasets = entries
        .into_iter()
        .filter(|entry| entry.overlay_of.is_none())
        .filter(|entry| selected.contains(&CatalogDatasetKey::from_entry(entry)))
        .map(|entry| entry.name.clone())
        .collect::<Vec<_>>();
    datasets.sort();
    datasets
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CatalogDatasetChoice {
    pub dataset_id: String,
    pub label: String,
}

pub fn image_dataset_choices(entries: &[DatasetListEntry]) -> Vec<CatalogDatasetChoice> {
    let multiple_sources = entries
        .iter()
        .map(|entry| entry.source_id.as_str())
        .collect::<HashSet<_>>()
        .len()
        > 1;
    let mut choices = entries
        .iter()
        .filter(|entry| entry.overlay_of.is_none())
        .map(|entry| {
            let path = if entry.path.is_empty() {
                entry.name.clone()
            } else {
                entry.path.join("/")
            };
            CatalogDatasetChoice {
                dataset_id: entry.name.clone(),
                label: if multiple_sources {
                    format!("{} · {path}", entry.source_id)
                } else {
                    path
                },
            }
        })
        .collect::<Vec<_>>();
    choices.sort_by(|left, right| {
        left.label
            .cmp(&right.label)
            .then(left.dataset_id.cmp(&right.dataset_id))
    });
    choices
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(
        name: &str,
        source: &str,
        path: &[&str],
        overlay_of: Option<&str>,
    ) -> DatasetListEntry {
        DatasetListEntry {
            dataset_id: newvolim_protocol::CanonicalDatasetId::new(format!("ds_{name}")).unwrap(),
            name: name.into(),
            source_id: source.into(),
            path: path.iter().map(|part| (*part).into()).collect(),
            absolute_path: None,
            overlay_of: overlay_of.map(str::to_owned),
            overlays: Vec::new(),
            metadata: None,
        }
    }

    #[test]
    fn image_choices_exclude_overlays_and_keep_catalog_context() {
        let choices = image_dataset_choices(&[
            entry("cells", "teresa", &["nedal", "cells"], None),
            entry(
                "cells-points",
                "teresa",
                &["nedal", "cells-points"],
                Some("cells"),
            ),
            entry("other", "s3", &["remote", "other"], None),
        ]);
        assert_eq!(choices.len(), 2);
        assert!(choices
            .iter()
            .all(|choice| choice.dataset_id != "cells-points"));
        assert_eq!(choices[0].label, "s3 · remote/other");
        assert_eq!(choices[1].label, "teresa · nedal/cells");
    }

    #[test]
    fn bulk_selection_is_stable_and_excludes_overlays() {
        let entries = vec![
            entry("z", "teresa", &["z"], None),
            entry("a-overlay", "teresa", &["a-overlay"], Some("a")),
            entry("a", "teresa", &["a"], None),
        ];
        let selected = entries.iter().map(CatalogDatasetKey::from_entry).collect();
        assert_eq!(selected_image_dataset_ids(&entries, &selected), ["a", "z"]);
    }

    #[test]
    fn catalog_actions_exclude_upload_and_no_input_definitions() {
        assert_eq!(
            catalog_job_definition("analysis.bead-layer-distance"),
            cfg!(feature = "ui-job-analysis")
        );
        assert_eq!(
            catalog_job_definition("labels.measure"),
            cfg!(feature = "ui-job-analysis")
        );
        assert_eq!(
            catalog_job_definition("dataset.register-merge"),
            cfg!(feature = "ui-job-registration")
        );
        assert!(!catalog_job_definition("sam.whole-image"));
        assert!(!catalog_job_definition("image.convert-omezarr"));
        assert!(!catalog_job_definition("model.manage"));
        assert_eq!(
            job_kind_for_definition("labels.measure"),
            cfg!(feature = "ui-job-analysis").then_some(JobFormCapability::Measure)
        );
    }
}
