//! Typed proofreading use cases. HTTP extraction and status mapping live in `routes`.

use crate::{
    features::store::FeatureStore, jobs::dataset_capabilities::DatasetChangePublisher,
    server_services::scoped_blocking,
};
use newvolim_protocol as features;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ProofreadingErrorKind {
    Invalid,
    Conflict,
    RevisionConflict,
    NotFound,
    TaskFailed,
}

#[derive(Debug)]
pub(super) struct ProofreadingError {
    pub(super) kind: ProofreadingErrorKind,
    pub(super) message: String,
    pub(super) current_revision: Option<u64>,
}

impl ProofreadingError {
    fn invalid(message: String) -> Self {
        Self {
            kind: ProofreadingErrorKind::Invalid,
            message,
            current_revision: None,
        }
    }

    fn not_found(message: String) -> Self {
        Self {
            kind: ProofreadingErrorKind::NotFound,
            message,
            current_revision: None,
        }
    }

    fn task_failed(task: &'static str) -> Self {
        Self {
            kind: ProofreadingErrorKind::TaskFailed,
            message: format!("{task} task failed"),
            current_revision: None,
        }
    }

    fn publication_failed(error: impl std::fmt::Display) -> Self {
        Self {
            kind: ProofreadingErrorKind::TaskFailed,
            message: format!("dataset change publication failed: {error}"),
            current_revision: None,
        }
    }

    fn mutation(error: crate::features::FeatureMutationError) -> Self {
        let current_revision = error.current_revision();
        let kind = match (error.kind(), current_revision) {
            (crate::features::FeatureMutationErrorKind::Conflict, Some(_)) => {
                ProofreadingErrorKind::RevisionConflict
            }
            (crate::features::FeatureMutationErrorKind::Invalid, _) => {
                ProofreadingErrorKind::Invalid
            }
            (crate::features::FeatureMutationErrorKind::Conflict, None) => {
                ProofreadingErrorKind::Conflict
            }
        };
        Self {
            kind,
            message: error.into_message(),
            current_revision,
        }
    }
}

#[derive(Clone)]
pub(super) struct ProofreadingService {
    features: FeatureStore,
    dataset_changes: DatasetChangePublisher,
}

impl ProofreadingService {
    pub(super) fn new(features: FeatureStore, dataset_changes: DatasetChangePublisher) -> Self {
        Self {
            features,
            dataset_changes,
        }
    }

    async fn run<T, F>(
        &self,
        task: &'static str,
        operation: F,
    ) -> Result<Result<T, String>, ProofreadingError>
    where
        T: Send + 'static,
        F: FnOnce(FeatureStore) -> Result<T, String> + Send + 'static,
    {
        let features = self.features.clone();
        scoped_blocking(move || operation(features))
            .await
            .map_err(|_| ProofreadingError::task_failed(task))
    }

    async fn run_mutation<T, F>(
        &self,
        task: &'static str,
        operation: F,
    ) -> Result<Result<T, crate::features::FeatureMutationError>, ProofreadingError>
    where
        T: Send + 'static,
        F: FnOnce(FeatureStore) -> Result<T, crate::features::FeatureMutationError>
            + Send
            + 'static,
    {
        let features = self.features.clone();
        scoped_blocking(move || operation(features))
            .await
            .map_err(|_| ProofreadingError::task_failed(task))
    }

    pub(super) async fn object_categories(
        &self,
        root: PathBuf,
        objects: String,
        query: newvolim_protocol::CategorySearch,
    ) -> Result<Vec<newvolim_protocol::CategoryValue>, ProofreadingError> {
        self.run("category search", move |features| {
            features.tracking().object_categories(&root, &objects, query)
        }).await?.map_err(ProofreadingError::invalid)
    }

    pub(super) async fn inspect_object(
        &self,
        root: PathBuf,
        objects: String,
        row: usize,
    ) -> Result<serde_json::Value, ProofreadingError> {
        self.run("object inspection", move |features| {
            features.tracking().inspect_object(&root, &objects, row)
        })
        .await?
        .map_err(ProofreadingError::invalid)
    }

    pub(super) async fn inspect_object_id(
        &self,
        root: PathBuf,
        objects: String,
        id: u64,
    ) -> Result<serde_json::Value, ProofreadingError> {
        self.run("object inspection", move |features| {
            features.tracking().inspect_object_id(&root, &objects, id)
        })
        .await?
        .map_err(ProofreadingError::not_found)
    }

    pub(super) async fn object_review(
        &self,
        root: PathBuf,
        objects: String,
    ) -> Result<features::ReviewSummary, ProofreadingError> {
        self.run("review", move |features| {
            features.reviews().review_summary(&root, &objects)
        })
        .await?
        .map_err(ProofreadingError::invalid)
    }

    pub(super) async fn label_review(
        &self,
        root: PathBuf,
        label: String,
    ) -> Result<features::ReviewSummary, ProofreadingError> {
        self.run("label review", move |features| {
            features.reviews().label_review_summary(&root, &label)
        })
        .await?
        .map_err(ProofreadingError::invalid)
    }

    pub(super) async fn label_review_item(
        &self,
        root: PathBuf,
        label: String,
        id: u64,
    ) -> Result<serde_json::Value, ProofreadingError> {
        self.run("label review item", move |features| {
            features.reviews().label_review_item(&root, &label, id)
        })
        .await?
        .map_err(ProofreadingError::invalid)
    }

    pub(super) async fn mutate_label_review(
        &self,
        dataset_id: features::CanonicalDatasetId,
        root: PathBuf,
        label: String,
        mutation: features::ReviewMutation,
    ) -> Result<features::ReviewSummary, ProofreadingError> {
        let event_label = label.clone();
        let summary = self
            .run_mutation("label review mutation", move |features| {
                features
                    .reviews()
                    .mutate_label_review(&root, &label, mutation)
            })
            .await?
            .map_err(ProofreadingError::mutation)?;
        self.publish_change(
            dataset_id,
            features::DatasetChangeKind::LabelReview,
            event_label,
        )?;
        Ok(summary)
    }

    pub(super) async fn segment_map(
        &self,
        root: PathBuf,
        label: String,
    ) -> Result<features::SegmentMapStatus, ProofreadingError> {
        self.run("segment map", move |features| {
            features.segment_maps().segment_map_status(&root, &label)
        })
        .await?
        .map_err(ProofreadingError::invalid)
    }

    async fn segment_edit<T, F>(
        &self,
        task: &'static str,
        dataset_id: features::CanonicalDatasetId,
        label: String,
        operation: F,
    ) -> Result<T, ProofreadingError>
    where
        T: Send + 'static,
        F: FnOnce(FeatureStore) -> Result<T, crate::features::FeatureMutationError>
            + Send
            + 'static,
    {
        let result = self
            .run_mutation(task, operation)
            .await?
            .map_err(ProofreadingError::mutation)?;
        self.publish_change(dataset_id, features::DatasetChangeKind::SegmentMap, label)?;
        Ok(result)
    }

    pub(super) async fn merge_segments(
        &self,
        dataset_id: features::CanonicalDatasetId,
        root: PathBuf,
        label: String,
        request: features::SegmentMergeRequest,
        author: Option<String>,
    ) -> Result<features::SegmentMapEditResponse, ProofreadingError> {
        let event_label = label.clone();
        self.segment_edit("segment merge", dataset_id, event_label, move |features| {
            features
                .segment_maps()
                .merge_segments(&root, &label, request, author)
        })
        .await
    }

    pub(super) async fn undo_segment_map(
        &self,
        dataset_id: features::CanonicalDatasetId,
        root: PathBuf,
        label: String,
        request: features::SegmentUndoRequest,
        author: Option<String>,
    ) -> Result<features::SegmentMapEditResponse, ProofreadingError> {
        let event_label = label.clone();
        self.segment_edit(
            "segment map undo",
            dataset_id,
            event_label,
            move |features| {
                features
                    .segment_maps()
                    .undo_segment_map(&root, &label, request, author)
            },
        )
        .await
    }

    pub(super) async fn redo_segment_map(
        &self,
        dataset_id: features::CanonicalDatasetId,
        root: PathBuf,
        label: String,
        request: features::SegmentUndoRequest,
        author: Option<String>,
    ) -> Result<features::SegmentMapEditResponse, ProofreadingError> {
        let event_label = label.clone();
        self.segment_edit(
            "segment map redo",
            dataset_id,
            event_label,
            move |features| {
                features
                    .segment_maps()
                    .redo_segment_map(&root, &label, request, author)
            },
        )
        .await
    }

    pub(super) async fn split_segment(
        &self,
        dataset_id: features::CanonicalDatasetId,
        root: PathBuf,
        label: String,
        request: features::SegmentSplitRequest,
        author: Option<String>,
    ) -> Result<features::SegmentSplitResponse, ProofreadingError> {
        let event_label = label.clone();
        self.segment_edit("segment split", dataset_id, event_label, move |features| {
            features
                .segment_maps()
                .split_segment(&root, &label, request, author)
        })
        .await
    }

    pub(super) async fn detach_fragment(
        &self,
        dataset_id: features::CanonicalDatasetId,
        root: PathBuf,
        label: String,
        request: features::SegmentDetachRequest,
        author: Option<String>,
    ) -> Result<features::SegmentMapEditResponse, ProofreadingError> {
        let event_label = label.clone();
        self.segment_edit(
            "fragment detach",
            dataset_id,
            event_label,
            move |features| {
                features
                    .segment_maps()
                    .detach_fragment(&root, &label, request, author)
            },
        )
        .await
    }

    pub(super) async fn create_label(
        &self,
        dataset_id: features::CanonicalDatasetId,
        root: PathBuf,
        name: String,
        source_revision: String,
    ) -> Result<features::LabelSummary, ProofreadingError> {
        let provenance = crate::features::store::AuthoredLabelSource {
            locator: dataset_id.clone(),
            revision: source_revision,
        };
        let event = name.clone();
        let summary = self
            .run("create surface annotation layer", move |features| {
                features.create_authored_label(&root, &name, &provenance)
            })
            .await?
            .map_err(ProofreadingError::invalid)?;
        self.publish_change(dataset_id, features::DatasetChangeKind::SegmentMap, event)?;
        Ok(summary)
    }

    pub(super) async fn paint_surface_label(
        &self,
        dataset_id: features::CanonicalDatasetId,
        root: PathBuf,
        source_root: PathBuf,
        dataset: String,
        label: String,
        request: features::LabelSurfacePaintRequest,
        sessions: crate::session_store::SessionStore,
    ) -> Result<features::LabelPaintResponse, ProofreadingError> {
        let event = label.clone();
        self.segment_edit("surface label paint", dataset_id, event, move |features| {
            let session = sessions
                .session_for(&dataset, &source_root)
                .map_err(crate::features::FeatureMutationError::invalid)?;
            super::surface::paint(&features, session, &root, &label, request)
        })
        .await
    }

    pub(super) async fn paint_label(
        &self,
        dataset_id: features::CanonicalDatasetId,
        root: PathBuf,
        label: String,
        request: features::LabelPaintRequest,
        author: Option<String>,
    ) -> Result<features::LabelPaintResponse, ProofreadingError> {
        let event_label = label.clone();
        self.segment_edit("label paint", dataset_id, event_label, move |features| {
            features
                .segment_maps()
                .paint_fragments(&root, &label, request, author)
        })
        .await
    }

    pub(super) async fn segment_info(
        &self,
        root: PathBuf,
        label: String,
        segment: u64,
    ) -> Result<features::SegmentInfo, ProofreadingError> {
        self.run("segment info", move |features| {
            features.segment_maps().segment_info(&root, &label, segment)
        })
        .await?
        .map_err(ProofreadingError::invalid)
    }

    pub(super) async fn mutate_object_review(
        &self,
        dataset_id: features::CanonicalDatasetId,
        root: PathBuf,
        objects: String,
        mutation: features::ReviewMutation,
    ) -> Result<features::ReviewSummary, ProofreadingError> {
        let event_layer = objects.clone();
        let summary = self
            .run_mutation("review mutation", move |features| {
                features.reviews().mutate_review(&root, &objects, mutation)
            })
            .await?
            .map_err(ProofreadingError::mutation)?;
        self.publish_change(
            dataset_id,
            features::DatasetChangeKind::ObjectReview,
            event_layer,
        )?;
        Ok(summary)
    }

    fn publish_change(
        &self,
        dataset_id: features::CanonicalDatasetId,
        kind: features::DatasetChangeKind,
        layer: String,
    ) -> Result<(), ProofreadingError> {
        self.dataset_changes
            .publish(features::DatasetChangeEvent {
                dataset_id,
                kind,
                layer: Some(layer),
            })
            .map_err(ProofreadingError::publication_failed)
    }
}
