//! Catalog-wide image metadata summaries.

use std::{
    collections::{BTreeMap, HashSet},
    path::Path,
};

use newvolim_protocol::{
    DatasetCatalogMetadata, DatasetListEntry, ImageMetadataKeySummary, ImageMetadataProperty,
};

pub(crate) fn catalog_metadata(root: &Path) -> DatasetCatalogMetadata {
    let loaded = (|| -> Result<DatasetCatalogMetadata, String> {
        let image_group = blockflow::ome_zarr::resolve_ome_image_group(root)
            .map_err(|error| error.to_string())?;
        let snapshot = blockflow::image_metadata::read_image_metadata(&image_group)
            .map_err(|error| error.to_string())?;
        let metadata_path = if image_group.join("zarr.json").is_file() {
            image_group.join("zarr.json")
        } else {
            image_group.join(".zattrs")
        };
        let writable = std::fs::metadata(metadata_path)
            .map(|metadata| !metadata.permissions().readonly())
            .unwrap_or(false);
        let properties = snapshot
            .document
            .properties
            .into_iter()
            .map(|(key, value)| (key, catalog_metadata_property(value)))
            .collect();
        Ok(DatasetCatalogMetadata {
            revision: snapshot.revision,
            writable,
            properties,
            error: None,
        })
    })();
    loaded.unwrap_or_else(|error| DatasetCatalogMetadata {
        revision: String::new(),
        writable: false,
        properties: BTreeMap::new(),
        error: Some(error),
    })
}

fn catalog_metadata_property(
    value: blockflow::image_metadata::ImageMetadataProperty,
) -> ImageMetadataProperty {
    use blockflow::image_metadata::ImageMetadataProperty as B;
    match value {
        B::Categorical {
            value,
            display_name,
            unit,
            description,
        } => ImageMetadataProperty::Categorical {
            value,
            display_name,
            unit,
            description,
        },
        B::String {
            value,
            display_name,
            unit,
            description,
        } => ImageMetadataProperty::String {
            value,
            display_name,
            unit,
            description,
        },
        B::Boolean {
            value,
            display_name,
            unit,
            description,
        } => ImageMetadataProperty::Boolean {
            value,
            display_name,
            unit,
            description,
        },
        B::Integer {
            value,
            display_name,
            unit,
            description,
        } => ImageMetadataProperty::Integer {
            value,
            display_name,
            unit,
            description,
        },
        B::Float {
            value,
            display_name,
            unit,
            description,
        } => ImageMetadataProperty::Float {
            value,
            display_name,
            unit,
            description,
        },
    }
}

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
