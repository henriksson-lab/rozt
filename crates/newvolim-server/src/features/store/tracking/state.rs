use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use newvolim_protocol::LineageAnnotationSnapshot;

/// Owns persisted lineage annotations and their in-memory projections.
#[derive(Clone, Default)]
pub(in crate::features::store) struct TrackingFeatureStore {
    pub(in crate::features::store) lineage_annotations:
        Arc<Mutex<HashMap<(PathBuf, String), LineageAnnotationSnapshot>>>,
}
