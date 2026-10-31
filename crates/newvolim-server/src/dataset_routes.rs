// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use super::*;

pub(super) const XY_TILE_EDGE: u32 = 512;

const MAX_PROFILE_SAMPLES: usize = 1024;

pub(super) async fn dataset_features(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
) -> Result<Json<feature_store::FeatureManifest>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.manifest(&root))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "feature discovery task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

pub(super) async fn dataset_label_tile(
    State(state): State<AppState>,
    AxumPath((dataset, label, level, tile_x, tile_y)): AxumPath<(String, String, usize, u32, u32)>,
    Query(query): Query<LabelTileQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    features
        .validate_identity_generation(
            &root,
            &label,
            query.color_domain.as_ref(),
            query.identity_generation.as_deref(),
        )
        .map_err(|message| (StatusCode::CONFLICT, message))?;
    let gate = query
        .gate
        .as_deref()
        .map(serde_json::from_str::<feature_store::GateDefinition>)
        .transpose()
        .map_err(|error| (StatusCode::BAD_REQUEST, format!("invalid gate: {error}")))?;
    let highlight_gate = query
        .highlight_gate
        .as_deref()
        .map(serde_json::from_str::<feature_store::GateDefinition>)
        .transpose()
        .map_err(|error| {
            (
                StatusCode::BAD_REQUEST,
                format!("invalid highlight gate: {error}"),
            )
        })?;
    let selected_entity = query
        .selected_entity
        .as_deref()
        .map(serde_json::from_str::<ngff_label_map::EntityKey>)
        .transpose()
        .map_err(|error| {
            (
                StatusCode::BAD_REQUEST,
                format!("invalid selected entity: {error}"),
            )
        })?;
    let png = scoped_blocking(move || {
        features.label_tile_at(
            &root,
            &label,
            level,
            tile_x,
            tile_y,
            XY_TILE_EDGE,
            query.outline,
            query.fragments,
            query.selected,
            selected_entity.as_ref(),
            query.opacity,
            query.z,
            query.t,
            query
                .table
                .as_deref()
                .zip(query.column)
                .zip(query.min.zip(query.max))
                .map(|((table, column), range)| (table, column, [range.0, range.1])),
            query.objects.as_deref().map(|objects| {
                (
                    objects,
                    query.toggled_only,
                    gate.as_ref(),
                    highlight_gate.as_ref(),
                )
            }),
            query.color_domain.as_ref(),
        )
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "label tile task failed".into(),
        )
    })?
    .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    Ok((
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("image/png")),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, max-age=31536000, immutable"),
            ),
        ],
        png,
    ))
}

pub(super) async fn dataset_label_plane_tile(
    State(state): State<AppState>,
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
) -> Result<impl IntoResponse, ApiError> {
    let plane = OrthogonalPlane::from_route_token(&plane).ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "plane must be xy, xz, or yz".to_owned(),
        )
    })?;
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    features
        .validate_identity_generation(
            &root,
            &label,
            query.color_domain.as_ref(),
            query.identity_generation.as_deref(),
        )
        .map_err(|message| (StatusCode::CONFLICT, message))?;
    let gate = query
        .gate
        .as_deref()
        .map(serde_json::from_str::<feature_store::GateDefinition>)
        .transpose()
        .map_err(|error| (StatusCode::BAD_REQUEST, format!("invalid gate: {error}")))?;
    let highlight_gate = query
        .highlight_gate
        .as_deref()
        .map(serde_json::from_str::<feature_store::GateDefinition>)
        .transpose()
        .map_err(|error| {
            (
                StatusCode::BAD_REQUEST,
                format!("invalid highlight gate: {error}"),
            )
        })?;
    let selected_entity = query
        .selected_entity
        .as_deref()
        .map(serde_json::from_str::<ngff_label_map::EntityKey>)
        .transpose()
        .map_err(|error| {
            (
                StatusCode::BAD_REQUEST,
                format!("invalid selected entity: {error}"),
            )
        })?;
    let png = scoped_blocking(move || {
        features.label_plane_tile_at(
            &root,
            &label,
            plane,
            level,
            cut,
            tile_u,
            tile_v,
            XY_TILE_EDGE,
            query.outline,
            query.fragments,
            query.selected,
            selected_entity.as_ref(),
            query.opacity,
            query.t,
            query
                .table
                .as_deref()
                .zip(query.column)
                .zip(query.min.zip(query.max))
                .map(|((table, column), range)| (table, column, [range.0, range.1])),
            query.objects.as_deref().map(|objects| {
                (
                    objects,
                    query.toggled_only,
                    gate.as_ref(),
                    highlight_gate.as_ref(),
                )
            }),
            query.color_domain.as_ref(),
        )
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "label tile task failed".into(),
        )
    })?
    .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    Ok((
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("image/png")),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, max-age=31536000, immutable"),
            ),
        ],
        png,
    ))
}

pub(super) async fn dataset_label_plane_ids(
    State(state): State<AppState>,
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
) -> Result<impl IntoResponse, ApiError> {
    let started = Instant::now();
    let plane = OrthogonalPlane::from_route_token(&plane).ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "plane must be xy, xz, or yz".to_owned(),
        )
    })?;
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    features
        .validate_identity_generation(
            &root,
            &label,
            query.color_domain.as_ref(),
            query.identity_generation.as_deref(),
        )
        .map_err(|message| (StatusCode::CONFLICT, message))?;
    let tile = scoped_blocking(move || {
        features.label_plane_id_tile_at(
            &root,
            &label,
            plane,
            level,
            cut,
            tile_u,
            tile_v,
            XY_TILE_EDGE,
            query.t,
            query.color_domain.as_ref(),
        )
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "raw label tile task failed".to_owned(),
        )
    })?
    .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    let source_ms = started.elapsed().as_secs_f64() * 1_000.0;
    let encode_started = Instant::now();
    let bytes = tile
        .encode()
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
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
    Ok((
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/octet-stream"),
            ),
            (HeaderName::from_static("server-timing"), server_timing),
        ],
        bytes,
    ))
}

pub(super) async fn dataset_label_value(
    State(state): State<AppState>,
    AxumPath((dataset, label)): AxumPath<(String, String)>,
    Query(query): Query<LabelValueQuery>,
) -> Result<Json<feature_store::LabelInspection>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || {
        features.inspect_label_at(&root, &label, query.x, query.y, query.z, query.t)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "label inspection task failed".into(),
        )
    })?
    .map(Json)
    .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

pub(super) async fn dataset_objects(
    State(state): State<AppState>,
    AxumPath((dataset, objects)): AxumPath<(String, String)>,
    Query(query): Query<ObjectsQuery>,
) -> Result<Json<feature_store::ObjectQueryResult>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    let bounds = [
        query.x0.min(query.x1),
        query.x0.max(query.x1),
        query.y0.min(query.y1),
        query.y0.max(query.y1),
        query.z0.unwrap_or(f64::NEG_INFINITY),
        query.z1.unwrap_or(f64::INFINITY),
    ];
    let gate = query
        .gate
        .as_deref()
        .map(serde_json::from_str::<feature_store::GateDefinition>)
        .transpose()
        .map_err(|error| (StatusCode::BAD_REQUEST, format!("invalid gate: {error}")))?;
    scoped_blocking(move || {
        features.query_objects_filtered(
            &root,
            &objects,
            bounds,
            query.max.clamp(1, 100_000),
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
    .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

/// Run a feature-store call for a dataset's feature root on the blocking pool, answering its
/// error as `400 Bad Request` (or `404` when `not_found`).
async fn tracking_call<T, F>(
    state: AppState,
    dataset: String,
    not_found: bool,
    call: F,
) -> Result<Json<T>, ApiError>
where
    T: Send + 'static,
    F: FnOnce(&FeatureStore, &Path) -> Result<T, String> + Send + 'static,
{
    let root = state.resolve_features(&dataset)?;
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
            (
                if not_found {
                    StatusCode::NOT_FOUND
                } else {
                    StatusCode::BAD_REQUEST
                },
                message,
            )
        })
}

pub(super) async fn dataset_tracking_track(
    State(state): State<AppState>,
    AxumPath((dataset, objects, track)): AxumPath<(String, String, u64)>,
) -> Result<Json<tracking::TrackDetail>, ApiError> {
    tracking_call(state, dataset, true, move |features, root| {
        features.tracking_track(root, &objects, track)
    })
    .await
}

pub(super) async fn mutate_dataset_tracking(
    State(state): State<AppState>,
    AxumPath((dataset, objects)): AxumPath<(String, String)>,
    Json(request): Json<newvolim_protocol::TrackingEditRequest>,
) -> Result<Json<newvolim_protocol::TrackingEditResponse>, ApiError> {
    tracking_call(state, dataset, false, move |features, root| {
        features.mutate_tracking_identity(root, &objects, request)
    })
    .await
}

pub(super) async fn dataset_tracking_lineage(
    State(state): State<AppState>,
    AxumPath((dataset, objects, track)): AxumPath<(String, String, u64)>,
    Query(query): Query<newvolim_protocol::TrackingLineageQuery>,
) -> Result<Json<tracking::LineageResponse>, ApiError> {
    tracking_call(state, dataset, true, move |features, root| {
        features.tracking_lineage(root, &objects, track, query.up, query.down)
    })
    .await
}

pub(super) async fn dataset_lineage_annotations(
    State(state): State<AppState>,
    AxumPath((dataset, objects)): AxumPath<(String, String)>,
) -> Result<Json<newvolim_protocol::LineageAnnotationSnapshot>, ApiError> {
    tracking_call(state, dataset, false, move |features, root| {
        features.lineage_annotations(root, &objects)
    })
    .await
}

pub(super) async fn mutate_dataset_lineage_annotations(
    State(state): State<AppState>,
    AxumPath((dataset, objects)): AxumPath<(String, String)>,
    Json(request): Json<newvolim_protocol::LineageAnnotationMutation>,
) -> Result<Json<newvolim_protocol::LineageAnnotationSnapshot>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.mutate_lineage_annotations(&root, &objects, request))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "lineage annotation task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| {
            let status = if message.starts_with("revision conflict:") {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, message)
        })
}

pub(super) async fn dataset_tracking_overview(
    State(state): State<AppState>,
    AxumPath((dataset, objects)): AxumPath<(String, String)>,
    Query(query): Query<newvolim_protocol::TrackingOverviewQuery>,
) -> Result<Json<Vec<tracking::LineageComponent>>, ApiError> {
    tracking_call(state, dataset, false, move |features, root| {
        features.tracking_overview(
            root,
            &objects,
            query.min_branches,
            query.bubbles,
            query.bubble_frames,
            query.limit.min(2_000),
        )
    })
    .await
}

pub(super) async fn dataset_tracking_resolve(
    State(state): State<AppState>,
    AxumPath((dataset, objects, id)): AxumPath<(String, String, u64)>,
) -> Result<Json<tracking::Resolved>, ApiError> {
    tracking_call(state, dataset, true, move |features, root| {
        features.tracking_resolve(root, &objects, id)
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

pub(super) async fn dataset_tracking_trails(
    State(state): State<AppState>,
    AxumPath((dataset, objects)): AxumPath<(String, String)>,
    Query(query): Query<newvolim_protocol::TrackingTrailsQuery>,
) -> Result<Json<tracking::TrailsResponse>, ApiError> {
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
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    tracking_call(state, dataset, false, move |features, root| {
        features.tracking_trails(
            root,
            &objects,
            query.t,
            query.back.min(10_000),
            query.forward.min(10_000),
            bounds,
            query.drift,
            query.max.clamp(1, 20_000),
            only.as_deref(),
            query.any_time,
        )
    })
    .await
}

pub(super) async fn dataset_tracking_series(
    State(state): State<AppState>,
    AxumPath((dataset, objects)): AxumPath<(String, String)>,
    Query(query): Query<newvolim_protocol::TrackingSeriesQuery>,
) -> Result<Json<Vec<tracking::TrackSeries>>, ApiError> {
    let tracks = parse_ids(&query.tracks).map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    if tracks.len() > 2_000 {
        return Err((
            StatusCode::BAD_REQUEST,
            "at most 2000 tracks per series request".into(),
        ));
    }
    tracking_call(state, dataset, false, move |features, root| {
        features.tracking_series(root, &objects, &tracks, &query.column)
    })
    .await
}

pub(super) async fn dataset_tracking_series_batch(
    State(state): State<AppState>,
    AxumPath((dataset, objects)): AxumPath<(String, String)>,
    Json(query): Json<newvolim_protocol::TrackingSeriesBatchRequest>,
) -> Result<Json<Vec<feature_store::FeatureSeries>>, ApiError> {
    if query.tracks.len() > 2_000 || query.columns.len() > 8 {
        return Err((
            StatusCode::BAD_REQUEST,
            "at most 2000 tracks and 8 features per request".into(),
        ));
    }
    tracking_call(state, dataset, false, move |features, root| {
        query
            .columns
            .iter()
            .map(|column| {
                Ok(feature_store::FeatureSeries {
                    column: column.clone(),
                    lines: features.tracking_series(root, &objects, &query.tracks, column)?,
                })
            })
            .collect()
    })
    .await
}

pub(super) async fn dataset_tracking_band(
    State(state): State<AppState>,
    AxumPath((dataset, objects)): AxumPath<(String, String)>,
    Query(query): Query<newvolim_protocol::TrackingBandQuery>,
) -> Result<Json<tracking::BandResponse>, ApiError> {
    let bounds = [
        query.x0.min(query.x1),
        query.x0.max(query.x1),
        query.y0.min(query.y1),
        query.y0.max(query.y1),
        query.z0.unwrap_or(f64::NEG_INFINITY),
        query.z1.unwrap_or(f64::INFINITY),
    ];
    let gate = query
        .gate
        .as_deref()
        .map(serde_json::from_str::<feature_store::GateDefinition>)
        .transpose()
        .map_err(|error| (StatusCode::BAD_REQUEST, format!("invalid gate: {error}")))?;
    tracking_call(state, dataset, false, move |features, root| {
        features.tracking_band(
            root,
            &objects,
            &query.column,
            query.t,
            bounds,
            gate.as_ref(),
            query.lines.min(500),
        )
    })
    .await
}

pub(super) async fn dataset_object_row(
    State(state): State<AppState>,
    AxumPath((dataset, objects, row)): AxumPath<(String, String, usize)>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.inspect_object(&root, &objects, row))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "object inspection task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

pub(super) async fn dataset_object_item(
    State(state): State<AppState>,
    AxumPath((dataset, objects, id)): AxumPath<(String, String, u64)>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.inspect_object_id(&root, &objects, id))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "object inspection task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| (StatusCode::NOT_FOUND, message))
}

pub(super) async fn dataset_object_review(
    State(state): State<AppState>,
    AxumPath((dataset, objects)): AxumPath<(String, String)>,
) -> Result<Json<feature_store::ReviewSummary>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.review_summary(&root, &objects))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "review task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

pub(super) async fn dataset_label_review(
    State(state): State<AppState>,
    AxumPath((dataset, label)): AxumPath<(String, String)>,
) -> Result<Json<feature_store::ReviewSummary>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.label_review_summary(&root, &label))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "label review task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

pub(super) async fn dataset_label_review_item(
    State(state): State<AppState>,
    AxumPath((dataset, label, id)): AxumPath<(String, String, u64)>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.label_review_item(&root, &label, id))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "label review item task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

pub(super) async fn mutate_dataset_label_review(
    State(state): State<AppState>,
    AxumPath((dataset, label)): AxumPath<(String, String)>,
    Json(mutation): Json<newvolim_protocol::ReviewMutation>,
) -> Result<Json<feature_store::ReviewSummary>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.mutate_label_review(&root, &label, mutation))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "label review mutation task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| {
            let status = if message.contains("revision conflict") {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, message)
        })
}

/// `GET .../labels/{label}/segment-map`: the fragment -> segment map's revision and undo state.
pub(super) async fn dataset_segment_map(
    State(state): State<AppState>,
    AxumPath((dataset, label)): AxumPath<(String, String)>,
) -> Result<Json<feature_store::SegmentMapStatus>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.segment_map_status(&root, &label))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "segment map task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

/// A segment map edit's error: 409 when the caller's revision is stale.
fn segment_map_error(message: String) -> (StatusCode, String) {
    let status = if message.contains("revision conflict") {
        StatusCode::CONFLICT
    } else {
        StatusCode::BAD_REQUEST
    };
    (status, message)
}

/// `POST .../labels/{label}/segment-map/merge`: merge segments `a` and `b`.
pub(super) async fn merge_dataset_segments(
    State(state): State<AppState>,
    identity: Option<Extension<Identity>>,
    AxumPath((dataset, label)): AxumPath<(String, String)>,
    Json(request): Json<feature_store::SegmentMergeRequest>,
) -> Result<Json<feature_store::SegmentMapEditResponse>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    let author = identity.map(|Extension(identity)| identity.0);
    scoped_blocking(move || features.merge_segments(&root, &label, request, author))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "segment merge task failed".into(),
            )
        })?
        .map(Json)
        .map_err(segment_map_error)
}

/// `POST .../labels/{label}/segment-map/undo`: undo the latest live map edit.
pub(super) async fn undo_dataset_segment_map(
    State(state): State<AppState>,
    identity: Option<Extension<Identity>>,
    AxumPath((dataset, label)): AxumPath<(String, String)>,
    Json(request): Json<feature_store::SegmentUndoRequest>,
) -> Result<Json<feature_store::SegmentMapEditResponse>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    let author = identity.map(|Extension(identity)| identity.0);
    scoped_blocking(move || features.undo_segment_map(&root, &label, request, author))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "segment map undo task failed".into(),
            )
        })?
        .map(Json)
        .map_err(segment_map_error)
}

/// `POST .../labels/{label}/segment-map/redo`: re-apply the latest undone map edit.
pub(super) async fn redo_dataset_segment_map(
    State(state): State<AppState>,
    identity: Option<Extension<Identity>>,
    AxumPath((dataset, label)): AxumPath<(String, String)>,
    Json(request): Json<feature_store::SegmentUndoRequest>,
) -> Result<Json<feature_store::SegmentMapEditResponse>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    let author = identity.map(|Extension(identity)| identity.0);
    scoped_blocking(move || features.redo_segment_map(&root, &label, request, author))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "segment map redo task failed".into(),
            )
        })?
        .map(Json)
        .map_err(segment_map_error)
}

/// `POST .../labels/{label}/segment-map/split`: split a segment between seed sets A and B
/// along the minimum cut of the label's region graph; side B gets a new segment id.
pub(super) async fn split_dataset_segment(
    State(state): State<AppState>,
    identity: Option<Extension<Identity>>,
    AxumPath((dataset, label)): AxumPath<(String, String)>,
    Json(request): Json<feature_store::SegmentSplitRequest>,
) -> Result<Json<feature_store::SegmentSplitResponse>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    let author = identity.map(|Extension(identity)| identity.0);
    scoped_blocking(move || features.split_segment(&root, &label, request, author))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "segment split task failed".into(),
            )
        })?
        .map(Json)
        .map_err(segment_map_error)
}

/// `POST .../labels/{label}/segment-map/detach`: move one fragment into a new segment.
pub(super) async fn detach_dataset_fragment(
    State(state): State<AppState>,
    identity: Option<Extension<Identity>>,
    AxumPath((dataset, label)): AxumPath<(String, String)>,
    Json(request): Json<feature_store::SegmentDetachRequest>,
) -> Result<Json<feature_store::SegmentMapEditResponse>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    let author = identity.map(|Extension(identity)| identity.0);
    scoped_blocking(move || features.detach_fragment(&root, &label, request, author))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "fragment detach task failed".into(),
            )
        })?
        .map(Json)
        .map_err(segment_map_error)
}

/// One pick-and-paint drag against a fragment/supervoxel label layer. The target identity is
/// frozen from pointer-down and every touched fragment is committed as one map revision.
pub(super) async fn paint_dataset_label(
    State(state): State<AppState>,
    identity: Option<Extension<Identity>>,
    AxumPath((dataset, label)): AxumPath<(String, String)>,
    Json(request): Json<newvolim_protocol::LabelPaintRequest>,
) -> Result<Json<newvolim_protocol::LabelPaintResponse>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    let author = identity.map(|Extension(identity)| identity.0);
    scoped_blocking(move || features.paint_fragments(&root, &label, request, author))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "label paint task failed".into(),
            )
        })?
        .map(Json)
        .map_err(segment_map_error)
}

/// `GET .../labels/{label}/segment-map/segments/{segment}`: a segment's fragments.
pub(super) async fn dataset_segment_info(
    State(state): State<AppState>,
    AxumPath((dataset, label, segment)): AxumPath<(String, String, u64)>,
) -> Result<Json<feature_store::SegmentInfo>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.segment_info(&root, &label, segment))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "segment info task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

pub(super) async fn mutate_dataset_object_review(
    State(state): State<AppState>,
    AxumPath((dataset, objects)): AxumPath<(String, String)>,
    Json(mutation): Json<newvolim_protocol::ReviewMutation>,
) -> Result<Json<feature_store::ReviewSummary>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.mutate_review(&root, &objects, mutation))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "review mutation task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| {
            let status = if message.contains("revision conflict")
                || message.contains("stale")
                || message.contains("expired")
            {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, message)
        })
}

pub(super) async fn dataset_object_gate_plot(
    State(state): State<AppState>,
    AxumPath((dataset, objects)): AxumPath<(String, String)>,
    Json(request): Json<feature_store::GatePlotRequest>,
) -> Result<Json<feature_store::GatePlotResponse>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.gate_plot(&root, &objects, request))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "gate plot task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

pub(super) async fn dataset_object_gate_evaluate(
    State(state): State<AppState>,
    AxumPath((dataset, objects)): AxumPath<(String, String)>,
    Json(request): Json<feature_store::GateEvaluateRequest>,
) -> Result<Json<feature_store::GateEvaluateResponse>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.evaluate_gate(&root, &objects, request))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "gate evaluation task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

pub(super) async fn dataset_object_export(
    State(state): State<AppState>,
    AxumPath((dataset, objects)): AxumPath<(String, String)>,
    Json(request): Json<feature_store::ExportRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    let filename = format!("{}-objects.csv", objects.replace(['\"', '\\'], "_"));
    let bytes = scoped_blocking(move || features.export_objects(&root, &objects, request))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "object export task failed".into(),
            )
        })?
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/csv; charset=utf-8"),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!("attachment; filename=\"{filename}\""))
            .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?,
    );
    Ok((headers, bytes))
}

pub(super) async fn mutate_dataset_object_review_from_gate(
    State(state): State<AppState>,
    AxumPath((dataset, objects)): AxumPath<(String, String)>,
    Json(mutation): Json<feature_store::GateReviewMutation>,
) -> Result<Json<feature_store::ReviewSummary>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.mutate_review_from_gate(&root, &objects, mutation))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "gate review task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| {
            let status = if message.contains("revision conflict")
                || message.contains("stale")
                || message.contains("expired")
            {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, message)
        })
}

pub(super) async fn trash_dataset_segmentation(
    State(state): State<AppState>,
    AxumPath((dataset, name)): AxumPath<(String, String)>,
) -> Result<Json<feature_store::TrashEntry>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.trash_segmentation(&root, &name))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "segmentation trash task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

pub(super) async fn dataset_segmentation_trash(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
) -> Result<Json<Vec<feature_store::TrashEntry>>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.trash_entries(&root))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "segmentation trash listing failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

pub(super) async fn restore_dataset_segmentation(
    State(state): State<AppState>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
) -> Result<Json<feature_store::TrashEntry>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.restore_segmentation(&root, &id))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "segmentation restore task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

pub(super) async fn dataset_region_counts(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
    Query(query): Query<RegionQuery>,
) -> Result<Json<Vec<feature_store::RegionCount>>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.region_counts(&root, &query.label, &query.objects))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "region count task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

fn requested_tile_edge(query: &XyTileQuery) -> Result<u32, (StatusCode, String)> {
    let edge = query.edge.unwrap_or(XY_TILE_EDGE);
    if matches!(edge, 64 | 128 | 256 | 512) {
        Ok(edge)
    } else {
        Err((
            StatusCode::BAD_REQUEST,
            "tile edge must be one of 64, 128, 256, or 512".to_owned(),
        ))
    }
}

pub(super) fn apply_tile_recipe(
    session: &mut LocalSession,
    encoded: Option<&str>,
) -> Result<(), String> {
    let Some(encoded) = encoded.filter(|value| !value.is_empty()) else {
        return Ok(());
    };
    let recipe: TileDisplayRecipe = serde_json::from_str(encoded)
        .map_err(|error| format!("invalid tile display recipe: {error}"))?;
    let requested_order = recipe.layers.iter().map(|l| l.layer_id).collect::<Vec<_>>();
    for layer in recipe.layers {
        if let Some(revision) = layer.source_revision.as_deref() {
            let source = session
                .layer_channels()
                .into_iter()
                .find(|s| s.layer_id == layer.layer_id)
                .ok_or("tile source is absent")?;
            if source.source_revision != revision {
                return Err("tile source revision changed".into());
            }
        }
        if let Some(pose) = layer.placement {
            session
                .set_image_layer_placement(newvolim_scene::LayerId(layer.layer_id), pose)
                .map_err(|e| e.to_string())?;
        }
        session
            .set_layer_visible(newvolim_scene::LayerId(layer.layer_id), layer.visible)
            .map_err(|error| error.to_string())?;
        for channel in layer.channels {
            session
                .set_channel_state(
                    newvolim_scene::LayerId(layer.layer_id),
                    channel.source_index,
                    channel.state.into_state()?,
                )
                .map_err(|error| error.to_string())?;
        }
    }
    if requested_order.len() == session.layer_channels().len() {
        let unique = requested_order.iter().copied().collect::<HashSet<_>>();
        if unique.len() != requested_order.len() {
            return Err("image recipe contains duplicate instances".into());
        }
        for (target, id) in requested_order.into_iter().enumerate() {
            for _ in 0..session.layer_channels().len() {
                let current = session
                    .layer_channels()
                    .iter()
                    .position(|l| l.layer_id == id)
                    .ok_or("recipe image is absent")?;
                if current == target {
                    break;
                }
                session
                    .move_image_layer(
                        newvolim_scene::LayerId(id),
                        if current > target { -1 } else { 1 },
                    )
                    .map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(())
}

fn validate_tile_revision(
    sessions: &SessionStore,
    dataset: &str,
    root: &Path,
    requested: Option<&str>,
) -> Result<(), (StatusCode, String)> {
    let Some(requested) = requested else {
        return Ok(());
    };
    let current = sessions
        .revision_for(dataset, root)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    if requested == current {
        Ok(())
    } else {
        Err((
            StatusCode::CONFLICT,
            "dataset image revision changed; refresh its descriptor".to_owned(),
        ))
    }
}

/// A whole-field miniature. Rendering is deliberately separate from plate metadata so opening
/// the file browser or plate layout never reads image chunks. The browser requests these images
/// lazily for visible wells and its HTTP cache reuses them across plate visits.
pub(super) async fn dataset_thumbnail(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
    Query(query): Query<ThumbnailQuery>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let root = state.resolve_dataset(&dataset)?;
    let sessions = state.sessions.clone();
    let side = query.side.unwrap_or(144).clamp(48, 512);
    let png = scoped_blocking(move || {
        let session = sessions.session_for(&dataset, &root)?;
        let shape = session
            .summary()
            .voxel_shape_xyz
            .ok_or_else(|| "dataset has no spatial shape".to_owned())?;
        let z = u32::try_from(shape[2] / 2).unwrap_or(u32::MAX);
        let crop = portable_xy_crop_rgba(
            &session,
            z,
            [0.0, 0.0, shape[0] as f64, shape[1] as f64],
            side,
        )?;
        let frame = palace_png::RgbaFrame::new(crop.width, crop.height, crop.rgba)
            .map_err(|error| error.to_string())?;
        Ok::<_, String>(palace_png::encode_rgba(&frame))
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "thumbnail task failed".to_owned(),
        )
    })?
    .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    Ok((
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("image/png")),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, max-age=86400"),
            ),
        ],
        png,
    ))
}

pub(super) fn parse_xy_tile_windows(
    encoded: Option<&str>,
) -> Result<Vec<(usize, [f64; 2])>, String> {
    let Some(encoded) = encoded.filter(|value| !value.is_empty()) else {
        return Ok(Vec::new());
    };
    encoded
        .split(',')
        .map(|entry| {
            let mut fields = entry.split(':');
            let channel = fields
                .next()
                .and_then(|value| value.parse().ok())
                .ok_or_else(|| format!("invalid 2D channel window {entry:?}"))?;
            let start: f64 = fields
                .next()
                .and_then(|value| value.parse().ok())
                .ok_or_else(|| format!("invalid 2D channel window {entry:?}"))?;
            let end: f64 = fields
                .next()
                .and_then(|value| value.parse().ok())
                .ok_or_else(|| format!("invalid 2D channel window {entry:?}"))?;
            if fields.next().is_some() || !start.is_finite() || !end.is_finite() || start >= end {
                return Err(format!("invalid 2D channel window {entry:?}"));
            }
            Ok((channel, [start, end]))
        })
        .collect()
}

pub(super) async fn dataset_xy_tile(
    State(state): State<AppState>,
    AxumPath((dataset, level, tile_x, tile_y)): AxumPath<(String, u32, u32, u32)>,
    Query(query): Query<XyTileQuery>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let tile_edge = requested_tile_edge(&query)?;
    let root = state.resolve_dataset(&dataset)?;
    let windows = parse_xy_tile_windows(query.windows.as_deref())
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    let sessions = state.sessions.clone();
    validate_tile_revision(&sessions, &dataset, &root, query.revision.as_deref())?;
    let recipe = query.recipe;
    let timepoint = query.t;
    let png = scoped_blocking(move || {
        let mut session = sessions.session_for(&dataset, &root)?;
        apply_tile_recipe(&mut session, recipe.as_deref())?;
        if let Some(timepoint) = timepoint {
            session
                .set_timepoint(timepoint)
                .map_err(|error| error.to_string())?;
        }
        portable_xy_tile_png(&session, level, tile_x, tile_y, tile_edge, &windows)
            .map(|(png, _)| png)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "tile task failed".to_owned(),
        )
    })?
    .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    Ok((
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("image/png")),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, max-age=31536000, immutable"),
            ),
        ],
        png,
    ))
}

pub(super) async fn dataset_plane_tile(
    State(state): State<AppState>,
    AxumPath((dataset, plane, level, cut, tile_u, tile_v)): AxumPath<(
        String,
        String,
        u32,
        u32,
        u32,
        u32,
    )>,
    Query(query): Query<XyTileQuery>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let tile_edge = requested_tile_edge(&query)?;
    let plane = OrthogonalPlane::from_route_token(&plane).ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "plane must be xy, xz, or yz".to_owned(),
        )
    })?;
    let root = state.resolve_dataset(&dataset)?;
    let windows = parse_xy_tile_windows(query.windows.as_deref())
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    let sessions = state.sessions.clone();
    validate_tile_revision(&sessions, &dataset, &root, query.revision.as_deref())?;
    let recipe = query.recipe;
    let timepoint = query.t;
    let png = scoped_blocking(move || {
        let mut session = sessions.session_for(&dataset, &root)?;
        apply_tile_recipe(&mut session, recipe.as_deref())?;
        if let Some(timepoint) = timepoint {
            session
                .set_timepoint(timepoint)
                .map_err(|error| error.to_string())?;
        }
        portable_plane_tile_png(
            &session, plane, level, cut, tile_u, tile_v, tile_edge, &windows,
        )
        .map(|(png, _)| png)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "tile task failed".to_owned(),
        )
    })?
    .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    Ok((
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("image/png")),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, max-age=31536000, immutable"),
            ),
        ],
        png,
    ))
}

pub(super) fn parse_profile_channels(encoded: &str) -> Result<Vec<usize>, String> {
    let mut channels = encoded
        .split(',')
        .filter(|value| !value.is_empty())
        .map(|value| {
            value
                .parse::<usize>()
                .map_err(|_| format!("invalid profile channel {value:?}"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    channels.sort_unstable();
    channels.dedup();
    if channels.is_empty() {
        return Err("profile needs at least one channel".into());
    }
    Ok(channels)
}

pub(super) async fn dataset_plane_profile(
    State(state): State<AppState>,
    AxumPath((dataset, plane)): AxumPath<(String, String)>,
    Query(query): Query<PlaneProfileQuery>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let plane = OrthogonalPlane::from_route_token(&plane).ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "plane must be xy, xz, or yz".to_owned(),
        )
    })?;
    let root = state.resolve_dataset(&dataset)?;
    let channels = parse_profile_channels(&query.channels)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    let sessions = state.sessions.clone();
    let profile = scoped_blocking(move || {
        let session = sessions.session_for(&dataset, &root)?;
        portable_plane_line_profile(
            &session,
            plane,
            query.level,
            [query.u0, query.v0],
            [query.u1, query.v1],
            query.cut,
            &channels,
            MAX_PROFILE_SAMPLES,
        )
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "profile task failed".to_owned(),
        )
    })?
    .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    Ok(Json(profile))
}

/// Serve a configured dataset asset without exposing its local path. This is intentionally a
/// narrow byte transport: NGFF metadata interpretation and codec selection stay in the browser
/// client, while source authorization remains at the server boundary.
pub(super) async fn read_zarr_asset(
    State(state): State<AppState>,
    AxumPath((dataset, asset)): AxumPath<(String, String)>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let root = state.resolve_dataset(&dataset)?;
    let path =
        zarr_asset_path(&root, &asset).map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    let metadata = std::fs::metadata(&path).map_err(|_| {
        (
            StatusCode::NOT_FOUND,
            "Zarr asset does not exist".to_owned(),
        )
    })?;
    if !metadata.is_file() {
        return Err((StatusCode::NOT_FOUND, "Zarr asset is not a file".to_owned()));
    }
    if metadata.len() > MAX_ZARR_ASSET_BYTES {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("Zarr asset exceeds {MAX_ZARR_ASSET_BYTES}-byte service limit"),
        ));
    }
    let bytes = scoped_blocking(move || std::fs::read(path))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Zarr read task failed".to_owned(),
            )
        })?
        .map_err(|_| {
            (
                StatusCode::NOT_FOUND,
                "Zarr asset could not be read".to_owned(),
            )
        })?;
    let content_type = if asset.ends_with("zarr.json") {
        HeaderValue::from_static("application/json")
    } else {
        HeaderValue::from_static("application/octet-stream")
    };
    Ok(([(header::CONTENT_TYPE, content_type)], bytes))
}
