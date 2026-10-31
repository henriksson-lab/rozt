//! Multi-image placement and instance-overlay ownership.

use super::*;

#[derive(Clone, Copy)]
pub(super) struct PlacementDomainStore {
    pub undo: StoredValue<HashMap<String, Vec<RigidPlacement>>>,
    pub preferences: StoredValue<HashMap<String, (String, bool)>>,
    pub open: RwSignal<HashSet<String>>,
    pub overlay_states: RwSignal<HashMap<String, instance_overlays::SourceOverlaySelection>>,
    pub display_markers: RwSignal<Option<(String, Arc<newvolim_residency::points::MarkerSet>)>>,
}

impl PlacementDomainStore {
    pub fn new() -> Self {
        Self {
            undo: StoredValue::new(HashMap::new()),
            preferences: StoredValue::new(HashMap::new()),
            open: RwSignal::new(HashSet::new()),
            overlay_states: RwSignal::new(HashMap::new()),
            display_markers: RwSignal::new(None),
        }
    }
}
