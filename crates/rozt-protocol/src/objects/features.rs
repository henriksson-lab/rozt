//! Shared HTTP contracts for dataset-local labels, objects, and measurements.

use std::collections::BTreeMap;

use crate::labels::label_map::{DomainId, EntityKey, Generation, IdentityGraphMetadata};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SegmentationSummary {
    pub name: String,
    pub label: Option<String>,
    pub objects: Option<String>,
    pub reviewable: bool,
    #[serde(default)]
    pub identity_column: Option<String>,
    #[serde(default)]
    pub label_identity: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrashEntry {
    pub id: String,
    pub name: String,
    pub labels: bool,
    pub objects: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object_name: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LabelSummary {
    pub name: String,
    /// Server-issued scientific publication identity for pixels behind this layer.
    #[serde(default)]
    pub content_revision: String,
    pub shape_xyz: [u32; 3],
    pub levels: Vec<[u32; 3]>,
    pub has_color_table: bool,
    #[serde(default = "one_timepoint")]
    pub timepoints: u32,
    #[serde(default)]
    pub has_segment_map: bool,
    #[serde(default)]
    pub has_region_graph: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_graph: Option<IdentityGraphMetadata>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub identity_generations: BTreeMap<DomainId, Generation>,
}

const fn one_timepoint() -> u32 {
    1
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FeatureMetadata {
    pub label: String,
    pub unit: String,
    pub source: String,
    pub statistic: String,
    pub producer: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectColumn {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feature: Option<FeatureMetadata>,
    pub name: String,
    pub numeric: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range: Option<[f64; 2]>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectSummary {
    pub name: String,
    /// Server-issued scientific publication identity for rows behind this table.
    #[serde(default)]
    pub content_revision: String,
    pub count: u64,
    pub has_z: bool,
    pub columns: Vec<ObjectColumn>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gene_groups: Vec<GeneGroup>,
    pub identity_column: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_domain: Option<DomainId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_column: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timepoints: Option<u32>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct CategorySearch {
    pub field: String,
    #[serde(default)]
    pub search: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CategoryValue {
    pub value: String,
    pub count: u64,
}

impl ObjectColumn {
    pub fn supports_categories(&self) -> bool {
        !self.numeric || self.name == "id" || self.name.ends_with("_id")
            || self.name.ends_with("ID") || matches!(self.name.as_str(), "cluster" | "cell_type")
    }
}

/// Counts of spots in an object table grouped by numeric gene ID.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct GeneGroup {
    pub id: u64,
    pub name: String,
    pub count: u64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MeasurementSummary {
    pub name: String,
    pub count: u64,
    pub region: Option<String>,
    pub columns: Vec<ObjectColumn>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectPoint {
    pub row: u64,
    pub id: Option<u64>,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub values: Vec<Option<f64>>,
    pub toggled: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectQueryResult {
    pub points: Vec<ObjectPoint>,
    pub total: u64,
    pub too_dense: bool,
    #[serde(default)]
    pub decimated: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LabelInspection {
    pub id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fragment: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub segment_map_revision: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stored_entity: Option<EntityKey>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_entity: Option<EntityKey>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub related_entities: BTreeMap<String, EntityKey>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acronym: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RegionCount {
    pub id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acronym: Option<String>,
    pub count: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_label_defaults_and_extended_trash_fields_share_one_contract() {
        let label: LabelSummary = serde_json::from_value(serde_json::json!({
            "name": "cells", "shapeXyz": [8, 9, 1], "levels": [[8, 9, 1]],
            "hasColorTable": false
        }))
        .unwrap();
        assert_eq!(label.timepoints, 1);
        assert!(!label.has_segment_map);

        let trash: TrashEntry = serde_json::from_value(serde_json::json!({
            "id": "1", "name": "old", "labels": true, "objects": false
        }))
        .unwrap();
        assert_eq!(trash.label_name, None);
        assert_eq!(serde_json::to_value(trash).unwrap().get("labelName"), None);
    }
}
