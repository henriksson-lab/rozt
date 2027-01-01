//! DOM-independent property editor and picker models.
//!
//! The browser views own rendering and controllers own I/O.  This module owns the small,
//! synchronous conversion boundary between editable text and the canonical property contracts.
//! Keeping that boundary here makes metadata, annotation and tracking editors agree without
//! giving a generic widget access to `Session` or to a service locator.

use newvolim_protocol::ImageMetadataPropertyExt;
use newvolim_protocol::{
    CollectionColumn, CollectionColumnRole, CollectionColumnType, FinitePropertyNumber,
    ImageMetadataColumnSchema, ImageMetadataProperty, LineageAnnotationOperation,
    LineagePropertyTarget, LineagePropertyValue, ObjectColumn, PropertyDefinition, PropertyValue,
    PropertyValueKind,
};

/// Stable choices presented by property type pickers.
pub const PROPERTY_VALUE_KINDS: [PropertyValueKind; 5] = [
    PropertyValueKind::Category,
    PropertyValueKind::Text,
    PropertyValueKind::Boolean,
    PropertyValueKind::Integer,
    PropertyValueKind::Number,
];

/// Editable key, type and scalar text, independent of any DOM input implementation.
#[derive(Clone, Debug, PartialEq)]
pub struct PropertyDraft {
    pub key: String,
    pub value_kind: PropertyValueKind,
    pub value: String,
}

impl Default for PropertyDraft {
    fn default() -> Self {
        Self {
            key: String::new(),
            value_kind: PropertyValueKind::Category,
            value: String::new(),
        }
    }
}

impl PropertyDraft {
    pub fn from_value(key: impl Into<String>, value: &PropertyValue) -> Self {
        Self {
            key: key.into(),
            value_kind: value.kind(),
            value: PropertyValueText::format(value),
        }
    }

    pub fn parse_value(&self) -> Result<PropertyValue, String> {
        let value = match self.value_kind {
            PropertyValueKind::Boolean => PropertyValue::Boolean(
                self.value
                    .parse()
                    .map_err(|_| "value must be true or false")?,
            ),
            PropertyValueKind::Integer => {
                PropertyValue::Integer(self.value.parse().map_err(|_| "value must be an integer")?)
            }
            PropertyValueKind::Number => {
                let value = self
                    .value
                    .parse::<f64>()
                    .map_err(|_| "value must be a finite number")?;
                PropertyValue::Number(
                    FinitePropertyNumber::new(value)
                        .map_err(|_| "value must be a finite number")?,
                )
            }
            PropertyValueKind::Text => PropertyValue::Text(self.value.clone()),
            PropertyValueKind::Category => PropertyValue::Category(self.value.clone()),
        };
        value.validate().map_err(str::to_owned)?;
        Ok(value)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.key.trim().is_empty() {
            return Err("property key must not be empty".into());
        }
        self.parse_value().map(|_| ())
    }

    pub fn value_input(&self) -> PropertyValueInput<'_> {
        match self.value_kind {
            PropertyValueKind::Boolean => PropertyValueInput::Boolean { text: &self.value },
            PropertyValueKind::Integer => PropertyValueInput::Number {
                text: &self.value,
                integer: true,
            },
            PropertyValueKind::Number => PropertyValueInput::Number {
                text: &self.value,
                integer: false,
            },
            PropertyValueKind::Text => PropertyValueInput::Text { text: &self.value },
            PropertyValueKind::Category => PropertyValueInput::Category {
                text: &self.value,
                choices: &[],
            },
        }
    }
}

/// What a rendering layer needs to choose an appropriate typed input control.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PropertyValueInput<'a> {
    Boolean {
        text: &'a str,
    },
    Number {
        text: &'a str,
        integer: bool,
    },
    Text {
        text: &'a str,
    },
    Category {
        text: &'a str,
        choices: &'a [String],
    },
}

/// Complete editor row used by image metadata and reusable property dialogs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PropertyEditorRow {
    pub draft: PropertyDraft,
    pub display_name: String,
    pub unit: String,
    pub description: String,
}

impl PropertyEditorRow {
    pub fn image_metadata(key: impl Into<String>, property: &ImageMetadataProperty) -> Self {
        Self {
            draft: PropertyDraft {
                key: key.into(),
                value_kind: property.value_kind(),
                value: property.value_text(),
            },
            display_name: property.display_name().unwrap_or_default().into(),
            unit: property.unit().unwrap_or_default().into(),
            description: property.description().unwrap_or_default().into(),
        }
    }

    pub fn to_image_metadata(&self) -> Result<ImageMetadataProperty, String> {
        let display_name = optional_text(&self.display_name);
        let unit = optional_text(&self.unit);
        let description = optional_text(&self.description);
        ImageMetadataProperty::parse(
            PropertyValueText::legacy_metadata_kind(self.draft.value_kind),
            self.draft.value.clone(),
            display_name,
            unit,
            description,
        )
        .map_err(|message| format!("{}: {message}", self.draft.key))
    }
}

/// Read-only representation shared by compact property chips.
#[derive(Clone, Debug, PartialEq)]
pub struct PropertyChip {
    pub key: String,
    pub value_kind: PropertyValueKind,
    pub value: String,
}

impl PropertyChip {
    pub fn from_value(key: impl Into<String>, value: &PropertyValue) -> Self {
        Self {
            key: key.into(),
            value_kind: value.kind(),
            value: PropertyValueText::format(value),
        }
    }

    pub fn label(&self) -> String {
        format!("{} = {}", self.key, self.value)
    }
}

/// Normalized column description consumed by feature, color and gate pickers.
#[derive(Clone, Debug, PartialEq)]
pub struct PropertyColumnDescriptor {
    pub key: String,
    pub label: String,
    pub value_kind: PropertyValueKind,
    pub unit: Option<String>,
    pub description: Option<String>,
    pub categories: Vec<String>,
    pub gateable: bool,
    pub colorable: bool,
    pub plottable: bool,
}

impl PropertyColumnDescriptor {
    pub fn from_definition(definition: &PropertyDefinition) -> Self {
        Self {
            key: definition.key.as_str().to_owned(),
            label: definition.display_name.clone(),
            value_kind: definition.value_kind,
            unit: definition.unit.clone(),
            description: definition.description.clone(),
            categories: definition.categories.clone(),
            gateable: definition.gateable,
            colorable: definition.colorable,
            plottable: definition.gateable
                && matches!(
                    definition.value_kind,
                    PropertyValueKind::Integer | PropertyValueKind::Number
                ),
        }
    }

    pub fn from_image_metadata(column: &ImageMetadataColumnSchema) -> Self {
        Self {
            key: column.key.clone(),
            label: column
                .display_name
                .clone()
                .unwrap_or_else(|| column.key.clone()),
            value_kind: column.value_kind,
            unit: column.unit.clone(),
            description: column.description.clone(),
            categories: column.categories.clone(),
            gateable: !matches!(column.value_kind, PropertyValueKind::Text),
            colorable: !matches!(column.value_kind, PropertyValueKind::Text),
            plottable: matches!(
                column.value_kind,
                PropertyValueKind::Integer | PropertyValueKind::Number
            ),
        }
    }

    /// Describe an object-table column. Callers must supply identity status from the owning
    /// `ObjectSummary`; a column name alone is not enough to infer scientific identity safely.
    pub fn from_object_column(column: &ObjectColumn, identity: bool) -> Self {
        let feature = column.feature.as_ref();
        Self {
            key: column.name.clone(),
            label: feature
                .map(|feature| feature.label.clone())
                .unwrap_or_else(|| column.name.clone()),
            value_kind: if column.numeric {
                PropertyValueKind::Number
            } else {
                PropertyValueKind::Category
            },
            unit: feature
                .map(|feature| feature.unit.clone())
                .filter(|unit| !unit.is_empty()),
            description: feature
                .map(|feature| format!("{} · {}", feature.source, feature.producer)),
            categories: Vec::new(),
            gateable: !identity,
            colorable: !identity,
            plottable: column.numeric && !identity,
        }
    }

    /// Normalize a cross-dataset collection column for histogram, color and gate pickers. Roles
    /// that encode locators or embedding coordinates remain operational even when numeric and are
    /// therefore not silently offered as scientific measurements.
    pub fn from_collection_column(column: &CollectionColumn) -> Self {
        let value_kind = match column.data_type {
            CollectionColumnType::Boolean => PropertyValueKind::Boolean,
            CollectionColumnType::UnsignedInteger | CollectionColumnType::SignedInteger => {
                PropertyValueKind::Integer
            }
            CollectionColumnType::Float => PropertyValueKind::Number,
            CollectionColumnType::String => PropertyValueKind::Text,
            CollectionColumnType::Categorical => PropertyValueKind::Category,
        };
        let scientific = matches!(
            column.role,
            CollectionColumnRole::Measurement
                | CollectionColumnRole::Classification
                | CollectionColumnRole::Population
                | CollectionColumnRole::Feature
                | CollectionColumnRole::ImageMetadata
        );
        let numeric = matches!(
            value_kind,
            PropertyValueKind::Integer | PropertyValueKind::Number
        );
        Self {
            key: column.name.clone(),
            label: column
                .display_name
                .clone()
                .unwrap_or_else(|| column.name.clone()),
            value_kind,
            unit: column.unit.clone(),
            description: None,
            categories: column.categories.clone(),
            gateable: scientific && numeric,
            colorable: scientific && !matches!(value_kind, PropertyValueKind::Text),
            plottable: scientific && numeric,
        }
    }

    pub fn label_with_unit(&self) -> String {
        match self.unit.as_deref().filter(|unit| !unit.is_empty()) {
            Some(unit) => format!("{} ({unit})", self.label),
            None => self.label.clone(),
        }
    }
}

/// Formatting and legacy-token conversion kept in one place.
pub struct PropertyValueText;

impl PropertyValueText {
    pub fn format(value: &PropertyValue) -> String {
        match value {
            PropertyValue::Boolean(value) => value.to_string(),
            PropertyValue::Integer(value) => value.to_string(),
            PropertyValue::Number(value) => value.get().to_string(),
            PropertyValue::Text(value) | PropertyValue::Category(value) => value.clone(),
        }
    }

    pub const fn legacy_metadata_kind(kind: PropertyValueKind) -> &'static str {
        match kind {
            PropertyValueKind::Category => "categorical",
            PropertyValueKind::Text => "string",
            PropertyValueKind::Boolean => "boolean",
            PropertyValueKind::Integer => "integer",
            PropertyValueKind::Number => "float",
        }
    }

    pub fn parse_legacy_metadata_kind(value: &str) -> Result<PropertyValueKind, &'static str> {
        match value {
            "categorical" => Ok(PropertyValueKind::Category),
            "string" => Ok(PropertyValueKind::Text),
            "boolean" => Ok(PropertyValueKind::Boolean),
            "integer" => Ok(PropertyValueKind::Integer),
            "float" => Ok(PropertyValueKind::Number),
            _ => Err("unknown image metadata property type"),
        }
    }
}

/// Narrow compatibility adapter for the persisted lineage-property API.
pub struct LineagePropertyCommands;

impl LineagePropertyCommands {
    pub fn chip(
        key: impl Into<String>,
        value: &LineagePropertyValue,
    ) -> Result<PropertyChip, String> {
        let value = PropertyValue::try_from(value).map_err(str::to_owned)?;
        Ok(PropertyChip::from_value(key, &value))
    }

    pub fn set(
        target: LineagePropertyTarget,
        draft: &PropertyDraft,
    ) -> Result<LineageAnnotationOperation, String> {
        draft.validate()?;
        let value = LineagePropertyValue::try_from(draft.parse_value()?).map_err(str::to_owned)?;
        Ok(LineageAnnotationOperation::SetProperty {
            target,
            key: draft.key.trim().to_owned(),
            value,
        })
    }

    pub fn remove(
        target: LineagePropertyTarget,
        key: impl Into<String>,
    ) -> LineageAnnotationOperation {
        LineageAnnotationOperation::RemoveProperty {
            target,
            key: key.into(),
        }
    }
}

fn optional_text(value: &str) -> Option<String> {
    (!value.trim().is_empty()).then(|| value.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draft_parses_every_canonical_scalar_kind() {
        let cases = [
            (
                PropertyValueKind::Boolean,
                "true",
                PropertyValue::Boolean(true),
            ),
            (PropertyValueKind::Integer, "-7", PropertyValue::Integer(-7)),
            (
                PropertyValueKind::Number,
                "2.5",
                PropertyValue::Number(FinitePropertyNumber::new(2.5).unwrap()),
            ),
            (
                PropertyValueKind::Text,
                "notes",
                PropertyValue::Text("notes".into()),
            ),
            (
                PropertyValueKind::Category,
                "alive",
                PropertyValue::Category("alive".into()),
            ),
        ];
        for (value_kind, text, expected) in cases {
            let draft = PropertyDraft {
                key: "user:test".into(),
                value_kind,
                value: text.into(),
            };
            assert_eq!(draft.parse_value().unwrap(), expected);
            assert_eq!(PropertyDraft::from_value("user:test", &expected), draft);
        }
    }

    #[test]
    fn draft_rejects_non_finite_numbers_and_invalid_categories() {
        let invalid_number = PropertyDraft {
            key: "user:test".into(),
            value_kind: PropertyValueKind::Number,
            value: "NaN".into(),
        };
        assert_eq!(
            invalid_number.parse_value().unwrap_err(),
            "value must be a finite number"
        );
        let invalid_category = PropertyDraft {
            key: "user:test".into(),
            value_kind: PropertyValueKind::Category,
            value: " ".into(),
        };
        assert_eq!(
            invalid_category.parse_value().unwrap_err(),
            "property category is invalid"
        );
    }

    #[test]
    fn metadata_editor_row_round_trips_legacy_wire_shape() {
        let property = ImageMetadataProperty::Float {
            value: 12.5,
            display_name: Some("Exposure".into()),
            unit: Some("ms".into()),
            description: Some("Camera exposure".into()),
        };
        let row = PropertyEditorRow::image_metadata("acquisition.exposure", &property);
        assert_eq!(row.draft.value_kind, PropertyValueKind::Number);
        assert_eq!(row.to_image_metadata().unwrap(), property);
    }

    #[test]
    fn lineage_adapter_produces_only_domain_commands() {
        let draft = PropertyDraft {
            key: "phenotype".into(),
            value_kind: PropertyValueKind::Category,
            value: "inclusion".into(),
        };
        assert_eq!(
            LineagePropertyCommands::set(LineagePropertyTarget::Track { track_id: 4 }, &draft,)
                .unwrap(),
            LineageAnnotationOperation::SetProperty {
                target: LineagePropertyTarget::Track { track_id: 4 },
                key: "phenotype".into(),
                value: LineagePropertyValue::Category("inclusion".into()),
            }
        );
    }

    #[test]
    fn object_columns_have_picker_descriptors() {
        let column = ObjectColumn {
            feature: Some(newvolim_protocol::FeatureMetadata {
                label: "Mean intensity".into(),
                unit: "a.u.".into(),
                source: "DAPI".into(),
                statistic: "mean".into(),
                producer: "measurements".into(),
            }),
            name: "dapi_mean".into(),
            numeric: true,
            range: Some([0.0, 1.0]),
        };
        let descriptor = PropertyColumnDescriptor::from_object_column(&column, false);
        assert_eq!(descriptor.key, "dapi_mean");
        assert_eq!(descriptor.label_with_unit(), "Mean intensity (a.u.)");
        assert_eq!(descriptor.value_kind, PropertyValueKind::Number);
    }

    #[test]
    fn object_identity_columns_are_never_gateable_or_colorable() {
        let column = ObjectColumn {
            feature: None,
            name: "label_id".into(),
            numeric: true,
            range: Some([1.0, 10.0]),
        };
        let descriptor = PropertyColumnDescriptor::from_object_column(&column, true);
        assert!(!descriptor.gateable);
        assert!(!descriptor.colorable);
        assert!(!descriptor.plottable);
    }

    #[test]
    fn collection_descriptors_exclude_operational_numeric_columns() {
        let coordinate = CollectionColumn {
            name: "umap_1".into(),
            data_type: CollectionColumnType::Float,
            role: CollectionColumnRole::EmbeddingCoordinate,
            scope: newvolim_protocol::CollectionColumnScope::Observation,
            display_name: Some("UMAP 1".into()),
            unit: None,
            nullable: false,
            categories: Vec::new(),
        };
        let measurement = CollectionColumn {
            role: CollectionColumnRole::Measurement,
            name: "dapi_mean".into(),
            display_name: Some("DAPI mean".into()),
            ..coordinate.clone()
        };
        let coordinate = PropertyColumnDescriptor::from_collection_column(&coordinate);
        assert!(!coordinate.gateable && !coordinate.colorable && !coordinate.plottable);
        let measurement = PropertyColumnDescriptor::from_collection_column(&measurement);
        assert!(measurement.gateable && measurement.colorable && measurement.plottable);
        assert_eq!(measurement.label, "DAPI mean");
    }
}
