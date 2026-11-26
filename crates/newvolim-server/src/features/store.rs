use super::review::ReviewFeatures;
use super::trash::SegmentationTrash;
use crate::session_store::{DatasetRevisionReader, SessionStore};
use std::{collections::HashSet, path::PathBuf, sync::Arc};

#[derive(Clone)]
pub(crate) struct FeatureStore {
    catalog: FeatureCatalog,
    labels: LabelFeatureStore,
    tracking: TrackingFeatureStore,
    queries: ObjectQueryStore,
    review_service: ReviewFeatures,
    trash: SegmentationTrash,
    revisions: DatasetRevisionReader,
    render_extensions: Arc<newvolim_render::RenderExtensions>,
}

impl Default for FeatureStore {
    fn default() -> Self {
        Self::compose(
            FeatureCatalog::default(),
            DatasetRevisionReader::new(SessionStore::default()),
            Arc::new(newvolim_render::RenderExtensions::builtin().clone()),
        )
    }
}

pub(super) mod catalog;
use catalog::FeatureCatalog;

mod authored_labels;
pub(crate) use authored_labels::AuthoredLabelSource;
mod cache;

pub(super) mod labels;
use labels::identity_segment_maps::IdentitySegmentMaps;
pub(crate) use labels::plane_sampling::ImageBaseSlice;
use labels::proofreading_context::ProofreadingContext;
use labels::segment_map;
use labels::state::LabelFeatureStore;
use labels::LabelFeatures;

mod manifest;
use manifest::FeatureManifestReader;

pub(super) mod query_store;
use query_store::ObjectQueryStore;

pub(super) mod review_gate_store;

mod tracking;
use tracking::state::TrackingFeatureStore;
use tracking::TrackingFeatures;

mod overlays;
use overlays::OverlayFeatures;

impl FeatureStore {
    fn compose(
        catalog: FeatureCatalog,
        revisions: DatasetRevisionReader,
        render_extensions: Arc<newvolim_render::RenderExtensions>,
    ) -> Self {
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
            revisions,
            render_extensions,
        }
    }

    fn identity_segment_maps(&self) -> IdentitySegmentMaps {
        IdentitySegmentMaps::new(
            self.labels.segment_maps.clone(),
            self.catalog.state_root.clone(),
        )
    }

    pub(crate) fn labels(&self) -> LabelFeatures {
        LabelFeatures::new(
            self.catalog.clone(),
            self.labels.clone(),
            self.identity_segment_maps(),
            #[cfg(test)]
            self.review_service.clone(),
        )
    }

    pub(crate) fn tracking(&self) -> TrackingFeatures {
        TrackingFeatures::new(
            self.catalog.clone(),
            self.labels(),
            self.review_service.clone(),
            self.queries.clone(),
            self.tracking.clone(),
        )
    }

    /// Cheap presence of labels and object tables for one feature root: directory listings and
    /// small metadata files only, never table rows or pixels. When the full feature data of
    /// `root` is already cached its exact answer is used.
    pub(crate) fn source_presence(&self, root: &std::path::Path) -> (bool, bool) {
        if let Some(data) = self.catalog.cached(root) {
            return (!data.labels.is_empty(), !data.objects.is_empty());
        }
        let (labels, objects) = super::discovery::source_presence(root);
        (labels || self.catalog.has_authored_labels(root), objects)
    }

    pub(crate) fn manifests(&self) -> FeatureManifestReader {
        FeatureManifestReader::new(
            self.catalog.clone(),
            self.identity_segment_maps(),
            self.revisions.clone(),
        )
    }

    pub(crate) fn overlays(&self) -> OverlayFeatures {
        OverlayFeatures::new(
            self.catalog.clone(),
            self.labels(),
            self.labels.clone(),
            self.identity_segment_maps(),
            self.review_service.clone(),
            self.queries.clone(),
            self.tracking(),
            self.render_extensions.clone(),
        )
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

    #[cfg(test)]
    pub fn with_state_root(state_root: Option<PathBuf>) -> Self {
        Self::compose(
            FeatureCatalog::with_state_root(state_root),
            DatasetRevisionReader::new(SessionStore::default()),
            Arc::new(newvolim_render::RenderExtensions::builtin().clone()),
        )
    }

    pub(crate) fn with_revision_reader(revisions: DatasetRevisionReader) -> Self {
        Self::compose(
            FeatureCatalog::default(),
            revisions,
            Arc::new(newvolim_render::RenderExtensions::builtin().clone()),
        )
    }

    pub(crate) fn with_state_root_and_sessions(
        state_root: Option<PathBuf>,
        revisions: DatasetRevisionReader,
        render_extensions: Arc<newvolim_render::RenderExtensions>,
    ) -> Self {
        Self::compose(
            FeatureCatalog::with_state_root(state_root),
            revisions,
            render_extensions,
        )
    }

    pub(crate) fn render_extensions(&self) -> Arc<newvolim_render::RenderExtensions> {
        self.render_extensions.clone()
    }
}
