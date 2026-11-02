//! Annotation-training snapshot transport and image-digest application helper.

use crate::{
    app_state::AnnotationSnapshotRouteState, auth_store::Identity, http::error::CanonicalApiError,
    sam::application::preview::apply_sam_image_recipe, server_services::scoped_blocking,
};
use axum::{
    extract::{Extension, Path as AxumPath, State},
    http::StatusCode,
    Json,
};
use newvolim_portable::{
    render::slices::{portable_plane_crop_rgba, rgba_over_black_rgb},
    session::LocalSession,
};
use newvolim_protocol::{
    AnnotationSnapshot, AnnotationSnapshotCreate, AnnotationSnapshotSummary, SamRleMask,
    SamWorkArea,
};
use sha2::{Digest, Sha256};

pub(crate) async fn get_annotation_snapshot(
    State(state): State<AnnotationSnapshotRouteState>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<Json<AnnotationSnapshot>, CanonicalApiError> {
    state
        .annotation_snapshots
        .get(&path.id)
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::NOT_FOUND, message))
}

pub(crate) async fn list_annotation_snapshots(
    State(state): State<AnnotationSnapshotRouteState>,
    Extension(identity): Extension<Identity>,
    AxumPath(dataset): AxumPath<String>,
) -> Result<Json<Vec<AnnotationSnapshotSummary>>, CanonicalApiError> {
    state.resolve_dataset(&dataset)?;
    state
        .annotation_snapshots
        .list(&identity.0, &dataset)
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))
}

pub(crate) async fn create_annotation_snapshot(
    State(state): State<AnnotationSnapshotRouteState>,
    Extension(identity): Extension<Identity>,
    AxumPath(dataset): AxumPath<String>,
    Json(request): Json<AnnotationSnapshotCreate>,
) -> Result<(StatusCode, Json<AnnotationSnapshot>), CanonicalApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let dataset_revision_id = state
        .sessions
        .revision_for(&dataset, &root)
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    let areas = state
        .sam_masks
        .list_work_areas(&identity.0, &dataset)
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    let session = state
        .sessions
        .session_for(&dataset, &root)
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    let snapshots = state.annotation_snapshots.clone();
    let masks = state.sam_masks.clone();
    let actor = identity.0.clone();
    let snapshot_dataset = dataset.clone();
    let snapshot = scoped_blocking(move || {
        let mut session = session;
        snapshots.create(
            &actor,
            &snapshot_dataset,
            dataset_revision_id,
            request,
            &areas,
            &masks,
            |area, mask| snapshot_image_digest(&mut session, area, mask),
        )
    })
    .await
    .map_err(|error| {
        CanonicalApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("annotation snapshot creation stopped: {error}"),
        )
    })?
    .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    state
        .audit
        .record(
            &identity.0,
            "annotation_snapshot.create",
            &format!("{dataset}/{}", snapshot.snapshot_id),
        )
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok((StatusCode::CREATED, Json(snapshot)))
}

fn snapshot_image_digest(
    session: &mut LocalSession,
    area: &SamWorkArea,
    mask: &SamRleMask,
) -> Result<String, String> {
    apply_sam_image_recipe(session, &area.image_recipe)?;
    let crop = portable_plane_crop_rgba(
        session,
        area.plane.axes().2,
        area.z,
        [
            mask.origin_xy[0],
            mask.origin_xy[1],
            mask.origin_xy[0] + mask.extent_xy[0],
            mask.origin_xy[1] + mask.extent_xy[1],
        ],
        1024,
    )?;
    let rgb = rgba_over_black_rgb(&crop.rgba);
    let mut digest = Sha256::new();
    digest.update(b"rozt.training-rgb-crop/v1\0");
    digest.update(crop.width.to_le_bytes());
    digest.update(crop.height.to_le_bytes());
    digest.update(crop.z.to_le_bytes());
    for value in crop.origin_xy.into_iter().chain(crop.extent_xy) {
        digest.update(value.to_bits().to_le_bytes());
    }
    digest.update(rgb);
    Ok(format!("{:x}", digest.finalize()))
}
