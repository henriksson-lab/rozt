//! Parallel editor workspaces. A canvas has one active tool, but each semantic panel
//! retains its own source, layer, selection, styles and undo history.
use super::*;
#[derive(Clone)]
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
#[derive(Clone, Default)]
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
        if self.annotations.editor_active.get() == index {
            EditorTarget {
                instance: self.annotations.instance.get(),
                layer: self.annotations.layer.get(),
                selected: self.annotations.selected.get(),
            }
        } else {
            self.annotations.editor_targets.get()[index].clone()
        }
    }
    pub(super) fn editor_layers(self, landmarks: bool) -> Vec<AnnotationLayer> {
        if self.annotations.editor_active.get() == Self::editor_index(landmarks) {
            return self.annotations.layers.get();
        }
        let target = self.editor_target(landmarks);
        let Some(image) = self
            .workspace
            .layers
            .get()
            .into_iter()
            .find(|i| i.instance_id == target.instance)
        else {
            return Vec::new();
        };
        self.annotations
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
        if self.annotations.editor_active.get() == index {
            self.current_annotation_style()
        } else {
            self.editor_target(landmarks)
                .layer
                .and_then(|id| {
                    self.annotations.editor_memories.get_value()[index]
                        .styles
                        .get(&id)
                        .cloned()
                })
                .unwrap_or_default()
        }
    }
    fn remember_annotation_editor(self) {
        let index = self.annotations.editor_active.get_untracked();
        let target = EditorTarget {
            instance: self.annotations.instance.get_untracked(),
            layer: self.annotations.layer.get_untracked(),
            selected: self.annotations.selected.get_untracked(),
        };
        let mut styles = self.annotations.styles.get_value();
        if let Some(id) = target.layer {
            styles.insert(id, self.current_annotation_style());
        }
        self.annotations.editor_memories.update_value(|slots| {
            slots[index] = EditorMemory {
                styles,
                undo: self.annotations.undo.get_value(),
            }
        });
        self.annotations
            .editor_targets
            .update(|slots| slots[index] = target);
    }
    pub(super) fn capture_annotation_editors(self) -> EditorWorkspace {
        self.remember_annotation_editor();
        EditorWorkspace {
            targets: self.annotations.editor_targets.get_untracked(),
            memories: self.annotations.editor_memories.get_value(),
            active: self.annotations.editor_active.get_untracked(),
        }
    }
    pub(super) fn restore_annotation_editors(self, workspace: EditorWorkspace) {
        self.annotations.editor_targets.set(workspace.targets);
        self.annotations
            .editor_memories
            .set_value(workspace.memories);
        self.annotations.editor_active.set(workspace.active);
    }
    /// Native rows (including dirty drafts) live in the shared source cache. They are not
    /// copied into another image or saved merely because a different panel receives focus.
    pub(super) fn preserve_annotation_source(self) {
        let Some(image) = self.annotation_image() else {
            return;
        };
        let layers = self.annotations.layers.get_untracked();
        self.annotations.peers.update(|sources| {
            if let Some(source) = sources.iter_mut().find(|s| {
                s.dataset_id == image.dataset_id && s.source_revision == image.source_revision
            }) {
                source.layers = layers;
            } else {
                sources.push(instance_annotations::AnnotationDatasetSource {
                    dataset_id: image.dataset_id,
                    source_revision: image.source_revision,
                    layers,
                });
            }
        });
    }
    pub(super) fn activate_annotation_editor(self, landmarks: bool) -> bool {
        let next = Self::editor_index(landmarks);
        if self.annotations.editor_active.get_untracked() == next {
            return true;
        }
        if self.annotations.create_inflight.get_value() {
            return false;
        }
        self.remember_annotation_editor();
        let target = self.annotations.editor_targets.get_untracked()[next].clone();
        let memory = self.annotations.editor_memories.get_value()[next].clone();
        self.annotations.editor_active.set(next);
        if !self.switch_annotation_image(target.instance) {
            self.annotations.editor_active.set(1 - next);
            return false;
        }
        self.annotations.styles.set_value(memory.styles);
        self.annotations.undo.set_value(memory.undo);
        let kind = if landmarks {
            AnnotationLayerKind::Landmark
        } else {
            AnnotationLayerKind::Annotation
        };
        let layers = self.annotations.layers.get_untracked();
        let layer = target
            .layer
            .filter(|id| layers.iter().any(|l| l.id == *id && l.kind == kind))
            .or_else(|| layers.iter().find(|l| l.kind == kind).map(|l| l.id));
        self.select_annotation_layer(layer);
        self.annotations.selected.set(target.selected);
        self.annotations.tool.set(if landmarks {
            AnnotationTool::LandmarkSelect
        } else {
            AnnotationTool::Select
        });
        true
    }
}
