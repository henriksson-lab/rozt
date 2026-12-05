use super::application::{ProofreadingError, ProofreadingErrorKind, ProofreadingService};
use crate::auth_store::Identity;
use crate::dataset::context::DatasetProofreadingRouteState;
use crate::http::error::CanonicalApiError;
use axum::{
    extract::{Extension, Path as AxumPath, State},
    http::StatusCode,
    Json,
};
use newvolim_api_contracts::endpoints;
use newvolim_protocol as features;

fn application_error(error: ProofreadingError) -> CanonicalApiError {
    if error.kind == ProofreadingErrorKind::RevisionConflict {
        return CanonicalApiError::revision_conflict(
            error.message,
            error
                .current_revision
                .expect("revision conflict carries the authoritative revision"),
        );
    }
    let status = match error.kind {
        ProofreadingErrorKind::Invalid => StatusCode::BAD_REQUEST,
        ProofreadingErrorKind::Conflict => StatusCode::CONFLICT,
        ProofreadingErrorKind::RevisionConflict => unreachable!(),
        ProofreadingErrorKind::NotFound => StatusCode::NOT_FOUND,
        ProofreadingErrorKind::TaskFailed => StatusCode::INTERNAL_SERVER_ERROR,
    };
    CanonicalApiError::new(status, error.message)
}

fn service(state: &DatasetProofreadingRouteState) -> ProofreadingService {
    ProofreadingService::new(state.features.clone(), state.dataset_changes.clone())
}

pub(crate) async fn dataset_object_categories(
    State(state): State<DatasetProofreadingRouteState>,
    AxumPath((dataset, objects)): AxumPath<(String, String)>,
    axum::extract::Query(query): axum::extract::Query<features::CategorySearch>,
) -> Result<Json<Vec<features::CategoryValue>>, CanonicalApiError> {
    let root = state.resolver.resolve_features(&dataset)?;
    service(&state).object_categories(root, objects, query).await.map(Json).map_err(application_error)
}

pub(crate) async fn dataset_object_row(
    State(state): State<DatasetProofreadingRouteState>,
    AxumPath((dataset, objects, row)): AxumPath<(String, String, usize)>,
) -> Result<Json<serde_json::Value>, CanonicalApiError> {
    let root = state.resolver.resolve_features(&dataset)?;
    service(&state)
        .inspect_object(root, objects, row)
        .await
        .map(Json)
        .map_err(application_error)
}

pub(crate) async fn dataset_object_item(
    State(state): State<DatasetProofreadingRouteState>,
    AxumPath((dataset, objects, id)): AxumPath<(String, String, u64)>,
) -> Result<Json<serde_json::Value>, CanonicalApiError> {
    let root = state.resolver.resolve_features(&dataset)?;
    service(&state)
        .inspect_object_id(root, objects, id)
        .await
        .map(Json)
        .map_err(application_error)
}

pub(crate) async fn dataset_object_review(
    State(state): State<DatasetProofreadingRouteState>,
    AxumPath((dataset, objects)): AxumPath<(String, String)>,
) -> Result<Json<features::ReviewSummary>, CanonicalApiError> {
    let root = state.resolver.resolve_features(&dataset)?;
    service(&state)
        .object_review(root, objects)
        .await
        .map(Json)
        .map_err(application_error)
}

pub(crate) async fn dataset_label_review(
    State(state): State<DatasetProofreadingRouteState>,
    AxumPath((dataset, label)): AxumPath<(String, String)>,
) -> Result<Json<features::ReviewSummary>, CanonicalApiError> {
    let root = state.resolver.resolve_features(&dataset)?;
    service(&state)
        .label_review(root, label)
        .await
        .map(Json)
        .map_err(application_error)
}

pub(crate) async fn dataset_label_review_item(
    State(state): State<DatasetProofreadingRouteState>,
    AxumPath((dataset, label, id)): AxumPath<(String, String, u64)>,
) -> Result<Json<serde_json::Value>, CanonicalApiError> {
    let root = state.resolver.resolve_features(&dataset)?;
    service(&state)
        .label_review_item(root, label, id)
        .await
        .map(Json)
        .map_err(application_error)
}

pub(crate) async fn mutate_dataset_label_review(
    State(state): State<DatasetProofreadingRouteState>,
    AxumPath((dataset, label)): AxumPath<(String, String)>,
    Json(mutation): Json<newvolim_protocol::ReviewMutation>,
) -> Result<Json<features::ReviewSummary>, CanonicalApiError> {
    let (dataset_id, _, _) = state.resolver.resolve_canonical_dataset_record(&dataset)?;
    let root = state.resolver.resolve_features(&dataset)?;
    service(&state)
        .mutate_label_review(dataset_id, root, label, mutation)
        .await
        .map(Json)
        .map_err(application_error)
}

/// `GET .../labels/{label}/segment-map`: the fragment -> segment map's revision and undo state.
pub(crate) async fn dataset_segment_map(
    State(state): State<DatasetProofreadingRouteState>,
    AxumPath(endpoints::DatasetLabelPath { dataset, label }): AxumPath<endpoints::DatasetLabelPath>,
) -> Result<Json<features::SegmentMapStatus>, CanonicalApiError> {
    let root = state.resolver.resolve_features(&dataset)?;
    service(&state)
        .segment_map(root, label)
        .await
        .map(Json)
        .map_err(application_error)
}

/// `POST .../labels/{label}/segment-map/merge`: merge segments `a` and `b`.
pub(crate) async fn merge_dataset_segments(
    State(state): State<DatasetProofreadingRouteState>,
    identity: Option<Extension<Identity>>,
    AxumPath(endpoints::DatasetLabelPath { dataset, label }): AxumPath<endpoints::DatasetLabelPath>,
    Json(request): Json<features::SegmentMergeRequest>,
) -> Result<Json<features::SegmentMapEditResponse>, CanonicalApiError> {
    let (dataset_id, _, _) = state.resolver.resolve_canonical_dataset_record(&dataset)?;
    let root = state.resolver.resolve_features(&dataset)?;
    let author = identity.map(|Extension(identity)| identity.0);
    service(&state)
        .merge_segments(dataset_id, root, label, request, author)
        .await
        .map(Json)
        .map_err(application_error)
}

/// `POST .../labels/{label}/segment-map/undo`: undo the latest live map edit.
pub(crate) async fn undo_dataset_segment_map(
    State(state): State<DatasetProofreadingRouteState>,
    identity: Option<Extension<Identity>>,
    AxumPath(endpoints::DatasetLabelPath { dataset, label }): AxumPath<endpoints::DatasetLabelPath>,
    Json(request): Json<features::SegmentUndoRequest>,
) -> Result<Json<features::SegmentMapEditResponse>, CanonicalApiError> {
    let (dataset_id, _, _) = state.resolver.resolve_canonical_dataset_record(&dataset)?;
    let root = state.resolver.resolve_features(&dataset)?;
    let author = identity.map(|Extension(identity)| identity.0);
    service(&state)
        .undo_segment_map(dataset_id, root, label, request, author)
        .await
        .map(Json)
        .map_err(application_error)
}

/// `POST .../labels/{label}/segment-map/redo`: re-apply the latest undone map edit.
pub(crate) async fn redo_dataset_segment_map(
    State(state): State<DatasetProofreadingRouteState>,
    identity: Option<Extension<Identity>>,
    AxumPath(endpoints::DatasetLabelPath { dataset, label }): AxumPath<endpoints::DatasetLabelPath>,
    Json(request): Json<features::SegmentUndoRequest>,
) -> Result<Json<features::SegmentMapEditResponse>, CanonicalApiError> {
    let (dataset_id, _, _) = state.resolver.resolve_canonical_dataset_record(&dataset)?;
    let root = state.resolver.resolve_features(&dataset)?;
    let author = identity.map(|Extension(identity)| identity.0);
    service(&state)
        .redo_segment_map(dataset_id, root, label, request, author)
        .await
        .map(Json)
        .map_err(application_error)
}

/// `POST .../labels/{label}/segment-map/split`: split a segment between seed sets A and B
/// along the minimum cut of the label's region graph; side B gets a new segment id.
pub(crate) async fn split_dataset_segment(
    State(state): State<DatasetProofreadingRouteState>,
    identity: Option<Extension<Identity>>,
    AxumPath(endpoints::DatasetLabelPath { dataset, label }): AxumPath<endpoints::DatasetLabelPath>,
    Json(request): Json<features::SegmentSplitRequest>,
) -> Result<Json<features::SegmentSplitResponse>, CanonicalApiError> {
    let (dataset_id, _, _) = state.resolver.resolve_canonical_dataset_record(&dataset)?;
    let root = state.resolver.resolve_features(&dataset)?;
    let author = identity.map(|Extension(identity)| identity.0);
    service(&state)
        .split_segment(dataset_id, root, label, request, author)
        .await
        .map(Json)
        .map_err(application_error)
}

/// `POST .../labels/{label}/segment-map/detach`: move one fragment into a new segment.
pub(crate) async fn detach_dataset_fragment(
    State(state): State<DatasetProofreadingRouteState>,
    identity: Option<Extension<Identity>>,
    AxumPath(endpoints::DatasetLabelPath { dataset, label }): AxumPath<endpoints::DatasetLabelPath>,
    Json(request): Json<features::SegmentDetachRequest>,
) -> Result<Json<features::SegmentMapEditResponse>, CanonicalApiError> {
    let (dataset_id, _, _) = state.resolver.resolve_canonical_dataset_record(&dataset)?;
    let root = state.resolver.resolve_features(&dataset)?;
    let author = identity.map(|Extension(identity)| identity.0);
    service(&state)
        .detach_fragment(dataset_id, root, label, request, author)
        .await
        .map(Json)
        .map_err(application_error)
}

pub(crate) async fn create_dataset_label(
    State(state): State<DatasetProofreadingRouteState>,
    AxumPath(dataset): AxumPath<String>,
    Json(request): Json<newvolim_protocol::LabelLayerCreateRequest>,
) -> Result<Json<newvolim_protocol::LabelSummary>, CanonicalApiError> {
    let (dataset_id, _, _) = state.resolver.resolve_canonical_dataset_record(&dataset)?;
    let root = state.resolver.resolve_features(&dataset)?;
    let source_revision = state.resolver.resolve_source_revision(&dataset)?;
    service(&state)
        .create_label(dataset_id, root, request.name, source_revision)
        .await
        .map(Json)
        .map_err(application_error)
}

pub(crate) async fn paint_dataset_surface_label(
    State(state): State<DatasetProofreadingRouteState>,
    AxumPath((dataset, label)): AxumPath<(String, String)>,
    Json(request): Json<newvolim_protocol::LabelSurfacePaintRequest>,
) -> Result<Json<newvolim_protocol::LabelPaintResponse>, CanonicalApiError> {
    let (dataset_id, _, _) = state.resolver.resolve_canonical_dataset_record(&dataset)?;
    let root = state.resolver.resolve_features(&dataset)?;
    let source_root = state.resolver.resolve_dataset(&dataset)?;
    service(&state)
        .paint_surface_label(
            dataset_id,
            root,
            source_root,
            dataset,
            label,
            request,
            state.resolver.sessions(),
        )
        .await
        .map(Json)
        .map_err(application_error)
}

/// One pick-and-paint drag against a fragment/supervoxel label layer. The target identity is
/// frozen from pointer-down and every touched fragment is committed as one map revision.
pub(crate) async fn paint_dataset_label(
    State(state): State<DatasetProofreadingRouteState>,
    identity: Option<Extension<Identity>>,
    AxumPath((dataset, label)): AxumPath<(String, String)>,
    Json(request): Json<newvolim_protocol::LabelPaintRequest>,
) -> Result<Json<newvolim_protocol::LabelPaintResponse>, CanonicalApiError> {
    let (dataset_id, _, _) = state.resolver.resolve_canonical_dataset_record(&dataset)?;
    let root = state.resolver.resolve_features(&dataset)?;
    let author = identity.map(|Extension(identity)| identity.0);
    service(&state)
        .paint_label(dataset_id, root, label, request, author)
        .await
        .map(Json)
        .map_err(application_error)
}

/// `GET .../labels/{label}/segment-map/segments/{segment}`: a segment's fragments.
pub(crate) async fn dataset_segment_info(
    State(state): State<DatasetProofreadingRouteState>,
    AxumPath(endpoints::DatasetLabelSegmentPath {
        dataset,
        label,
        segment,
    }): AxumPath<endpoints::DatasetLabelSegmentPath>,
) -> Result<Json<features::SegmentInfo>, CanonicalApiError> {
    let root = state.resolver.resolve_features(&dataset)?;
    service(&state)
        .segment_info(root, label, segment)
        .await
        .map(Json)
        .map_err(application_error)
}

pub(crate) async fn mutate_dataset_object_review(
    State(state): State<DatasetProofreadingRouteState>,
    AxumPath((dataset, objects)): AxumPath<(String, String)>,
    Json(mutation): Json<newvolim_protocol::ReviewMutation>,
) -> Result<Json<features::ReviewSummary>, CanonicalApiError> {
    let (dataset_id, _, _) = state.resolver.resolve_canonical_dataset_record(&dataset)?;
    let root = state.resolver.resolve_features(&dataset)?;
    service(&state)
        .mutate_object_review(dataset_id, root, objects, mutation)
        .await
        .map(Json)
        .map_err(application_error)
}
