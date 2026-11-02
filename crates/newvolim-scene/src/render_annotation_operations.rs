use crate::{
    error::SceneError, identity::AnnotationId, render_annotation::Annotation,
    render_annotation_geometry::AnnotationGeometry,
};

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
}
