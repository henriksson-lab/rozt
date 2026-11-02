//! Multi-image placement and instance-overlay service ownership.
use newvolim_protocol::{ImageInstanceOverlays, RigidPlacement};
use leptos::prelude::*;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq)]
pub(in crate::app) struct InstanceOverlayKey(pub Vec<ImageInstanceOverlays>);

#[derive(Clone)]
pub(in crate::app) struct SourceOverlaySelection {
    pub labels: Vec<String>,
    pub objects: Vec<String>,
    pub opacity: f32,
}

impl Default for SourceOverlaySelection {
    fn default() -> Self {
        Self {
            labels: Vec::new(),
            objects: Vec::new(),
            opacity: 0.5,
        }
    }
}

#[derive(Clone)]
pub(in crate::app) enum PlacementCommand {
    RememberPlacement {
        key: String,
        placement: RigidPlacement,
    },
    PreferenceChanged {
        key: String,
        degrees: String,
        pivot_landmark: bool,
    },
    DisclosureChanged {
        key: String,
        open: bool,
    },
    OverlaySelectionsLoaded(HashMap<String, SourceOverlaySelection>),
    OverlaySelectionChanged {
        source: String,
        selection: Option<SourceOverlaySelection>,
    },
    OverlayRevisionAdvanced,
    DisplayMarkersLoaded {
        key: InstanceOverlayKey,
        markers: Arc<newvolim_residency::points::MarkerSet>,
    },
    DisplayMarkersCleared,
}

#[derive(Clone, Copy)]
pub(in crate::app) struct PlacementDomainStore {
    undo: StoredValue<HashMap<String, Vec<RigidPlacement>>>,
    preferences: StoredValue<HashMap<String, (String, bool)>>,
    open: RwSignal<HashSet<String>>,
    overlay_states: RwSignal<HashMap<String, SourceOverlaySelection>>,
    overlay_revision: RwSignal<u64>,
    display_markers: RwSignal<
        Option<(
            InstanceOverlayKey,
            Arc<newvolim_residency::points::MarkerSet>,
        )>,
    >,
}
impl PlacementDomainStore {
    pub(in crate::app) fn open(self) -> ReadSignal<HashSet<String>> {
        self.open.read_only()
    }
    pub(in crate::app) fn overlay_states(
        self,
    ) -> ReadSignal<HashMap<String, SourceOverlaySelection>> {
        self.overlay_states.read_only()
    }
    pub(in crate::app) fn overlay_revision(self) -> ReadSignal<u64> {
        self.overlay_revision.read_only()
    }
    pub(in crate::app) fn display_markers(
        self,
    ) -> ReadSignal<
        Option<(
            InstanceOverlayKey,
            Arc<newvolim_residency::points::MarkerSet>,
        )>,
    > {
        self.display_markers.read_only()
    }
    pub(in crate::app) fn preference(self, key: &str) -> Option<(String, bool)> {
        self.preferences.with_value(|m| m.get(key).cloned())
    }
    pub(in crate::app) fn pop_undo(self, key: &str) -> Option<RigidPlacement> {
        let mut v = None;
        self.undo
            .update_value(|h| v = h.get_mut(key).and_then(Vec::pop));
        v
    }
    pub(in crate::app) fn apply(self, c: PlacementCommand) {
        match c {
            PlacementCommand::RememberPlacement { key, placement } => self.undo.update_value(|h| {
                let history = h.entry(key).or_default();
                history.push(placement);
                if history.len() > 64 {
                    history.remove(0);
                }
            }),
            PlacementCommand::PreferenceChanged {
                key,
                degrees,
                pivot_landmark,
            } => self.preferences.update_value(|m| {
                m.insert(key, (degrees, pivot_landmark));
            }),
            PlacementCommand::DisclosureChanged { key, open } => self.open.update(|s| {
                if open {
                    let _ = s.insert(key);
                } else {
                    let _ = s.remove(&key);
                }
            }),
            PlacementCommand::OverlaySelectionsLoaded(v) => self.overlay_states.set(v),
            PlacementCommand::OverlaySelectionChanged { source, selection } => {
                self.overlay_states.update(|m| match selection {
                    Some(v) => {
                        m.insert(source, v);
                    }
                    None => {
                        m.remove(&source);
                    }
                })
            }
            PlacementCommand::OverlayRevisionAdvanced => {
                self.overlay_revision.update(|v| *v = v.wrapping_add(1))
            }
            PlacementCommand::DisplayMarkersLoaded { key, markers } => {
                self.display_markers.set(Some((key, markers)))
            }
            PlacementCommand::DisplayMarkersCleared => self.display_markers.set(None),
        }
    }
    pub fn new() -> Self {
        Self {
            undo: StoredValue::new(HashMap::new()),
            preferences: StoredValue::new(HashMap::new()),
            open: RwSignal::new(HashSet::new()),
            overlay_states: RwSignal::new(HashMap::new()),
            overlay_revision: RwSignal::new(0),
            display_markers: RwSignal::new(None),
        }
    }
}
