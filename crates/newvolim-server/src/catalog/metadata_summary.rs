//! Catalog-wide image metadata summaries.

use std::collections::{BTreeMap, HashSet};

use newvolim_protocol::{DatasetListEntry, ImageMetadataKeySummary, ImageMetadataProperty};

pub(crate) fn metadata_key_summaries(entries: &[DatasetListEntry]) -> Vec<ImageMetadataKeySummary> {
    let mut summaries = BTreeMap::<String, (String, usize, HashSet<String>, bool)>::new();
    for metadata in entries.iter().filter_map(|entry| entry.metadata.as_ref()) {
        for (key, property) in &metadata.properties {
            let kind = property_kind(property).to_owned();
            let value = property_value(property);
            let summary = summaries
                .entry(key.clone())
                .or_insert_with(|| (kind.clone(), 0, HashSet::new(), false));
            summary.1 += 1;
            summary.3 |= summary.0 != kind;
            if summary.2.len() < 128 {
                summary.2.insert(value);
            }
        }
    }
    summaries
        .into_iter()
        .map(
            |(key, (property_type, present, values, inconsistent_type))| {
                let mut values = values.into_iter().collect::<Vec<_>>();
                values.sort();
                ImageMetadataKeySummary {
                    key,
                    property_type,
                    present,
                    values,
                    inconsistent_type,
                }
            },
        )
        .collect()
}

fn property_kind(property: &ImageMetadataProperty) -> &'static str {
    match property {
        ImageMetadataProperty::Categorical { .. } => "categorical",
        ImageMetadataProperty::String { .. } => "string",
        ImageMetadataProperty::Boolean { .. } => "boolean",
        ImageMetadataProperty::Integer { .. } => "integer",
        ImageMetadataProperty::Float { .. } => "float",
    }
}

fn property_value(property: &ImageMetadataProperty) -> String {
    match property {
        ImageMetadataProperty::Categorical { value, .. }
        | ImageMetadataProperty::String { value, .. } => value.clone(),
        ImageMetadataProperty::Boolean { value, .. } => value.to_string(),
        ImageMetadataProperty::Integer { value, .. } => value.to_string(),
        ImageMetadataProperty::Float { value, .. } => value.to_string(),
    }
}
