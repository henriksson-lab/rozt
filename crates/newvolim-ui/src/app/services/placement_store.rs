//! Multi-image placement and instance-overlay service ownership.
use leptos::prelude::*;
use newvolim_protocol::{ImageInstanceOverlays, RigidPlacement};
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
    /// Push the state left by a placement undo, so redo can return to it.
    RedoRemembered {
        key: String,
        placement: RigidPlacement,
    },
    /// A new placement edit: the redo branch of `key` no longer applies.
    RedoCleared {
        key: String,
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
    /// Replace the set of image instances excluded from context picking (view restore).
    PickExclusionsLoaded(HashSet<String>),
    PickExclusionChanged {
        instance_id: String,
        excluded: bool,
    },
    /// Merge batched source label/object presence per dataset locator.
    SourceFeaturePresenceLoaded(
        HashMap<String, newvolim_api_contracts::endpoints::SourceFeaturePresence>,
    ),
}

#[derive(Clone, Copy)]
pub(in crate::app) struct PlacementDomainStore {
    undo: StoredValue<HashMap<String, Vec<RigidPlacement>>>,
    redo: StoredValue<HashMap<String, Vec<RigidPlacement>>>,
    preferences: StoredValue<HashMap<String, (String, bool)>>,
    open: RwSignal<HashSet<String>>,
    overlay_states: RwSignal<HashMap<String, SourceOverlaySelection>>,
    overlay_revision: RwSignal<u64>,
    pick_excluded: RwSignal<HashSet<String>>,
    source_feature_presence:
        RwSignal<HashMap<String, newvolim_api_contracts::endpoints::SourceFeaturePresence>>,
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
    /// Image instance IDs that context picking ignores; persisted in saved views.
    pub(in crate::app) fn pick_excluded(self) -> ReadSignal<HashSet<String>> {
        self.pick_excluded.read_only()
    }
    /// Known source label/object presence keyed by dataset locator. A missing entry means
    /// "not yet known".
    pub(in crate::app) fn source_feature_presence(
        self,
    ) -> ReadSignal<HashMap<String, newvolim_api_contracts::endpoints::SourceFeaturePresence>>
    {
        self.source_feature_presence.read_only()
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
    pub(in crate::app) fn pop_redo(self, key: &str) -> Option<RigidPlacement> {
        let mut v = None;
        self.redo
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
            PlacementCommand::RedoRemembered { key, placement } => self.redo.update_value(|h| {
                let history = h.entry(key).or_default();
                history.push(placement);
                if history.len() > 64 {
                    history.remove(0);
                }
            }),
            PlacementCommand::RedoCleared { key } => self.redo.update_value(|h| {
                h.remove(&key);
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
            PlacementCommand::PickExclusionsLoaded(v) => self.pick_excluded.set(v),
            PlacementCommand::PickExclusionChanged {
                instance_id,
                excluded,
            } => self.pick_excluded.update(|s| {
                if excluded {
                    let _ = s.insert(instance_id);
                } else {
                    let _ = s.remove(&instance_id);
                }
            }),
            PlacementCommand::SourceFeaturePresenceLoaded(v) => {
                self.source_feature_presence.update(|m| m.extend(v))
            }
        }
    }
    pub fn new() -> Self {
        Self {
            undo: StoredValue::new(HashMap::new()),
            redo: StoredValue::new(HashMap::new()),
            preferences: StoredValue::new(HashMap::new()),
            open: RwSignal::new(HashSet::new()),
            overlay_states: RwSignal::new(HashMap::new()),
            overlay_revision: RwSignal::new(0),
            pick_excluded: RwSignal::new(HashSet::new()),
            source_feature_presence: RwSignal::new(HashMap::new()),
            display_markers: RwSignal::new(None),
        }
    }
}
