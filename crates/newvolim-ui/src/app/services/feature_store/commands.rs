//! Typed feature-domain commands and invalidations.
//!
//! Each reducer accepts only its own vocabulary. `FeatureCommand` is an orchestration envelope at
//! the Session boundary, not a state-owner mega enum.

use super::LayerId;
use crate::app::features::labels::ui_state::{LabelUiState, LayerPresentation};
use crate::app::features::measurements::object_ui_state::{
    ObjectPresentation, SelectedObjectRecord,
};
use crate::label_presentation::{Label3dMode, MergePick};
use crate::measurement_gate::ObjectDisplayMode;
use crate::tracking_state::{self, SeriesMode, TrackScope, TrackSelection};
use crate::transport::tracking::PaneTrails;
use newvolim_protocol::TraceGraphData;
use newvolim_protocol::{
    BandResponse, LabelInspection, LineageComponent, LineageResponse, ObjectPoint, OrthogonalPlane,
    PerPlane, RegionCount, ReviewSummary, SegmentMapStatus, SegmentationSummary, TrackDetail,
    TrackSeries, TrackingSummary, TrashEntry,
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(in crate::app) struct RenderInvalidation {
    pub plane: bool,
    pub volume: bool,
    pub markers: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(in crate::app) struct LabelInvalidation {
    pub content: bool,
    pub presentation: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(in crate::app) struct ObjectInvalidation {
    pub presentation: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(in crate::app) struct TrackingInvalidation {
    pub highlight: bool,
    pub isolation_sync: bool,
    pub objects_reveal: bool,
    pub trails: bool,
    pub series: bool,
    pub lineage_series: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(in crate::app) struct FeatureEffects {
    pub render: RenderInvalidation,
    pub label: LabelInvalidation,
    pub object: ObjectInvalidation,
    pub tracking: TrackingInvalidation,
    pub persistence: bool,
}

impl FeatureEffects {
    pub(in crate::app) const PLANE: Self = Self {
        render: RenderInvalidation {
            plane: true,
            volume: false,
            markers: false,
        },
        label: LabelInvalidation {
            content: false,
            presentation: false,
        },
        object: ObjectInvalidation {
            presentation: false,
        },
        tracking: TrackingInvalidation {
            highlight: false,
            isolation_sync: false,
            objects_reveal: false,
            trails: false,
            series: false,
            lineage_series: false,
        },
        persistence: true,
    };
    pub(in crate::app) const VOLUME: Self = Self {
        render: RenderInvalidation {
            plane: false,
            volume: true,
            markers: true,
        },
        ..Self::PLANE
    };
    pub(in crate::app) const BOTH: Self = Self {
        render: RenderInvalidation {
            plane: true,
            volume: true,
            markers: true,
        },
        ..Self::PLANE
    };

    pub fn merge(self, other: Self) -> Self {
        Self {
            render: RenderInvalidation {
                plane: self.render.plane || other.render.plane,
                volume: self.render.volume || other.render.volume,
                markers: self.render.markers || other.render.markers,
            },
            label: LabelInvalidation {
                content: self.label.content || other.label.content,
                presentation: self.label.presentation || other.label.presentation,
            },
            object: ObjectInvalidation {
                presentation: self.object.presentation || other.object.presentation,
            },
            tracking: TrackingInvalidation {
                highlight: self.tracking.highlight || other.tracking.highlight,
                isolation_sync: self.tracking.isolation_sync || other.tracking.isolation_sync,
                objects_reveal: self.tracking.objects_reveal || other.tracking.objects_reveal,
                trails: self.tracking.trails || other.tracking.trails,
                series: self.tracking.series || other.tracking.series,
                lineage_series: self.tracking.lineage_series || other.tracking.lineage_series,
            },
            persistence: self.persistence || other.persistence,
        }
    }

    pub(in crate::app) fn label_presentation(mut self) -> Self {
        self.label.presentation = true;
        self
    }

    pub(in crate::app) fn object_presentation(mut self) -> Self {
        self.object.presentation = true;
        self
    }

    pub(in crate::app) fn label_content(mut self) -> Self {
        self.label.content = true;
        self
    }
}

pub(in crate::app) enum LabelCommand {
    Reconcile(Vec<LabelUiState>),
    PixelsChanged,
    PresentationRevisionChanged,
    DiscoverSegmentations(Vec<SegmentationSummary>),
    LoadSegmentationTrash(Vec<TrashEntry>),
    LoadRegionCounts(Vec<RegionCount>),
    BeginHover {
        generation: u64,
    },
    SetHoverPosition {
        generation: u64,
        plane: OrthogonalPlane,
        xyz: [u32; 3],
    },
    PutHovered {
        layer: String,
        value: LabelInspection,
    },
    RemoveHovered(String),
    ClearHover,
    ClearAllSelections,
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
        value: Option<crate::label_map_compat::DomainId>,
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
    PresentationChanged {
        layer: LayerId,
        value: LayerPresentation,
    },
}

pub(in crate::app) enum ProofreadCommand {
    SetMergePick {
        layer: LayerId,
        value: Option<MergePick>,
    },
    Select {
        layer: LayerId,
        value: LabelInspection,
        additive: bool,
    },
    ClearSelection {
        layer: LayerId,
    },
    SetReview {
        layer: LayerId,
        value: Option<ReviewSummary>,
    },
    SetSegmentMap {
        layer: LayerId,
        value: Option<SegmentMapStatus>,
    },
    SelectionChanged {
        layer: LayerId,
        selected: Option<LabelInspection>,
        additional: Vec<LabelInspection>,
    },
    SetSegmentMapRevision {
        layer: LayerId,
        revision: u64,
    },
    ContentChanged {
        layer: LayerId,
    },
}

pub(in crate::app) enum ObjectCommand {
    ToggleExpanded {
        layer: LayerId,
    },
    SetVisible {
        layer: LayerId,
        value: bool,
    },
    SetColor {
        layer: LayerId,
        value: [u8; 3],
    },
    SetSize {
        layer: LayerId,
        value: f64,
    },
    SetOpacity {
        layer: LayerId,
        value: f64,
    },
    SetDisplayMode {
        layer: LayerId,
        value: ObjectDisplayMode,
    },
    SetIsolateSelected3d {
        layer: LayerId,
        value: bool,
    },
    SetSlab {
        layer: LayerId,
        value: f64,
    },
    SetCategorical {
        layer: LayerId,
        value: bool,
    },
    SetColorBy {
        layer: LayerId,
        value: Option<usize>,
        categorical: bool,
    },
    SetSizeBy {
        layer: LayerId,
        value: Option<usize>,
    },
    SetMarkerFilter {
        layer: LayerId,
        value: Option<(String, Vec<String>)>,
    },
    SetShapeBy {
        layer: LayerId,
        value: Option<usize>,
    },
    SetGeneGroupVisible {
        layer: LayerId,
        group: u64,
        value: bool,
    },
    ShowAllGeneGroups {
        layer: LayerId,
    },
    SetFilter {
        layer: LayerId,
        column: usize,
        value: [f64; 2],
    },
    PresentationChanged {
        layer: LayerId,
        value: ObjectPresentation,
    },
    SetPlaneData {
        layer: LayerId,
        plane: OrthogonalPlane,
        points: Vec<ObjectPoint>,
        total: usize,
        too_dense: bool,
        decimated: bool,
    },
    SetSelection {
        layer: LayerId,
        value: Option<SelectedObjectRecord>,
    },
    SetReview {
        layer: LayerId,
        value: Option<ReviewSummary>,
    },
}

pub(in crate::app) enum MeasurementPresentationCommand {
    ToggleExpanded { table: String },
    Delete { table: String },
    SetColorBy { table: String, value: Option<usize> },
    SetFilter { table: String, value: [f64; 2] },
}

pub(in crate::app) enum TrackingCommand {
    Discover(Vec<TrackingSummary>),
    SelectionChosen(TrackSelection),
    SelectionCleared,
    StateReset,
    DetailLoaded {
        track_id: u64,
        detail: TrackDetail,
    },
    ScopeChanged(TrackScope),
    LineageLoaded(LineageResponse),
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
    LabelStylesChanged(Option<tracking_state::TrackingLabelStyles>),
}

pub(in crate::app) enum VesselCommand {
    BindWorkspace(crate::vessel_workspace::TraceWorkspace),
    Invalidate,
    BeginPreview(u64),
    CompletePreview {
        generation: u64,
        preview: Option<TraceGraphData>,
    },
    ClearPreview,
    LoadEdit {
        sources: Vec<[f64; 3]>,
        targets: Vec<Vec<[f64; 3]>>,
        edit: (u64, u64, String, TraceGraphData),
    },
    AddSource([f64; 3]),
    AddTarget([f64; 3]),
    AddRequired([f64; 3]),
    AddTargetAlternative([f64; 3]),
    UndoRequired,
    Clear,
}

pub(in crate::app) enum FeatureCommand {
    Label(LabelCommand),
    Proofread(ProofreadCommand),
    Object(ObjectCommand),
    Measurement(MeasurementPresentationCommand),
    Tracking(TrackingCommand),
    Vessel(VesselCommand),
}
