use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

use super::cache::BoundedLru;
use crate::features::model::DatasetFeatures;

type DatasetFeatureSlot = Arc<Mutex<Option<Arc<DatasetFeatures>>>>;

/// Owns discovered feature data and the optional server-side persistence root.
///
/// Other feature services share this owner rather than maintaining independent discovery or
/// persistence identities.
#[derive(Clone)]
pub(super) struct FeatureCatalog {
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
