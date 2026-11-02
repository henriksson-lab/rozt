use crate::app_state::AppState;
use crate::auth_store::Identity;
use crate::http::error::CanonicalApiError;
use crate::server_services::scoped_blocking;
use axum::{
    extract::{Extension, Path as AxumPath, State},
    http::StatusCode,
    Json,
};
use newvolim_api_contracts::endpoints;
use newvolim_protocol as features;

pub(crate) async fn dataset_object_row(
    State(state): State<AppState>,
    AxumPath((dataset, objects, row)): AxumPath<(String, String, usize)>,
) -> Result<Json<serde_json::Value>, CanonicalApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.tracking().inspect_object(&root, &objects, row))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "object inspection task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(crate) async fn dataset_object_item(
    State(state): State<AppState>,
    AxumPath((dataset, objects, id)): AxumPath<(String, String, u64)>,
) -> Result<Json<serde_json::Value>, CanonicalApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.tracking().inspect_object_id(&root, &objects, id))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "object inspection task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::NOT_FOUND, message))
}

pub(crate) async fn dataset_object_review(
    State(state): State<AppState>,
    AxumPath((dataset, objects)): AxumPath<(String, String)>,
) -> Result<Json<features::ReviewSummary>, CanonicalApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.reviews().review_summary(&root, &objects))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "review task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(crate) async fn dataset_label_review(
    State(state): State<AppState>,
    AxumPath((dataset, label)): AxumPath<(String, String)>,
) -> Result<Json<features::ReviewSummary>, CanonicalApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.reviews().label_review_summary(&root, &label))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "label review task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(crate) async fn dataset_label_review_item(
    State(state): State<AppState>,
    AxumPath((dataset, label, id)): AxumPath<(String, String, u64)>,
) -> Result<Json<serde_json::Value>, CanonicalApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.reviews().label_review_item(&root, &label, id))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "label review item task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(crate) async fn mutate_dataset_label_review(
    State(state): State<AppState>,
    AxumPath((dataset, label)): AxumPath<(String, String)>,
    Json(mutation): Json<newvolim_protocol::ReviewMutation>,
) -> Result<Json<features::ReviewSummary>, CanonicalApiError> {
    let (dataset_id, _, _) = state.resolve_canonical_dataset_record(&dataset)?;
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    let changed_layer = label.clone();
    let result = scoped_blocking(move || {
        features
            .reviews()
            .mutate_label_review(&root, &label, mutation)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "label review mutation task failed".into(),
        )
    })?;
    let summary = result.map_err(|message| -> CanonicalApiError {
        let status = if message.contains("revision conflict") {
            StatusCode::CONFLICT
        } else {
            StatusCode::BAD_REQUEST
        };
        (status, message).into()
    })?;
    state
        .jobs
        .publish_dataset_change(newvolim_protocol::DatasetChangeEvent {
            dataset_id,
            kind: newvolim_protocol::DatasetChangeKind::LabelReview,
            layer: Some(changed_layer),
        });
    Ok(Json(summary))
}

/// `GET .../labels/{label}/segment-map`: the fragment -> segment map's revision and undo state.
pub(crate) async fn dataset_segment_map(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetLabelPath { dataset, label }): AxumPath<endpoints::DatasetLabelPath>,
) -> Result<Json<features::SegmentMapStatus>, CanonicalApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.segment_maps().segment_map_status(&root, &label))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "segment map task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

/// A segment map edit's error: 409 when the caller's revision is stale.
fn segment_map_error(message: String) -> CanonicalApiError {
    let status = if message.contains("revision conflict") {
        StatusCode::CONFLICT
    } else {
        StatusCode::BAD_REQUEST
    };
    (status, message).into()
}

fn publish_segment_edit<T>(
    state: &AppState,
    dataset: &str,
    label: String,
    result: Result<T, String>,
) -> Result<Json<T>, CanonicalApiError> {
    let value = result.map_err(segment_map_error)?;
    let (dataset_id, _, _) = state.resolve_canonical_dataset_record(dataset)?;
    state
        .jobs
        .publish_dataset_change(newvolim_protocol::DatasetChangeEvent {
            dataset_id,
            kind: newvolim_protocol::DatasetChangeKind::SegmentMap,
            layer: Some(label),
        });
    Ok(Json(value))
}

/// `POST .../labels/{label}/segment-map/merge`: merge segments `a` and `b`.
pub(crate) async fn merge_dataset_segments(
    State(state): State<AppState>,
    identity: Option<Extension<Identity>>,
    AxumPath(endpoints::DatasetLabelPath { dataset, label }): AxumPath<endpoints::DatasetLabelPath>,
    Json(request): Json<features::SegmentMergeRequest>,
) -> Result<Json<features::SegmentMapEditResponse>, CanonicalApiError> {
    let root = state.resolve_features(&dataset)?;
    let event_dataset = dataset.clone();
    let event_label = label.clone();
    let features = state.features.clone();
    let author = identity.map(|Extension(identity)| identity.0);
    let result = scoped_blocking(move || {
        features
            .segment_maps()
            .merge_segments(&root, &label, request, author)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "segment merge task failed".into(),
        )
    })?;
    publish_segment_edit(&state, &event_dataset, event_label, result)
}

/// `POST .../labels/{label}/segment-map/undo`: undo the latest live map edit.
pub(crate) async fn undo_dataset_segment_map(
    State(state): State<AppState>,
    identity: Option<Extension<Identity>>,
    AxumPath(endpoints::DatasetLabelPath { dataset, label }): AxumPath<endpoints::DatasetLabelPath>,
    Json(request): Json<features::SegmentUndoRequest>,
) -> Result<Json<features::SegmentMapEditResponse>, CanonicalApiError> {
    let root = state.resolve_features(&dataset)?;
    let event_dataset = dataset.clone();
    let event_label = label.clone();
    let features = state.features.clone();
    let author = identity.map(|Extension(identity)| identity.0);
    let result = scoped_blocking(move || {
        features
            .segment_maps()
            .undo_segment_map(&root, &label, request, author)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "segment map undo task failed".into(),
        )
    })?;
    publish_segment_edit(&state, &event_dataset, event_label, result)
}

/// `POST .../labels/{label}/segment-map/redo`: re-apply the latest undone map edit.
pub(crate) async fn redo_dataset_segment_map(
    State(state): State<AppState>,
    identity: Option<Extension<Identity>>,
    AxumPath(endpoints::DatasetLabelPath { dataset, label }): AxumPath<endpoints::DatasetLabelPath>,
    Json(request): Json<features::SegmentUndoRequest>,
) -> Result<Json<features::SegmentMapEditResponse>, CanonicalApiError> {
    let root = state.resolve_features(&dataset)?;
    let event_dataset = dataset.clone();
    let event_label = label.clone();
    let features = state.features.clone();
    let author = identity.map(|Extension(identity)| identity.0);
    let result = scoped_blocking(move || {
        features
            .segment_maps()
            .redo_segment_map(&root, &label, request, author)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "segment map redo task failed".into(),
        )
    })?;
    publish_segment_edit(&state, &event_dataset, event_label, result)
}

/// `POST .../labels/{label}/segment-map/split`: split a segment between seed sets A and B
/// along the minimum cut of the label's region graph; side B gets a new segment id.
pub(crate) async fn split_dataset_segment(
    State(state): State<AppState>,
    identity: Option<Extension<Identity>>,
    AxumPath(endpoints::DatasetLabelPath { dataset, label }): AxumPath<endpoints::DatasetLabelPath>,
    Json(request): Json<features::SegmentSplitRequest>,
) -> Result<Json<features::SegmentSplitResponse>, CanonicalApiError> {
    let root = state.resolve_features(&dataset)?;
    let event_dataset = dataset.clone();
    let event_label = label.clone();
    let features = state.features.clone();
    let author = identity.map(|Extension(identity)| identity.0);
    let result = scoped_blocking(move || {
        features
            .segment_maps()
            .split_segment(&root, &label, request, author)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "segment split task failed".into(),
        )
    })?;
    publish_segment_edit(&state, &event_dataset, event_label, result)
}

/// `POST .../labels/{label}/segment-map/detach`: move one fragment into a new segment.
pub(crate) async fn detach_dataset_fragment(
    State(state): State<AppState>,
    identity: Option<Extension<Identity>>,
    AxumPath(endpoints::DatasetLabelPath { dataset, label }): AxumPath<endpoints::DatasetLabelPath>,
    Json(request): Json<features::SegmentDetachRequest>,
) -> Result<Json<features::SegmentMapEditResponse>, CanonicalApiError> {
    let root = state.resolve_features(&dataset)?;
    let event_dataset = dataset.clone();
    let event_label = label.clone();
    let features = state.features.clone();
    let author = identity.map(|Extension(identity)| identity.0);
    let result = scoped_blocking(move || {
        features
            .segment_maps()
            .detach_fragment(&root, &label, request, author)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "fragment detach task failed".into(),
        )
    })?;
    publish_segment_edit(&state, &event_dataset, event_label, result)
}

/// One pick-and-paint drag against a fragment/supervoxel label layer. The target identity is
/// frozen from pointer-down and every touched fragment is committed as one map revision.
pub(crate) async fn paint_dataset_label(
    State(state): State<AppState>,
    identity: Option<Extension<Identity>>,
    AxumPath((dataset, label)): AxumPath<(String, String)>,
    Json(request): Json<newvolim_protocol::LabelPaintRequest>,
) -> Result<Json<newvolim_protocol::LabelPaintResponse>, CanonicalApiError> {
    let root = state.resolve_features(&dataset)?;
    let event_dataset = dataset.clone();
    let event_label = label.clone();
    let features = state.features.clone();
    let author = identity.map(|Extension(identity)| identity.0);
    let result = scoped_blocking(move || {
        features
            .segment_maps()
            .paint_fragments(&root, &label, request, author)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "label paint task failed".into(),
        )
    })?;
    publish_segment_edit(&state, &event_dataset, event_label, result)
}

/// `GET .../labels/{label}/segment-map/segments/{segment}`: a segment's fragments.
pub(crate) async fn dataset_segment_info(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetLabelSegmentPath {
        dataset,
        label,
        segment,
    }): AxumPath<endpoints::DatasetLabelSegmentPath>,
) -> Result<Json<features::SegmentInfo>, CanonicalApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.segment_maps().segment_info(&root, &label, segment))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "segment info task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(crate) async fn mutate_dataset_object_review(
    State(state): State<AppState>,
    AxumPath((dataset, objects)): AxumPath<(String, String)>,
    Json(mutation): Json<newvolim_protocol::ReviewMutation>,
) -> Result<Json<features::ReviewSummary>, CanonicalApiError> {
    let (dataset_id, _, _) = state.resolve_canonical_dataset_record(&dataset)?;
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    let changed_layer = objects.clone();
    let result =
        scoped_blocking(move || features.reviews().mutate_review(&root, &objects, mutation))
            .await
            .map_err(|_| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "review mutation task failed".into(),
                )
            })?;
    let summary = result.map_err(|message| -> CanonicalApiError {
        let status = if message.contains("revision conflict")
            || message.contains("stale")
            || message.contains("expired")
        {
            StatusCode::CONFLICT
        } else {
            StatusCode::BAD_REQUEST
        };
        (status, message).into()
    })?;
    state
        .jobs
        .publish_dataset_change(newvolim_protocol::DatasetChangeEvent {
            dataset_id,
            kind: newvolim_protocol::DatasetChangeKind::ObjectReview,
            layer: Some(changed_layer),
        });
    Ok(Json(summary))
}
