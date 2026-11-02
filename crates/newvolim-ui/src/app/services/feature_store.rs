//! Dataset-derived feature domain service state.

mod commands;
mod reducers;

pub(in crate::app) use commands::{
    FeatureCommand, FeatureEffects, LabelCommand, MeasurementPresentationCommand, ObjectCommand,
    ProofreadCommand, TrackingCommand, VesselCommand,
};

use crate::app::features::labels::ui_state::{
    FeatureManifestSnapshot, LabelUiState, LayerPresentation, LayerRuntime,
};
use crate::label_presentation::Label3dMode;
use crate::tracking_state::{self, SeriesMode, TrackScope};
use crate::tracking_state::{SeriesState, TrackSelection, TrailSettings};
use crate::transport::tracking::PaneTrails;
use leptos::prelude::*;
use newvolim_protocol::{
    LabelInspection, LineageComponent, LineageResponse, OrthogonalPlane, PerPlane, RegionCount,
    SegmentationSummary, TrackingSummary, TrashEntry,
};
use std::collections::HashMap;
use std::sync::Arc;

use newvolim_protocol::OrthogonalPlane as Plane;

/// Stable identity for a feature layer inside one published dataset workspace. Layer names are
/// part of the NGFF path contract; display labels must never be used as mutation selectors.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(in crate::app) struct LayerId(Arc<str>);

impl LayerId {
    pub fn new(value: impl Into<Arc<str>>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[cfg(test)]
mod write_boundary_tests {
    #[test]
    fn domain_stores_do_not_export_field_shaped_mutators() {
        for source in [
            include_str!("feature_store.rs"),
            include_str!("measurement_store.rs"),
            include_str!("segmentation_store.rs"),
            include_str!("render_store.rs"),
        ] {
            let field_setter = ["pub(in crate::app) fn ", "set_"].concat();
            let field_updater = ["pub(in crate::app) fn ", "update_"].concat();
            let old_macro = ["rw_", "accessors"].concat();
            assert!(!source.contains(&field_setter));
            assert!(!source.contains(&field_updater));
            assert!(!source.contains(&old_macro));
        }

        let feature_source = include_str!("feature_store.rs");
        for prefix in ["set_", "update_", "replace_", "edit_", "bump_"] {
            let forbidden = ["pub(in crate::app) fn ", prefix].concat();
            assert!(
                !feature_source.contains(&forbidden),
                "FeatureDomainStore must be mutated through exhaustive commands, not {prefix}* methods"
            );
        }
    }
}

impl From<&LabelUiState> for LayerId {
    fn from(layer: &LabelUiState) -> Self {
        layer.id().clone()
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
struct LabelLayerAuthorities {
    order: Vec<LayerId>,
    manifests: HashMap<LayerId, FeatureManifestSnapshot>,
    runtimes: HashMap<LayerId, LayerRuntime>,
    presentations: HashMap<LayerId, LayerPresentation>,
}

impl LabelLayerAuthorities {
    fn from_joined(layers: Vec<LabelUiState>) -> Self {
        let mut state = Self::default();
        for layer in layers {
            let (manifest, runtime, presentation) = layer.into_domains();
            let id = manifest.id.clone();
            state.order.push(id.clone());
            state.manifests.insert(id.clone(), manifest);
            state.runtimes.insert(id.clone(), runtime);
            state.presentations.insert(id, presentation);
        }
        state
    }

    fn joined(&self) -> Vec<LabelUiState> {
        self.order
            .iter()
            .filter_map(|id| {
                Some(LabelUiState::join(
                    self.manifests.get(id)?.clone(),
                    self.runtimes.get(id)?.clone(),
                    self.presentations.get(id)?.clone(),
                ))
            })
            .collect()
    }
}

/// Keyed label authority. `update` is an atomic compatibility transaction: callers may edit a
/// joined snapshot, but the committed state is immediately decomposed into the three domains.
#[derive(Clone, Copy)]
pub(in crate::app) struct LabelLayerStore(RwSignal<LabelLayerAuthorities>);

impl LabelLayerStore {
    fn new() -> Self {
        Self(RwSignal::new(LabelLayerAuthorities::default()))
    }
    pub fn get(self) -> Vec<LabelUiState> {
        self.0.get().joined()
    }
    pub fn get_untracked(self) -> Vec<LabelUiState> {
        self.0.get_untracked().joined()
    }
    fn reconcile_discovery(self, layers: Vec<LabelUiState>) {
        self.0.set(LabelLayerAuthorities::from_joined(layers));
    }
    fn update_runtime(
        self,
        layer: &LayerId,
        edit: impl FnOnce(&FeatureManifestSnapshot, &mut LayerRuntime),
    ) {
        self.0.update(|state| {
            if let (Some(manifest), Some(runtime)) =
                (state.manifests.get(layer), state.runtimes.get_mut(layer))
            {
                edit(manifest, runtime)
            }
        });
    }
    fn update_all_runtime(self, mut edit: impl FnMut(&FeatureManifestSnapshot, &mut LayerRuntime)) {
        self.0.update(|state| {
            for id in state.order.clone() {
                if let (Some(manifest), Some(runtime)) =
                    (state.manifests.get(&id), state.runtimes.get_mut(&id))
                {
                    edit(manifest, runtime);
                }
            }
        });
    }
    fn update_presentation(self, layer: &LayerId, edit: impl FnOnce(&mut LayerPresentation)) {
        self.0.update(|state| {
            if let Some(value) = state.presentations.get_mut(layer) {
                edit(value)
            }
        });
    }
}

pub(in crate::app) fn label3d_mode_control(value: Label3dMode) -> &'static str {
    match value {
        Label3dMode::Hidden => "none",
        Label3dMode::Filled { .. } => "filled",
        Label3dMode::Surface {
            exclude_volume_boundary: false,
            ..
        } => "surface-edge",
        Label3dMode::Surface {
            exclude_volume_boundary: true,
            ..
        } => "surface-inner",
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub(in crate::app) struct LabelContentRevision(u64);
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub(in crate::app) struct LabelPresentationRevision(pub(in crate::app) u64);

impl LabelContentRevision {
    pub fn value(self) -> u64 {
        self.0
    }

    fn next(self) -> Self {
        Self(self.0.wrapping_add(1))
    }
}

#[derive(Clone, Copy)]
pub(in crate::app) struct FeatureDomainStore {
    /// Changes only when stored label pixels change. Visibility, selection and styling must not
    /// invalidate immutable raw label tiles.
    label_content_revision: RwSignal<LabelContentRevision>,
    label_presentation_revision: RwSignal<LabelPresentationRevision>,
    vessel_trace: RwSignal<crate::vessel_workspace::TraceWorkspace>,
    label_layers: LabelLayerStore,
    hovered_labels: RwSignal<Vec<(String, LabelInspection)>>,
    hovered_label_position: RwSignal<Option<(Plane, [u32; 3])>>,
    segmentations: RwSignal<Vec<SegmentationSummary>>,
    segmentation_trash: RwSignal<Vec<TrashEntry>>,
    region_counts: RwSignal<Vec<RegionCount>>,
    label_hover_generation: StoredValue<u64>,
    tracking: RwSignal<Vec<TrackingSummary>>,
    selected_track: RwSignal<Option<TrackSelection>>,
    track_lineage: RwSignal<Option<LineageResponse>>,
    lineage_overview: RwSignal<Vec<LineageComponent>>,
    trail_settings: RwSignal<TrailSettings>,
    tracking_label_styles: StoredValue<Option<tracking_state::TrackingLabelStyles>>,
    trails: RwSignal<PerPlane<PaneTrails>>,
    series: RwSignal<SeriesState>,
    trail_generation: StoredValue<PerPlane<u64>>,
}

fn invalidate_vessel_edit(workspace: &mut crate::vessel_workspace::TraceWorkspace) {
    workspace.invalidate_edit();
}

macro_rules! feature_read_accessors {
    ($(($read:ident, $field:ident, $ty:ty)),+ $(,)?) => {$(
        pub(in crate::app) fn $read(self) -> ReadSignal<$ty> { self.$field.read_only() }
    )+};
}

impl FeatureDomainStore {
    feature_read_accessors!(
        (
            label_content_revision,
            label_content_revision,
            LabelContentRevision
        ),
        (
            label_presentation_revision,
            label_presentation_revision,
            LabelPresentationRevision
        ),
        (
            vessel_trace,
            vessel_trace,
            crate::vessel_workspace::TraceWorkspace
        ),
        (
            hovered_labels,
            hovered_labels,
            Vec<(String, LabelInspection)>
        ),
        (
            hovered_label_position,
            hovered_label_position,
            Option<(Plane, [u32; 3])>
        ),
        (segmentations, segmentations, Vec<SegmentationSummary>),
        (segmentation_trash, segmentation_trash, Vec<TrashEntry>),
        (region_counts, region_counts, Vec<RegionCount>),
        (tracking, tracking, Vec<TrackingSummary>),
        (selected_track, selected_track, Option<TrackSelection>),
        (track_lineage, track_lineage, Option<LineageResponse>),
        (lineage_overview, lineage_overview, Vec<LineageComponent>),
        (trail_settings, trail_settings, TrailSettings),
        (trails, trails, PerPlane<PaneTrails>),
        (series, series, SeriesState),
    );

    pub(in crate::app) fn label_layers(self) -> LabelLayerStore {
        self.label_layers
    }
    pub(in crate::app) fn label_hover_generation(self) -> u64 {
        self.label_hover_generation.get_value()
    }
    pub(in crate::app) fn tracking_label_styles(
        self,
    ) -> Option<tracking_state::TrackingLabelStyles> {
        self.tracking_label_styles.get_value()
    }
    pub(in crate::app) fn trail_generation(self) -> PerPlane<u64> {
        self.trail_generation.get_value()
    }
    pub fn new() -> Self {
        Self {
            label_content_revision: RwSignal::new(LabelContentRevision::default()),
            label_presentation_revision: RwSignal::new(LabelPresentationRevision::default()),
            vessel_trace: RwSignal::new(crate::vessel_workspace::TraceWorkspace::default()),
            label_layers: LabelLayerStore::new(),
            hovered_labels: RwSignal::new(Vec::new()),
            hovered_label_position: RwSignal::new(None),
            segmentations: RwSignal::new(Vec::new()),
            segmentation_trash: RwSignal::new(Vec::new()),
            region_counts: RwSignal::new(Vec::new()),
            label_hover_generation: StoredValue::new(0),
            tracking: RwSignal::new(Vec::new()),
            selected_track: RwSignal::new(None),
            track_lineage: RwSignal::new(None),
            lineage_overview: RwSignal::new(Vec::new()),
            trail_settings: RwSignal::new(TrailSettings::default()),
            tracking_label_styles: StoredValue::new(None),
            trails: RwSignal::new(PerPlane::from_fn(|_| PaneTrails::default())),
            series: RwSignal::new(SeriesState::default()),
            trail_generation: StoredValue::new(PerPlane::from_fn(|_| 0)),
        }
    }

}
