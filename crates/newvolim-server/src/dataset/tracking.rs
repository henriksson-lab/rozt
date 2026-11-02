use crate::dataset::context::DatasetFeatureRouteState;
use crate::features::store::FeatureStore;
use crate::http::error::CanonicalApiError;
use crate::server_services::scoped_blocking;
use axum::{
    extract::{Path as AxumPath, Query, State},
    http::StatusCode,
    Json,
};
use newvolim_api_contracts::endpoints;
use newvolim_protocol as tracking;
use newvolim_protocol as features;
use std::path::Path;

/// Run a feature-store call for a dataset's feature root on the blocking pool, answering its
/// error as `400 Bad Request` (or `404` when `not_found`).
async fn tracking_call<T, F>(
    state: DatasetFeatureRouteState,
    dataset: String,
    not_found: bool,
    call: F,
) -> Result<Json<T>, CanonicalApiError>
where
    T: Send + 'static,
    F: FnOnce(&FeatureStore, &Path) -> Result<T, String> + Send + 'static,
{
    let root = state.resolver.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || call(&features, &root))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "tracking task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| {
            CanonicalApiError::from((
                if not_found {
                    StatusCode::NOT_FOUND
                } else {
                    StatusCode::BAD_REQUEST
                },
                message,
            ))
        })
}

pub(crate) async fn dataset_tracking_track(
    State(state): State<DatasetFeatureRouteState>,
    AxumPath(endpoints::DatasetTrackPath {
        dataset,
        objects,
        track,
    }): AxumPath<endpoints::DatasetTrackPath>,
) -> Result<Json<tracking::TrackDetail>, CanonicalApiError> {
    tracking_call(state, dataset, true, move |features, root| {
        features.tracking().tracking_track(root, &objects, track)
    })
    .await
}

pub(crate) async fn mutate_dataset_tracking(
    State(state): State<DatasetFeatureRouteState>,
    AxumPath(endpoints::DatasetTrackingPath { dataset, objects }): AxumPath<
        endpoints::DatasetTrackingPath,
    >,
    Json(request): Json<newvolim_protocol::TrackingEditRequest>,
) -> Result<Json<newvolim_protocol::TrackingEditResponse>, CanonicalApiError> {
    tracking_call(state, dataset, false, move |features, root| {
        features.tracking().mutate_identity(root, &objects, request)
    })
    .await
}

pub(crate) async fn dataset_tracking_lineage(
    State(state): State<DatasetFeatureRouteState>,
    AxumPath(endpoints::DatasetTrackPath {
        dataset,
        objects,
        track,
    }): AxumPath<endpoints::DatasetTrackPath>,
    Query(query): Query<newvolim_protocol::TrackingLineageQuery>,
) -> Result<Json<tracking::LineageResponse>, CanonicalApiError> {
    tracking_call(state, dataset, true, move |features, root| {
        features
            .tracking()
            .tracking_lineage(root, &objects, track, query.up, query.down)
    })
    .await
}

pub(crate) async fn dataset_lineage_annotations(
    State(state): State<DatasetFeatureRouteState>,
    AxumPath(endpoints::DatasetTrackingPath { dataset, objects }): AxumPath<
        endpoints::DatasetTrackingPath,
    >,
) -> Result<Json<newvolim_protocol::LineageAnnotationSnapshot>, CanonicalApiError> {
    tracking_call(state, dataset, false, move |features, root| {
        features.tracking().lineage_annotations(root, &objects)
    })
    .await
}

pub(crate) async fn mutate_dataset_lineage_annotations(
    State(state): State<DatasetFeatureRouteState>,
    AxumPath(endpoints::DatasetTrackingPath { dataset, objects }): AxumPath<
        endpoints::DatasetTrackingPath,
    >,
    Json(request): Json<newvolim_protocol::LineageAnnotationMutation>,
) -> Result<Json<newvolim_protocol::LineageAnnotationSnapshot>, CanonicalApiError> {
    let root = state.resolver.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || {
        features
            .tracking()
            .mutate_lineage_annotations(&root, &objects, request)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "lineage annotation task failed".into(),
        )
    })?
    .map(Json)
    .map_err(|error| {
        let status = match error.kind() {
            crate::features::FeatureMutationErrorKind::Conflict => StatusCode::CONFLICT,
            crate::features::FeatureMutationErrorKind::Invalid => StatusCode::BAD_REQUEST,
        };
        (status, error.into_message()).into()
    })
}

pub(crate) async fn dataset_tracking_overview(
    State(state): State<DatasetFeatureRouteState>,
    AxumPath(endpoints::DatasetTrackingPath { dataset, objects }): AxumPath<
        endpoints::DatasetTrackingPath,
    >,
    Query(query): Query<newvolim_protocol::TrackingOverviewQuery>,
) -> Result<Json<Vec<tracking::LineageComponent>>, CanonicalApiError> {
    tracking_call(state, dataset, false, move |features, root| {
        let min_branches = usize::try_from(query.min_branches)
            .map_err(|_| "minimum branch count exceeds this platform")?;
        let limit = usize::try_from(query.limit.min(2_000))
            .map_err(|_| "tracking overview limit exceeds this platform")?;
        features.tracking().tracking_overview(
            root,
            &objects,
            min_branches,
            query.bubbles,
            query.bubble_frames,
            limit,
        )
    })
    .await
}

pub(crate) async fn dataset_tracking_resolve(
    State(state): State<DatasetFeatureRouteState>,
    AxumPath(endpoints::DatasetTrackingObjectPath {
        dataset,
        objects,
        id,
    }): AxumPath<endpoints::DatasetTrackingObjectPath>,
) -> Result<Json<tracking::ResolvedTrackingObject>, CanonicalApiError> {
    tracking_call(state, dataset, true, move |features, root| {
        features.tracking().tracking_resolve(root, &objects, id)
    })
    .await
}

fn parse_ids(list: &str) -> Result<Vec<u64>, String> {
    list.split(',')
        .filter(|part| !part.is_empty())
        .map(|part| {
            part.trim()
                .parse::<u64>()
                .map_err(|_| format!("bad track id {part}"))
        })
        .collect()
}

pub(crate) async fn dataset_tracking_trails(
    State(state): State<DatasetFeatureRouteState>,
    AxumPath(endpoints::DatasetTrackingPath { dataset, objects }): AxumPath<
        endpoints::DatasetTrackingPath,
    >,
    Query(query): Query<newvolim_protocol::TrackingTrailsQuery>,
) -> Result<Json<tracking::TrailsResponse>, CanonicalApiError> {
    let bounds = [
        query.x0.min(query.x1),
        query.x0.max(query.x1),
        query.y0.min(query.y1),
        query.y0.max(query.y1),
        query.z0.unwrap_or(f64::NEG_INFINITY),
        query.z1.unwrap_or(f64::INFINITY),
    ];
    let only = query
        .tracks
        .as_deref()
        .map(parse_ids)
        .transpose()
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    tracking_call(state, dataset, false, move |features, root| {
        let max_tracks = usize::try_from(query.max.clamp(1, 20_000))
            .map_err(|_| "tracking trail limit exceeds this platform")?;
        features.tracking().tracking_trails(
            root,
            &objects,
            query.t,
            query.back.min(10_000),
            query.forward.min(10_000),
            bounds,
            query.drift,
            max_tracks,
            only.as_deref(),
            query.any_time,
        )
    })
    .await
}

pub(crate) async fn dataset_tracking_series(
    State(state): State<DatasetFeatureRouteState>,
    AxumPath(endpoints::DatasetTrackingPath { dataset, objects }): AxumPath<
        endpoints::DatasetTrackingPath,
    >,
    Query(query): Query<newvolim_protocol::TrackingSeriesQuery>,
) -> Result<Json<Vec<tracking::TrackSeries>>, CanonicalApiError> {
    let tracks = parse_ids(&query.tracks)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    if tracks.len() > 2_000 {
        return Err(CanonicalApiError::from((
            StatusCode::BAD_REQUEST,
            "at most 2000 tracks per series request".into(),
        )));
    }
    tracking_call(state, dataset, false, move |features, root| {
        features
            .tracking()
            .tracking_series(root, &objects, &tracks, &query.column)
    })
    .await
}

pub(crate) async fn dataset_tracking_series_batch(
    State(state): State<DatasetFeatureRouteState>,
    AxumPath(endpoints::DatasetTrackingPath { dataset, objects }): AxumPath<
        endpoints::DatasetTrackingPath,
    >,
    Json(query): Json<newvolim_protocol::TrackingSeriesBatchRequest>,
) -> Result<Json<Vec<features::FeatureSeries>>, CanonicalApiError> {
    if query.tracks.len() > 2_000 || query.columns.len() > 8 {
        return Err((
            StatusCode::BAD_REQUEST,
            "at most 2000 tracks and 8 features per request".into(),
        )
            .into());
    }
    tracking_call(state, dataset, false, move |features, root| {
        query
            .columns
            .iter()
            .map(|column| {
                Ok(features::FeatureSeries {
                    column: column.clone(),
                    lines: features.tracking().tracking_series(
                        root,
                        &objects,
                        &query.tracks,
                        column,
                    )?,
                })
            })
            .collect()
    })
    .await
}

pub(crate) async fn dataset_tracking_band(
    State(state): State<DatasetFeatureRouteState>,
    AxumPath(endpoints::DatasetTrackingPath { dataset, objects }): AxumPath<
        endpoints::DatasetTrackingPath,
    >,
    Query(query): Query<newvolim_protocol::TrackingBandQuery>,
) -> Result<Json<tracking::BandResponse>, CanonicalApiError> {
    let bounds = [
        query.x0.min(query.x1),
        query.x0.max(query.x1),
        query.y0.min(query.y1),
        query.y0.max(query.y1),
        query.z0.unwrap_or(f64::NEG_INFINITY),
        query.z1.unwrap_or(f64::INFINITY),
    ];
    let gate = query.gate.map(|value| value.0);
    tracking_call(state, dataset, false, move |features, root| {
        let max_lines = usize::try_from(query.lines.min(500))
            .map_err(|_| "tracking band limit exceeds this platform")?;
        features.tracking().tracking_band(
            root,
            &objects,
            &query.column,
            query.t,
            bounds,
            gate.as_ref(),
            max_lines,
        )
    })
    .await
}
