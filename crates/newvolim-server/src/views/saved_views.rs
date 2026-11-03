use crate::render::context::MOVIE_THUMBNAIL_RENDER_LOCK;
use crate::render::frame::service::render_prepared_volume_frame;
use crate::{
    app_state::SavedViewRouteState,
    auth_store::Identity,
    dataset_identity,
    http::{error::CanonicalApiError, response::BinaryRouteResponse},
    movie_job,
    render::{
        completion::RenderStageRelease, encoding::VolumeImageCodec,
        frame::prepared_scene::PreparedSceneBuilder,
    },
    server_services::scoped_blocking,
};
use axum::{
    extract::{Extension, Path as AxumPath, State},
    http::{header, HeaderValue, StatusCode},
    Json,
};
use newvolim_api_contracts::endpoints;
use newvolim_protocol::{
    MovieProject, MovieProjectCreate, MovieProjectSummary, MovieProjectUpdate, VolumeRenderIntent,
};
use palace_frame::{CameraControls, FrameSize};
use std::sync::Mutex;

pub(crate) async fn list_movies(
    State(state): State<SavedViewRouteState>,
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

pub(crate) async fn list_bookmarks(
    State(state): State<SavedViewRouteState>,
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

pub(crate) async fn create_bookmark(
    State(state): State<SavedViewRouteState>,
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

pub(crate) async fn get_bookmark(
    State(state): State<SavedViewRouteState>,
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

pub(crate) async fn update_bookmark(
    State(state): State<SavedViewRouteState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
    Json(request): Json<newvolim_protocol::BookmarkUpdate>,
) -> Result<Json<newvolim_protocol::Bookmark>, CanonicalApiError> {
    state.resolve_dataset(&dataset)?;
    state
        .views
        .update(&identity.0, &dataset, &id, request)
        .map(Json)
        .map_err(|error| {
            let status = match error {
                crate::views::store::BookmarkUpdateError::Conflict(_) => StatusCode::CONFLICT,
                crate::views::store::BookmarkUpdateError::Invalid(_) => StatusCode::BAD_REQUEST,
            };
            CanonicalApiError::new(status, error.into_message())
        })
}

pub(crate) async fn delete_bookmark(
    State(state): State<SavedViewRouteState>,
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

pub(crate) async fn share_bookmark(
    State(state): State<SavedViewRouteState>,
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

pub(crate) async fn share_current_view(
    State(state): State<SavedViewRouteState>,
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

pub(crate) async fn list_shared_views(
    State(state): State<SavedViewRouteState>,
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

pub(crate) async fn get_shared_view(
    State(state): State<SavedViewRouteState>,
    AxumPath(token): AxumPath<String>,
) -> Result<Json<newvolim_protocol::SharedView>, CanonicalApiError> {
    let value = state
        .views
        .shared(&token)
        .map_err(|message| CanonicalApiError::new(StatusCode::NOT_FOUND, message))?;
    state.resolve_dataset(&value.dataset_id)?;
    Ok(Json(value))
}

pub(crate) async fn revoke_shared_view(
    State(state): State<SavedViewRouteState>,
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
    state: &SavedViewRouteState,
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

pub(crate) async fn create_movie(
    State(state): State<SavedViewRouteState>,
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
        .audit
        .record(
            &identity.0,
            "movie.create",
            &format!("{dataset}/{}", movie.id),
        )
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok((StatusCode::CREATED, Json(movie)))
}

pub(crate) async fn get_movie(
    State(state): State<SavedViewRouteState>,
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

pub(crate) async fn movie_keyframe_thumbnail(
    State(state): State<SavedViewRouteState>,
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
        let extensions = features.render_extensions();
        let prepared = PreparedSceneBuilder {
            sessions: &sessions,
            annotations: &annotations,
            annotation_roots: &annotation_roots,
            features: &features,
            extensions: &extensions,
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
            .as_ref()
            .ok_or("movie thumbnail has no image session")?;
        let shape = session
            .summary()
            .voxel_shape_xyz
            .ok_or("movie thumbnail input has no spatial shape")?;
        let focus_xyz = Some(std::array::from_fn(|axis| {
            (scene.camera.focus_xyz[axis] / shape[axis].max(1) as f64).clamp(0.0, 1.0) as f32
        }));
        let mut stage = RenderStageRelease::detached();
        render_prepared_volume_frame(
            &prepared,
            &primary,
            FrameSize::new(width, height).map_err(|error| error.to_string())?,
            CameraControls {
                orbit_delta: [0; 2],
                zoom: scene.camera.zoom,
                focus_xyz,
                orientation: Some(scene.camera.orientation),
            },
            None,
            VolumeRenderIntent::Settled,
            false,
            VolumeImageCodec::Png,
            &mut stage,
        )
        .map(|value| value.png)
        .map_err(|error| error.to_string())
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

pub(crate) async fn update_movie(
    State(state): State<SavedViewRouteState>,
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
        .map_err(|error| {
            let status = match error {
                crate::movie_store::MovieUpdateError::Conflict(_) => StatusCode::CONFLICT,
                crate::movie_store::MovieUpdateError::NotFound(_) => StatusCode::NOT_FOUND,
                crate::movie_store::MovieUpdateError::Invalid(_) => StatusCode::BAD_REQUEST,
            };
            (status, error.into_message())
        })?;
    state
        .audit
        .record(&identity.0, "movie.update", &format!("{dataset}/{id}"))
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok(Json(movie))
}

fn hydrate_movie_scene_revisions(
    state: &SavedViewRouteState,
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

pub(crate) async fn delete_movie(
    State(state): State<SavedViewRouteState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
) -> Result<StatusCode, CanonicalApiError> {
    state.resolve_dataset(&dataset)?;
    state
        .movies
        .delete(&identity.0, &dataset, &id)
        .map_err(|message| CanonicalApiError::new(StatusCode::NOT_FOUND, message))?;
    state
        .audit
        .record(&identity.0, "movie.delete", &format!("{dataset}/{id}"))
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok(StatusCode::NO_CONTENT)
}
