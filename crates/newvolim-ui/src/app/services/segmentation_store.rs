//! Interactive segmentation/model workspace service.

use crate::segmentation_state::PromptEdit as SamPromptEdit;
use crate::segmentation_state::{
    record_propagation_mask, upsert_work_area, CorrectionHistory, PromptCommand, PromptHistory,
};
use leptos::prelude::*;
use newvolim_protocol::{
    AnnotationClassSchema, AnnotationSnapshotSummary, SamAcceptMode, SamMaskSessionState,
    SamMaskStroke, SamMaskTilePlanes, SamPreviewResponse, SamPromptSet, SamPropagationDirection,
    SamPropagationStatus, SamRleMask, SamWorkArea, SegmentationModelRevision,
};
use std::collections::HashMap;

fn default_sam_label_schema() -> AnnotationClassSchema {
    AnnotationClassSchema {
        schema_id: "rozt-annotation-types".into(),
        revision_id: "initial".into(),
        name: "Annotation types".into(),
        classes: vec![newvolim_protocol::AnnotationClassDefinition {
            class_id: 1,
            name: "Object".into(),
            color_rgba: [55, 196, 255, 255],
            parent_class_id: None,
            description: None,
            ontology_term: None,
            disabled: false,
        }],
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::app) struct SamAreaContextMenu {
    pub client: [i32; 2],
    pub id: String,
    pub name: String,
    pub point_index: Option<usize>,
}

#[derive(Clone, Copy)]
pub(in crate::app) struct SegmentationDomainStore {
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
pub(in crate::app) enum SegmentationCommand {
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
    PromptMaskSessionChanged(Option<newvolim_protocol::SamMaskSessionRef>),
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

macro_rules! segmentation_reads {
    ($(($read:ident, $field:ident, $ty:ty)),+ $(,)?) => {$(
        pub(in crate::app) fn $read(self) -> ReadSignal<$ty> { self.$field.read_only() }
    )+};
}

impl SegmentationDomainStore {
    fn prompt_history(self) -> PromptHistory {
        PromptHistory {
            current: self.prompts.get_untracked(),
            undo: self.prompt_undo.get_untracked(),
            redo: self.prompt_redo.get_untracked(),
        }
    }

    fn apply_prompt(self, command: PromptCommand) {
        let mut state = self.prompt_history();
        state.apply(command);
        self.prompts.set(state.current);
        self.prompt_undo.set(state.undo);
        self.prompt_redo.set(state.redo);
        self.preview.set(None);
    }

    fn correction_history(self) -> CorrectionHistory {
        CorrectionHistory {
            applied: self.corrections.get_untracked(),
            redo: self.correction_redo.get_untracked(),
        }
    }

    fn apply_corrections(self, edit: impl FnOnce(&mut CorrectionHistory)) {
        let mut state = self.correction_history();
        edit(&mut state);
        self.corrections.set(state.applied);
        self.correction_redo.set(state.redo);
    }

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

    pub(in crate::app) fn apply(self, command: SegmentationCommand) {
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
            SegmentationCommand::WorkAreaUpserted(value) => self
                .work_areas
                .update(|areas| upsert_work_area(areas, value)),
            SegmentationCommand::WorkAreasGenerationSet(value) => {
                self.work_areas_generation.set_value(value)
            }
            SegmentationCommand::WorkAreasGenerationAdvanced => self
                .work_areas_generation
                .update_value(|value| *value = value.wrapping_add(1)),
            SegmentationCommand::PromptsRestored(value) => {
                self.apply_prompt(PromptCommand::Restore(value))
            }
            SegmentationCommand::PromptEdited { z, edit } => {
                self.apply_prompt(PromptCommand::Edit { z, edit });
                super::app_history::record(super::app_history::HistoryFeature::SamPrompt, "Edit SAM prompts");
            }
            SegmentationCommand::PromptUndo => self.apply_prompt(PromptCommand::Undo),
            SegmentationCommand::PromptRedo => self.apply_prompt(PromptCommand::Redo),
            SegmentationCommand::PromptHistoryCleared => {
                self.apply_prompt(PromptCommand::ClearHistory)
            }
            SegmentationCommand::PromptMaskSessionChanged(value) => {
                self.prompts.update(|prompts| prompts.mask_session = value)
            }
            SegmentationCommand::CorrectionsLoaded(value) => self.corrections.set(value),
            SegmentationCommand::CorrectionRedoLoaded(value) => self.correction_redo.set(value),
            SegmentationCommand::CorrectionAdded(value) => {
                self.apply_corrections(|state| state.add(value));
                super::app_history::record(super::app_history::HistoryFeature::LabelCorrection, "Correct label");
            }
            SegmentationCommand::CorrectionUndo => self.apply_corrections(CorrectionHistory::undo),
            SegmentationCommand::CorrectionRedo => self.apply_corrections(CorrectionHistory::redo),
            SegmentationCommand::CorrectionsCleared => {
                self.apply_corrections(CorrectionHistory::clear)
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
            SegmentationCommand::PropagationMaskRecorded(value) => self
                .propagation_masks
                .update(|items| record_propagation_mask(items, value)),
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
    pub(in crate::app) fn work_areas_generation(self) -> u64 {
        self.work_areas_generation.get_value()
    }
    pub(in crate::app) fn preview_after_save(self) -> bool {
        self.preview_after_save.get_value()
    }
    pub(in crate::app) fn mask_tiles(self) -> HashMap<(u32, u32), SamMaskTilePlanes> {
        self.mask_tiles.get_value()
    }
    pub(in crate::app) fn propagation_generation(self) -> u64 {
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
