use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::features::{model::DatasetFeatures, review::ReviewFeatures};

use super::{
    catalog::FeatureCatalog,
    labels::{identity_segment_maps::IdentitySegmentMaps, state::LabelFeatureStore},
    query_store::ObjectQueryStore,
    tracking::state::TrackingFeatureStore,
};

/// Shared read capabilities used by label and tracking services.
///
/// Review membership remains owned by `ReviewFeatures`; this context only carries its narrow
/// read service alongside the catalog and label caches needed by those consumers.
#[derive(Clone)]
pub(super) struct FeatureReadContext {
    pub(super) catalog: FeatureCatalog,
    pub(super) labels: LabelFeatureStore,
    pub(super) identity_maps: IdentitySegmentMaps,
    pub(super) reviews: ReviewFeatures,
    pub(super) queries: ObjectQueryStore,
    pub(super) tracking: TrackingFeatureStore,
}

impl FeatureReadContext {
    pub(super) fn dataset(&self, root: &Path) -> Result<Arc<DatasetFeatures>, String> {
        self.catalog.dataset(root)
    }

    pub(super) fn state_dataset_dir(&self, root: &Path) -> Option<PathBuf> {
        self.catalog.state_dataset_dir(root)
    }

    pub(super) fn invalidate_dataset(&self, root: &Path) -> Result<(), String> {
        self.catalog.invalidate_dataset(root)?;
        self.queries.invalidate_dataset(root)?;
        self.reviews.invalidate_dataset(root)
    }
}
