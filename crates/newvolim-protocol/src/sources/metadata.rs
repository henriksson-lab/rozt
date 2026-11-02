use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::properties::ports::{PropertySchemaSource, PropertySubjectResolver};
use crate::{
    FinitePropertyNumber, PropertyAssignment, PropertyDefinition, PropertyKey, PropertyProvenance,
    PropertyProvenanceSource, PropertyScope, PropertySubject, PropertySubjectKind, PropertyValue,
    PropertyValueKind,
};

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
    pub fn parse(
        type_name: &str,
        value: String,
        display_name: Option<String>,
        unit: Option<String>,
        description: Option<String>,
    ) -> Result<Self, &'static str> {
        Ok(match type_name {
            "categorical" => Self::Categorical {
                value,
                display_name,
                unit,
                description,
            },
            "string" => Self::String {
                value,
                display_name,
                unit,
                description,
            },
            "boolean" => Self::Boolean {
                value: value.parse().map_err(|_| "value must be true or false")?,
                display_name,
                unit,
                description,
            },
            "integer" => Self::Integer {
                value: value.parse().map_err(|_| "value must be an integer")?,
                display_name,
                unit,
                description,
            },
            "float" => {
                let value: f64 = value.parse().map_err(|_| "value must be a finite number")?;
                if !value.is_finite() {
                    return Err("value must be a finite number");
                }
                Self::Float {
                    value,
                    display_name,
                    unit,
                    description,
                }
            }
            _ => return Err("unknown image metadata property type"),
        })
    }

    /// Stable legacy token used by the existing metadata editor and catalog API.
    pub const fn type_name(&self) -> &'static str {
        match self {
            Self::Categorical { .. } => "categorical",
            Self::String { .. } => "string",
            Self::Boolean { .. } => "boolean",
            Self::Integer { .. } => "integer",
            Self::Float { .. } => "float",
        }
    }

    pub const fn value_kind(&self) -> PropertyValueKind {
        match self {
            Self::Categorical { .. } => PropertyValueKind::Category,
            Self::String { .. } => PropertyValueKind::Text,
            Self::Boolean { .. } => PropertyValueKind::Boolean,
            Self::Integer { .. } => PropertyValueKind::Integer,
            Self::Float { .. } => PropertyValueKind::Number,
        }
    }

    pub fn property_value(&self) -> Result<PropertyValue, &'static str> {
        Ok(match self {
            Self::Categorical { value, .. } => PropertyValue::Category(value.clone()),
            Self::String { value, .. } => PropertyValue::Text(value.clone()),
            Self::Boolean { value, .. } => PropertyValue::Boolean(*value),
            Self::Integer { value, .. } => PropertyValue::Integer(*value),
            Self::Float { value, .. } => PropertyValue::Number(FinitePropertyNumber::new(*value)?),
        })
    }

    pub fn value_text(&self) -> String {
        match self {
            Self::Categorical { value, .. } | Self::String { value, .. } => value.clone(),
            Self::Boolean { value, .. } => value.to_string(),
            Self::Integer { value, .. } => value.to_string(),
            Self::Float { value, .. } => value.to_string(),
        }
    }

    pub fn matches_text(&self, candidate: &str) -> bool {
        match self {
            Self::Categorical { value, .. } | Self::String { value, .. } => value == candidate,
            Self::Boolean { value, .. } => candidate.parse::<bool>().is_ok_and(|v| v == *value),
            Self::Integer { value, .. } => candidate.parse::<i64>().is_ok_and(|v| v == *value),
            Self::Float { value, .. } => candidate.parse::<f64>().is_ok_and(|v| v == *value),
        }
    }

    pub fn has_display_value(&self) -> bool {
        match self {
            Self::Categorical { value, .. } | Self::String { value, .. } => {
                !value.trim().is_empty()
            }
            Self::Boolean { .. } | Self::Integer { .. } | Self::Float { .. } => true,
        }
    }

    /// Value used by categorical dataset-level coloring. Numeric values remain numeric columns.
    pub fn category_text(&self) -> Option<String> {
        match self {
            Self::Categorical { value, .. } | Self::String { value, .. } => Some(value.clone()),
            Self::Boolean { value, .. } => Some(value.to_string()),
            Self::Integer { .. } | Self::Float { .. } => None,
        }
    }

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

    pub fn description(&self) -> Option<&str> {
        match self {
            Self::Categorical { description, .. }
            | Self::String { description, .. }
            | Self::Boolean { description, .. }
            | Self::Integer { description, .. }
            | Self::Float { description, .. } => description.as_deref(),
        }
    }

    pub fn property_definition(
        &self,
        key: PropertyKey,
        categories: Vec<String>,
    ) -> PropertyDefinition {
        let value_kind = self.value_kind();
        let categories = if value_kind == PropertyValueKind::Category {
            categories
        } else {
            Vec::new()
        };
        let scalar = !matches!(value_kind, PropertyValueKind::Text);
        PropertyDefinition {
            display_name: self
                .display_name()
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| key.as_str())
                .to_owned(),
            key,
            value_kind,
            description: self.description().map(str::to_owned),
            unit: self.unit().map(str::to_owned),
            categories,
            gateable: scalar,
            indexed: scalar,
            colorable: scalar,
            allowed_subjects: vec![PropertySubjectKind::Image],
        }
    }
}

/// Project a legacy unqualified image-metadata key without changing its persisted spelling.
/// Strict already-namespaced keys pass through; older lowercase identifier keys live under the
/// `image:` namespace only in the canonical property view.
pub fn canonical_image_metadata_key(key: &str) -> Result<PropertyKey, &'static str> {
    if key.contains(':') {
        PropertyKey::new(key.to_owned())
    } else {
        PropertyKey::new(format!("image:{key}"))
    }
}

/// Logical schema accumulated across image documents. Persisted documents stay independent; this
/// projection is what collection discovery, coloring and column pickers share.
#[derive(Clone, Debug, PartialEq)]
pub struct ImageMetadataColumnSchema {
    pub key: String,
    pub value_kind: PropertyValueKind,
    pub display_name: Option<String>,
    pub unit: Option<String>,
    pub description: Option<String>,
    pub categories: Vec<String>,
    pub present: u64,
}

#[derive(Clone, Default)]
pub struct ImageMetadataSchemaAccumulator {
    documents: u64,
    entries: BTreeMap<String, ImageMetadataSchemaEntry>,
}

#[derive(Clone)]
struct ImageMetadataSchemaEntry {
    value_kind: PropertyValueKind,
    display_name: Option<String>,
    unit: Option<String>,
    description: Option<String>,
    categories: BTreeSet<String>,
    present: u64,
}

impl ImageMetadataSchemaAccumulator {
    pub fn observe(
        &mut self,
        properties: &BTreeMap<String, ImageMetadataProperty>,
    ) -> Result<(), String> {
        let mut next = self.clone();
        next.observe_in_place(properties)?;
        *self = next;
        Ok(())
    }

    fn observe_in_place(
        &mut self,
        properties: &BTreeMap<String, ImageMetadataProperty>,
    ) -> Result<(), String> {
        self.documents = self
            .documents
            .checked_add(1)
            .ok_or("image metadata document count overflow")?;
        for (key, property) in properties {
            let value_kind = property.value_kind();
            let display_name = property.display_name().map(str::to_owned);
            let unit = property.unit().map(str::to_owned);
            let description = property.description().map(str::to_owned);
            let entry =
                self.entries
                    .entry(key.clone())
                    .or_insert_with(|| ImageMetadataSchemaEntry {
                        value_kind,
                        display_name: display_name.clone(),
                        unit: unit.clone(),
                        description: description.clone(),
                        categories: BTreeSet::new(),
                        present: 0,
                    });
            if entry.value_kind != value_kind {
                return Err(format!("image metadata {key:?} has inconsistent types"));
            }
            fill_optional_schema_field(&mut entry.display_name, display_name);
            merge_optional_schema_unit(key, &mut entry.unit, unit)?;
            fill_optional_schema_field(&mut entry.description, description);
            entry.present = entry
                .present
                .checked_add(1)
                .ok_or("image metadata presence count overflow")?;
            if let Some(category) = property.category_text() {
                entry.categories.insert(category);
            }
        }
        Ok(())
    }

    pub const fn document_count(&self) -> u64 {
        self.documents
    }

    pub fn finish(self) -> Vec<ImageMetadataColumnSchema> {
        self.entries
            .into_iter()
            .map(|(key, entry)| ImageMetadataColumnSchema {
                key,
                value_kind: entry.value_kind,
                display_name: entry.display_name,
                unit: entry.unit,
                description: entry.description,
                categories: entry.categories.into_iter().collect(),
                present: entry.present,
            })
            .collect()
    }
}

fn fill_optional_schema_field(current: &mut Option<String>, candidate: Option<String>) {
    if current.is_none() {
        *current = candidate;
    }
}

fn merge_optional_schema_unit(
    key: &str,
    current: &mut Option<String>,
    candidate: Option<String>,
) -> Result<(), String> {
    match (&*current, candidate) {
        (Some(current), Some(candidate)) if current != &candidate => {
            Err(format!("image metadata {key:?} has inconsistent units"))
        }
        (None, Some(candidate)) => {
            *current = Some(candidate);
            Ok(())
        }
        _ => Ok(()),
    }
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageMetadataProvenance {
    pub writer: String,
    pub updated_at_ms: u64,
}

impl ImageMetadataProvenance {
    pub fn property_provenance(&self) -> Result<PropertyProvenance, &'static str> {
        let provenance = PropertyProvenance {
            source: PropertyProvenanceSource::Import {
                format: self.writer.clone(),
            },
            recorded_at: Some(format!("unix-ms:{}", self.updated_at_ms)),
            confidence: None,
            method: Some("image-metadata".into()),
        };
        provenance.validate()?;
        Ok(provenance)
    }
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

impl ImageMetadataDocument {
    pub fn property_assignments(&self) -> Result<Vec<PropertyAssignment>, &'static str> {
        self.properties
            .iter()
            .map(|(key, value)| {
                let assignment = PropertyAssignment {
                    key: canonical_image_metadata_key(key)?,
                    value: value.property_value()?,
                    provenance: self
                        .provenance
                        .as_ref()
                        .map(ImageMetadataProvenance::property_provenance)
                        .transpose()?,
                };
                assignment.validate()?;
                Ok(assignment)
            })
            .collect()
    }
}

impl PropertySchemaSource for ImageMetadataDocument {
    type Error = &'static str;

    fn property_definitions(
        &self,
        _scope: &PropertyScope,
        kind: PropertySubjectKind,
    ) -> Result<Vec<PropertyDefinition>, Self::Error> {
        if kind != PropertySubjectKind::Image {
            return Ok(Vec::new());
        }
        self.properties
            .iter()
            .map(|(legacy_key, property)| {
                let key = canonical_image_metadata_key(legacy_key)?;
                let categories = property.category_text().into_iter().collect();
                let definition = property.property_definition(key, categories);
                definition.validate()?;
                Ok(definition)
            })
            .collect()
    }
}

impl PropertySubjectResolver for ImageMetadataDocument {
    type Error = &'static str;

    fn validate_property_subject(
        &self,
        _scope: &PropertyScope,
        subject: &PropertySubject,
    ) -> Result<(), Self::Error> {
        if subject == &PropertySubject::Image {
            Ok(())
        } else {
            Err("image metadata only supports the image property subject")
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

/// Cached, browser-safe image metadata carried by a dataset catalog row.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetCatalogMetadata {
    pub revision: String,
    pub writable: bool,
    #[serde(default)]
    pub properties: BTreeMap<String, ImageMetadataProperty>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageMetadataKeySummary {
    pub key: String,
    pub property_type: String,
    pub present: usize,
    #[serde(default)]
    pub values: Vec<String>,
    #[serde(default)]
    pub inconsistent_type: bool,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "operation", rename_all = "camelCase", deny_unknown_fields)]
pub enum ImageMetadataPatchOperation {
    Set {
        key: String,
        property: ImageMetadataProperty,
    },
    Remove {
        key: String,
    },
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BulkImageMetadataPatchRequest {
    pub dataset_ids: Vec<String>,
    pub operation: ImageMetadataPatchOperation,
    pub expected_revisions: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ImageMetadataPatchStatus {
    Updated,
    Unchanged,
    Conflict,
    ReadOnly,
    Error,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageMetadataPatchResult {
    pub dataset_id: String,
    pub status: ImageMetadataPatchStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<DatasetCatalogMetadata>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BulkImageMetadataPatchResponse {
    pub results: Vec<ImageMetadataPatchResult>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::properties::ports::{PropertySchemaSource, PropertySubjectResolver};
    use crate::{DatasetId, PropertySourceId};
    use serde_json::json;

    fn scope() -> PropertyScope {
        PropertyScope {
            dataset_id: DatasetId("sample".into()),
            publication: None,
            source_id: PropertySourceId::new("image-metadata").unwrap(),
            source_revision: "r1".into(),
        }
    }

    #[test]
    fn legacy_wire_is_unchanged_and_projects_to_canonical_properties() {
        let fixture = json!({
            "schemaVersion": 1,
            "properties": {
                "genotype": {
                    "type": "categorical",
                    "value": "WT",
                    "displayName": "Genotype",
                    "description": "experimental genotype"
                },
                "exposure-ms": {
                    "type": "float",
                    "value": 12.5,
                    "unit": "ms"
                }
            },
            "provenance": { "writer": "rozt", "updatedAtMs": 42 }
        });
        let document: ImageMetadataDocument = serde_json::from_value(fixture.clone()).unwrap();
        assert_eq!(serde_json::to_value(&document).unwrap(), fixture);

        let assignments = document.property_assignments().unwrap();
        assert_eq!(assignments[0].key.as_str(), "image:exposure-ms");
        assert_eq!(assignments[0].value.kind(), PropertyValueKind::Number);
        assert_eq!(assignments[1].key.as_str(), "image:genotype");
        assert_eq!(assignments[1].value, PropertyValue::Category("WT".into()));

        let definitions = document
            .property_definitions(&scope(), PropertySubjectKind::Image)
            .unwrap();
        assert_eq!(definitions.len(), 2);
        assert!(definitions
            .iter()
            .all(|definition| definition.validate().is_ok()));
        assert!(document
            .validate_property_subject(&scope(), &PropertySubject::Image)
            .is_ok());
        assert!(document
            .validate_property_subject(&scope(), &PropertySubject::Track { track_id: 1 },)
            .is_err());
    }

    #[test]
    fn central_value_parser_and_matcher_are_typed() {
        let property =
            ImageMetadataProperty::parse("integer", "17".into(), Some("Count".into()), None, None)
                .unwrap();
        assert_eq!(property.type_name(), "integer");
        assert_eq!(property.value_kind(), PropertyValueKind::Integer);
        assert_eq!(property.value_text(), "17");
        assert!(property.matches_text("17"));
        assert!(!property.matches_text("18"));
        assert!(ImageMetadataProperty::parse("float", "NaN".into(), None, None, None,).is_err());
    }

    #[test]
    fn legacy_key_projection_is_strict_and_collision_free() {
        assert_eq!(
            canonical_image_metadata_key("condition.wt")
                .unwrap()
                .as_str(),
            "image:condition.wt"
        );
        assert_eq!(
            canonical_image_metadata_key("user:reviewed")
                .unwrap()
                .as_str(),
            "user:reviewed"
        );
        assert!(canonical_image_metadata_key("Mixed Case").is_err());
    }

    #[test]
    fn schema_accumulator_collects_categories_across_documents() {
        let categorical = |value: &str| ImageMetadataProperty::Categorical {
            value: value.into(),
            display_name: Some("Genotype".into()),
            unit: None,
            description: None,
        };
        let mut schema = ImageMetadataSchemaAccumulator::default();
        schema
            .observe(&BTreeMap::from([("genotype".into(), categorical("WT"))]))
            .unwrap();
        schema
            .observe(&BTreeMap::from([("genotype".into(), categorical("KO"))]))
            .unwrap();
        schema.observe(&BTreeMap::new()).unwrap();
        assert_eq!(schema.document_count(), 3);
        let columns = schema.finish();
        assert_eq!(columns.len(), 1);
        assert_eq!(columns[0].present, 2);
        assert_eq!(columns[0].categories, vec!["KO", "WT"]);
    }

    #[test]
    fn rejected_schema_document_is_transactional() {
        let mut schema = ImageMetadataSchemaAccumulator::default();
        schema
            .observe(&BTreeMap::from([(
                "genotype".into(),
                ImageMetadataProperty::Categorical {
                    value: "WT".into(),
                    display_name: None,
                    unit: None,
                    description: None,
                },
            )]))
            .unwrap();
        let bad = BTreeMap::from([
            (
                "added-before-error".into(),
                ImageMetadataProperty::Boolean {
                    value: true,
                    display_name: None,
                    unit: None,
                    description: None,
                },
            ),
            (
                "genotype".into(),
                ImageMetadataProperty::Integer {
                    value: 3,
                    display_name: None,
                    unit: None,
                    description: None,
                },
            ),
        ]);
        assert!(schema.observe(&bad).is_err());
        assert_eq!(schema.document_count(), 1);
        let columns = schema.finish();
        assert_eq!(columns.len(), 1);
        assert_eq!(columns[0].key, "genotype");
        assert_eq!(columns[0].present, 1);
    }

    #[test]
    fn invalid_legacy_provenance_only_rejects_canonical_projection() {
        let document = ImageMetadataDocument {
            properties: BTreeMap::from([(
                "condition".into(),
                ImageMetadataProperty::String {
                    value: "control".into(),
                    display_name: None,
                    unit: None,
                    description: None,
                },
            )]),
            provenance: Some(ImageMetadataProvenance {
                writer: String::new(),
                updated_at_ms: 3,
            }),
            ..ImageMetadataDocument::default()
        };
        assert!(document.property_assignments().is_err());
        assert!(serde_json::to_value(document).is_ok());
    }
}
