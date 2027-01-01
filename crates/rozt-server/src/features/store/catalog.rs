use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use super::cache::BoundedLru;
use crate::features::{discovery::discover, model::DatasetFeatures};
use ngff_label_map::TrackingIdentityState;

type DatasetFeatureSlot = Arc<Mutex<Option<Arc<DatasetFeatures>>>>;

/// Owns discovered feature data and the optional server-side persistence root.
///
/// Other feature services share this owner rather than maintaining independent discovery or
/// persistence identities.
#[derive(Clone)]
pub(in crate::features) struct FeatureCatalog {
    pub(super) datasets: Arc<Mutex<BoundedLru<PathBuf, DatasetFeatureSlot>>>,
    pub(super) state_root: Option<Arc<PathBuf>>,
}

impl Default for FeatureCatalog {
    fn default() -> Self {
        Self {
            datasets: Arc::new(Mutex::new(BoundedLru::new(8))),
            state_root: None,
        }
    }
}

impl FeatureCatalog {
    pub(in crate::features) fn with_state_root(state_root: Option<PathBuf>) -> Self {
        Self {
            state_root: state_root.map(Arc::new),
            ..Self::default()
        }
    }

    pub(in crate::features) fn has_state_root(&self) -> bool {
        self.state_root.is_some()
    }

    pub(in crate::features) fn state_dataset_dir(&self, root: &Path) -> Option<PathBuf> {
        let state_root = self.state_root.as_ref()?;
        let canonical = root.canonicalize().unwrap_or_else(|_| root.to_owned());
        let mut hash = 0xcbf29ce484222325_u64;
        for byte in canonical.to_string_lossy().as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        Some(state_root.join(format!("{hash:016x}")))
    }

    /// Already-discovered feature data for `root`, without discovering or waiting on a
    /// discovery in progress.
    pub(in crate::features) fn cached(&self, root: &Path) -> Option<Arc<DatasetFeatures>> {
        let slot = self.datasets.lock().ok()?.get_cloned(&root.to_owned())?;
        let state = slot.try_lock().ok()?;
        state.clone()
    }

    pub(in crate::features) fn dataset(&self, root: &Path) -> Result<Arc<DatasetFeatures>, String> {
        let key = root.to_owned();
        let slot = {
            let mut datasets = self
                .datasets
                .lock()
                .map_err(|_| "feature cache lock was poisoned")?;
            if let Some(slot) = datasets.get_cloned(&key) {
                slot
            } else {
                let slot = Arc::new(Mutex::new(None));
                datasets.insert(key, slot.clone());
                slot
            }
        };
        let mut state = slot
            .lock()
            .map_err(|_| "dataset feature slot was poisoned")?;
        if let Some(found) = state.as_ref() {
            return Ok(found.clone());
        }
        let mut loaded = discover(root)?;
        self.load_authored_labels(root, &mut loaded)?;
        self.apply_tracking_identity_overlays(root, &mut loaded)?;
        let loaded = Arc::new(loaded);
        *state = Some(loaded.clone());
        Ok(loaded)
    }

    fn tracking_identity_path(&self, root: &Path, name: &str) -> PathBuf {
        self.state_dataset_dir(root)
            .map(|state| {
                state
                    .join("tracking")
                    .join(name)
                    .join("identity-state.json")
            })
            .unwrap_or_else(|| root.join("tracking").join(name).join("identity-state.json"))
    }

    fn apply_tracking_identity_overlays(
        &self,
        root: &Path,
        data: &mut DatasetFeatures,
    ) -> Result<(), String> {
        for set in &mut data.tracking {
            let sidecar = self.tracking_identity_path(root, &set.detections);
            let source = root
                .join("tracking")
                .join(&set.detections)
                .join("identity-state.json");
            let path = if sidecar.is_file() { &sidecar } else { &source };
            if !path.is_file() {
                continue;
            }
            let state: TrackingIdentityState = serde_json::from_slice(
                &fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?,
            )
            .map_err(|error| format!("{}: {error}", path.display()))?;
            let table = data
                .objects
                .iter()
                .find(|table| table.name == set.detections)
                .ok_or("tracking detections table disappeared")?;
            let ids = table
                .ids
                .as_ref()
                .ok_or("tracking detections table has no IDs")?;
            Arc::make_mut(set).apply_identity_state(ids, &state)?;
        }
        for table in &mut data.objects {
            if let Some(set) = data
                .tracking
                .iter()
                .find(|set| set.detections == table.name)
            {
                table.tracking = Some(set.clone());
            }
        }
        Ok(())
    }

    pub(in crate::features) fn invalidate_dataset(&self, root: &Path) -> Result<(), String> {
        self.datasets
            .lock()
            .map_err(|_| "feature cache lock was poisoned")?
            .remove(&root.to_owned());
        Ok(())
    }
}
