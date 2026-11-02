// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use crate::{AnnotationGeometry, AnnotationId};
use serde::{Deserialize, Serialize};

/// A labelled annotation with style intentionally independent of a renderer backend.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Annotation {
    pub id: AnnotationId,
    pub label: String,
    pub geometry: AnnotationGeometry,
    pub color_srgb: [u8; 3],
    pub visible: bool,
    #[serde(default = "opaque_annotation")]
    pub opacity: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_override_srgb: Option<[u8; 3]>,
}

fn opaque_annotation() -> f32 {
    1.0
}
