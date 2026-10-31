//! Interactive segmentation/model workspace owner.

use super::{default_sam_label_schema, HashMap, SamAreaContextMenu};
use crate::api::{
    AnnotationClassSchema, AnnotationSnapshotSummary, SamAcceptMode, SamBoxPrompt,
    SamMaskSessionState, SamMaskStroke, SamMaskTilePlanes, SamPointPrompt, SamPreviewResponse,
    SamPromptSet, SamPropagationDirection, SamPropagationStatus, SamRleMask, SamWorkArea,
    SegmentationModelRevision,
};
use leptos::prelude::*;
use wasm_bindgen::prelude::*;

#[derive(Clone, Copy)]
pub(super) struct SegmentationDomainStore {
    models: RwSignal<Vec<SegmentationModelRevision>>,
    snapshots: RwSignal<Vec<AnnotationSnapshotSummary>>,
    model_revision_id: RwSignal<Option<String>>,
    label_schema: RwSignal<AnnotationClassSchema>,
    active_class_id: RwSignal<u32>,
    work_areas: RwSignal<Vec<SamWorkArea>>,
    work_area: RwSignal<Option<SamWorkArea>>,
    prompts: RwSignal<SamPromptSet>,
    prompt_undo: RwSignal<Vec<SamPromptSet>>,
    prompt_redo: RwSignal<Vec<SamPromptSet>>,
    corrections: RwSignal<Vec<SamMaskStroke>>,
    correction_redo: RwSignal<Vec<SamMaskStroke>>,
    mask_session: RwSignal<Option<SamMaskSessionState>>,
    brush_diameter: RwSignal<f64>,
    result_name: RwSignal<String>,
    accept_mode: RwSignal<SamAcceptMode>,
    label_id: RwSignal<u64>,
    preview: RwSignal<Option<SamPreviewResponse>>,
    candidate: RwSignal<u32>,
    inference: RwSignal<bool>,
    propagation: RwSignal<Option<SamPropagationStatus>>,
    propagation_preview_z: RwSignal<Option<u32>>,
    propagation_masks: RwSignal<Vec<(u64, u32, SamRleMask)>>,
    z_start: RwSignal<u32>,
    z_end: RwSignal<u32>,
    direction: RwSignal<SamPropagationDirection>,
    work_areas_generation: StoredValue<u64>,
    area_save_inflight: RwSignal<bool>,
    area_save_dirty: RwSignal<bool>,
    preview_after_save: StoredValue<bool>,
    mask_tiles: StoredValue<HashMap<(u32, u32), SamMaskTilePlanes>>,
    propagation_generation: StoredValue<u64>,
    area_context_menu: RwSignal<Option<SamAreaContextMenu>>,
}

/// Semantic segmentation transitions.  No variant carries an arbitrary closure or names a raw
/// signal operation: callers describe a domain event and this reducer owns every write.
pub(super) enum SegmentationCommand {
    ModelsLoaded(Vec<SegmentationModelRevision>),
    SnapshotsLoaded(Vec<AnnotationSnapshotSummary>),
    ModelSelected(Option<String>),
    LabelSchemaChanged(AnnotationClassSchema),
    ActiveClassChanged(u32),
    WorkAreasLoaded(Vec<SamWorkArea>),
    WorkAreaActivated(Option<SamWorkArea>),
    WorkAreaAdded(SamWorkArea),
    WorkAreaRemoved(String),
    WorkAreaUpserted(SamWorkArea),
    WorkAreasGenerationSet(u64),
    WorkAreasGenerationAdvanced,
    PromptsRestored(SamPromptSet),
    PromptEdited { z: u32, edit: SamPromptEdit },
    PromptUndo,
    PromptRedo,
    PromptHistoryCleared,
    PromptMaskSessionChanged(Option<crate::api::SamMaskSessionRef>),
    CorrectionsLoaded(Vec<SamMaskStroke>),
    CorrectionRedoLoaded(Vec<SamMaskStroke>),
    CorrectionAdded(SamMaskStroke),
    CorrectionUndo,
    CorrectionRedo,
    CorrectionsCleared,
    MaskSessionChanged(Option<SamMaskSessionState>),
    BrushDiameterSet(f64),
    BrushDiameterScaled(f64),
    ResultNamed(String),
    AcceptModeSelected(SamAcceptMode),
    LabelIdSelected(u64),
    PreviewChanged(Option<SamPreviewResponse>),
    CandidateSelected(u32),
    InferenceChanged(bool),
    PropagationChanged(Option<SamPropagationStatus>),
    PropagationPreviewSelected(Option<u32>),
    PropagationMasksLoaded(Vec<(u64, u32, SamRleMask)>),
    PropagationMaskRecorded((u64, u32, SamRleMask)),
    PropagationRangeStart(u32),
    PropagationRangeEnd(u32),
    PropagationDirectionSelected(SamPropagationDirection),
    AreaSaveInflightChanged(bool),
    AreaSaveDirtyChanged(bool),
    AreaContextMenuChanged(Option<SamAreaContextMenu>),
    PreviewAfterSaveChanged(bool),
    MaskTilesLoaded(HashMap<(u32, u32), SamMaskTilePlanes>),
    PropagationGenerationSet(u64),
    PropagationGenerationAdvanced,
}

pub(super) enum SamPromptEdit {
    AddPoint(SamPointPrompt),
    AddBox(SamBoxPrompt),
    AddMaskStroke(SamMaskStroke),
    DeletePoint(usize),
    Clear,
}

macro_rules! segmentation_reads {
    ($(($read:ident, $field:ident, $ty:ty)),+ $(,)?) => {$(
        pub(super) fn $read(self) -> ReadSignal<$ty> { self.$field.read_only() }
    )+};
}

impl SegmentationDomainStore {
    segmentation_reads!(
        (models, models, Vec<SegmentationModelRevision>),
        (snapshots, snapshots, Vec<AnnotationSnapshotSummary>),
        (model_revision_id, model_revision_id, Option<String>),
        (label_schema, label_schema, AnnotationClassSchema),
        (active_class_id, active_class_id, u32),
        (work_areas, work_areas, Vec<SamWorkArea>),
        (work_area, work_area, Option<SamWorkArea>),
        (prompts, prompts, SamPromptSet),
        (prompt_undo, prompt_undo, Vec<SamPromptSet>),
        (prompt_redo, prompt_redo, Vec<SamPromptSet>),
        (corrections, corrections, Vec<SamMaskStroke>),
        (correction_redo, correction_redo, Vec<SamMaskStroke>),
        (mask_session, mask_session, Option<SamMaskSessionState>),
        (brush_diameter, brush_diameter, f64),
        (result_name, result_name, String),
        (accept_mode, accept_mode, SamAcceptMode),
        (label_id, label_id, u64),
        (preview, preview, Option<SamPreviewResponse>),
        (candidate, candidate, u32),
        (inference, inference, bool),
        (propagation, propagation, Option<SamPropagationStatus>),
        (propagation_preview_z, propagation_preview_z, Option<u32>),
        (
            propagation_masks,
            propagation_masks,
            Vec<(u64, u32, SamRleMask)>
        ),
        (z_start, z_start, u32),
        (z_end, z_end, u32),
        (direction, direction, SamPropagationDirection),
        (area_save_inflight, area_save_inflight, bool),
        (area_save_dirty, area_save_dirty, bool),
        (
            area_context_menu,
            area_context_menu,
            Option<SamAreaContextMenu>
        )
    );

    pub(super) fn apply(self, command: SegmentationCommand) {
        match command {
            SegmentationCommand::ModelsLoaded(value) => self.models.set(value),
            SegmentationCommand::SnapshotsLoaded(value) => self.snapshots.set(value),
            SegmentationCommand::ModelSelected(value) => self.model_revision_id.set(value),
            SegmentationCommand::LabelSchemaChanged(value) => self.label_schema.set(value),
            SegmentationCommand::ActiveClassChanged(value) => self.active_class_id.set(value),
            SegmentationCommand::WorkAreasLoaded(value) => self.work_areas.set(value),
            SegmentationCommand::WorkAreaActivated(value) => self.work_area.set(value),
            SegmentationCommand::WorkAreaAdded(value) => {
                self.work_areas.update(|areas| areas.push(value))
            }
            SegmentationCommand::WorkAreaRemoved(id) => self
                .work_areas
                .update(|areas| areas.retain(|area| area.id != id)),
            SegmentationCommand::WorkAreaUpserted(value) => self.work_areas.update(|areas| {
                if let Some(area) = areas.iter_mut().find(|area| area.id == value.id) {
                    *area = value;
                } else {
                    areas.push(value);
                    areas.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
                }
            }),
            SegmentationCommand::WorkAreasGenerationSet(value) => {
                self.work_areas_generation.set_value(value)
            }
            SegmentationCommand::WorkAreasGenerationAdvanced => self
                .work_areas_generation
                .update_value(|value| *value = value.wrapping_add(1)),
            SegmentationCommand::PromptsRestored(value) => self.prompts.set(value),
            SegmentationCommand::PromptEdited { z, edit } => {
                let previous = self.prompts.get_untracked();
                self.prompt_undo.update(|items| {
                    items.push(previous);
                    if items.len() > 100 {
                        items.remove(0);
                    }
                });
                self.prompt_redo.set(Vec::new());
                self.prompts.update(|prompts| {
                    prompts.revision = prompts.revision.wrapping_add(1);
                    prompts.z = z;
                    match edit {
                        SamPromptEdit::AddPoint(value) => prompts.points.push(value),
                        SamPromptEdit::AddBox(value) => prompts.boxes.push(value),
                        SamPromptEdit::AddMaskStroke(value) => prompts.mask_strokes.push(value),
                        SamPromptEdit::DeletePoint(index) => {
                            if index < prompts.points.len() {
                                prompts.points.remove(index);
                            }
                        }
                        SamPromptEdit::Clear => {
                            prompts.points.clear();
                            prompts.boxes.clear();
                            prompts.mask_strokes.clear();
                        }
                    }
                });
                self.preview.set(None);
            }
            SegmentationCommand::PromptUndo => {
                if let Some(previous) = self.prompt_undo.write().pop() {
                    self.prompt_redo.write().push(self.prompts.get_untracked());
                    self.prompts.set(previous);
                    self.preview.set(None);
                }
            }
            SegmentationCommand::PromptRedo => {
                if let Some(next) = self.prompt_redo.write().pop() {
                    self.prompt_undo.write().push(self.prompts.get_untracked());
                    self.prompts.set(next);
                    self.preview.set(None);
                }
            }
            SegmentationCommand::PromptHistoryCleared => {
                self.prompt_undo.set(Vec::new());
                self.prompt_redo.set(Vec::new());
            }
            SegmentationCommand::PromptMaskSessionChanged(value) => {
                self.prompts.update(|prompts| prompts.mask_session = value)
            }
            SegmentationCommand::CorrectionsLoaded(value) => self.corrections.set(value),
            SegmentationCommand::CorrectionRedoLoaded(value) => self.correction_redo.set(value),
            SegmentationCommand::CorrectionAdded(value) => {
                self.corrections.update(|items| items.push(value));
                self.correction_redo.set(Vec::new());
            }
            SegmentationCommand::CorrectionUndo => {
                if let Some(value) = self.corrections.write().pop() {
                    self.correction_redo.write().push(value);
                }
            }
            SegmentationCommand::CorrectionRedo => {
                if let Some(value) = self.correction_redo.write().pop() {
                    self.corrections.write().push(value);
                }
            }
            SegmentationCommand::CorrectionsCleared => {
                self.corrections.set(Vec::new());
                self.correction_redo.set(Vec::new());
            }
            SegmentationCommand::MaskSessionChanged(value) => self.mask_session.set(value),
            SegmentationCommand::BrushDiameterSet(value) => {
                self.brush_diameter.set(value.clamp(2.0, 512.0))
            }
            SegmentationCommand::BrushDiameterScaled(factor) => self
                .brush_diameter
                .update(|value| *value = (*value * factor).clamp(2.0, 512.0)),
            SegmentationCommand::ResultNamed(value) => self.result_name.set(value),
            SegmentationCommand::AcceptModeSelected(value) => self.accept_mode.set(value),
            SegmentationCommand::LabelIdSelected(value) => self.label_id.set(value.max(1)),
            SegmentationCommand::PreviewChanged(value) => self.preview.set(value),
            SegmentationCommand::CandidateSelected(value) => self.candidate.set(value),
            SegmentationCommand::InferenceChanged(value) => self.inference.set(value),
            SegmentationCommand::PropagationChanged(value) => self.propagation.set(value),
            SegmentationCommand::PropagationPreviewSelected(value) => {
                self.propagation_preview_z.set(value)
            }
            SegmentationCommand::PropagationMasksLoaded(value) => self.propagation_masks.set(value),
            SegmentationCommand::PropagationMaskRecorded(value) => {
                self.propagation_masks.update(|items| {
                    items.retain(|(_, loaded, _)| *loaded != value.1);
                    items.push(value);
                    items.sort_unstable_by_key(|(_, z, _)| *z);
                })
            }
            SegmentationCommand::PropagationRangeStart(value) => self.z_start.set(value),
            SegmentationCommand::PropagationRangeEnd(value) => self.z_end.set(value),
            SegmentationCommand::PropagationDirectionSelected(value) => self.direction.set(value),
            SegmentationCommand::AreaSaveInflightChanged(value) => {
                self.area_save_inflight.set(value)
            }
            SegmentationCommand::AreaSaveDirtyChanged(value) => self.area_save_dirty.set(value),
            SegmentationCommand::AreaContextMenuChanged(value) => self.area_context_menu.set(value),
            SegmentationCommand::PreviewAfterSaveChanged(value) => {
                self.preview_after_save.set_value(value)
            }
            SegmentationCommand::MaskTilesLoaded(value) => self.mask_tiles.set_value(value),
            SegmentationCommand::PropagationGenerationSet(value) => {
                self.propagation_generation.set_value(value)
            }
            SegmentationCommand::PropagationGenerationAdvanced => self
                .propagation_generation
                .update_value(|value| *value = value.wrapping_add(1)),
        }
    }
}

impl SegmentationDomainStore {
    pub(super) fn work_areas_generation(self) -> u64 {
        self.work_areas_generation.get_value()
    }
    pub(super) fn preview_after_save(self) -> bool {
        self.preview_after_save.get_value()
    }
    pub(super) fn mask_tiles(self) -> HashMap<(u32, u32), SamMaskTilePlanes> {
        self.mask_tiles.get_value()
    }
    pub(super) fn propagation_generation(self) -> u64 {
        self.propagation_generation.get_value()
    }

    pub fn new() -> Self {
        Self {
            models: RwSignal::new(Vec::new()),
            snapshots: RwSignal::new(Vec::new()),
            model_revision_id: RwSignal::new(None),
            label_schema: RwSignal::new(default_sam_label_schema()),
            active_class_id: RwSignal::new(1),
            work_areas: RwSignal::new(Vec::new()),
            work_area: RwSignal::new(None),
            prompts: RwSignal::new(SamPromptSet {
                revision: 0,
                z: 0,
                points: Vec::new(),
                boxes: Vec::new(),
                mask_strokes: Vec::new(),
                mask_session: None,
            }),
            prompt_undo: RwSignal::new(Vec::new()),
            prompt_redo: RwSignal::new(Vec::new()),
            corrections: RwSignal::new(Vec::new()),
            correction_redo: RwSignal::new(Vec::new()),
            mask_session: RwSignal::new(None),
            brush_diameter: RwSignal::new(24.0),
            result_name: RwSignal::new("sam-result".into()),
            accept_mode: RwSignal::new(SamAcceptMode::NewResult),
            label_id: RwSignal::new(1),
            preview: RwSignal::new(None),
            candidate: RwSignal::new(0),
            inference: RwSignal::new(false),
            propagation: RwSignal::new(None),
            propagation_preview_z: RwSignal::new(None),
            propagation_masks: RwSignal::new(Vec::new()),
            z_start: RwSignal::new(0),
            z_end: RwSignal::new(0),
            direction: RwSignal::new(SamPropagationDirection::Both),
            work_areas_generation: StoredValue::new(0),
            area_save_inflight: RwSignal::new(false),
            area_save_dirty: RwSignal::new(false),
            preview_after_save: StoredValue::new(false),
            mask_tiles: StoredValue::new(HashMap::new()),
            propagation_generation: StoredValue::new(0),
            area_context_menu: RwSignal::new(None),
        }
    }
}
