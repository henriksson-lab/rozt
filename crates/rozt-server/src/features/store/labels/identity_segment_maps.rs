use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use ngff_label_map::{
    store::{self, SegmentMapStore},
    LoadedSegmentMap,
};

use crate::features::model::LabelLayer;

type Slot = Arc<Mutex<Option<CachedMap>>>;

/// Loaded maps by `(dataset root, label name)`. Every consumer shares these slots, so identity
/// traversal, tile rendering, and edits observe one refreshed map and one revision authority.
#[derive(Clone, Default)]
pub(in crate::features::store) struct SegmentMapCache {
    slots: Arc<Mutex<HashMap<(PathBuf, String), Slot>>>,
}

pub(in crate::features::store::labels) struct CachedMap {
    dir: PathBuf,
    loaded: LoadedSegmentMap,
}

impl SegmentMapCache {
    pub(in crate::features::store) fn clear(&self) -> Result<(), String> {
        self.slots
            .lock()
            .map_err(|_| "segment map cache lock was poisoned")?
            .clear();
        Ok(())
    }

    pub(in crate::features::store) fn remove_roots(
        &self,
        roots: &HashSet<PathBuf>,
    ) -> Result<(), String> {
        self.slots
            .lock()
            .map_err(|_| "segment map cache lock was poisoned")?
            .retain(|(root, _), _| !roots.contains(root));
        Ok(())
    }

    pub(in crate::features::store::labels) fn slot(
        &self,
        root: &Path,
        name: &str,
    ) -> Result<Slot, String> {
        Ok(self
            .slots
            .lock()
            .map_err(|_| "segment map cache lock was poisoned")?
            .entry((root.to_owned(), name.to_owned()))
            .or_default()
            .clone())
    }
}

/// Clone-cheap identity capability sharing the label service's cache and immutable state root.
#[derive(Clone)]
pub(in crate::features::store) struct IdentitySegmentMaps {
    cache: SegmentMapCache,
    state_root: Option<Arc<PathBuf>>,
}

impl IdentitySegmentMaps {
    pub(in crate::features::store) fn new(
        cache: SegmentMapCache,
        state_root: Option<Arc<PathBuf>>,
    ) -> Self {
        Self { cache, state_root }
    }

    pub(in crate::features::store) fn with_segment_map<R>(
        &self,
        root: &Path,
        label: &LabelLayer,
        f: impl FnOnce(&LoadedSegmentMap) -> R,
    ) -> Result<Option<R>, String> {
        let state = self.state_root.as_ref().map(|state_root| {
            let canonical = root.canonicalize().unwrap_or_else(|_| root.to_owned());
            let mut hash = 0xcbf29ce484222325_u64;
            for byte in canonical.to_string_lossy().as_bytes() {
                hash ^= u64::from(*byte);
                hash = hash.wrapping_mul(0x100000001b3);
            }
            SegmentMapStore::new(
                state_root
                    .join(format!("{hash:016x}"))
                    .join(format!("label--{}", label.name))
                    .join(store::DEFAULT_DIR),
            )
        });
        let active = state
            .filter(SegmentMapStore::exists)
            .or_else(|| label.segment_map.clone().map(SegmentMapStore::new))
            .filter(SegmentMapStore::exists);
        let Some(active) = active else {
            return Ok(None);
        };
        let slot = self.cache.slot(root, &label.name)?;
        let mut cached = slot.lock().map_err(|_| "segment map lock was poisoned")?;
        let loaded = current(&mut cached, &active)?;
        Ok(Some(f(loaded)))
    }
}

pub(in crate::features::store::labels) fn current<'a>(
    cached: &'a mut Option<CachedMap>,
    store: &SegmentMapStore,
) -> Result<&'a mut LoadedSegmentMap, String> {
    match cached {
        Some(entry) if entry.dir == store.dir() => {
            store
                .refresh(&mut entry.loaded)
                .map_err(|error| error.to_string())?;
        }
        _ => {
            *cached = Some(CachedMap {
                dir: store.dir().to_owned(),
                loaded: store.load().map_err(|error| error.to_string())?,
            });
        }
    }
    Ok(&mut cached.as_mut().expect("just filled").loaded)
}
