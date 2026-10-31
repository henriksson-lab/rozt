//! Parallel editor workspaces. A canvas has one active tool, but each semantic panel
//! retains its own source, layer, selection, styles and undo history.
use super::{
    instance_annotations, Annotation, AnnotationCommand, AnnotationTool, AnnotationViewStyle,
    HashMap, Session,
};
use crate::api::{AnnotationLayer, AnnotationLayerKind};
use leptos::prelude::*;
use wasm_bindgen::prelude::*;
#[derive(Clone, Debug)]
pub(super) struct EditorTarget {
    pub instance: String,
    pub layer: Option<u64>,
    pub selected: Option<u64>,
}
impl Default for EditorTarget {
    fn default() -> Self {
        Self {
            instance: "primary".into(),
            layer: None,
            selected: None,
        }
    }
}
#[derive(Clone, Debug, Default)]
pub(super) struct EditorMemory {
    styles: HashMap<u64, AnnotationViewStyle>,
    undo: Vec<(u64, Vec<Annotation>)>,
}
#[derive(Clone)]
pub(super) struct EditorWorkspace {
    pub targets: [EditorTarget; 2],
    pub memories: [EditorMemory; 2],
    pub active: usize,
}
impl Default for EditorWorkspace {
    fn default() -> Self {
        Self {
            targets: std::array::from_fn(|_| EditorTarget::default()),
            memories: std::array::from_fn(|_| EditorMemory::default()),
            active: 1,
        }
    }
}
impl Session {
    fn editor_index(landmarks: bool) -> usize {
        if landmarks {
            0
        } else {
            1
        }
    }
    pub(super) fn editor_target(self, landmarks: bool) -> EditorTarget {
        let index = Self::editor_index(landmarks);
        if self.annotation_store().editor_active.get() == index {
            EditorTarget {
                instance: self.annotation_store().instance.get(),
                layer: self.annotation_store().layer.get(),
                selected: self.annotation_store().selected.get(),
            }
        } else {
            self.annotation_store().editor_targets.get()[index].clone()
        }
    }
    pub(super) fn editor_layers(self, landmarks: bool) -> Vec<AnnotationLayer> {
        if self.annotation_store().editor_active.get() == Self::editor_index(landmarks) {
            return self.annotation_store().layers.get();
        }
        let target = self.editor_target(landmarks);
        let Some(image) = self
            .workspace_store()
            .layers
            .get()
            .into_iter()
            .find(|i| i.instance_id == target.instance)
        else {
            return Vec::new();
        };
        self.annotation_store()
            .peers
            .get()
            .into_iter()
            .find(|s| {
                s.dataset_id == image.dataset_id && s.source_revision == image.source_revision
            })
            .map(|s| s.layers)
            .unwrap_or_default()
    }
    pub(super) fn editor_style(self, landmarks: bool) -> AnnotationViewStyle {
        let index = Self::editor_index(landmarks);
        if self.annotation_store().editor_active.get() == index {
            self.current_annotation_style()
        } else {
            self.editor_target(landmarks)
                .layer
                .and_then(|id| {
                    self.annotation_store().editor_memories()[index]
                        .styles
                        .get(&id)
                        .cloned()
                })
                .unwrap_or_default()
        }
    }
    fn remember_annotation_editor(self) {
        let index = self.annotation_store().editor_active.get_untracked();
        let target = EditorTarget {
            instance: self.annotation_store().instance.get_untracked(),
            layer: self.annotation_store().layer.get_untracked(),
            selected: self.annotation_store().selected.get_untracked(),
        };
        let mut styles = self.annotation_store().styles();
        if let Some(id) = target.layer {
            styles.insert(id, self.current_annotation_style());
        }
        self.annotation_store().change_editor_memory(
            index,
            EditorMemory {
                styles,
                undo: self.annotation_store().undo(),
            },
        );
        self.annotation_store().change_editor_target(index, target);
    }
    pub(super) fn capture_annotation_editors(self) -> EditorWorkspace {
        self.remember_annotation_editor();
        EditorWorkspace {
            targets: self.annotation_store().editor_targets.get_untracked(),
            memories: self.annotation_store().editor_memories(),
            active: self.annotation_store().editor_active.get_untracked(),
        }
    }
    pub(super) fn restore_annotation_editors(self, workspace: EditorWorkspace) {
        self.annotation_store()
            .restore_editor_targets(workspace.targets);
        self.annotation_store()
            .restore_editor_memories(workspace.memories);
        self.annotation_store().select_editor(workspace.active);
    }
    /// Native rows (including dirty drafts) live in the shared source cache. They are not
    /// copied into another image or saved merely because a different panel receives focus.
    pub(super) fn preserve_annotation_source(self) {
        let Some(image) = self.annotation_image() else {
            return;
        };
        let layers = self.annotation_store().layers.get_untracked();
        self.annotation_store()
            .upsert_peer_source(instance_annotations::AnnotationDatasetSource {
                dataset_id: image.dataset_id,
                source_revision: image.source_revision,
                layers,
            });
    }
    pub(super) fn activate_annotation_editor(self, landmarks: bool) -> bool {
        let next = Self::editor_index(landmarks);
        if self.annotation_store().editor_active.get_untracked() == next {
            return true;
        }
        if self.annotation_store().create_inflight() {
            return false;
        }
        self.remember_annotation_editor();
        let target = self.annotation_store().editor_targets.get_untracked()[next].clone();
        let memory = self.annotation_store().editor_memories()[next].clone();
        self.annotation_store().select_editor(next);
        if !self.switch_annotation_image(target.instance) {
            self.annotation_store().select_editor(1 - next);
            return false;
        }
        self.annotation_store().restore_styles(memory.styles);
        self.annotation_store().restore_undo_history(memory.undo);
        let kind = if landmarks {
            AnnotationLayerKind::Landmark
        } else {
            AnnotationLayerKind::Annotation
        };
        let layers = self.annotation_store().layers.get_untracked();
        let layer = target
            .layer
            .filter(|id| layers.iter().any(|l| l.id == *id && l.kind == kind))
            .or_else(|| layers.iter().find(|l| l.kind == kind).map(|l| l.id));
        self.select_annotation_layer(layer);
        self.annotation_store()
            .dispatch(AnnotationCommand::SelectObject(target.selected));
        self.annotation_store()
            .dispatch(AnnotationCommand::SelectTool(if landmarks {
                AnnotationTool::LandmarkSelect
            } else {
                AnnotationTool::Select
            }));
        true
    }
}
