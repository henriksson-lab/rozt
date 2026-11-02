use super::{
    access_policy, apply_sam_image_recipe, dataset_identity, endpoints, header, movie_job,
    portable_plane_crop_rgba, rgba_over_black_rgb, scoped_blocking, AccessClass,
    AnnotationSnapshot, AnnotationSnapshotCreate, AnnotationSnapshotSummary, AppState, AuthSession,
    AuthStore, AxumPath, BinaryRouteResponse, Body, CameraControls, CanonicalApiError, Extension,
    FrameSize, HeaderMap, HeaderValue, Identity, Json, LocalSession, LoginRequest, MatchedPath,
    ModelAliasRequest, ModelArchiveRequest, MovieProject, MovieProjectCreate, MovieProjectSummary,
    MovieProjectUpdate, Mutex, Next, OperationPolicy, Path, PathBuf, PreparedSceneBuilder,
    RenderStageRelease, Request, Response, SamRleMask, SamWorkArea, SegmentationModelRevision,
    Sha256, State, StatusCode, VolumeImageCodec, VolumeRenderIntent,
};
use crate::render::context::MOVIE_THUMBNAIL_RENDER_LOCK;
use crate::render::frame::service::render_volume_frame;
use axum::response::IntoResponse;
use sha2::Digest;

/// The access gate: every routed request is checked against the whitelist in
/// [`access_policy`] before its handler runs. Unlisted operations are refused, read-only
/// accounts are refused operations that change data or run jobs, and audited operations are
/// logged with their actor first (a request whose audit record cannot be written is refused).
pub(super) async fn auth_gate(
    State(auth): State<AuthStore>,
    matched: Option<MatchedPath>,
    mut request: Request<Body>,
    next: Next,
) -> Response {
    let method = request.method().as_str().to_owned();
    let Some(operation) = matched
        .as_ref()
        .and_then(|matched| access_policy::lookup(&method, matched.as_str()))
    else {
        return (
            StatusCode::FORBIDDEN,
            format!(
                "{method} {} is not an operation in the access policy",
                request.uri().path()
            ),
        )
            .into_response();
    };
    if operation.access == AccessClass::Public {
        return next.run(request).await;
    }
    let principal = match auth.principal(request.headers()) {
        Ok(Some(principal)) => principal,
        Ok(None) => return (StatusCode::UNAUTHORIZED, "login required").into_response(),
        Err(message) => return (StatusCode::INTERNAL_SERVER_ERROR, message).into_response(),
    };
    if !matches!(method.as_str(), "GET" | "HEAD") {
        match auth.verify_csrf(request.headers()) {
            Ok(true) => {}
            Ok(false) => {
                return (StatusCode::FORBIDDEN, "missing or invalid CSRF token").into_response();
            }
            Err(message) => {
                return (StatusCode::INTERNAL_SERVER_ERROR, message).into_response();
            }
        }
    }
    if !operation.access.permits(principal.readonly) {
        return (
            StatusCode::FORBIDDEN,
            format!("read-only account: {} is not permitted", operation.name),
        )
            .into_response();
    }
    if operation.audited {
        if let Err(message) = auth.audit(
            &principal.username,
            &format!("op:{}", operation.name),
            request.uri().path(),
        ) {
            return (StatusCode::INTERNAL_SERVER_ERROR, message).into_response();
        }
    }
    request
        .extensions_mut()
        .insert(Identity(principal.username));
    next.run(request).await
}

/// `GET /v1/auth/policy`: the whole access policy, and which operations this account may use.
pub(super) async fn auth_policy(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<OperationPolicy>>, CanonicalApiError> {
    let readonly = state
        .auth
        .principal(&headers)
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?
        .is_some_and(|principal| principal.readonly);
    Ok(Json(
        access_policy::operations()
            .iter()
            .map(|operation| OperationPolicy {
                name: operation.name.to_owned(),
                method: operation.method.to_owned(),
                path: operation.path.to_owned(),
                access: operation.access,
                audited: operation.audited,
                allowed: operation.access.permits(readonly),
            })
            .collect(),
    ))
}

/// `GET /v1/models`: immutable model revisions available to this server.
pub(super) async fn list_models(
    State(state): State<AppState>,
) -> Result<Json<Vec<SegmentationModelRevision>>, CanonicalApiError> {
    state
        .model_catalog
        .list()
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))
}

pub(super) async fn set_model_alias(
    State(state): State<AppState>,
    Json(request): Json<ModelAliasRequest>,
) -> Result<Json<Vec<SegmentationModelRevision>>, CanonicalApiError> {
    state
        .model_catalog
        .set_alias(&request.alias, &request.revision_id)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    state
        .model_catalog
        .list()
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))
}

pub(super) async fn set_model_archived(
    State(state): State<AppState>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::ModelRevisionPath>,
    Json(request): Json<ModelArchiveRequest>,
) -> Result<Json<Vec<SegmentationModelRevision>>, CanonicalApiError> {
    let model_id = path.model_id;
    let revision_id = path.revision_id;
    state
        .model_catalog
        .set_archived(&model_id, &revision_id, request.archived)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    state
        .model_catalog
        .list()
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))
}

pub(super) async fn get_model_preview_artifact(
    State(state): State<AppState>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::ModelArtifactPath>,
) -> Result<BinaryRouteResponse<endpoints::ModelsPreviewArtifact>, CanonicalApiError> {
    let newvolim_api_contracts::endpoints::ModelArtifactPath {
        model_id,
        revision_id,
        role,
    } = path;
    if !matches!(
        role.as_str(),
        "evaluationTargetPreview" | "evaluationParentPreview" | "evaluationCandidatePreview"
    ) {
        return Err(CanonicalApiError::from((
            StatusCode::NOT_FOUND,
            "model preview artifact not found".into(),
        )));
    }
    let (media_type, bytes) = state
        .model_catalog
        .artifact(&model_id, &revision_id, &role)
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                "model preview artifact not found".into(),
            )
        })?;
    let content_type = HeaderValue::from_str(&media_type).map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "invalid artifact media type".into(),
        )
    })?;
    BinaryRouteResponse::<endpoints::ModelsPreviewArtifact>::from_parts(
        [(header::CONTENT_TYPE, content_type)],
        bytes,
    )
}

pub(super) async fn get_annotation_snapshot(
    State(state): State<AppState>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::JobPath>,
) -> Result<Json<AnnotationSnapshot>, CanonicalApiError> {
    let id = path.id;
    state
        .annotation_snapshots
        .get(&id)
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::NOT_FOUND, message))
}

pub(super) async fn list_movies(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(dataset): AxumPath<String>,
) -> Result<Json<Vec<MovieProjectSummary>>, CanonicalApiError> {
    state.resolve_dataset(&dataset)?;
    state
        .movies
        .list(&identity.0, &dataset)
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))
}

pub(super) async fn list_bookmarks(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(dataset): AxumPath<String>,
) -> Result<Json<Vec<newvolim_protocol::BookmarkSummary>>, CanonicalApiError> {
    state.resolve_dataset(&dataset)?;
    state
        .views
        .list(&identity.0, &dataset)
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))
}

pub(super) async fn create_bookmark(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(dataset): AxumPath<String>,
    Json(request): Json<newvolim_protocol::BookmarkCreate>,
) -> Result<(StatusCode, Json<newvolim_protocol::Bookmark>), CanonicalApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let revision = state.sessions.revision_for(&dataset, &root).ok();
    state
        .views
        .create(&identity.0, &dataset, revision, request)
        .map(|value| (StatusCode::CREATED, Json(value)))
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(super) async fn get_bookmark(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
) -> Result<Json<newvolim_protocol::Bookmark>, CanonicalApiError> {
    state.resolve_dataset(&dataset)?;
    state
        .views
        .get(&identity.0, &dataset, &id)
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::NOT_FOUND, message))
}

pub(super) async fn update_bookmark(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
    Json(request): Json<newvolim_protocol::BookmarkUpdate>,
) -> Result<Json<newvolim_protocol::Bookmark>, CanonicalApiError> {
    state.resolve_dataset(&dataset)?;
    state
        .views
        .update(&identity.0, &dataset, &id, request)
        .map(Json)
        .map_err(|message| {
            CanonicalApiError::new(
                if message.starts_with("bookmark revision changed") {
                    StatusCode::CONFLICT
                } else {
                    StatusCode::BAD_REQUEST
                },
                message,
            )
        })
}

pub(super) async fn delete_bookmark(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
) -> Result<StatusCode, CanonicalApiError> {
    state.resolve_dataset(&dataset)?;
    state
        .views
        .delete(&identity.0, &dataset, &id)
        .map_err(|message| CanonicalApiError::new(StatusCode::NOT_FOUND, message))?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn share_bookmark(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
) -> Result<(StatusCode, Json<newvolim_protocol::ShareLink>), CanonicalApiError> {
    state.resolve_dataset(&dataset)?;
    state
        .views
        .share_bookmark(&identity.0, &dataset, &id)
        .map(|value| (StatusCode::CREATED, Json(value)))
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(super) async fn share_current_view(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(dataset): AxumPath<String>,
    Json(request): Json<newvolim_protocol::ShareCurrentView>,
) -> Result<(StatusCode, Json<newvolim_protocol::ShareLink>), CanonicalApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let revision = state.sessions.revision_for(&dataset, &root).ok();
    state
        .views
        .share_current(&identity.0, &dataset, revision, request)
        .map(|value| (StatusCode::CREATED, Json(value)))
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(super) async fn list_shared_views(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(dataset): AxumPath<String>,
) -> Result<Json<Vec<newvolim_protocol::SharedViewSummary>>, CanonicalApiError> {
    state.resolve_dataset(&dataset)?;
    state
        .views
        .list_shares(&identity.0, &dataset)
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))
}

pub(super) async fn get_shared_view(
    State(state): State<AppState>,
    AxumPath(token): AxumPath<String>,
) -> Result<Json<newvolim_protocol::SharedView>, CanonicalApiError> {
    let value = state
        .views
        .shared(&token)
        .map_err(|message| CanonicalApiError::new(StatusCode::NOT_FOUND, message))?;
    state.resolve_dataset(&value.dataset_id)?;
    Ok(Json(value))
}

pub(super) async fn revoke_shared_view(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(token): AxumPath<String>,
) -> Result<StatusCode, CanonicalApiError> {
    state
        .views
        .revoke(&identity.0, &token)
        .map_err(|message| CanonicalApiError::new(StatusCode::NOT_FOUND, message))?;
    Ok(StatusCode::NO_CONTENT)
}

fn require_movie_placement_support(
    state: &AppState,
    dataset: &str,
) -> Result<(), CanonicalApiError> {
    let root = state.resolve_dataset(dataset)?;
    let session = state
        .sessions
        .session_for(dataset, &root)
        .map_err(|e| CanonicalApiError::new(StatusCode::BAD_REQUEST, e))?;
    if newvolim_portable::comparison_slice::needs_common_frame(&session) {
        return Err(CanonicalApiError::new(
            StatusCode::BAD_REQUEST,
            "Movie scenes cannot capture multi-image rigid placements yet; save/share a comparison view".into(),
        ));
    }
    Ok(())
}

pub(super) async fn create_movie(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(dataset): AxumPath<String>,
    Json(mut request): Json<MovieProjectCreate>,
) -> Result<(StatusCode, Json<MovieProject>), CanonicalApiError> {
    require_movie_placement_support(&state, &dataset)?;
    let root = state.resolve_dataset(&dataset)?;
    let dataset_revision = state
        .sessions
        .revision_for(&dataset, &root)
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    hydrate_movie_scene_revisions(&state, &dataset, &mut request.initial_scene)?;
    let movie = state
        .movies
        .create(&identity.0, &dataset, dataset_revision, request)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    state
        .auth
        .audit(
            &identity.0,
            "movie.create",
            &format!("{dataset}/{}", movie.id),
        )
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok((StatusCode::CREATED, Json(movie)))
}

pub(super) async fn get_movie(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
) -> Result<Json<MovieProject>, CanonicalApiError> {
    state.resolve_dataset(&dataset)?;
    state
        .movies
        .get(&identity.0, &dataset, &id)
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::NOT_FOUND, message))
}

pub(super) async fn movie_keyframe_thumbnail(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id, keyframe)): AxumPath<(String, String, String)>,
) -> Result<BinaryRouteResponse<endpoints::MoviesThumbnail>, CanonicalApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let feature_root = state.resolve_features(&dataset)?;
    let project = state
        .movies
        .get(&identity.0, &dataset, &id)
        .map_err(|message| CanonicalApiError::new(StatusCode::NOT_FOUND, message))?;
    let scene = project
        .scene_keyframes
        .iter()
        .find(|value| value.id == keyframe)
        .map(|value| value.scene.clone())
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                "movie keyframe does not exist".into(),
            )
        })?;
    if let Some(png) = state
        .movies
        .thumbnail(&id, &keyframe, project.revision)
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?
    {
        return BinaryRouteResponse::<endpoints::MoviesThumbnail>::from_parts(
            [
                (header::CONTENT_TYPE, HeaderValue::from_static("image/png")),
                (
                    header::CACHE_CONTROL,
                    HeaderValue::from_static("private, max-age=31536000, immutable"),
                ),
            ],
            png,
        );
    }
    let sources = scene
        .layers
        .iter()
        .filter(|layer| layer.kind == newvolim_protocol::MovieLayerKind::Image)
        .filter_map(|layer| {
            layer.source_dataset.as_deref().map(|source| {
                state.resolve_dataset(source).map(|root| {
                    (
                        source.to_owned(),
                        root,
                        layer
                            .stable_key
                            .strip_prefix("image:")
                            .unwrap_or(&layer.stable_key)
                            .to_owned(),
                    )
                })
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let annotations = state.annotations.clone();
    let sessions = state.sessions.clone();
    let annotation_roots = state.catalog_snapshot()?.overlays.clone();
    let features = state.features.clone();
    let dataset_for_worker = dataset.clone();
    let aspect = project.default_render.width as f64 / project.default_render.height.max(1) as f64;
    let width = 192_u32;
    let height = (f64::from(width) / aspect).round().clamp(64.0, 192.0) as u32;
    let png = scoped_blocking(move || -> Result<Vec<u8>, String> {
        let _render_slot = MOVIE_THUMBNAIL_RENDER_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .map_err(|_| "movie thumbnail render lock was poisoned")?;
        let (primary_id, primary, _) = sources
            .first()
            .cloned()
            .unwrap_or_else(|| (dataset_for_worker.clone(), root.clone(), "primary".into()));
        let mut session = sessions.session_for(&primary_id, &primary)?;
        for (source_id, source, instance_id) in sources.iter().skip(1) {
            let revision = sessions.revision_for(source_id, source)?;
            let stable_source = dataset_identity::stable_dataset_id(source)?;
            let publication = sessions
                .dataset_versions
                .version(stable_source.as_str())?
                .try_into()
                .map_err(|message: &'static str| message.to_owned())?;
            session
                .add_portable_image_layer_instance_with_publication(
                    source,
                    stable_source.into(),
                    publication,
                    revision,
                    instance_id.clone(),
                )
                .map_err(|error| error.to_string())?;
        }
        let prepared = PreparedSceneBuilder {
            sessions: &sessions,
            annotations: &annotations,
            annotation_roots: &annotation_roots,
            features: &features,
        }
        .prepare(
            Some(session),
            &feature_root,
            Some(&scene),
            &scene.object_overlays,
            &[],
            &[],
        )?;
        let session = prepared
            .session
            .ok_or("movie thumbnail has no image session")?;
        let shape = session
            .summary()
            .voxel_shape_xyz
            .ok_or("movie thumbnail input has no spatial shape")?;
        let focus_xyz = Some(std::array::from_fn(|axis| {
            (scene.camera.focus_xyz[axis] / shape[axis].max(1) as f64).clamp(0.0, 1.0) as f32
        }));
        let mut stage = RenderStageRelease::detached();
        render_volume_frame(
            Some(&session),
            &primary,
            FrameSize::new(width, height).map_err(|error| error.to_string())?,
            CameraControls {
                orbit_delta: [0; 2],
                zoom: scene.camera.zoom,
                focus_xyz,
                orientation: Some(scene.camera.orientation),
            },
            &prepared.markers,
            None,
            VolumeRenderIntent::Settled,
            false,
            VolumeImageCodec::Png,
            &mut stage,
        )
        .map(|value| value.png)
    })
    .await
    .map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("movie thumbnail task stopped: {error}"),
        )
    })?
    .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    state
        .movies
        .store_thumbnail(&id, &keyframe, project.revision, &png)
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    BinaryRouteResponse::<endpoints::MoviesThumbnail>::from_parts(
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("image/png")),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, max-age=31536000, immutable"),
            ),
        ],
        png,
    )
}

pub(super) async fn update_movie(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
    Json(mut request): Json<MovieProjectUpdate>,
) -> Result<Json<MovieProject>, CanonicalApiError> {
    require_movie_placement_support(&state, &dataset)?;
    state.resolve_dataset(&dataset)?;
    for keyframe in &mut request.scene_keyframes {
        hydrate_movie_scene_revisions(&state, &dataset, &mut keyframe.scene)?;
    }
    let movie = state
        .movies
        .update(&identity.0, &dataset, &id, request)
        .map_err(|message| {
            let status = if message.starts_with("movie revision changed") {
                StatusCode::CONFLICT
            } else if message == "movie does not exist" {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, message)
        })?;
    state
        .auth
        .audit(&identity.0, "movie.update", &format!("{dataset}/{id}"))
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok(Json(movie))
}

fn hydrate_movie_scene_revisions(
    state: &AppState,
    primary_dataset: &str,
    scene: &mut newvolim_protocol::SceneSnapshot,
) -> Result<(), CanonicalApiError> {
    let needs_annotations = scene
        .layers
        .iter()
        .any(|layer| layer.kind == newvolim_protocol::MovieLayerKind::Annotation);
    let needs_features = scene.layers.iter().any(|layer| {
        matches!(
            layer.kind,
            newvolim_protocol::MovieLayerKind::Label
                | newvolim_protocol::MovieLayerKind::Object
                | newvolim_protocol::MovieLayerKind::Measurement
                | newvolim_protocol::MovieLayerKind::Tracking
        )
    });
    let feature_root = (needs_annotations || needs_features)
        .then(|| state.resolve_features(primary_dataset))
        .transpose()?;
    let annotation_revision = if needs_annotations {
        let root = feature_root.as_deref().expect("feature root was resolved");
        Some(
            movie_job::annotation_revision(
                &state
                    .annotations
                    .layers(primary_dataset, root)
                    .map_err(|message| {
                        CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message)
                    })?,
            )
            .map_err(|message| {
                CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message)
            })?,
        )
    } else {
        None
    };
    let feature_revision = if needs_features {
        Some(
            movie_job::feature_revision(
                &state.features,
                feature_root.as_deref().expect("feature root was resolved"),
            )
            .map_err(|message| {
                CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message)
            })?,
        )
    } else {
        None
    };
    for layer in &mut scene.layers {
        match layer.kind {
            newvolim_protocol::MovieLayerKind::Image => {
                let dataset = layer
                    .source_dataset
                    .clone()
                    .unwrap_or_else(|| primary_dataset.to_owned());
                let root = state.resolve_dataset(&dataset)?;
                layer.source_dataset = Some(dataset.clone());
                layer.source_revision = Some(
                    state
                        .sessions
                        .revision_for(&dataset, &root)
                        .map_err(|message| {
                            CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message)
                        })?,
                );
            }
            newvolim_protocol::MovieLayerKind::Annotation => {
                layer.source_revision = annotation_revision.clone();
            }
            _ => layer.source_revision = feature_revision.clone(),
        }
    }
    Ok(())
}

pub(super) async fn delete_movie(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
) -> Result<StatusCode, CanonicalApiError> {
    state.resolve_dataset(&dataset)?;
    state
        .movies
        .delete(&identity.0, &dataset, &id)
        .map_err(|message| CanonicalApiError::new(StatusCode::NOT_FOUND, message))?;
    state
        .auth
        .audit(&identity.0, "movie.delete", &format!("{dataset}/{id}"))
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn list_annotation_snapshots(
    State(state): State<AppState>,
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

pub(super) async fn create_annotation_snapshot(
    State(state): State<AppState>,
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
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("annotation snapshot creation stopped: {error}"),
        )
    })?
    .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    state
        .auth
        .audit(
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

pub(super) fn zarr_metadata_revision(root: &Path) -> Result<String, String> {
    fn collect(root: &Path, directory: &Path, files: &mut Vec<PathBuf>) -> Result<(), String> {
        // A Zarr array is a leaf in the node hierarchy. Its subdirectories are chunk keys
        // (for example `c/0/1/2` in Zarr v3), so descending into them can turn a metadata
        // revision into a walk over every chunk in a large image.
        let v3_metadata = directory.join("zarr.json");
        if v3_metadata.is_file() {
            let bytes = std::fs::read(&v3_metadata).map_err(|error| error.to_string())?;
            let is_array = serde_json::from_slice::<serde_json::Value>(&bytes)
                .ok()
                .and_then(|json| {
                    json.get("node_type")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned)
                })
                .as_deref()
                == Some("array");
            files.push(v3_metadata.clone());
            if is_array {
                return Ok(());
            }
        }
        let v2_array = directory.join(".zarray");
        if v2_array.is_file() {
            files.push(v2_array);
            let attributes = directory.join(".zattrs");
            if attributes.is_file() {
                files.push(attributes);
            }
            return Ok(());
        }
        for entry in std::fs::read_dir(directory).map_err(|error| error.to_string())? {
            let entry = entry.map_err(|error| error.to_string())?;
            let path = entry.path();
            let relative = path.strip_prefix(root).map_err(|error| error.to_string())?;
            if entry
                .file_type()
                .map_err(|error| error.to_string())?
                .is_dir()
            {
                if relative.components().next().is_some_and(|part| {
                    matches!(
                        part.as_os_str().to_str(),
                        Some("labels" | "tables" | "annotations")
                    )
                }) {
                    continue;
                }
                collect(root, &path, files)?;
            } else if path != v3_metadata
                && path != v2_array
                && matches!(
                    path.file_name().and_then(|name| name.to_str()),
                    Some("zarr.json" | ".zarray" | ".zattrs" | ".zgroup")
                )
            {
                files.push(path);
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    collect(root, root, &mut files)?;
    files.sort();
    if files.is_empty() {
        return Err("dataset contains no Zarr metadata to identify".into());
    }
    let mut digest = Sha256::new();
    digest.update(b"rozt.zarr-metadata-revision/v1\0");
    for path in files {
        let relative = path.strip_prefix(root).map_err(|error| error.to_string())?;
        let mut bytes = std::fs::read(&path).map_err(|error| error.to_string())?;
        if matches!(
            path.file_name().and_then(|name| name.to_str()),
            Some("zarr.json" | ".zattrs")
        ) {
            if let Ok(mut json) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                let attributes =
                    if path.file_name().and_then(|name| name.to_str()) == Some("zarr.json") {
                        json.get_mut("attributes")
                    } else {
                        Some(&mut json)
                    };
                if let Some(attributes) = attributes.and_then(serde_json::Value::as_object_mut) {
                    attributes.remove(blockflow::image_metadata::ATTRIBUTE_KEY);
                    bytes = serde_json::to_vec(&json).map_err(|error| error.to_string())?;
                }
            }
        }
        digest.update((relative.as_os_str().len() as u64).to_le_bytes());
        digest.update(relative.as_os_str().as_encoded_bytes());
        digest.update((bytes.len() as u64).to_le_bytes());
        digest.update(bytes);
    }
    Ok(format!("zarr-metadata-sha256:{:x}", digest.finalize()))
}

pub(super) fn object_table_revision(root: &Path, table_id: &str) -> Result<String, String> {
    let metadata = std::fs::read(root.join("tables").join(table_id).join("zarr.json"))
        .map_err(|error| format!("read object table metadata: {error}"))?;
    let mut digest = Sha256::new();
    digest.update(b"rozt-object-table-revision/v1\0");
    digest.update(&metadata);
    Ok(format!("{:x}", digest.finalize()))
}

/// `POST /v1/auth/guest`: sign in as the passwordless guest, when the server enables it.
pub(super) async fn auth_guest_login(
    State(state): State<AppState>,
) -> Result<(HeaderMap, Json<AuthSession>), CanonicalApiError> {
    let (session, cookies) = state
        .auth
        .login_guest_at_source("guest-endpoint")
        .map_err(|message| CanonicalApiError::new(StatusCode::UNAUTHORIZED, message))?;
    session_response(session, cookies).map_err(Into::into)
}

fn session_response(
    session: AuthSession,
    cookies: Vec<String>,
) -> Result<(HeaderMap, Json<AuthSession>), CanonicalApiError> {
    let mut headers = HeaderMap::new();
    for cookie in cookies {
        headers.append(
            header::SET_COOKIE,
            HeaderValue::from_str(&cookie).map_err(|error| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("invalid session cookie: {error}"),
                )
            })?,
        );
    }
    Ok((headers, Json(session)))
}

pub(super) async fn auth_session(
    State(state): State<AppState>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
) -> Result<(HeaderMap, Json<AuthSession>), CanonicalApiError> {
    let (session, cookies) = state
        .auth
        .session_with_cookie_at_source(&headers, &peer.ip().to_string())
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    session_response(session, cookies).map_err(Into::into)
}

pub(super) async fn auth_login(
    State(state): State<AppState>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>,
    Json(request): Json<LoginRequest>,
) -> Result<(HeaderMap, Json<AuthSession>), CanonicalApiError> {
    let auth = state.auth.clone();
    let username = request.username;
    let password = request.password;
    let source = peer.ip().to_string();
    let admission = auth
        .admit_login(&source, &username)
        .map_err(|message| CanonicalApiError::new(StatusCode::TOO_MANY_REQUESTS, message))?;
    static LOGIN_WORKERS: std::sync::OnceLock<std::sync::Arc<tokio::sync::Semaphore>> =
        std::sync::OnceLock::new();
    let permit = LOGIN_WORKERS
        .get_or_init(|| std::sync::Arc::new(tokio::sync::Semaphore::new(4)))
        .clone()
        .try_acquire_owned()
        .map_err(|_| {
            CanonicalApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "login worker queue is full".to_owned(),
            )
        })?;
    let (session, cookies) = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        auth.login_admitted(admission, &password)
    })
    .await
    .map_err(|_| {
        CanonicalApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "login worker stopped".to_owned(),
        )
    })?
    .map_err(|message| CanonicalApiError::new(StatusCode::UNAUTHORIZED, message))?;
    session_response(session, cookies).map_err(Into::into)
}

pub(super) async fn auth_logout(
    State(state): State<AppState>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
) -> Result<(HeaderMap, Json<AuthSession>), CanonicalApiError> {
    let cookies = state
        .auth
        .logout(&headers)
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    let mut response_headers = HeaderMap::new();
    for cookie in cookies {
        response_headers.append(
            header::SET_COOKIE,
            HeaderValue::from_str(&cookie).map_err(|error| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("invalid session cookie: {error}"),
                )
            })?,
        );
    }
    // A logged-out browser still needs a render scope. Issue it through the one API that returns
    // the capability and its cookie together; allocating a scope and discarding the cookie leaks
    // bounded capacity and gives the client an unusable identity.
    let (session, replacement) = state
        .auth
        .session_with_cookie_at_source(&HeaderMap::new(), &peer.ip().to_string())
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    for cookie in replacement {
        response_headers.append(
            header::SET_COOKIE,
            HeaderValue::from_str(&cookie).map_err(|error| {
                CanonicalApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("invalid replacement view cookie: {error}"),
                )
            })?,
        );
    }
    Ok((response_headers, Json(session)))
}
