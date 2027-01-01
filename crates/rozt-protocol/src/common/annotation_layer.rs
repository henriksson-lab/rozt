//! Annotation-layer creation and semantic-kind contracts.

use crate::annotations::landmarks::LandmarkCoordinateSystem;
use crate::properties::PropertyPatch;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AnnotationLayerKind {
    #[default]
    Annotation,
    Landmark,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnnotationLayerCreateRequest {
    pub name: String,
    #[serde(default)]
    pub kind: AnnotationLayerKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coordinate_system: Option<LandmarkCoordinateSystem>,
}

/// Concrete CAS request for native authored-property writes. The fixed-width revision is the
/// layer property revision exposed by `AnnotationLayerWire`, not a JSON/string source revision.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnnotationPropertyPatchRequest {
    pub expected_revision: u64,
    pub patch: PropertyPatch,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnnotationPropertyPatchResponse {
    pub property_revision: u64,
    pub changed: bool,
}
