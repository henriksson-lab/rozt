use super::review::ReviewFeatures;
use super::trash::SegmentationTrash;
use std::{collections::HashSet, path::PathBuf, sync::Arc};

#[derive(Clone)]
pub(crate) struct FeatureStore {
    catalog: FeatureCatalog,
    labels: LabelFeatureStore,
    tracking: TrackingFeatureStore,
    queries: ObjectQueryStore,
    review_service: ReviewFeatures,
    trash: SegmentationTrash,
}

impl Default for FeatureStore {
    fn default() -> Self {
        let catalog = FeatureCatalog::default();
        let queries = ObjectQueryStore::with_marker_capacity(8);
        let review_gates = review_gate_store::ReviewGateStore::default();
        let reviews = ReviewFeatures::new(catalog.clone(), review_gates);
        Self {
            trash: SegmentationTrash::new(catalog.clone(), queries.clone(), reviews.clone()),
            review_service: reviews,
            catalog,
            labels: LabelFeatureStore::default(),
            tracking: TrackingFeatureStore::default(),
            queries,
        }
    }
}

mod catalog;
pub(super) use catalog::FeatureCatalog;

mod cache;

mod labels;
use labels::identity_segment_maps::IdentitySegmentMaps;
use labels::proofreading_context::ProofreadingContext;
use labels::state::LabelFeatureStore;
use labels::LabelFeatures;

mod manifest;
use manifest::FeatureManifestReader;

mod query_store;
pub(super) use query_store::ObjectQueryStore;

mod read_context;
use read_context::FeatureReadContext;

mod review_gate_store;
pub(super) use review_gate_store::ReviewGateStore;

pub(super) use labels::segment_map;

mod tracking;
use tracking::state::TrackingFeatureStore;
use tracking::TrackingFeatures;

mod overlays;
use overlays::OverlayFeatures;

impl FeatureStore {
    fn read_context(&self) -> FeatureReadContext {
        FeatureReadContext {
            catalog: self.catalog.clone(),
            labels: self.labels.clone(),
            identity_maps: self.identity_segment_maps(),
            reviews: self.review_service.clone(),
            queries: self.queries.clone(),
            tracking: self.tracking.clone(),
        }
    }

    fn identity_segment_maps(&self) -> IdentitySegmentMaps {
        IdentitySegmentMaps::new(
            self.labels.segment_maps.clone(),
            self.catalog.state_root.clone(),
        )
    }

    pub(crate) fn labels(&self) -> LabelFeatures {
        LabelFeatures::new(self.read_context())
    }

    pub(crate) fn tracking(&self) -> TrackingFeatures {
        TrackingFeatures::new(self.read_context())
    }

    pub(crate) fn manifests(&self) -> FeatureManifestReader {
        FeatureManifestReader::new(self.read_context())
    }

    pub(crate) fn overlays(&self) -> OverlayFeatures {
        OverlayFeatures::new(self.read_context())
    }

    pub(crate) fn reviews(&self) -> ReviewFeatures {
        self.review_service.clone()
    }

    pub(crate) fn trash(&self) -> SegmentationTrash {
        self.trash.clone()
    }

    pub(crate) fn segment_maps(&self) -> segment_map::SegmentMapFeatures {
        segment_map::SegmentMapFeatures::new(ProofreadingContext {
            catalog: self.catalog.clone(),
            labels: self.labels.clone(),
            identity_maps: self.identity_segment_maps(),
        })
    }

    pub fn invalidate_discovery(&self) -> Result<(), String> {
        self.catalog
            .datasets
            .lock()
            .map_err(|_| "feature cache lock was poisoned")?
            .clear();
        self.queries
            .markers
            .lock()
            .map_err(|_| "marker cache lock was poisoned")?
            .clear();
        self.review_service.clear_gate_tokens()?;
        self.labels
            .arrays
            .lock()
            .map_err(|_| "label array cache lock was poisoned")?
            .clear();
        self.labels.segment_maps.clear()?;
        Ok(())
    }

    /// Invalidate only datasets whose catalog identity or feature root changed. An ordinary
    /// no-change rescan must not evict gigabyte-scale tables, marker sets, or label readers for
    /// unrelated open images.
    pub fn invalidate_roots(&self, roots: &HashSet<PathBuf>) -> Result<(), String> {
        if roots.is_empty() {
            return Ok(());
        }
        self.catalog
            .datasets
            .lock()
            .map_err(|_| "feature cache lock was poisoned")?
            .retain(|root| !roots.contains(root));
        self.queries
            .markers
            .lock()
            .map_err(|_| "marker cache lock was poisoned")?
            .retain(|root| !roots.contains(root));
        self.review_service.retain_gate_tokens_for_roots(roots)?;
        self.labels
            .arrays
            .lock()
            .map_err(|_| "label array cache lock was poisoned")?
            .retain(|(root, _)| !roots.contains(root));
        self.labels.segment_maps.remove_roots(roots)?;
        self.labels.region_graphs.remove_roots(roots)?;
        Ok(())
    }

    pub fn with_state_root(state_root: Option<PathBuf>) -> Self {
        let mut store = Self::default();
        store.catalog.state_root = state_root.map(Arc::new);
        store.review_service = ReviewFeatures::new(
            store.catalog.clone(),
            review_gate_store::ReviewGateStore::default(),
        );
        store.trash = SegmentationTrash::new(
            store.catalog.clone(),
            store.queries.clone(),
            store.review_service.clone(),
        );
        store
    }
}
