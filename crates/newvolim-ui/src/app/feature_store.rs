//! Dataset-derived labels, segmentations, tracking, and vessel feature state.

use super::*;

#[derive(Clone, Copy)]
pub(super) struct FeatureDomainStore {
    pub vessel_trace: RwSignal<vessel_tracing::TraceWorkspace>,
    pub label_layers: RwSignal<Vec<LabelUiState>>,
    pub hovered_labels: RwSignal<Vec<(String, LabelInspection)>>,
    pub hovered_label_position: RwSignal<Option<(Plane, [u32; 3])>>,
    pub segmentations: RwSignal<Vec<SegmentationSummary>>,
    pub segmentation_trash: RwSignal<Vec<TrashEntry>>,
    pub region_counts: RwSignal<Vec<RegionCount>>,
    pub label_hover_generation: StoredValue<u64>,
    pub tracking: RwSignal<Vec<TrackingSummary>>,
    pub selected_track: RwSignal<Option<TrackSelection>>,
    pub track_lineage: RwSignal<Option<LineageResponse>>,
    pub lineage_overview: RwSignal<Vec<LineageComponent>>,
    pub trail_settings: RwSignal<TrailSettings>,
    pub tracking_label_styles: StoredValue<Option<tracking_view::TrackingLabelStyles>>,
    pub trails: RwSignal<PerPlane<PaneTrails>>,
    pub series: RwSignal<SeriesState>,
    pub trail_generation: StoredValue<PerPlane<u64>>,
}

impl FeatureDomainStore {
    pub fn new() -> Self {
        Self {
            vessel_trace: RwSignal::new(vessel_tracing::TraceWorkspace::default()),
            label_layers: RwSignal::new(Vec::new()),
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
