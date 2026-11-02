use std::{fs, path::Path};

use newvolim_protocol::SegmentationSummary;

use super::model::DatasetFeatures;

pub(super) fn segmentation_summaries(
    root: &Path,
    data: &DatasetFeatures,
) -> Vec<SegmentationSummary> {
    let mut metadata_files = vec![root.join("zarr.json"), root.join(".zattrs")];
    for parent in [root.join("labels"), root.join("tables")] {
        if let Ok(entries) = fs::read_dir(parent) {
            for entry in entries.flatten().filter(|entry| entry.path().is_dir()) {
                metadata_files.push(entry.path().join("zarr.json"));
                metadata_files.push(entry.path().join(".zattrs"));
            }
        }
    }
    let basename = |value: &str| {
        Path::new(value)
            .file_name()
            .and_then(|value| value.to_str())
            .map(str::to_owned)
    };
    let mut explicit = Vec::<(
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    )>::new();
    for path in metadata_files {
        let Ok(bytes) = fs::read(path) else { continue };
        let Ok(json) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            continue;
        };
        let attrs = json.get("attributes").unwrap_or(&json);
        let Some(result) = attrs.get("segmentation_result") else {
            continue;
        };
        let label = result
            .get("labels")
            .and_then(|value| value.as_str())
            .and_then(basename);
        let objects = result
            .get("objects")
            .and_then(|value| value.as_str())
            .and_then(basename);
        let identity = result
            .get("identity")
            .and_then(|value| value.as_str())
            .map(str::to_owned);
        let label_identity = result
            .get("label_value")
            .and_then(|value| value.as_str())
            .map(str::to_owned);
        let name = result
            .get("id")
            .or_else(|| result.get("name"))
            .and_then(|value| value.as_str())
            .map(str::to_owned)
            .or_else(|| objects.clone())
            .or_else(|| label.clone());
        if let Some(name) = name {
            if !explicit
                .iter()
                .any(|(existing, _, _, _, _)| existing == &name)
            {
                explicit.push((name, label, objects, identity, label_identity));
            }
        }
    }
    let mut used_labels = std::collections::HashSet::new();
    let mut used_objects = std::collections::HashSet::new();
    let mut summaries = Vec::new();
    for (name, label, objects, identity, label_identity) in explicit {
        let label =
            label.filter(|candidate| data.labels.iter().any(|item| &item.name == candidate));
        let objects =
            objects.filter(|candidate| data.objects.iter().any(|item| &item.name == candidate));
        if label.is_none() && objects.is_none() {
            continue;
        }
        used_labels.extend(label.iter().cloned());
        used_objects.extend(objects.iter().cloned());
        let object_table = objects
            .as_ref()
            .and_then(|name| data.objects.iter().find(|item| &item.name == name));
        let actual_identity = object_table.and_then(|item| item.identity_column.clone());
        let identity_column = identity.or(actual_identity);
        let mapping_valid = label_identity
            .as_ref()
            .is_none_or(|label_value| identity_column.as_ref() == Some(label_value));
        let reviewable = object_table.is_some_and(|item| item.ids.is_some()) && mapping_valid;
        summaries.push(SegmentationSummary {
            name,
            label,
            objects,
            reviewable,
            identity_column,
            label_identity,
        });
    }
    let mut names = data
        .labels
        .iter()
        .filter(|item| !used_labels.contains(&item.name))
        .map(|item| item.name.clone())
        .chain(
            data.objects
                .iter()
                .filter(|item| !used_objects.contains(&item.name))
                .map(|item| item.name.clone()),
        )
        .collect::<Vec<_>>();
    names.sort();
    names.dedup();
    for name in names {
        let label = data
            .labels
            .iter()
            .find(|item| item.name == name && !used_labels.contains(&item.name))
            .map(|item| item.name.clone());
        let objects = data
            .objects
            .iter()
            .find(|item| item.name == name && !used_objects.contains(&item.name));
        summaries.push(SegmentationSummary {
            name,
            label,
            objects: objects.map(|item| item.name.clone()),
            reviewable: objects.is_some_and(|item| item.ids.is_some()),
            identity_column: objects.and_then(|item| item.identity_column.clone()),
            label_identity: objects.and_then(|item| item.identity_column.clone()),
        });
    }
    summaries.sort_by(|a, b| a.name.cmp(&b.name));
    summaries
}
