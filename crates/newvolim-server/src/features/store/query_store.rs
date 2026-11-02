use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

use newvolim_residency::points::MarkerSet;

use super::cache::BoundedLru;
use super::review_gate_store::ReviewGateStore;

/// Owns query/review state and the derived marker cache used by scene composition.
#[derive(Clone)]
pub(super) struct ObjectQueryStore {
    pub(super) review_gates: ReviewGateStore,
    pub(super) markers: Arc<Mutex<BoundedLru<PathBuf, (String, Arc<MarkerSet>)>>>,
}

impl Default for ObjectQueryStore {
    fn default() -> Self {
        Self::with_marker_capacity(8)
    }
}

impl ObjectQueryStore {
    pub(super) fn with_marker_capacity(capacity: usize) -> Self {
        Self {
            review_gates: ReviewGateStore::default(),
            markers: Arc::new(Mutex::new(BoundedLru::new(capacity))),
        }
    }
}
