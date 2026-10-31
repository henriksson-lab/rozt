//! Dataset-derived labels, segmentations, tracking, and vessel feature state.

use super::tracking_view::{SeriesMode, TrackScope};
use super::{
    tracking_view, vessel_tracing, Arc, FeatureManifestSnapshot, LabelUiState, LayerPresentation,
    LayerRuntime, MergePick, ObjectDisplayMode, ObjectPresentation, Plane, SeriesState,
    TrackSelection, TrailSettings,
};
use crate::api::{
    BandResponse, LabelInspection, LineageComponent, LineageResponse, ObjectPoint, OrthogonalPlane,
    PaneTrails, PerPlane, RegionCount, ReviewSummary, SegmentMapStatus, SegmentationSummary,
    TrackDetail, TrackSeries, TrackingSummary, TrashEntry,
};
use leptos::prelude::*;
use newvolim_protocol::TraceGraphData;
use std::collections::HashMap;
use wasm_bindgen::prelude::*;

/// Stable identity for a feature layer inside one published dataset workspace. Layer names are
/// part of the NGFF path contract; display labels must never be used as mutation selectors.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct LayerId(Arc<str>);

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
            let field_setter = ["pub(super) fn ", "set_"].concat();
            let field_updater = ["pub(super) fn ", "update_"].concat();
            let old_macro = ["rw_", "accessors"].concat();
            assert!(!source.contains(&field_setter));
            assert!(!source.contains(&field_updater));
            assert!(!source.contains(&old_macro));
        }

        let feature_source = include_str!("feature_store.rs");
        for prefix in ["set_", "update_", "replace_", "edit_", "bump_"] {
            let forbidden = ["pub(super) fn ", prefix].concat();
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
pub(super) struct LabelLayerStore(RwSignal<LabelLayerAuthorities>);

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
    fn clear(self) {
        self.0.set(LabelLayerAuthorities::default());
    }
    pub fn with<T>(self, read: impl FnOnce(&Vec<LabelUiState>) -> T) -> T {
        let layers = self.get();
        read(&layers)
    }
    pub fn with_untracked<T>(self, read: impl FnOnce(&Vec<LabelUiState>) -> T) -> T {
        let layers = self.get_untracked();
        read(&layers)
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

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct FeatureEffects {
    pub content_invalidation: bool,
    pub plane_redraw: bool,
    pub volume_rebuild: bool,
    pub marker_refresh: bool,
    pub persistence: bool,
    pub label_presentation: bool,
    pub object_presentation: bool,
    pub tracking_highlight: bool,
    pub tracking_isolation_sync: bool,
    pub tracking_objects_reveal: bool,
    pub trail_reload: bool,
    pub series_reload: bool,
    pub lineage_series_reload: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Label3dMode {
    Hidden,
    Filled {
        shaded: bool,
    },
    Surface {
        exclude_volume_boundary: bool,
        shaded: bool,
    },
}

impl Label3dMode {
    pub fn visible(self) -> bool {
        self != Self::Hidden
    }
    pub fn surface_only(self) -> bool {
        matches!(self, Self::Surface { .. })
    }
    pub fn excludes_boundary(self) -> bool {
        matches!(
            self,
            Self::Surface {
                exclude_volume_boundary: true,
                ..
            }
        )
    }
    pub fn shaded(self) -> bool {
        match self {
            Self::Hidden => false,
            Self::Filled { shaded } | Self::Surface { shaded, .. } => shaded,
        }
    }
    pub fn with_shading(self, shaded: bool) -> Self {
        match self {
            Self::Hidden => Self::Hidden,
            Self::Filled { .. } => Self::Filled { shaded },
            Self::Surface {
                exclude_volume_boundary,
                ..
            } => Self::Surface {
                exclude_volume_boundary,
                shaded,
            },
        }
    }
    pub fn from_control(value: &str) -> Self {
        match value {
            "filled" => Self::Filled { shaded: true },
            "surface-edge" => Self::Surface {
                exclude_volume_boundary: false,
                shaded: true,
            },
            "surface-inner" => Self::Surface {
                exclude_volume_boundary: true,
                shaded: true,
            },
            _ => Self::Hidden,
        }
    }
}
pub(super) fn label3d_mode_control(value: Label3dMode) -> &'static str {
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

impl FeatureEffects {
    pub(super) const PLANE: Self = Self {
        content_invalidation: false,
        plane_redraw: true,
        volume_rebuild: false,
        marker_refresh: false,
        persistence: true,
        label_presentation: false,
        object_presentation: false,
        tracking_highlight: false,
        tracking_isolation_sync: false,
        tracking_objects_reveal: false,
        trail_reload: false,
        series_reload: false,
        lineage_series_reload: false,
    };
    pub(super) const VOLUME: Self = Self {
        content_invalidation: false,
        plane_redraw: false,
        volume_rebuild: true,
        marker_refresh: true,
        persistence: true,
        label_presentation: false,
        object_presentation: false,
        tracking_highlight: false,
        tracking_isolation_sync: false,
        tracking_objects_reveal: false,
        trail_reload: false,
        series_reload: false,
        lineage_series_reload: false,
    };
    pub(super) const BOTH: Self = Self {
        content_invalidation: false,
        plane_redraw: true,
        volume_rebuild: true,
        marker_refresh: true,
        persistence: true,
        label_presentation: false,
        object_presentation: false,
        tracking_highlight: false,
        tracking_isolation_sync: false,
        tracking_objects_reveal: false,
        trail_reload: false,
        series_reload: false,
        lineage_series_reload: false,
    };

    pub fn merge(self, other: Self) -> Self {
        Self {
            content_invalidation: self.content_invalidation || other.content_invalidation,
            plane_redraw: self.plane_redraw || other.plane_redraw,
            volume_rebuild: self.volume_rebuild || other.volume_rebuild,
            marker_refresh: self.marker_refresh || other.marker_refresh,
            persistence: self.persistence || other.persistence,
            label_presentation: self.label_presentation || other.label_presentation,
            object_presentation: self.object_presentation || other.object_presentation,
            tracking_highlight: self.tracking_highlight || other.tracking_highlight,
            tracking_isolation_sync: self.tracking_isolation_sync || other.tracking_isolation_sync,
            tracking_objects_reveal: self.tracking_objects_reveal || other.tracking_objects_reveal,
            trail_reload: self.trail_reload || other.trail_reload,
            series_reload: self.series_reload || other.series_reload,
            lineage_series_reload: self.lineage_series_reload || other.lineage_series_reload,
        }
    }
    fn with_revisions(mut self, label: bool, object: bool) -> Self {
        self.label_presentation = label;
        self.object_presentation = object;
        self
    }
    pub(super) fn label(self) -> Self {
        self.with_revisions(true, false)
    }
    pub(super) fn object(self) -> Self {
        self.with_revisions(false, true)
    }
}

/// Presentation commands are the only place where their render effects are specified. This
/// prevents controls for the same property from forgetting one of cache invalidation/redraw/3D.
pub(super) enum FeatureCommand {
    /// Dataset feature/runtime transitions share this reducer with presentation commands so the
    /// store has one write authority and one typed effect boundary.
    Domain(FeatureDomainCommand),
    ToggleMeasurementExpanded {
        table: String,
    },
    DeleteMeasurementTable {
        table: String,
    },
    SetMeasurementColorBy {
        table: String,
        value: Option<usize>,
    },
    SetMeasurementFilter {
        table: String,
        value: [f64; 2],
    },
    ToggleExpanded {
        layer: LayerId,
    },
    SetVisible {
        layer: LayerId,
        value: bool,
    },
    SetOpacity {
        layer: LayerId,
        value: f64,
    },
    SetOutline {
        layer: LayerId,
        value: bool,
    },
    SetHoverOutline {
        layer: LayerId,
        value: bool,
    },
    SetShowFragments {
        layer: LayerId,
        value: bool,
    },
    SetIsolate {
        layer: LayerId,
        value: bool,
    },
    SetToggledOnly {
        layer: LayerId,
        value: bool,
    },
    SetColorDomain {
        layer: LayerId,
        value: Option<ngff_label_map::DomainId>,
    },
    SetAll3dMode {
        layer: LayerId,
        value: Label3dMode,
    },
    SetShadeAll3d {
        layer: LayerId,
        value: bool,
    },
    SetSelected3dMode {
        layer: LayerId,
        value: Label3dMode,
    },
    SetSelected3dColor {
        layer: LayerId,
        value: Option<[u8; 3]>,
    },
    SetShadeSelected3d {
        layer: LayerId,
        value: bool,
    },
    LabelPresentationChanged {
        layer: LayerId,
        value: LayerPresentation,
    },
    SetMergePick {
        layer: LayerId,
        value: Option<MergePick>,
    },
    SelectLabel {
        layer: LayerId,
        value: LabelInspection,
        additive: bool,
    },
    ClearLabelSelection {
        layer: LayerId,
    },
    SetLabelReview {
        layer: LayerId,
        value: Option<ReviewSummary>,
    },
    SetSegmentMap {
        layer: LayerId,
        value: Option<SegmentMapStatus>,
    },
    LabelSelectionChanged {
        layer: LayerId,
        selected: Option<LabelInspection>,
        additional: Vec<LabelInspection>,
    },
    SetSegmentMapRevision {
        layer: LayerId,
        revision: u64,
    },
    LabelContentChanged {
        layer: LayerId,
    },
    ToggleObjectExpanded {
        layer: LayerId,
    },
    SetObjectVisible {
        layer: LayerId,
        value: bool,
    },
    SetObjectColor {
        layer: LayerId,
        value: [u8; 3],
    },
    SetObjectSize {
        layer: LayerId,
        value: f64,
    },
    SetObjectOpacity {
        layer: LayerId,
        value: f64,
    },
    SetObjectDisplayMode {
        layer: LayerId,
        value: ObjectDisplayMode,
    },
    SetObjectIsolateSelected3d {
        layer: LayerId,
        value: bool,
    },
    SetObjectSlab {
        layer: LayerId,
        value: f64,
    },
    SetObjectCategorical {
        layer: LayerId,
        value: bool,
    },
    SetObjectColorBy {
        layer: LayerId,
        value: Option<usize>,
        categorical: bool,
    },
    SetObjectSizeBy {
        layer: LayerId,
        value: Option<usize>,
    },
    SetObjectFilter {
        layer: LayerId,
        column: usize,
        value: [f64; 2],
    },
    ObjectPresentationChanged {
        layer: LayerId,
        value: ObjectPresentation,
    },
    SetObjectPlaneData {
        layer: LayerId,
        plane: Plane,
        points: Vec<ObjectPoint>,
        total: usize,
        too_dense: bool,
        decimated: bool,
    },
    SetObjectSelection {
        layer: LayerId,
        value: Option<serde_json::Value>,
    },
    SetObjectReview {
        layer: LayerId,
        value: Option<ReviewSummary>,
    },
}

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub(super) struct LabelContentRevision(u64);
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub(super) struct LabelPresentationRevision(pub(super) u64);

impl LabelContentRevision {
    pub fn value(self) -> u64 {
        self.0
    }

    fn next(self) -> Self {
        Self(self.0.wrapping_add(1))
    }
}

#[derive(Clone, Copy)]
pub(super) struct FeatureDomainStore {
    /// Changes only when stored label pixels change. Visibility, selection and styling must not
    /// invalidate immutable raw label tiles.
    label_content_revision: RwSignal<LabelContentRevision>,
    label_presentation_revision: RwSignal<LabelPresentationRevision>,
    vessel_trace: RwSignal<vessel_tracing::TraceWorkspace>,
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
    tracking_label_styles: StoredValue<Option<tracking_view::TrackingLabelStyles>>,
    trails: RwSignal<PerPlane<PaneTrails>>,
    series: RwSignal<SeriesState>,
    trail_generation: StoredValue<PerPlane<u64>>,
}

fn invalidate_vessel_edit(workspace: &mut vessel_tracing::TraceWorkspace) {
    workspace.preview = None;
    workspace.busy = false;
    workspace.edit = None;
    workspace.generation = workspace.generation.wrapping_add(1);
}

/// Every non-presentation mutation of dataset feature state.  Keeping these transitions as data
/// (rather than exporting `RwSignal`s or edit closures) makes the owner the only write authority
/// and gives each asynchronous completion one auditable commit operation.
pub(super) enum FeatureDomainCommand {
    ReconcileLabels(Vec<LabelUiState>),
    LabelPixelsChanged,
    LabelPresentationChanged,
    DiscoverSegmentations(Vec<SegmentationSummary>),
    LoadSegmentationTrash(Vec<TrashEntry>),
    LoadRegionCounts(Vec<RegionCount>),
    DiscoverTracking(Vec<TrackingSummary>),
    TrackSelectionChosen(TrackSelection),
    TrackSelectionCleared,
    TrackingStateReset,
    TrackDetailLoaded {
        track_id: u64,
        detail: TrackDetail,
    },
    TrackScopeChanged(TrackScope),
    TrackLineageLoaded(LineageResponse),
    LoadLineageOverview(Vec<LineageComponent>),
    TrailPathsVisibilityChanged(bool),
    TrailIsolationChanged(bool),
    TrailDriftCompensationChanged(bool),
    TrailsLoaded(PerPlane<PaneTrails>),
    BeginTrailPlane {
        plane: OrthogonalPlane,
        generation: u64,
        clear: bool,
    },
    LoadTrailPlane {
        plane: OrthogonalPlane,
        generation: u64,
        trails: PaneTrails,
    },
    SeriesCleared,
    SeriesModeChanged(SeriesMode),
    SeriesColumnChanged(String),
    BeginSeries {
        mode: SeriesMode,
        column: String,
    },
    CompleteSeries {
        mode: SeriesMode,
        result: Result<(Vec<TrackSeries>, Option<BandResponse>), String>,
    },
    TrackingLabelStylesChanged(Option<tracking_view::TrackingLabelStyles>),
    BindVesselWorkspace(vessel_tracing::TraceWorkspace),
    InvalidateVessel,
    BeginVesselPreview(u64),
    CompleteVesselPreview {
        generation: u64,
        preview: Option<TraceGraphData>,
    },
    ClearVesselPreview,
    LoadVesselEdit {
        sources: Vec<[f64; 3]>,
        targets: Vec<Vec<[f64; 3]>>,
        edit: (u64, u64, String, TraceGraphData),
    },
    AddVesselSource([f64; 3]),
    AddVesselTarget([f64; 3]),
    AddVesselRequired([f64; 3]),
    AddVesselTargetAlternative([f64; 3]),
    UndoVesselRequired,
    ClearVessel,
    BeginLabelHover {
        generation: u64,
    },
    SetLabelHoverPosition {
        generation: u64,
        plane: Plane,
        xyz: [u32; 3],
    },
    PutHoveredLabel {
        layer: String,
        value: LabelInspection,
    },
    RemoveHoveredLabel(String),
    ClearLabelHover,
    ClearAllLabelSelections,
}

impl FeatureDomainCommand {
    /// Effects are classified exhaustively beside the transition vocabulary. Adding a domain
    /// transition therefore requires an explicit decision about its controller work instead of
    /// silently inheriting `FeatureEffects::default()`.
    fn effects(&self) -> FeatureEffects {
        match self {
            Self::TrackScopeChanged(_) => FeatureEffects {
                tracking_highlight: true,
                trail_reload: true,
                volume_rebuild: true,
                ..FeatureEffects::default()
            },
            Self::TrailPathsVisibilityChanged(enabled) => FeatureEffects {
                tracking_objects_reveal: *enabled,
                trail_reload: true,
                volume_rebuild: true,
                ..FeatureEffects::default()
            },
            Self::TrailIsolationChanged(_) => FeatureEffects {
                tracking_highlight: true,
                tracking_isolation_sync: true,
                trail_reload: true,
                ..FeatureEffects::default()
            },
            Self::TrailDriftCompensationChanged(_) => FeatureEffects {
                trail_reload: true,
                volume_rebuild: true,
                ..FeatureEffects::default()
            },
            Self::SeriesModeChanged(_) | Self::SeriesColumnChanged(_) => FeatureEffects {
                series_reload: true,
                ..FeatureEffects::default()
            },
            Self::TrackDetailLoaded { .. } => FeatureEffects {
                tracking_highlight: true,
                trail_reload: true,
                series_reload: true,
                ..FeatureEffects::default()
            },
            Self::TrackLineageLoaded(_) => FeatureEffects {
                tracking_highlight: true,
                trail_reload: true,
                volume_rebuild: true,
                lineage_series_reload: true,
                ..FeatureEffects::default()
            },
            Self::TrackSelectionCleared => FeatureEffects {
                trail_reload: true,
                ..FeatureEffects::default()
            },
            Self::ReconcileLabels(_)
            | Self::LabelPixelsChanged
            | Self::LabelPresentationChanged
            | Self::DiscoverSegmentations(_)
            | Self::LoadSegmentationTrash(_)
            | Self::LoadRegionCounts(_)
            | Self::DiscoverTracking(_)
            | Self::TrackSelectionChosen(_)
            | Self::TrackingStateReset
            | Self::LoadLineageOverview(_)
            | Self::TrailsLoaded(_)
            | Self::BeginTrailPlane { .. }
            | Self::LoadTrailPlane { .. }
            | Self::SeriesCleared
            | Self::BeginSeries { .. }
            | Self::CompleteSeries { .. }
            | Self::TrackingLabelStylesChanged(_)
            | Self::BindVesselWorkspace(_)
            | Self::InvalidateVessel
            | Self::BeginVesselPreview(_)
            | Self::CompleteVesselPreview { .. }
            | Self::ClearVesselPreview
            | Self::LoadVesselEdit { .. }
            | Self::AddVesselSource(_)
            | Self::AddVesselTarget(_)
            | Self::AddVesselRequired(_)
            | Self::AddVesselTargetAlternative(_)
            | Self::UndoVesselRequired
            | Self::ClearVessel
            | Self::BeginLabelHover { .. }
            | Self::SetLabelHoverPosition { .. }
            | Self::PutHoveredLabel { .. }
            | Self::RemoveHoveredLabel(_)
            | Self::ClearLabelHover
            | Self::ClearAllLabelSelections => FeatureEffects::default(),
        }
    }
}

macro_rules! feature_read_accessors {
    ($(($read:ident, $field:ident, $ty:ty)),+ $(,)?) => {$(
        pub(super) fn $read(self) -> ReadSignal<$ty> { self.$field.read_only() }
    )+};
}

impl FeatureDomainStore {
    /// Ergonomic entry point for runtime producers; all writes still pass through the unified
    /// `FeatureCommand` reducer and return the same typed/coalescible effects.
    pub(super) fn dispatch_domain(self, command: FeatureDomainCommand) -> FeatureEffects {
        self.dispatch(&FeatureCommand::Domain(command))
    }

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
        (vessel_trace, vessel_trace, vessel_tracing::TraceWorkspace),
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

    fn reduce_domain(self, command: &FeatureDomainCommand) -> FeatureEffects {
        let effects = command.effects();
        match command {
            FeatureDomainCommand::ReconcileLabels(value) => {
                self.label_layers.reconcile_discovery(value.clone())
            }
            FeatureDomainCommand::LabelPixelsChanged => self
                .label_content_revision
                .update(|revision| *revision = revision.next()),
            FeatureDomainCommand::LabelPresentationChanged => self
                .label_presentation_revision
                .update(|revision| revision.0 = revision.0.wrapping_add(1)),
            FeatureDomainCommand::DiscoverSegmentations(value) => {
                self.segmentations.set(value.clone())
            }
            FeatureDomainCommand::LoadSegmentationTrash(value) => {
                self.segmentation_trash.set(value.clone())
            }
            FeatureDomainCommand::LoadRegionCounts(value) => self.region_counts.set(value.clone()),
            FeatureDomainCommand::DiscoverTracking(value) => self.tracking.set(value.clone()),
            FeatureDomainCommand::TrackSelectionChosen(value) => {
                self.selected_track.set(Some(value.clone()))
            }
            FeatureDomainCommand::TrackSelectionCleared
            | FeatureDomainCommand::TrackingStateReset => {
                self.selected_track.set(None);
                self.track_lineage.set(None);
                self.series.update(|series| {
                    series.lines.clear();
                    series.band = None;
                });
            }
            FeatureDomainCommand::TrackDetailLoaded { track_id, detail } => {
                self.selected_track.update(|selection| {
                    if let Some(selection) = selection.as_mut().filter(|s| s.track_id == *track_id)
                    {
                        selection.detail = Some(detail.clone());
                    }
                })
            }
            FeatureDomainCommand::TrackScopeChanged(scope) => {
                self.selected_track.update(|selection| {
                    if let Some(selection) = selection {
                        selection.scope = *scope;
                    }
                })
            }
            FeatureDomainCommand::TrackLineageLoaded(value) => {
                self.track_lineage.set(Some(value.clone()))
            }
            FeatureDomainCommand::LoadLineageOverview(value) => {
                self.lineage_overview.set(value.clone())
            }
            FeatureDomainCommand::TrailPathsVisibilityChanged(enabled) => {
                self.trail_settings.update(|settings| {
                    settings.enabled = *enabled;
                    settings.in_3d = *enabled;
                    settings.span = tracking_view::TrailSpan::WholeTracks;
                })
            }
            FeatureDomainCommand::TrailIsolationChanged(enabled) => self
                .trail_settings
                .update(|settings| settings.selected_only = *enabled),
            FeatureDomainCommand::TrailDriftCompensationChanged(value) => self
                .trail_settings
                .update(|settings| settings.drift = *value),
            FeatureDomainCommand::TrailsLoaded(value) => self.trails.set(value.clone()),
            FeatureDomainCommand::BeginTrailPlane {
                plane,
                generation,
                clear,
            } => {
                self.trail_generation
                    .update_value(|stored| *stored.get_mut(*plane) = *generation);
                if *clear {
                    self.trails
                        .update(|trails| *trails.get_mut(*plane) = PaneTrails::default());
                }
            }
            FeatureDomainCommand::LoadTrailPlane {
                plane,
                generation,
                trails,
            } => {
                if *self.trail_generation.get_value().get(*plane) == *generation {
                    self.trails
                        .update(|stored| *stored.get_mut(*plane) = trails.clone());
                }
            }
            FeatureDomainCommand::SeriesCleared => self.series.update(|series| {
                series.lines.clear();
                series.band = None;
            }),
            FeatureDomainCommand::SeriesModeChanged(value) => {
                self.series.update(|series| series.mode = *value)
            }
            FeatureDomainCommand::SeriesColumnChanged(value) => self
                .series
                .update(|series| series.column = Some(value.clone())),
            FeatureDomainCommand::BeginSeries { mode, column } => self.series.update(|series| {
                series.mode = *mode;
                series.loading = true;
                series.error = None;
                series.column = Some(column.clone());
            }),
            FeatureDomainCommand::CompleteSeries { mode, result } => self.series.update(|series| {
                if series.mode == *mode {
                    series.loading = false;
                    match result {
                        Ok((lines, band)) => {
                            series.lines = lines.clone();
                            series.band = band.clone();
                            series.error = None;
                        }
                        Err(error) => series.error = Some(error.clone()),
                    }
                }
            }),
            FeatureDomainCommand::TrackingLabelStylesChanged(value) => {
                self.tracking_label_styles.set_value(value.clone())
            }
            FeatureDomainCommand::BindVesselWorkspace(value) => {
                self.vessel_trace.set(value.clone())
            }
            FeatureDomainCommand::InvalidateVessel => self.vessel_trace.update(|v| {
                v.preview = None;
                v.busy = false;
                v.generation = v.generation.wrapping_add(1);
            }),
            FeatureDomainCommand::BeginVesselPreview(generation) => self.vessel_trace.update(|v| {
                v.preview = None;
                v.busy = true;
                v.generation = *generation;
            }),
            FeatureDomainCommand::CompleteVesselPreview {
                generation,
                preview,
            } => self.vessel_trace.update(|v| {
                if v.generation == *generation {
                    v.busy = false;
                    v.preview = preview.clone();
                }
            }),
            FeatureDomainCommand::ClearVesselPreview => {
                self.vessel_trace.update(|v| v.preview = None)
            }
            FeatureDomainCommand::LoadVesselEdit {
                sources,
                targets,
                edit,
            } => self.vessel_trace.update(|v| {
                v.sources = sources.clone();
                v.targets = targets.clone();
                v.preview = None;
                v.busy = false;
                v.edit = Some(edit.clone());
                v.generation = v.generation.wrapping_add(1);
            }),
            FeatureDomainCommand::AddVesselSource(value) => self.vessel_trace.update(|v| {
                v.sources.push(*value);
                invalidate_vessel_edit(v);
            }),
            FeatureDomainCommand::AddVesselTarget(value) => self.vessel_trace.update(|v| {
                v.targets.push(vec![*value]);
                invalidate_vessel_edit(v);
            }),
            FeatureDomainCommand::AddVesselRequired(value) => self.vessel_trace.update(|v| {
                v.required.push(*value);
                v.preview = None;
                v.busy = false;
                v.generation = v.generation.wrapping_add(1);
            }),
            FeatureDomainCommand::AddVesselTargetAlternative(value) => {
                self.vessel_trace.update(|v| {
                    if let Some(group) = v.targets.last_mut() {
                        group.push(*value);
                    }
                    invalidate_vessel_edit(v);
                })
            }
            FeatureDomainCommand::UndoVesselRequired => self.vessel_trace.update(|v| {
                v.required.pop();
                v.preview = None;
                v.busy = false;
                v.generation = v.generation.wrapping_add(1);
            }),
            FeatureDomainCommand::ClearVessel => self.vessel_trace.update(|v| {
                let generation = v.generation.wrapping_add(1);
                *v = vessel_tracing::TraceWorkspace {
                    generation,
                    ..Default::default()
                };
            }),
            FeatureDomainCommand::BeginLabelHover { generation } => {
                self.label_hover_generation.set_value(*generation);
            }
            FeatureDomainCommand::SetLabelHoverPosition {
                generation,
                plane,
                xyz,
            } => {
                if self.label_hover_generation.get_value() == *generation {
                    self.hovered_label_position.set(Some((*plane, *xyz)));
                }
            }
            FeatureDomainCommand::PutHoveredLabel { layer, value } => {
                self.hovered_labels.update(|labels| {
                    labels.retain(|(name, _)| name != layer);
                    labels.push((layer.clone(), value.clone()));
                })
            }
            FeatureDomainCommand::RemoveHoveredLabel(layer) => self
                .hovered_labels
                .update(|labels| labels.retain(|(name, _)| name != layer)),
            FeatureDomainCommand::ClearLabelHover => {
                self.label_hover_generation
                    .update_value(|value| *value = value.wrapping_add(1));
                self.hovered_labels.set(Vec::new());
                self.hovered_label_position.set(None);
            }
            FeatureDomainCommand::ClearAllLabelSelections => {
                self.label_layers.update_all_runtime(|_, layer| {
                    layer.selected = None;
                    layer.additional_selected.clear();
                })
            }
        }
        effects
    }
    pub(super) fn label_layers(self) -> LabelLayerStore {
        self.label_layers
    }
    pub(super) fn label_hover_generation(self) -> u64 {
        self.label_hover_generation.get_value()
    }
    pub(super) fn tracking_label_styles(self) -> Option<tracking_view::TrackingLabelStyles> {
        self.tracking_label_styles.get_value()
    }
    pub(super) fn trail_generation(self) -> PerPlane<u64> {
        self.trail_generation.get_value()
    }
    pub fn new() -> Self {
        Self {
            label_content_revision: RwSignal::new(LabelContentRevision::default()),
            label_presentation_revision: RwSignal::new(LabelPresentationRevision::default()),
            vessel_trace: RwSignal::new(vessel_tracing::TraceWorkspace::default()),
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

    pub fn dispatch(self, command: &FeatureCommand) -> FeatureEffects {
        if let FeatureCommand::Domain(command) = command {
            return self.reduce_domain(command);
        }
        let (layer, effect) = match command {
            FeatureCommand::Domain(_) => unreachable!("domain commands returned above"),
            FeatureCommand::ToggleMeasurementExpanded { .. }
            | FeatureCommand::DeleteMeasurementTable { .. }
            | FeatureCommand::SetMeasurementColorBy { .. }
            | FeatureCommand::SetMeasurementFilter { .. } => return FeatureEffects::default(),
            FeatureCommand::ToggleExpanded { layer } => (layer, FeatureEffects::default()),
            FeatureCommand::SetVisible { layer, .. } => (layer, FeatureEffects::BOTH),
            FeatureCommand::SetOpacity { layer, .. } => (layer, FeatureEffects::VOLUME),
            FeatureCommand::SetOutline { layer, .. }
            | FeatureCommand::SetShowFragments { layer, .. }
            | FeatureCommand::SetIsolate { layer, .. }
            | FeatureCommand::SetToggledOnly { layer, .. } => (layer, FeatureEffects::PLANE),
            FeatureCommand::SetHoverOutline { layer, .. } => (layer, FeatureEffects::default()),
            FeatureCommand::SetColorDomain { layer, .. } => (layer, FeatureEffects::BOTH),
            FeatureCommand::SetAll3dMode { layer, .. }
            | FeatureCommand::SetShadeAll3d { layer, .. }
            | FeatureCommand::SetSelected3dMode { layer, .. }
            | FeatureCommand::SetSelected3dColor { layer, .. }
            | FeatureCommand::SetShadeSelected3d { layer, .. } => (layer, FeatureEffects::VOLUME),
            FeatureCommand::LabelPresentationChanged { layer, .. } => (layer, FeatureEffects::BOTH),
            FeatureCommand::SetMergePick { layer, .. } => (layer, FeatureEffects::default()),
            FeatureCommand::SelectLabel { layer, .. }
            | FeatureCommand::ClearLabelSelection { layer } => (layer, FeatureEffects::BOTH),
            FeatureCommand::SetLabelReview { layer, .. } => (layer, FeatureEffects::PLANE),
            FeatureCommand::SetSegmentMap { layer, .. } => (
                layer,
                FeatureEffects {
                    content_invalidation: true,
                    plane_redraw: true,
                    volume_rebuild: true,
                    ..FeatureEffects::default()
                },
            ),
            FeatureCommand::LabelSelectionChanged { layer, .. } => (layer, FeatureEffects::BOTH),
            FeatureCommand::SetSegmentMapRevision { layer, .. } => (
                layer,
                FeatureEffects {
                    content_invalidation: true,
                    plane_redraw: true,
                    volume_rebuild: true,
                    ..FeatureEffects::default()
                },
            ),
            FeatureCommand::LabelContentChanged { layer } => (
                layer,
                FeatureEffects {
                    content_invalidation: true,
                    plane_redraw: true,
                    volume_rebuild: true,
                    ..FeatureEffects::default()
                },
            ),
            FeatureCommand::ToggleObjectExpanded { .. }
            | FeatureCommand::SetObjectVisible { .. }
            | FeatureCommand::SetObjectColor { .. }
            | FeatureCommand::SetObjectSize { .. }
            | FeatureCommand::SetObjectOpacity { .. }
            | FeatureCommand::SetObjectDisplayMode { .. }
            | FeatureCommand::SetObjectIsolateSelected3d { .. }
            | FeatureCommand::SetObjectSlab { .. }
            | FeatureCommand::SetObjectCategorical { .. }
            | FeatureCommand::SetObjectColorBy { .. }
            | FeatureCommand::SetObjectSizeBy { .. }
            | FeatureCommand::SetObjectFilter { .. }
            | FeatureCommand::SetObjectPlaneData { .. }
            | FeatureCommand::SetObjectSelection { .. }
            | FeatureCommand::SetObjectReview { .. } => return FeatureEffects::default(),
            FeatureCommand::ObjectPresentationChanged { .. } => return FeatureEffects::default(),
        };
        if matches!(
            command,
            FeatureCommand::SetMergePick { .. }
                | FeatureCommand::SelectLabel { .. }
                | FeatureCommand::ClearLabelSelection { .. }
                | FeatureCommand::SetLabelReview { .. }
                | FeatureCommand::SetSegmentMap { .. }
                | FeatureCommand::LabelSelectionChanged { .. }
                | FeatureCommand::SetSegmentMapRevision { .. }
                | FeatureCommand::LabelContentChanged { .. }
        ) {
            self.label_layers
                .update_runtime(layer, |_manifest, target| match command {
                    FeatureCommand::SetMergePick { value, .. } => target.merge_pick = *value,
                    FeatureCommand::SelectLabel {
                        value, additive, ..
                    } => {
                        if value.id == 0 {
                            if !additive {
                                target.selected = None;
                                target.additional_selected.clear();
                            }
                        } else if !additive {
                            target.selected = Some(value.clone());
                            target.additional_selected.clear();
                        } else if target.selected.as_ref().is_some_and(|v| v.id == value.id) {
                            target.selected = target.additional_selected.pop();
                        } else if let Some(index) = target
                            .additional_selected
                            .iter()
                            .position(|v| v.id == value.id)
                        {
                            target.additional_selected.remove(index);
                        } else if let Some(previous) = target.selected.replace(value.clone()) {
                            target.additional_selected.push(previous);
                        }
                    }
                    FeatureCommand::ClearLabelSelection { .. } => {
                        target.selected = None;
                        target.additional_selected.clear();
                    }
                    FeatureCommand::SetLabelReview { value, .. } => target.review = value.clone(),
                    FeatureCommand::SetSegmentMap { value, .. } => {
                        if target.segment_map.as_ref().zip(value.as_ref()).is_some_and(
                            |(old, new)| {
                                old.revision != new.revision && (old.present || new.present)
                            },
                        ) {
                            target.selected = None;
                            target.additional_selected.clear();
                        }
                        target.segment_map = value.clone()
                    }
                    FeatureCommand::LabelSelectionChanged {
                        selected,
                        additional,
                        ..
                    } => {
                        target.selected = selected.clone();
                        target.additional_selected = additional.clone();
                    }
                    FeatureCommand::SetSegmentMapRevision { revision, .. } => {
                        if let Some(status) = target
                            .segment_map
                            .as_mut()
                            .filter(|status| status.revision <= *revision)
                        {
                            status.revision = *revision;
                        }
                    }
                    FeatureCommand::LabelContentChanged { .. } => {}
                    _ => unreachable!(),
                });
        } else {
            self.label_layers
                .update_presentation(layer, |target| match command {
                    FeatureCommand::ToggleExpanded { .. } => target.expanded = !target.expanded,
                    FeatureCommand::SetVisible { value, .. } => target.visible = *value,
                    FeatureCommand::SetOpacity { value, .. } => target.opacity = *value,
                    FeatureCommand::SetOutline { value, .. } => target.outline = *value,
                    FeatureCommand::SetHoverOutline { value, .. } => target.hover_outline = *value,
                    FeatureCommand::SetShowFragments { value, .. } => {
                        target.show_fragments = *value
                    }
                    FeatureCommand::SetIsolate { value, .. } => target.isolate = *value,
                    FeatureCommand::SetToggledOnly { value, .. } => target.toggled_only = *value,
                    FeatureCommand::SetColorDomain { value, .. } => {
                        target.color_domain = value.clone()
                    }
                    FeatureCommand::SetAll3dMode { value, .. } => target.all_3d = *value,
                    FeatureCommand::SetShadeAll3d { value, .. } => {
                        target.all_3d = target.all_3d.with_shading(*value)
                    }
                    FeatureCommand::SetSelected3dMode { value, .. } => target.selected_3d = *value,
                    FeatureCommand::SetSelected3dColor { value, .. } => {
                        target.selected_3d_color = *value
                    }
                    FeatureCommand::SetShadeSelected3d { value, .. } => {
                        target.selected_3d = target.selected_3d.with_shading(*value)
                    }
                    FeatureCommand::LabelPresentationChanged { value, .. } => {
                        *target = value.clone()
                    }
                    _ => unreachable!("object command was filtered before label reduction"),
                });
        }
        if matches!(
            command,
            FeatureCommand::ToggleExpanded { .. }
                | FeatureCommand::SetMergePick { .. }
                | FeatureCommand::SetSegmentMap { .. }
                | FeatureCommand::SetSegmentMapRevision { .. }
                | FeatureCommand::LabelContentChanged { .. }
        ) {
            effect
        } else {
            effect.label()
        }
    }
}
