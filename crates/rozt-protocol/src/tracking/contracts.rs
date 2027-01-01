use super::lineage::LineagePropertyValue;
use crate::{labels::label_map, properties::ports::PropertySubjectAdapter, PropertySubject};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrackingEditRequest {
    pub expected_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transaction_id: Option<String>,
    #[schemars(with = "serde_json::Value")]
    pub operation: label_map::TrackingEditOperation,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackingEditResponse {
    pub revision: u64,
    pub edit: label_map::TrackingEdit,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DaughterOutcome {
    Present,
    Absent,
    Uncertain,
    NotAssessable,
}

/// Derived from the outcomes of every daughter of a division. It is stored in responses, never
/// accepted as input, so the summary cannot disagree with the individual daughter calls.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DivisionOutcome {
    Both,
    One,
    Neither,
    Uncertain,
    Unreviewed,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DaughterOutcomeSuggestion {
    pub outcome: DaughterOutcome,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f32>,
}

impl Default for DivisionOutcome {
    fn default() -> Self {
        Self::Unreviewed
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DivisionAnnotation {
    pub parent_track_id: u64,
    #[serde(default)]
    pub daughters: std::collections::BTreeMap<u64, DaughterOutcome>,
    #[serde(default)]
    pub suggestions: std::collections::BTreeMap<u64, DaughterOutcomeSuggestion>,
    pub outcome: DivisionOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_outcome: Option<DivisionOutcome>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LineageAnnotationSnapshot {
    pub revision: u64,
    #[serde(default)]
    pub tracks:
        std::collections::BTreeMap<u64, std::collections::BTreeMap<String, LineagePropertyValue>>,
    #[serde(default)]
    pub divisions: std::collections::BTreeMap<u64, DivisionAnnotation>,
    #[serde(default)]
    pub lineages:
        std::collections::BTreeMap<u64, std::collections::BTreeMap<String, LineagePropertyValue>>,
    /// Additional properties on division events. Daughter outcomes remain in `divisions` because
    /// they are a typed scientific operation rather than an arbitrary property.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub division_properties:
        std::collections::BTreeMap<u64, std::collections::BTreeMap<String, LineagePropertyValue>>,
    /// Additional properties on stable rows of the tracking links table. Topology edits remain
    /// dedicated operations and invalidate these assignments when link identity cannot be kept.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub tracking_link_properties:
        std::collections::BTreeMap<u64, std::collections::BTreeMap<String, LineagePropertyValue>>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(
    tag = "scope",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum LineagePropertyTarget {
    Track { track_id: u64 },
    Lineage { lineage_id: u64 },
    Division { parent_track_id: u64 },
    TrackingLink { link_id: u64 },
}

impl PropertySubjectAdapter for LineagePropertyTarget {
    fn property_subject(&self) -> PropertySubject {
        match *self {
            Self::Track { track_id } => PropertySubject::Track { track_id },
            Self::Lineage { lineage_id } => PropertySubject::Lineage { lineage_id },
            Self::Division { parent_track_id } => PropertySubject::Division { parent_track_id },
            Self::TrackingLink { link_id } => PropertySubject::TrackingLink { link_id },
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(
    tag = "operation",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum LineageAnnotationOperation {
    SetProperty {
        target: LineagePropertyTarget,
        key: String,
        value: LineagePropertyValue,
    },
    RemoveProperty {
        target: LineagePropertyTarget,
        key: String,
    },
    SetDaughterOutcome {
        parent_track_id: u64,
        daughter_track_id: u64,
        outcome: DaughterOutcome,
    },
    ClearDaughterOutcome {
        parent_track_id: u64,
        daughter_track_id: u64,
    },
    SetDaughterSuggestion {
        parent_track_id: u64,
        daughter_track_id: u64,
        suggestion: DaughterOutcomeSuggestion,
    },
    ClearDaughterSuggestion {
        parent_track_id: u64,
        daughter_track_id: u64,
    },
    ClearDivision {
        parent_track_id: u64,
    },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LineageAnnotationMutation {
    pub expected_revision: u64,
    pub change: LineageAnnotationOperation,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_snapshot_reader_and_writer_keep_the_v0_shape() {
        let legacy = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../fixtures/property_compat/lineage-v0.json"
        ))
        .trim();
        let snapshot: LineageAnnotationSnapshot = serde_json::from_str(legacy).unwrap();
        assert!(snapshot.division_properties.is_empty());
        assert!(snapshot.tracking_link_properties.is_empty());
        assert_eq!(serde_json::to_string(&snapshot).unwrap(), legacy);
    }

    #[test]
    fn legacy_targets_adapt_to_canonical_subjects() {
        let cases = [
            (
                LineagePropertyTarget::Track { track_id: 3 },
                PropertySubject::Track { track_id: 3 },
            ),
            (
                LineagePropertyTarget::Lineage { lineage_id: 5 },
                PropertySubject::Lineage { lineage_id: 5 },
            ),
            (
                LineagePropertyTarget::Division { parent_track_id: 7 },
                PropertySubject::Division { parent_track_id: 7 },
            ),
            (
                LineagePropertyTarget::TrackingLink { link_id: 11 },
                PropertySubject::TrackingLink { link_id: 11 },
            ),
        ];
        for (legacy, canonical) in cases {
            assert_eq!(legacy.property_subject(), canonical);
        }
    }

    #[test]
    fn existing_property_mutation_wire_shape_is_unchanged() {
        let value = LineageAnnotationOperation::SetProperty {
            target: LineagePropertyTarget::Track { track_id: 9 },
            key: "phenotype".into(),
            value: LineagePropertyValue::Category("mixed".into()),
        };
        assert_eq!(
            serde_json::to_string(&value).unwrap(),
            r#"{"operation":"setProperty","target":{"scope":"track","trackId":9},"key":"phenotype","value":{"kind":"category","value":"mixed"}}"#
        );
    }
}
