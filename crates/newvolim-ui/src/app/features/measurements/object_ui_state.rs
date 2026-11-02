//! Measured-object view state.
use crate::app::features::labels::proofread::ProofContext;
use crate::app::services::feature_store::LayerId;
use crate::measurement_gate::ObjectDisplayMode;
use newvolim_protocol::{
    Axis3, ObjectPoint, ObjectSummary, OrthogonalPlane, PerPlane, ReviewSummary,
};

#[derive(Clone, Debug, PartialEq)]
pub(in crate::app) struct SelectedObjectRecord {
    pub id: u64,
    pub values: serde_json::Value,
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::app) struct ObjectContextMenu {
    pub(in crate::app) client: [i32; 2],
    pub(in crate::app) object_name: String,
    pub(in crate::app) id: u64,
    pub(in crate::app) toggled: bool,
    pub(in crate::app) centroid: [f64; 3],
    pub(in crate::app) label_only: bool,
    pub(in crate::app) proof: Option<ProofContext>,
}

pub(in crate::app) fn typed_object_record(
    summary: &ObjectSummary,
    values: serde_json::Value,
) -> Option<SelectedObjectRecord> {
    let value = summary
        .identity_column
        .as_deref()
        .and_then(|column| values.get(column))
        .or_else(|| values.get("id"))
        .or_else(|| values.get("label_id"))?;
    let id = value
        .as_u64()
        .or_else(|| value.as_i64().and_then(|value| u64::try_from(value).ok()))
        .or_else(|| value.as_str().and_then(|value| value.parse().ok()))?;
    Some(SelectedObjectRecord { id, values })
}

/// Explicit join of the independently-owned manifest, runtime and presentation records.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::app) struct ObjectUiState {
    pub id: LayerId,
    pub summary: ObjectSummary,
    pub plane_points: PerPlane<Vec<ObjectPoint>>,
    pub plane_totals: PerPlane<usize>,
    pub plane_too_dense: PerPlane<bool>,
    pub plane_decimated: PerPlane<bool>,
    pub selected: Option<SelectedObjectRecord>,
    pub review: Option<ReviewSummary>,
    pub expanded: bool,
    pub visible: bool,
    pub color: [u8; 3],
    pub opacity: f64,
    pub size: f64,
    pub slab: f64,
    pub color_by: Option<usize>,
    pub size_by: Option<usize>,
    pub filters: Vec<Option<[f64; 2]>>,
    pub categorical: bool,
    pub isolate_selected_3d: bool,
    pub display_mode: ObjectDisplayMode,
}

pub(in crate::app) fn selected_object_id(layer: &ObjectUiState) -> Option<u64> {
    layer.selected.as_ref().map(|selected| selected.id)
}

pub(in crate::app) fn object_supports_cut(has_z: bool, plane: OrthogonalPlane) -> bool {
    has_z || plane.axes().2 != Axis3::Z.index()
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::app) struct ObjectManifestSnapshot {
    pub id: LayerId,
    pub summary: ObjectSummary,
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::app) struct ObjectRuntime {
    pub plane_points: PerPlane<Vec<ObjectPoint>>,
    pub plane_totals: PerPlane<usize>,
    pub plane_too_dense: PerPlane<bool>,
    pub plane_decimated: PerPlane<bool>,
    pub selected: Option<SelectedObjectRecord>,
    pub review: Option<ReviewSummary>,
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::app) struct ObjectPresentation {
    pub expanded: bool,
    pub visible: bool,
    pub color: [u8; 3],
    pub opacity: f64,
    pub size: f64,
    pub slab: f64,
    pub color_by: Option<usize>,
    pub size_by: Option<usize>,
    pub filters: Vec<Option<[f64; 2]>>,
    pub categorical: bool,
    pub isolate_selected_3d: bool,
    pub display_mode: ObjectDisplayMode,
}

impl ObjectUiState {
    pub(in crate::app) fn id(&self) -> &LayerId {
        &self.id
    }
    pub(in crate::app) fn replace_manifest(&mut self, summary: ObjectSummary) {
        self.summary = summary;
    }
    pub(in crate::app) fn into_domains(
        self,
    ) -> (ObjectManifestSnapshot, ObjectRuntime, ObjectPresentation) {
        let manifest = ObjectManifestSnapshot {
            id: self.id,
            summary: self.summary,
        };
        let runtime = ObjectRuntime {
            plane_points: self.plane_points,
            plane_totals: self.plane_totals,
            plane_too_dense: self.plane_too_dense,
            plane_decimated: self.plane_decimated,
            selected: self.selected,
            review: self.review,
        };
        let presentation = ObjectPresentation {
            expanded: self.expanded,
            visible: self.visible,
            color: self.color,
            opacity: self.opacity,
            size: self.size,
            slab: self.slab,
            color_by: self.color_by,
            size_by: self.size_by,
            filters: self.filters,
            categorical: self.categorical,
            isolate_selected_3d: self.isolate_selected_3d,
            display_mode: self.display_mode,
        };
        (manifest, runtime, presentation)
    }
    pub(in crate::app) fn join(
        manifest: ObjectManifestSnapshot,
        runtime: ObjectRuntime,
        presentation: ObjectPresentation,
    ) -> Self {
        Self {
            id: manifest.id,
            summary: manifest.summary,
            plane_points: runtime.plane_points,
            plane_totals: runtime.plane_totals,
            plane_too_dense: runtime.plane_too_dense,
            plane_decimated: runtime.plane_decimated,
            selected: runtime.selected,
            review: runtime.review,
            expanded: presentation.expanded,
            visible: presentation.visible,
            color: presentation.color,
            opacity: presentation.opacity,
            size: presentation.size,
            slab: presentation.slab,
            color_by: presentation.color_by,
            size_by: presentation.size_by,
            filters: presentation.filters,
            categorical: presentation.categorical,
            isolate_selected_3d: presentation.isolate_selected_3d,
            display_mode: presentation.display_mode,
        }
    }
}
