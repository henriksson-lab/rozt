//! Annotation-layer creation and semantic-kind contracts.

use crate::annotations::landmarks::LandmarkCoordinateSystem;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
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
