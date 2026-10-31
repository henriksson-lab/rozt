use super::{
    feature_store::{Label3dMode, LayerId},
    MergePick,
};
use crate::api::{LabelInspection, LabelSummary, ReviewSummary, SegmentMapStatus};

/// Read-only join returned to components. Ownership lives in three keyed stores; this value is a
/// snapshot and deliberately has no `DerefMut` escape hatch.
#[derive(Clone, Debug, PartialEq)]
pub struct LabelUiState {
    pub id: LayerId,
    pub summary: LabelSummary,
    pub selected: Option<LabelInspection>,
    pub additional_selected: Vec<LabelInspection>,
    pub review: Option<ReviewSummary>,
    pub segment_map: Option<SegmentMapStatus>,
    pub merge_pick: Option<MergePick>,
    pub expanded: bool,
    pub visible: bool,
    pub opacity: f64,
    pub color_domain: Option<ngff_label_map::DomainId>,
    pub outline: bool,
    pub hover_outline: bool,
    pub show_fragments: bool,
    pub isolate: bool,
    pub all_3d: Label3dMode,
    pub selected_3d: Label3dMode,
    pub selected_3d_color: Option<[u8; 3]>,
    pub toggled_only: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FeatureManifestSnapshot {
    pub id: LayerId,
    pub summary: LabelSummary,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LayerRuntime {
    pub selected: Option<LabelInspection>,
    pub additional_selected: Vec<LabelInspection>,
    pub review: Option<ReviewSummary>,
    pub segment_map: Option<SegmentMapStatus>,
    pub merge_pick: Option<MergePick>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LayerPresentation {
    pub expanded: bool,
    pub visible: bool,
    pub opacity: f64,
    pub color_domain: Option<ngff_label_map::DomainId>,
    pub outline: bool,
    pub hover_outline: bool,
    pub show_fragments: bool,
    pub isolate: bool,
    pub all_3d: Label3dMode,
    pub selected_3d: Label3dMode,
    pub selected_3d_color: Option<[u8; 3]>,
    pub toggled_only: bool,
}

impl LabelUiState {
    pub(super) fn id(&self) -> &LayerId {
        &self.id
    }
    pub(super) fn selections(&self) -> impl Iterator<Item = &LabelInspection> {
        self.additional_selected.iter().chain(self.selected.iter())
    }
    pub(super) fn replace_manifest(&mut self, summary: LabelSummary) {
        self.summary = summary;
    }
    pub(super) fn select_inspection(&mut self, value: LabelInspection, additive: bool) {
        if value.id == 0 {
            if !additive {
                self.selected = None;
                self.additional_selected.clear();
            }
        } else if !additive {
            self.selected = Some(value);
            self.additional_selected.clear();
        } else if self.selected.as_ref().is_some_and(|v| v.id == value.id) {
            self.selected = self.additional_selected.pop();
        } else if let Some(index) = self
            .additional_selected
            .iter()
            .position(|v| v.id == value.id)
        {
            self.additional_selected.remove(index);
        } else if let Some(previous) = self.selected.replace(value) {
            self.additional_selected.push(previous);
        }
    }

    pub(super) fn into_domains(self) -> (FeatureManifestSnapshot, LayerRuntime, LayerPresentation) {
        let manifest = FeatureManifestSnapshot {
            id: self.id,
            summary: self.summary,
        };
        let runtime = LayerRuntime {
            selected: self.selected,
            additional_selected: self.additional_selected,
            review: self.review,
            segment_map: self.segment_map,
            merge_pick: self.merge_pick,
        };
        let presentation = LayerPresentation {
            expanded: self.expanded,
            visible: self.visible,
            opacity: self.opacity,
            color_domain: self.color_domain,
            outline: self.outline,
            hover_outline: self.hover_outline,
            show_fragments: self.show_fragments,
            isolate: self.isolate,
            all_3d: self.all_3d,
            selected_3d: self.selected_3d,
            selected_3d_color: self.selected_3d_color,
            toggled_only: self.toggled_only,
        };
        (manifest, runtime, presentation)
    }

    pub(super) fn join(
        manifest: FeatureManifestSnapshot,
        runtime: LayerRuntime,
        presentation: LayerPresentation,
    ) -> Self {
        Self {
            id: manifest.id,
            summary: manifest.summary,
            selected: runtime.selected,
            additional_selected: runtime.additional_selected,
            review: runtime.review,
            segment_map: runtime.segment_map,
            merge_pick: runtime.merge_pick,
            expanded: presentation.expanded,
            visible: presentation.visible,
            opacity: presentation.opacity,
            color_domain: presentation.color_domain,
            outline: presentation.outline,
            hover_outline: presentation.hover_outline,
            show_fragments: presentation.show_fragments,
            isolate: presentation.isolate,
            all_3d: presentation.all_3d,
            selected_3d: presentation.selected_3d,
            selected_3d_color: presentation.selected_3d_color,
            toggled_only: presentation.toggled_only,
        }
    }
}
