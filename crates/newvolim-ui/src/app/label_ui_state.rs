// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use super::*;

#[derive(Clone, Debug, PartialEq)]
pub struct LabelUiState {
    pub summary: LabelSummary,
    /// Kept with the layer so periodic review refreshes do not collapse its controls.
    pub expanded: bool,
    pub visible: bool,
    pub opacity: f64,
    /// Identity domain used for deterministic label colors; `None` uses the display domain.
    pub color_domain: Option<ngff_label_map::DomainId>,
    pub outline: bool,
    /// Draw the boundary of the label currently beneath the pointer without outlining every ID.
    pub hover_outline: bool,
    /// Tint source fragments and draw their internal seams for this label layer.
    pub show_fragments: bool,
    pub isolate: bool,
    /// Render every nonzero identity from this label layer in the 3D pane.
    pub show_all_3d: bool,
    pub all_3d_surface_only: bool,
    pub all_3d_excludes_volume_boundary: bool,
    pub shade_all_3d: bool,
    /// Render the selected mask's sampled voxel surface in the 3D pane.
    pub highlight_selected_3d: bool,
    /// Custom RGB colour for selected labels in 3D. `None` uses each identity's label colour.
    pub selected_3d_color: Option<[u8; 3]>,
    /// Colour the sampled surface using normals derived from the mask boundary.
    pub shade_selected_3d: bool,
    /// Hide intensity volume rendering while this selected surface is enabled.
    pub selected_surface_only: bool,
    pub selected_surface_excludes_volume_boundary: bool,
    /// Most recently selected identity; mask editing commands operate on this one.
    pub selected: Option<LabelInspection>,
    /// Other identities retained by Shift-click selection.
    pub additional_selected: Vec<LabelInspection>,
    pub review: Option<ReviewSummary>,
    pub toggled_only: bool,
    /// The fragment -> segment map's status; `None` until fetched.
    pub segment_map: Option<SegmentMapStatus>,
    /// The merge tool's progress, when it is active.
    pub merge_pick: Option<MergePick>,
}

impl LabelUiState {
    pub(super) fn selections(&self) -> impl Iterator<Item = &LabelInspection> {
        self.additional_selected.iter().chain(self.selected.iter())
    }

    pub(super) fn select_inspection(&mut self, value: LabelInspection, additive: bool) {
        if value.id == 0 {
            if !additive {
                self.selected = None;
                self.additional_selected.clear();
            }
            return;
        }
        if !additive {
            self.selected = Some(value);
            self.additional_selected.clear();
            return;
        }
        if self
            .selected
            .as_ref()
            .is_some_and(|selected| selected.id == value.id)
        {
            self.selected = self.additional_selected.pop();
        } else if let Some(index) = self
            .additional_selected
            .iter()
            .position(|selected| selected.id == value.id)
        {
            self.additional_selected.remove(index);
        } else {
            if let Some(previous) = self.selected.replace(value) {
                self.additional_selected.push(previous);
            }
        }
    }

    pub(super) fn selection_variants(&self) -> Vec<Self> {
        self.selections()
            .cloned()
            .map(|selected| {
                let mut layer = self.clone();
                layer.selected = Some(selected);
                layer.additional_selected.clear();
                layer
            })
            .collect()
    }
}
