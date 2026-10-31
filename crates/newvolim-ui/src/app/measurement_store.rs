//! Measurement, gating and object-review state owner.

use super::*;

#[derive(Clone, Copy)]
pub(super) struct MeasurementDomainStore {
    pub object_layers: RwSignal<Vec<ObjectUiState>>,
    pub measurement_tables: RwSignal<Vec<MeasurementUiState>>,
    pub object_drawn_counts: RwSignal<[HashMap<String, usize>; 3]>,
    pub gate_editor: RwSignal<Option<GateEditorState>>,
    pub gate_polygon_draft: RwSignal<Vec<[f64; 2]>>,
    pub object_context_menu: RwSignal<Option<ObjectContextMenu>>,
    pub proofread: RwSignal<ProofreadState>,
    pub review_undo_toast: RwSignal<Option<(String, u64)>>,
    pub feature_loading: RwSignal<bool>,
    pub feature_generation: RwSignal<u64>,
    pub object_query_generations: StoredValue<HashMap<String, u64>>,
    pub last_plane_object_bounds: StoredValue<PerPlane<Option<[f64; 6]>>>,
    pub last_overlay_key: StoredValue<String>,
    pub object_marker_cache:
        StoredValue<Option<(String, Arc<newvolim_residency::points::MarkerSet>)>>,
    pub object_marker_stats: RwSignal<Option<(u64, u64)>>,
    pub line_profile: RwSignal<Option<LineProfileView>>,
    pub profile_normalize: RwSignal<bool>,
    pub profile_generation: StoredValue<u64>,
    pub gate_generation: StoredValue<u64>,
    pub gate_abort: StoredValue<Option<web_sys::AbortController>>,
}

impl MeasurementDomainStore {
    pub fn new() -> Self {
        Self {
            object_layers: RwSignal::new(Vec::new()),
            measurement_tables: RwSignal::new(Vec::new()),
            object_drawn_counts: RwSignal::new(std::array::from_fn(|_| HashMap::new())),
            gate_editor: RwSignal::new(None),
            gate_polygon_draft: RwSignal::new(Vec::new()),
            object_context_menu: RwSignal::new(None),
            proofread: RwSignal::new(ProofreadState::default()),
            review_undo_toast: RwSignal::new(None),
            feature_loading: RwSignal::new(false),
            feature_generation: RwSignal::new(0),
            object_query_generations: StoredValue::new(HashMap::new()),
            last_plane_object_bounds: StoredValue::new(PerPlane::from_fn(|_| None)),
            last_overlay_key: StoredValue::new(String::new()),
            object_marker_cache: StoredValue::new(None),
            object_marker_stats: RwSignal::new(None),
            line_profile: RwSignal::new(None),
            profile_normalize: RwSignal::new(false),
            profile_generation: StoredValue::new(0),
            gate_generation: StoredValue::new(0),
            gate_abort: StoredValue::new(None),
        }
    }
}
