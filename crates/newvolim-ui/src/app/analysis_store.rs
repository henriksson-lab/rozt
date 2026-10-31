//! Cross-dataset analysis workspace owner.

use super::*;

#[derive(Clone, Copy)]
pub(super) struct AnalysisDomainStore {
    pub collections: RwSignal<Vec<CollectionSummary>>,
    pub selected_collection: RwSignal<Option<CollectionManifest>>,
    pub embedding: RwSignal<Option<Arc<EmbeddingSample>>>,
    pub embedding_loading: RwSignal<bool>,
    pub embedding_axes: RwSignal<Vec<String>>,
    pub embedding_3d: RwSignal<bool>,
    pub embedding_camera: RwSignal<[f64; 3]>,
    pub scree_open: RwSignal<bool>,
    pub selected_object: RwSignal<Option<EmbeddingPoint>>,
    pub located_object: RwSignal<Option<LocatedObject>>,
    pub selected_objects: RwSignal<Vec<EmbeddingPoint>>,
    pub predicates: RwSignal<Vec<CollectionRangePredicate>>,
    pub histogram: RwSignal<Option<CollectionHistogram>>,
    pub grouped_histogram: RwSignal<Option<CollectionHistogram>>,
    pub grouped_histogram_loading: RwSignal<bool>,
    pub histogram_mode: RwSignal<AnalysisHistogramMode>,
    pub histogram_column: RwSignal<Option<String>>,
    pub color_column: RwSignal<Option<String>>,
    pub pending_selection: StoredValue<Vec<ObjectRef>>,
    pub requests: StoredValue<AnalysisStore>,
}

impl AnalysisDomainStore {
    pub fn new() -> Self {
        Self {
            collections: RwSignal::new(Vec::new()),
            selected_collection: RwSignal::new(None),
            embedding: RwSignal::new(None),
            embedding_loading: RwSignal::new(false),
            embedding_axes: RwSignal::new(Vec::new()),
            embedding_3d: RwSignal::new(false),
            embedding_camera: RwSignal::new([0.65, -0.45, 1.0]),
            scree_open: RwSignal::new(false),
            selected_object: RwSignal::new(None),
            located_object: RwSignal::new(None),
            selected_objects: RwSignal::new(Vec::new()),
            predicates: RwSignal::new(Vec::new()),
            histogram: RwSignal::new(None),
            grouped_histogram: RwSignal::new(None),
            grouped_histogram_loading: RwSignal::new(false),
            histogram_mode: RwSignal::new(AnalysisHistogramMode::Single),
            histogram_column: RwSignal::new(None),
            color_column: RwSignal::new(None),
            pending_selection: StoredValue::new(Vec::new()),
            requests: StoredValue::new(AnalysisStore::default()),
        }
    }
}
