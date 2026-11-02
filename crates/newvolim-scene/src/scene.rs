use crate::{
    error::SceneError,
    identity::{AnnotationId, LayerId},
    layer::Layer,
    render_annotation::Annotation,
};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, sync::Arc};

/// Immutable annotation lane which has passed geometry, opacity, and identity validation.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ValidatedAnnotations(Arc<Vec<Annotation>>);

/// Ordered session state. Later image layers are composited over earlier ones.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(try_from = "SceneWire")]
pub struct Scene {
    pub(super) layers: Vec<Layer>,
    pub(super) annotations: Arc<Vec<Annotation>>,
}

#[derive(Deserialize)]
struct SceneWire {
    layers: Vec<Layer>,
    annotations: Vec<Annotation>,
}

impl TryFrom<SceneWire> for Scene {
    type Error = SceneError;

    fn try_from(value: SceneWire) -> Result<Self, Self::Error> {
        let mut scene = Self {
            layers: value.layers,
            annotations: Arc::default(),
        };
        scene.replace_annotations(value.annotations)?;
        Ok(scene)
    }
}

impl Scene {
    pub fn layers(&self) -> &[Layer] {
        &self.layers
    }

    pub fn layer(&self, id: LayerId) -> Option<&Layer> {
        self.layers.iter().find(|layer| layer.id == id)
    }
    pub fn layer_mut(&mut self, id: LayerId) -> Option<&mut Layer> {
        self.layers.iter_mut().find(|layer| layer.id == id)
    }

    pub fn annotations(&self) -> &[Annotation] {
        &self.annotations
    }

    pub fn annotation(&self, id: AnnotationId) -> Option<&Annotation> {
        self.annotations
            .iter()
            .find(|annotation| annotation.id == id)
    }

    pub fn insert_annotation(&mut self, annotation: Annotation) -> Result<(), SceneError> {
        annotation.validate()?;
        if self.annotation(annotation.id).is_some() {
            return Err(SceneError::DuplicateAnnotationId(annotation.id));
        }
        Arc::make_mut(&mut self.annotations).push(annotation);
        Ok(())
    }

    /// Replace the complete annotation lane after validating IDs in linear time.
    ///
    /// Frame-time binding can install thousands of graph paths at once. Calling
    /// `insert_annotation` for each path would repeatedly scan the growing vector and turn a
    /// valid graph into quadratic preparation work.
    pub fn replace_annotations(&mut self, annotations: Vec<Annotation>) -> Result<(), SceneError> {
        for annotation in &annotations {
            annotation.validate()?;
        }
        let mut ids = HashSet::with_capacity(annotations.len());
        if let Some(duplicate) = annotations
            .iter()
            .map(|annotation| annotation.id)
            .find(|id| !ids.insert(*id))
        {
            return Err(SceneError::DuplicateAnnotationId(duplicate));
        }
        self.annotations = Arc::new(annotations);
        Ok(())
    }

    /// Install a previously validated immutable annotation lane in O(1). Untrusted documents
    /// must pass through `replace_annotations` before entering a shared binding cache.
    pub fn replace_annotations_shared(&mut self, annotations: ValidatedAnnotations) {
        self.annotations = annotations.0;
    }

    pub fn shared_annotations(&self) -> ValidatedAnnotations {
        ValidatedAnnotations(self.annotations.clone())
    }

    pub fn remove_annotation(&mut self, id: AnnotationId) -> Option<Annotation> {
        self.annotations
            .iter()
            .position(|annotation| annotation.id == id)
            .map(|index| Arc::make_mut(&mut self.annotations).remove(index))
    }

    pub fn insert_layer(&mut self, layer: Layer) -> Result<(), SceneError> {
        if self.layer(layer.id).is_some() {
            return Err(SceneError::DuplicateLayerId(layer.id));
        }
        self.layers.push(layer);
        Ok(())
    }

    pub fn remove_layer(&mut self, id: LayerId) -> Option<Layer> {
        self.layers
            .iter()
            .position(|layer| layer.id == id)
            .map(|index| self.layers.remove(index))
    }

    /// Exchange two existing layer positions without changing either identity. Rendering order
    /// is scene order, so this is the only mutation needed by the image-instance sidebar.
    pub fn swap_layers(&mut self, left: LayerId, right: LayerId) -> Result<(), SceneError> {
        let left_index = self
            .layers
            .iter()
            .position(|layer| layer.id == left)
            .ok_or(SceneError::MissingLayer(left))?;
        let right_index = self
            .layers
            .iter()
            .position(|layer| layer.id == right)
            .ok_or(SceneError::MissingLayer(right))?;
        self.layers.swap(left_index, right_index);
        Ok(())
    }
}
