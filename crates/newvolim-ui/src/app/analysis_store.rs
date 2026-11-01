//! Cross-dataset analysis workspace owner.
use super::{AnalysisHistogramMode, AnalysisQueryKey, AnalysisStore, Arc, HashMap, RequestToken};
use crate::api::{
    CollectionHistogram, CollectionManifest, CollectionRangePredicate, CollectionSummary,
    DatasetImageDescriptor, EmbeddingPoint, EmbeddingSample, LocatedObject, ObjectRef,
};
use leptos::prelude::*;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct AnalysisImageRequestKey {
    pub(super) origin: String,
    pub(super) connection_generation: u64,
    pub(super) source_id: String,
    pub(super) dataset_id: String,
    pub(super) publication: u64,
    pub(super) source_revision: String,
}

impl AnalysisImageRequestKey {
    pub(super) fn route_token(&self) -> String {
        format!("{}::{}", self.source_id, self.dataset_id)
    }

    pub(super) fn dataset_authority(
        &self,
    ) -> Result<crate::dataset_workspace::DatasetAuthority, String> {
        let dataset_id = newvolim_protocol::CanonicalDatasetId::new(self.dataset_id.clone())?;
        let publication = std::num::NonZeroU64::new(self.publication)
            .map(newvolim_protocol::PinnedDatasetVersion::new)
            .ok_or_else(|| "analysis image publication must be nonzero".to_owned())?;
        Ok(crate::dataset_workspace::DatasetAuthority {
            origin: self.origin.clone(),
            source_id: self.source_id.clone(),
            dataset_id,
            publication,
            source_revision: self.source_revision.clone(),
        })
    }
}

pub(super) enum AnalysisCommand {
    CollectionsLoaded(Vec<CollectionSummary>),
    DisplayCollection(Option<CollectionManifest>),
    DisplayEmbedding(Option<Arc<EmbeddingSample>>),
    MarkEmbeddingLoading(bool),
    ChooseAxes(Vec<String>),
    ChooseProjectionMode(bool),
    MoveCamera([f64; 3]),
    ShowScree(bool),
    FocusPrimaryObject(Option<EmbeddingPoint>),
    ResolveLocatedObject(Option<LocatedObject>),
    CommitObjectSelection(Vec<EmbeddingPoint>),
    CommitGates(Vec<CollectionRangePredicate>),
    PresentHistogram(Option<CollectionHistogram>),
    GroupedPresentHistogram(Option<CollectionHistogram>),
    MarkGroupedHistogramLoading(bool),
    HistogramModeChosen(AnalysisHistogramMode),
    HistogramColumnChosen(Option<String>),
    ColorColumnChosen(Option<String>),
    RestorePendingSelection(Vec<ObjectRef>),
    ImageDescriptorCached {
        key: AnalysisImageRequestKey,
        descriptor: DatasetImageDescriptor,
    },
}

#[derive(Clone, Copy)]
pub(super) struct AnalysisDomainStore {
    pub(super) collections: ReadSignal<Vec<CollectionSummary>>,
    write_collections: WriteSignal<Vec<CollectionSummary>>,
    pub(super) selected_collection: ReadSignal<Option<CollectionManifest>>,
    write_selected_collection: WriteSignal<Option<CollectionManifest>>,
    pub(super) embedding: ReadSignal<Option<Arc<EmbeddingSample>>>,
    write_embedding: WriteSignal<Option<Arc<EmbeddingSample>>>,
    pub(super) embedding_loading: ReadSignal<bool>,
    write_embedding_loading: WriteSignal<bool>,
    pub(super) embedding_axes: ReadSignal<Vec<String>>,
    write_embedding_axes: WriteSignal<Vec<String>>,
    pub embedding_3d: ReadSignal<bool>,
    write_embedding_3d: WriteSignal<bool>,
    pub(super) embedding_camera: ReadSignal<[f64; 3]>,
    write_embedding_camera: WriteSignal<[f64; 3]>,
    pub(super) scree_open: ReadSignal<bool>,
    write_scree_open: WriteSignal<bool>,
    pub(super) selected_object: ReadSignal<Option<EmbeddingPoint>>,
    write_selected_object: WriteSignal<Option<EmbeddingPoint>>,
    pub(super) located_object: ReadSignal<Option<LocatedObject>>,
    write_located_object: WriteSignal<Option<LocatedObject>>,
    pub(super) selected_objects: ReadSignal<Vec<EmbeddingPoint>>,
    write_selected_objects: WriteSignal<Vec<EmbeddingPoint>>,
    pub(super) predicates: ReadSignal<Vec<CollectionRangePredicate>>,
    write_predicates: WriteSignal<Vec<CollectionRangePredicate>>,
    pub(super) histogram: ReadSignal<Option<CollectionHistogram>>,
    write_histogram: WriteSignal<Option<CollectionHistogram>>,
    pub(super) grouped_histogram: ReadSignal<Option<CollectionHistogram>>,
    write_grouped_histogram: WriteSignal<Option<CollectionHistogram>>,
    pub(super) grouped_histogram_loading: ReadSignal<bool>,
    write_grouped_histogram_loading: WriteSignal<bool>,
    pub(super) histogram_mode: ReadSignal<AnalysisHistogramMode>,
    write_histogram_mode: WriteSignal<AnalysisHistogramMode>,
    pub(super) histogram_column: ReadSignal<Option<String>>,
    write_histogram_column: WriteSignal<Option<String>>,
    pub(super) color_column: ReadSignal<Option<String>>,
    write_color_column: WriteSignal<Option<String>>,
    pending_selection: StoredValue<Vec<ObjectRef>>,
    requests: StoredValue<AnalysisStore>,
    image_descriptors: StoredValue<HashMap<AnalysisImageRequestKey, DatasetImageDescriptor>>,
}

impl AnalysisDomainStore {
    pub fn new() -> Self {
        let (collections, write_collections) = signal(Vec::new());
        let (selected_collection, write_selected_collection) = signal(None);
        let (embedding, write_embedding) = signal(None);
        let (embedding_loading, write_embedding_loading) = signal(false);
        let (embedding_axes, write_embedding_axes) = signal(Vec::new());
        let (embedding_3d, write_embedding_3d) = signal(false);
        let (embedding_camera, write_embedding_camera) = signal([0.65, -0.45, 1.0]);
        let (scree_open, write_scree_open) = signal(false);
        let (selected_object, write_selected_object) = signal(None);
        let (located_object, write_located_object) = signal(None);
        let (selected_objects, write_selected_objects) = signal(Vec::new());
        let (predicates, write_predicates) = signal(Vec::new());
        let (histogram, write_histogram) = signal(None);
        let (grouped_histogram, write_grouped_histogram) = signal(None);
        let (grouped_histogram_loading, write_grouped_histogram_loading) = signal(false);
        let (histogram_mode, write_histogram_mode) = signal(AnalysisHistogramMode::Single);
        let (histogram_column, write_histogram_column) = signal(None);
        let (color_column, write_color_column) = signal(None);
        Self {
            collections,
            write_collections,
            selected_collection,
            write_selected_collection,
            embedding,
            write_embedding,
            embedding_loading,
            write_embedding_loading,
            embedding_axes,
            write_embedding_axes,
            embedding_3d,
            write_embedding_3d,
            embedding_camera,
            write_embedding_camera,
            scree_open,
            write_scree_open,
            selected_object,
            write_selected_object,
            located_object,
            write_located_object,
            selected_objects,
            write_selected_objects,
            predicates,
            write_predicates,
            histogram,
            write_histogram,
            grouped_histogram,
            write_grouped_histogram,
            grouped_histogram_loading,
            write_grouped_histogram_loading,
            histogram_mode,
            write_histogram_mode,
            histogram_column,
            write_histogram_column,
            color_column,
            write_color_column,
            pending_selection: StoredValue::new(Vec::new()),
            requests: StoredValue::new(AnalysisStore::default()),
            image_descriptors: StoredValue::new(HashMap::new()),
        }
    }
    pub(super) fn apply(self, c: AnalysisCommand) {
        match c {
            AnalysisCommand::CollectionsLoaded(v) => self.write_collections.set(v),
            AnalysisCommand::DisplayCollection(v) => self.write_selected_collection.set(v),
            AnalysisCommand::DisplayEmbedding(v) => self.write_embedding.set(v),
            AnalysisCommand::MarkEmbeddingLoading(v) => self.write_embedding_loading.set(v),
            AnalysisCommand::ChooseAxes(v) => self.write_embedding_axes.set(v),
            AnalysisCommand::ChooseProjectionMode(v) => self.write_embedding_3d.set(v),
            AnalysisCommand::MoveCamera(v) => self.write_embedding_camera.set(v),
            AnalysisCommand::ShowScree(v) => self.write_scree_open.set(v),
            AnalysisCommand::FocusPrimaryObject(v) => self.write_selected_object.set(v),
            AnalysisCommand::ResolveLocatedObject(v) => self.write_located_object.set(v),
            AnalysisCommand::CommitObjectSelection(v) => self.write_selected_objects.set(v),
            AnalysisCommand::CommitGates(v) => self.write_predicates.set(v),
            AnalysisCommand::PresentHistogram(v) => self.write_histogram.set(v),
            AnalysisCommand::GroupedPresentHistogram(v) => self.write_grouped_histogram.set(v),
            AnalysisCommand::MarkGroupedHistogramLoading(v) => {
                self.write_grouped_histogram_loading.set(v)
            }
            AnalysisCommand::HistogramModeChosen(v) => self.write_histogram_mode.set(v),
            AnalysisCommand::HistogramColumnChosen(v) => self.write_histogram_column.set(v),
            AnalysisCommand::ColorColumnChosen(v) => self.write_color_column.set(v),
            AnalysisCommand::RestorePendingSelection(v) => self.pending_selection.set_value(v),
            AnalysisCommand::ImageDescriptorCached { key, descriptor } => {
                self.image_descriptors.update_value(|cache| {
                    cache.insert(key, descriptor);
                })
            }
        }
    }
    pub(super) fn pending_selection(self) -> Vec<ObjectRef> {
        self.pending_selection.get_value()
    }
    pub(super) fn begin_request(self, key: AnalysisQueryKey) -> RequestToken {
        self.requests
            .try_update_value(|store| store.request(key))
            .expect("analysis request store is live")
    }
    pub(super) fn accepts_request(self, token: RequestToken, key: &AnalysisQueryKey) -> bool {
        self.requests
            .try_with_value(|store| store.accepts(token, key))
            .unwrap_or(false)
    }
    pub(super) fn finish_request(self, token: RequestToken, key: &AnalysisQueryKey) -> bool {
        self.requests
            .try_update_value(|store| store.finish(token, key))
            .unwrap_or(false)
    }
    pub(super) fn fail_request(
        self,
        token: RequestToken,
        key: &AnalysisQueryKey,
        message: String,
    ) -> bool {
        self.requests
            .try_update_value(|store| store.fail(token, key, message))
            .unwrap_or(false)
    }
    pub(super) fn cached_image_descriptor(
        self,
        key: &AnalysisImageRequestKey,
    ) -> Option<DatasetImageDescriptor> {
        self.image_descriptors
            .with_value(|cache| cache.get(key).cloned())
    }

    pub(super) fn retire_requests(self) {
        self.requests.update_value(AnalysisStore::retire_all);
    }
}
