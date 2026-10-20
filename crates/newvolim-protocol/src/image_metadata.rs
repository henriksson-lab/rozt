use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const IMAGE_METADATA_SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum ImageMetadataProperty {
    Categorical {
        value: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        display_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unit: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
    },
    String {
        value: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        display_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unit: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
    },
    Boolean {
        value: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        display_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unit: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
    },
    Integer {
        value: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        display_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unit: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
    },
    Float {
        value: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        display_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unit: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
    },
}

impl ImageMetadataProperty {
    pub fn display_name(&self) -> Option<&str> {
        match self {
            Self::Categorical { display_name, .. }
            | Self::String { display_name, .. }
            | Self::Boolean { display_name, .. }
            | Self::Integer { display_name, .. }
            | Self::Float { display_name, .. } => display_name.as_deref(),
        }
    }

    pub fn unit(&self) -> Option<&str> {
        match self {
            Self::Categorical { unit, .. }
            | Self::String { unit, .. }
            | Self::Boolean { unit, .. }
            | Self::Integer { unit, .. }
            | Self::Float { unit, .. } => unit.as_deref(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageMetadataProvenance {
    pub writer: String,
    pub updated_at_ms: u64,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageMetadataDocument {
    pub schema_version: u32,
    #[serde(default)]
    pub properties: BTreeMap<String, ImageMetadataProperty>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<ImageMetadataProvenance>,
}

impl Default for ImageMetadataDocument {
    fn default() -> Self {
        Self {
            schema_version: IMAGE_METADATA_SCHEMA_VERSION,
            properties: BTreeMap::new(),
            provenance: None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetImageMetadata {
    pub dataset_id: String,
    pub revision: String,
    pub writable: bool,
    pub document: ImageMetadataDocument,
    #[serde(default)]
    pub standard_fields: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReplaceImageMetadataRequest {
    pub expected_revision: String,
    pub document: ImageMetadataDocument,
}
