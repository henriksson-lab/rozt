use crate::dataset::context::DatasetLabelRouteState;
use crate::http::{error::CanonicalApiError, response::BinaryRouteResponse};
use crate::server_services::scoped_blocking;
use axum::{
    extract::{Path as AxumPath, Query, State},
    http::{header, HeaderName, HeaderValue, StatusCode},
    Json,
};
use newvolim_api_contracts::endpoints;
use newvolim_protocol as features;
use newvolim_protocol::{LabelTileQuery, ObjectsQuery, OrthogonalPlane};
use std::time::Instant;

pub(crate) const XY_TILE_EDGE: u32 = 512;

pub(crate) async fn dataset_features(
    State(state): State<DatasetLabelRouteState>,
    AxumPath(dataset): AxumPath<String>,
) -> Result<Json<features::FeatureManifest>, CanonicalApiError> {
    let root = state.resolver.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.manifests().read(&root))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "feature discovery task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

/// Batched source-label/object presence for many datasets (one request per view, not one
/// manifest per image card). Unresolvable locators are omitted rather than failing the batch.
pub(crate) async fn dataset_feature_presence(
    State(state): State<DatasetLabelRouteState>,
    Json(request): Json<endpoints::SourceFeaturePresenceRequest>,
) -> Result<Json<endpoints::SourceFeaturePresenceResponse>, CanonicalApiError> {
    const MAX_DATASETS: usize = 4096;
    if request.datasets.len() > MAX_DATASETS {
        return Err(CanonicalApiError::new(
            StatusCode::BAD_REQUEST,
            format!("at most {MAX_DATASETS} datasets per presence request"),
        ));
    }
    let mut datasets = request.datasets;
    datasets.sort();
    datasets.dedup();
    let roots = datasets
        .into_iter()
        .filter_map(|dataset| {
            let root = state.resolver.resolve_features(&dataset).ok()?;
            Some((dataset, root))
        })
        .collect::<Vec<_>>();
    let features = state.features.clone();
    let datasets = scoped_blocking(move || {
        roots
            .into_iter()
            .map(|(dataset, root)| {
                let (labels, objects) = features.source_presence(&root);
                (dataset, endpoints::SourceFeaturePresence { labels, objects })
            })
            .collect()
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "feature presence task failed".into(),
        )
    })?;
    Ok(Json(endpoints::SourceFeaturePresenceResponse { datasets }))
}

pub(crate) async fn dataset_label_plane_ids(
    State(state): State<DatasetLabelRouteState>,
    AxumPath((dataset, label, plane, level, cut, tile_u, tile_v)): AxumPath<(
        String,
        String,
        String,
        usize,
        u32,
        u32,
        u32,
    )>,
    Query(query): Query<LabelTileQuery>,
) -> Result<BinaryRouteResponse<endpoints::LabelsRawPlaneTile>, CanonicalApiError> {
    let started = Instant::now();
    let plane = OrthogonalPlane::from_route_token(&plane).ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "plane must be xy, xz, or yz".to_owned(),
        )
    })?;
    let authority = query
        .content_authority
        .as_ref()
        .ok_or_else(|| {
            CanonicalApiError::new(
                StatusCode::BAD_REQUEST,
                "raw label tiles require content authority".into(),
            )
        })?
        .0
        .clone();
    let (route_id, _, image_root) = state.resolver.resolve_canonical_dataset_record(&dataset)?;
    if route_id != authority.dataset_id || authority.label != label {
        return Err(CanonicalApiError::new(
            StatusCode::CONFLICT,
            "label tile authority does not match the route".into(),
        ));
    }
    let _dataset_read_lease = state
        .dataset_reads
        .acquire([newvolim_protocol::DatasetId(route_id.as_str().to_owned())])
        .await
        .map_err(|message| CanonicalApiError::new(StatusCode::SERVICE_UNAVAILABLE, message))?;
    let actual_source = state
        .resolver
        .sessions()
        .source_authority(route_id.as_str(), &image_root)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    if actual_source != (authority.publication, authority.source_revision.clone()) {
        return Err(CanonicalApiError::new(
            StatusCode::CONFLICT,
            "label tile source publication changed".into(),
        ));
    }
    let root = state.resolver.resolve_features(&dataset)?;
    let features = state.features.clone();
    let tile = scoped_blocking(move || {
        let summary = features
            .manifests()
            .read(&root)?
            .labels
            .into_iter()
            .find(|candidate| candidate.name == label)
            .ok_or_else(|| format!("unknown label layer {label}"))?;
        if summary.content_revision != authority.content_revision {
            return Err("label content revision changed; refresh the layer".into());
        }
        features.labels().image_aligned_label_plane_id_tile_at(
            &root,
            &image_root,
            &label,
            plane,
            level,
            crate::features::store::ImageBaseSlice(cut),
            tile_u,
            tile_v,
            XY_TILE_EDGE,
            query.t,
            None,
        )
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "raw label tile task failed".to_owned(),
        )
    })?
    .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    let source_ms = started.elapsed().as_secs_f64() * 1_000.0;
    let encode_started = Instant::now();
    let bytes = tile
        .encode()
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    let encode_ms = encode_started.elapsed().as_secs_f64() * 1_000.0;
    let server_timing = HeaderValue::try_from(format!(
        "source;dur={source_ms:.3}, encode;dur={encode_ms:.3}"
    ))
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not encode label timing header".to_owned(),
        )
    })?;
    BinaryRouteResponse::<endpoints::LabelsRawPlaneTile>::from_parts(
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/octet-stream"),
            ),
            (HeaderName::from_static("server-timing"), server_timing),
        ],
        bytes,
    )
}

pub(crate) async fn dataset_label_value(
    State(state): State<DatasetLabelRouteState>,
    AxumPath((dataset, label)): AxumPath<(String, String)>,
    Query(query): Query<endpoints::LabelValueQuery>,
) -> Result<Json<features::LabelInspection>, CanonicalApiError> {
    let root = state.resolver.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || {
        features
            .labels()
            .inspect_label_at(&root, &label, query.x, query.y, query.z, query.t)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "label inspection task failed".into(),
        )
    })?
    .map(Json)
    .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(crate) async fn dataset_objects(
    State(state): State<DatasetLabelRouteState>,
    AxumPath((dataset, objects)): AxumPath<(String, String)>,
    Query(query): Query<ObjectsQuery>,
) -> Result<Json<features::ObjectQueryResult>, CanonicalApiError> {
    let root = state.resolver.resolve_features(&dataset)?;
    let features = state.features.clone();
    let bounds = [
        query.x0.min(query.x1),
        query.x0.max(query.x1),
        query.y0.min(query.y1),
        query.y0.max(query.y1),
        query.z0.unwrap_or(f64::NEG_INFINITY),
        query.z1.unwrap_or(f64::INFINITY),
    ];
    let gate = query.gate.map(|value| value.0);
    scoped_blocking(move || {
        let max = usize::try_from(query.max.clamp(1, 100_000))
            .map_err(|_| "object query limit exceeds this platform".to_owned())?;
        features.tracking().query_objects_filtered(
            &root,
            &objects,
            bounds,
            max,
            query.toggled_only,
            gate.as_ref(),
            query.include_values,
            query.t,
        )
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "object query task failed".into(),
        )
    })?
    .map(Json)
    .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}
