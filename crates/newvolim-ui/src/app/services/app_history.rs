//! One app-wide undo history. Feature stores keep their own state snapshots (annotation rows,
//! SAM prompts, label corrections, rigid placements, displacement fields); this store only
//! keeps the *order* of edits across features, as `(feature, label)` entries, so one Undo/Redo
//! control and Ctrl/Cmd+Z / Shift+Ctrl/Cmd+Z / Ctrl+Y step through every undoable operation.
//!
//! Features call [`record`] where they push their own undo snapshot. Undo and redo take an
//! entry here and delegate to that feature's own stack (see `features::undo_history`).
use crate::undo_order::UndoOrder;
use leptos::prelude::*;
use std::cell::Cell;

/// Entries kept; older ones fall off (feature stacks are bounded too).
const MAX_ENTRIES: usize = 200;

/// Which feature stack an entry belongs to, with the key that feature's stack uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::app) enum HistoryFeature {
    /// Authored annotations of the active annotation layer (undo only).
    Annotations,
    /// SAM prompt points/boxes.
    SamPrompt,
    /// Direct SAM label corrections (brush strokes).
    LabelCorrection,
    /// Rigid placement of one image instance; `key` is the placement store's undo key.
    Placement { key: String, instance_id: String },
    /// Rigid placements of several image instances moved together: one step for all.
    PlacementGroup { members: Vec<(String, String)> },
    /// Displacement field (and placement) of one image instance.
    Deformation { instance_id: String },
    /// An attached fitting's overlays were shown (`shown`) or hidden; undo flips them back.
    FittingOverlays { fitting: String, shown: bool },
}

impl HistoryFeature {
    /// Whether the feature can redo what it undid.
    pub(in crate::app) fn redoable(&self) -> bool {
        !matches!(self, Self::Annotations)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::app) struct HistoryEntry {
    pub(in crate::app) feature: HistoryFeature,
    /// Short user-facing label, e.g. "Place image 18b".
    pub(in crate::app) label: String,
}

#[derive(Clone, Copy)]
pub(in crate::app) struct AppHistory {
    order: RwSignal<UndoOrder<HistoryEntry>>,
}

thread_local! {
    static HISTORY: Cell<Option<AppHistory>> = const { Cell::new(None) };
    /// Set while a redo replays a feature edit, so the feature's own push is not recorded as
    /// a new edit (which would drop the redo branch).
    static REPLAYING: Cell<bool> = const { Cell::new(false) };
}

impl AppHistory {
    /// Create the app history (once, in the app root's reactive owner).
    pub(in crate::app) fn provide() -> Self {
        let history = Self {
            order: RwSignal::new(UndoOrder::new(MAX_ENTRIES)),
        };
        HISTORY.with(|cell| cell.set(Some(history)));
        history
    }

    pub(in crate::app) fn get() -> Option<Self> {
        HISTORY.with(Cell::get)
    }

    /// Undo entries, oldest first.
    pub(in crate::app) fn undo_entries(self) -> Vec<HistoryEntry> {
        self.order.with(|order| order.undo_entries().to_vec())
    }

    /// Redo entries, oldest undone last.
    pub(in crate::app) fn redo_entries(self) -> Vec<HistoryEntry> {
        self.order.with(|order| order.redo_entries().to_vec())
    }

    pub(in crate::app) fn push(self, entry: HistoryEntry) {
        if REPLAYING.with(Cell::get) {
            return;
        }
        self.order.update(|order| order.push(entry));
    }

    pub(in crate::app) fn take_undo(self) -> Option<HistoryEntry> {
        let mut entry = None;
        self.order
            .update(|order| entry = order.take_undo(|entry| entry.feature.redoable()));
        entry
    }

    pub(in crate::app) fn take_redo(self) -> Option<HistoryEntry> {
        let mut entry = None;
        self.order.update(|order| entry = order.take_redo());
        entry
    }

    pub(in crate::app) fn clear(self) {
        self.order.update(UndoOrder::clear);
    }
}

/// Record that a feature pushed an undo snapshot. A no-op before the app root exists.
pub(in crate::app) fn record(feature: HistoryFeature, label: impl Into<String>) {
    if let Some(history) = AppHistory::get() {
        history.push(HistoryEntry {
            feature,
            label: label.into(),
        });
    }
}

/// Run a feature redo without recording its own undo push as a new edit.
pub(in crate::app) fn replaying<T>(run: impl FnOnce() -> T) -> T {
    REPLAYING.with(|flag| flag.set(true));
    let result = run();
    REPLAYING.with(|flag| flag.set(false));
    result
}
