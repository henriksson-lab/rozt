use crate::error::SceneError;
use crate::{identity::AnnotationId, render_annotation_geometry::AnnotationGeometry};
use serde::{Deserialize, Serialize};

/// A labelled annotation with style intentionally independent of a renderer backend.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(try_from = "AnnotationWire")]
pub struct Annotation {
    pub id: AnnotationId,
    pub label: String,
    pub geometry: AnnotationGeometry,
    pub color_srgb: [u8; 3],
    pub visible: bool,
    #[serde(default = "opaque_annotation")]
    pub(crate) opacity: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_override_srgb: Option<[u8; 3]>,
}

#[derive(Deserialize)]
struct AnnotationWire {
    id: AnnotationId,
    label: String,
    geometry: AnnotationGeometry,
    color_srgb: [u8; 3],
    visible: bool,
    #[serde(default = "opaque_annotation")]
    opacity: f32,
    #[serde(default)]
    color_override_srgb: Option<[u8; 3]>,
}

impl TryFrom<AnnotationWire> for Annotation {
    type Error = SceneError;

    fn try_from(value: AnnotationWire) -> Result<Self, Self::Error> {
        let mut annotation = Self {
            id: value.id,
            label: value.label,
            geometry: value.geometry,
            color_srgb: value.color_srgb,
            visible: value.visible,
            opacity: 1.0,
            color_override_srgb: value.color_override_srgb,
        };
        annotation.set_opacity(value.opacity)?;
        annotation.validate()?;
        Ok(annotation)
    }
}

impl Annotation {
    pub fn new(
        id: AnnotationId,
        label: impl Into<String>,
        geometry: AnnotationGeometry,
        color_srgb: [u8; 3],
    ) -> Result<Self, SceneError> {
        geometry.validate()?;
        Ok(Self {
            id,
            label: label.into(),
            geometry,
            color_srgb,
            visible: true,
            opacity: 1.0,
            color_override_srgb: None,
        })
    }

    pub fn opacity(&self) -> f32 {
        self.opacity
    }

    pub fn set_opacity(&mut self, opacity: f32) -> Result<(), SceneError> {
        if !opacity.is_finite() || !(0.0..=1.0).contains(&opacity) {
            return Err(SceneError::InvalidOpacity(opacity));
        }
        self.opacity = opacity;
        Ok(())
    }

    pub fn validate(&self) -> Result<(), SceneError> {
        if !self.opacity.is_finite() || !(0.0..=1.0).contains(&self.opacity) {
            return Err(SceneError::InvalidOpacity(self.opacity));
        }
        self.geometry.validate()
    }
}

fn opaque_annotation() -> f32 {
    1.0
}
