use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use newvolim_residency::points::MarkerSet;

use super::cache::BoundedLru;
/// Owns the derived marker cache used by scene composition.
#[derive(Clone)]
pub(in crate::features) struct ObjectQueryStore {
    pub(super) markers: Arc<Mutex<BoundedLru<PathBuf, (String, Arc<MarkerSet>)>>>,
}

impl Default for ObjectQueryStore {
    fn default() -> Self {
        Self::with_marker_capacity(8)
    }
}

impl ObjectQueryStore {
    pub(in crate::features) fn with_marker_capacity(capacity: usize) -> Self {
        Self {
            markers: Arc::new(Mutex::new(BoundedLru::new(capacity))),
        }
    }

    pub(in crate::features) fn invalidate_dataset(&self, root: &Path) -> Result<(), String> {
        self.markers
            .lock()
            .map_err(|_| "marker cache lock was poisoned")?
            .remove(&root.to_owned());
        Ok(())
    }
}
