//! Annotation editing application operations.
use super::Session;
use crate::app::features::annotations::editors::{EditorMemory, EditorTarget};
use crate::app::services::annotation_store::{AnnotationCommand, AnnotationViewStyle};
use crate::transport::annotations::AnnotationLayer;
use crate::ui_capabilities::ToolCapability as AnnotationTool;
use leptos::prelude::*;
use newvolim_protocol::AnnotationLayerKind;
use newvolim_scene::authoring::Annotation;
impl Session {
    fn editor_index(landmarks: bool) -> usize {
        if landmarks {
            0
        } else {
            1
        }
    }
    pub(in crate::app) fn editor_target(self, landmarks: bool) -> EditorTarget {
        let index = Self::editor_index(landmarks);
        if self.resources.annotations().editor_active.get() == index {
            EditorTarget {
                instance: self.resources.annotations().instance.get(),
                layer: self.resources.annotations().layer.get(),
                selected: self.resources.annotations().selected.get(),
            }
        } else {
            self.resources.annotations().editor_targets.get()[index].clone()
        }
    }
    pub(in crate::app) fn editor_layers(self, landmarks: bool) -> Vec<AnnotationLayer> {
        if self.resources.annotations().editor_active.get() == Self::editor_index(landmarks) {
            return self.resources.annotations().layers.get();
        }
        let target = self.editor_target(landmarks);
        let Some(image) = self
            .resources
            .workspace()
            .layers
            .get()
            .into_iter()
            .find(|i| i.instance_id == target.instance)
        else {
            return Vec::new();
        };
        self.resources
            .annotations()
            .peers
            .get()
            .into_iter()
            .find(|s| {
                s.dataset_id == image.dataset_id && s.source_revision == image.source_revision
            })
            .map(|s| s.layers)
            .unwrap_or_default()
    }
    pub(in crate::app) fn editor_style(self, landmarks: bool) -> AnnotationViewStyle {
        let index = Self::editor_index(landmarks);
        if self.resources.annotations().editor_active.get() == index {
            self.annotations.current_style()
        } else {
            self.editor_target(landmarks)
                .layer
                .and_then(|id| {
                    self.resources.annotations().editor_memories()[index]
                        .styles
                        .get(&id)
                        .cloned()
                })
                .unwrap_or_default()
        }
    }
    fn remember_annotation_editor(self) {
        let index = self.resources.annotations().editor_active.get_untracked();
        let target = EditorTarget {
            instance: self.resources.annotations().instance.get_untracked(),
            layer: self.resources.annotations().layer.get_untracked(),
            selected: self.resources.annotations().selected.get_untracked(),
        };
        let mut styles = self.resources.annotations().styles();
        if let Some(id) = target.layer {
            styles.insert(id, self.annotations.current_style());
        }
        self.resources.annotations().change_editor_memory(
            index,
            EditorMemory {
                styles,
                undo: self.resources.annotations().undo(),
            },
        );
        self.resources
            .annotations()
            .change_editor_target(index, target);
    }
    /// Native rows (including dirty drafts) live in the shared source cache. They are not
    /// copied into another image or saved merely because a different panel receives focus.
    pub(in crate::app) fn preserve_annotation_source(self) {
        let Some(image) = self.annotation_image() else {
            return;
        };
        let layers = self.resources.annotations().layers.get_untracked();
        self.resources.annotations().upsert_peer_source(
            crate::app::features::annotations::instance_annotations::AnnotationDatasetSource {
                dataset_id: image.dataset_id,
                source_revision: image.source_revision,
                layers,
            },
        );
    }
    pub(in crate::app) fn activate_annotation_editor(self, landmarks: bool) -> bool {
        let next = Self::editor_index(landmarks);
        if self.resources.annotations().editor_active.get_untracked() == next {
            return true;
        }
        if self.resources.annotations().create_inflight() {
            return false;
        }
        self.remember_annotation_editor();
        let target = self.resources.annotations().editor_targets.get_untracked()[next].clone();
        let memory = self.resources.annotations().editor_memories()[next].clone();
        self.resources.annotations().select_editor(next);
        if !self.switch_annotation_image(target.instance) {
            self.resources.annotations().select_editor(1 - next);
            return false;
        }
        self.resources.annotations().restore_styles(memory.styles);
        self.resources
            .annotations()
            .restore_undo_history(memory.undo);
        let kind = if landmarks {
            AnnotationLayerKind::Landmark
        } else {
            AnnotationLayerKind::Annotation
        };
        let layers = self.resources.annotations().layers.get_untracked();
        let layer = target
            .layer
            .filter(|id| layers.iter().any(|l| l.id == *id && l.kind == kind))
            .or_else(|| layers.iter().find(|l| l.kind == kind).map(|l| l.id));
        self.annotations.select_layer(layer);
        self.resources
            .annotations()
            .dispatch(AnnotationCommand::SelectObject(target.selected));
        self.resources
            .annotations()
            .dispatch(AnnotationCommand::SelectTool(if landmarks {
                AnnotationTool::LandmarkSelect
            } else {
                AnnotationTool::Select
            }));
        true
    }
}
