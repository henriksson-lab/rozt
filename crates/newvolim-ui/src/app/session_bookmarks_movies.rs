use super::http_client::{delete_route, get_route, post_route, put_route};
use super::{
    api, effective_placement, quaternion_product, show_share_link, spawn_local, RenderMovieJob,
    Session,
};
use crate::api::{
    route_target, Bookmark, BookmarkCreate, BookmarkUpdate, JobOutputTarget, JobSubmission,
    MovieEasing, MovieOutputFormat, MovieOverlayState, MovieProject, MovieProjectCreate,
    MovieProjectUpdate, MovieRenderJobPayload, MovieRenderSettings, MovieSceneKeyframe, MovieTrack,
    QuaternionKeyframe, RouteTarget, ScalarKeyframe, ShareCurrentView, U32Keyframe, Vec3Keyframe,
};
use leptos::prelude::*;
use wasm_bindgen::prelude::*;

fn dataset_route<R>(origin: &str, dataset: &str) -> Result<api::RouteTarget<R>, String>
where
    R: newvolim_api_contracts::RouteContract<
        Path = newvolim_api_contracts::endpoints::DatasetPath,
        Query = newvolim_protocol::NoParameters,
    >,
{
    api::route_target::<R>(
        origin,
        &newvolim_api_contracts::endpoints::DatasetPath {
            dataset: dataset.to_owned(),
        },
        &newvolim_protocol::NoParameters {},
    )
}

fn dataset_item_route<R>(
    origin: &str,
    dataset: &str,
    id: &str,
) -> Result<api::RouteTarget<R>, String>
where
    R: newvolim_api_contracts::RouteContract<
        Path = newvolim_api_contracts::endpoints::DatasetItemPath,
        Query = newvolim_protocol::NoParameters,
    >,
{
    api::route_target::<R>(
        origin,
        &newvolim_api_contracts::endpoints::DatasetItemPath {
            dataset: dataset.to_owned(),
            id: id.to_owned(),
        },
        &newvolim_protocol::NoParameters {},
    )
}

impl Session {
    pub(super) fn refresh_bookmarks(self) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let presentation = self.presentation_store();
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let dataset_path = newvolim_api_contracts::endpoints::DatasetPath {
                dataset: identity.route_name.clone(),
            };
            let bookmarks_target = api::route_target::<
                newvolim_api_contracts::endpoints::LegacyBookmarksList,
            >(&identity.origin, &dataset_path, &empty);
            let shares_target = api::route_target::<
                newvolim_api_contracts::endpoints::LegacySharedViewsList,
            >(&identity.origin, &dataset_path, &empty);
            let bookmarks = match bookmarks_target {
                Ok(target) => get_route(&target).await,
                Err(error) => Err(error.into()),
            };
            let shares = match shares_target {
                Ok(target) => get_route(&target).await,
                Err(error) => Err(error.into()),
            };
            if !self.accepts_workspace_request(&identity) {
                return;
            }
            match (bookmarks, shares) {
                (Ok(bookmarks), Ok(shares)) => {
                    let default = presentation
                        .pending_default_view()
                        .then(|| {
                            bookmarks
                                .iter()
                                .find(|bookmark| bookmark.name == "Default view")
                                .map(|bookmark| bookmark.id.clone())
                        })
                        .flatten();
                    presentation.apply(super::PresentationCommand::DefaultViewPending(false));
                    presentation.apply(super::PresentationCommand::BookmarksLoaded(bookmarks));
                    presentation.apply(super::PresentationCommand::SharedViewsLoaded(shares));
                    if let Some(id) = default {
                        self.status.set("Opening default view…".into());
                        self.open_bookmark(id);
                    }
                }
                (Err(message), _) | (_, Err(message)) => self.fail(message.to_string()),
            }
        });
    }

    pub(super) fn create_bookmark(self, name: String) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let presentation = self.presentation_store();
        let request = BookmarkCreate {
            name,
            snapshot: self.current_viewer_snapshot(),
        };
        spawn_local(async move {
            let result = async {
                let target = dataset_route::<
                    newvolim_api_contracts::endpoints::LegacyBookmarksCreate,
                >(&identity.origin, &identity.route_name)?;
                post_route(&target, &request).await
            }
            .await;
            match result {
                Ok(value) if self.accepts_workspace_request(&identity) => {
                    presentation.apply(super::PresentationCommand::BookmarkActivated(Some(value)));
                    self.refresh_bookmarks();
                    self.status.set("View bookmarked".into());
                }
                Ok(_) => {}
                Err(message) if self.accepts_workspace_request(&identity) => {
                    self.fail(message.to_string())
                }
                Err(_) => {}
            }
        });
    }

    pub(super) fn open_bookmark(self, id: String) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let presentation = self.presentation_store();
        spawn_local(async move {
            let result = async {
                let target = dataset_item_route::<
                    newvolim_api_contracts::endpoints::LegacyBookmarksGet,
                >(&identity.origin, &identity.route_name, &id)?;
                get_route(&target).await
            }
            .await;
            match result {
                Ok(value) if self.accepts_workspace_request(&identity) => {
                    self.apply_viewer_snapshot(value.snapshot.clone());
                    presentation.apply(super::PresentationCommand::BookmarkActivated(Some(value)));
                }
                Ok(_) => {}
                Err(message) if self.accepts_workspace_request(&identity) => {
                    self.fail(message.to_string())
                }
                Err(_) => {}
            }
        });
    }

    pub(super) fn update_bookmark_from_current(self, id: String) {
        let (Some(identity), Some(current)) = (
            self.workspace_request_identity(),
            self.presentation_store()
                .active_bookmark()
                .get_untracked()
                .filter(|v| v.id == id),
        ) else {
            return;
        };
        let presentation = self.presentation_store();
        let request = BookmarkUpdate {
            expected_revision: current.revision,
            name: current.name,
            snapshot: self.current_viewer_snapshot(),
        };
        spawn_local(async move {
            let result = async {
                let target = dataset_item_route::<
                    newvolim_api_contracts::endpoints::LegacyBookmarksUpdate,
                >(&identity.origin, &identity.route_name, &id)?;
                put_route(&target, &request).await
            }
            .await;
            match result {
                Ok(value) if self.accepts_workspace_request(&identity) => {
                    presentation.apply(super::PresentationCommand::BookmarkActivated(Some(value)));
                    self.refresh_bookmarks();
                    self.status.set("Bookmark updated".into());
                }
                Ok(_) => {}
                Err(message) if self.accepts_workspace_request(&identity) => {
                    self.fail(message.to_string())
                }
                Err(_) => {}
            }
        });
    }

    pub(super) fn delete_bookmark(self, id: String) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let presentation = self.presentation_store();
        spawn_local(async move {
            let result = async {
                let target = dataset_item_route::<
                    newvolim_api_contracts::endpoints::LegacyBookmarksDelete,
                >(&identity.origin, &identity.route_name, &id)?;
                delete_route(&target).await
            }
            .await;
            match result {
                Ok(_) if self.accepts_workspace_request(&identity) => {
                    if presentation
                        .active_bookmark()
                        .get_untracked()
                        .is_some_and(|v| v.id == id)
                    {
                        presentation.apply(super::PresentationCommand::BookmarkActivated(None));
                    }
                    self.refresh_bookmarks();
                }
                Ok(_) => {}
                Err(message) if self.accepts_workspace_request(&identity) => {
                    self.fail(message.to_string())
                }
                Err(_) => {}
            }
        });
    }

    pub(super) fn share_bookmark(self, id: String) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        spawn_local(async move {
            let result = async {
                let target = dataset_item_route::<
                    newvolim_api_contracts::endpoints::LegacyBookmarksShare,
                >(&identity.origin, &identity.route_name, &id)?;
                post_route(&target, &()).await
            }
            .await;
            match result {
                Ok(link) if self.accepts_workspace_request(&identity) => {
                    show_share_link(&link.relative_url);
                    self.refresh_bookmarks();
                }
                Ok(_) => {}
                Err(message) if self.accepts_workspace_request(&identity) => {
                    self.fail(message.to_string())
                }
                Err(_) => {}
            }
        });
    }

    pub(super) fn share_current_view(self) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let request = ShareCurrentView {
            snapshot: self.current_viewer_snapshot(),
        };
        spawn_local(async move {
            let result = async {
                let target = dataset_route::<
                    newvolim_api_contracts::endpoints::LegacySharedViewsCreate,
                >(&identity.origin, &identity.route_name)?;
                post_route(&target, &request).await
            }
            .await;
            match result {
                Ok(link) if self.accepts_workspace_request(&identity) => {
                    show_share_link(&link.relative_url);
                    self.refresh_bookmarks();
                }
                Ok(_) => {}
                Err(message) if self.accepts_workspace_request(&identity) => {
                    self.fail(message.to_string())
                }
                Err(_) => {}
            }
        });
    }

    pub(super) fn revoke_shared_view(self, token: String) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        spawn_local(async move {
            let result = async {
                let target = api::route_target::<
                    newvolim_api_contracts::endpoints::LegacySharedViewsRevoke,
                >(
                    &identity.origin,
                    &newvolim_api_contracts::endpoints::TokenPath {
                        token: token.clone(),
                    },
                    &newvolim_protocol::NoParameters {},
                )?;
                delete_route(&target).await
            }
            .await;
            match result {
                Ok(_) if self.accepts_workspace_request(&identity) => {
                    self.refresh_bookmarks();
                    self.status.set("Shared link revoked".into());
                }
                Ok(_) => {}
                Err(message) if self.accepts_workspace_request(&identity) => {
                    self.fail(message.to_string())
                }
                Err(_) => {}
            }
        });
    }

    pub(super) fn create_movie(self, name: String) {
        if self.workspace_store().layers.get_untracked().len() > 1
            || self
                .workspace_store()
                .layers
                .get_untracked()
                .iter()
                .any(|l| !effective_placement(l).is_identity())
        {
            self.fail(
                "Movies do not yet capture image placements; save/share this comparison as a view",
            );
            return;
        }

        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let presentation = self.presentation_store();
        let request = MovieProjectCreate {
            name,
            duration_seconds: 4.0,
            initial_scene: self.current_scientific_scene(),
            default_render: MovieRenderSettings::default(),
        };
        spawn_local(async move {
            let result = async {
                let target = dataset_route::<newvolim_api_contracts::endpoints::LegacyMoviesCreate>(
                    &identity.origin,
                    &identity.route_name,
                )?;
                post_route(&target, &request).await
            }
            .await;
            match result {
                Ok(project) if self.accepts_workspace_request(&identity) => {
                    presentation.apply(super::PresentationCommand::MovieLoaded(Some(
                        project.clone(),
                    )));
                    if let Ok(scene) = project.evaluate(0.0) {
                        self.apply_movie_scene(scene);
                    }
                    presentation.apply(super::PresentationCommand::MovieTimeChanged(0.0));
                    self.refresh_movies();
                }
                Ok(_) => {}
                Err(message) if self.accepts_workspace_request(&identity) => {
                    self.fail(message.to_string())
                }
                Err(_) => {}
            }
        });
    }

    pub(super) fn open_movie(self, id: String) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let presentation = self.presentation_store();
        spawn_local(async move {
            let result = async {
                let target = dataset_item_route::<
                    newvolim_api_contracts::endpoints::LegacyMoviesGet,
                >(&identity.origin, &identity.route_name, &id)?;
                get_route(&target).await
            }
            .await;
            match result {
                Ok(project) if self.accepts_workspace_request(&identity) => {
                    presentation.apply(super::PresentationCommand::MovieTimeChanged(0.0));
                    presentation.apply(super::PresentationCommand::MovieLoaded(Some(
                        project.clone(),
                    )));
                    if let Ok(scene) = project.evaluate(0.0) {
                        self.apply_movie_scene(scene);
                    }
                }
                Ok(_) => {}
                Err(message) if self.accepts_workspace_request(&identity) => {
                    self.fail(message.to_string())
                }
                Err(_) => {}
            }
        });
    }

    pub(super) fn save_movie(self, project: MovieProject) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let presentation = self.presentation_store();
        let id = project.id.clone();
        let request = MovieProjectUpdate {
            expected_revision: project.revision,
            name: project.name,
            duration_seconds: project.duration_seconds,
            scene_keyframes: project.scene_keyframes,
            tracks: project.tracks,
            default_render: project.default_render,
        };
        spawn_local(async move {
            let result = async {
                let target = dataset_item_route::<
                    newvolim_api_contracts::endpoints::LegacyMoviesUpdate,
                >(&identity.origin, &identity.route_name, &id)?;
                put_route(&target, &request).await
            }
            .await;
            match result {
                Ok(project) if self.accepts_workspace_request(&identity) => {
                    presentation.apply(super::PresentationCommand::MovieLoaded(Some(project)));
                    self.refresh_movies();
                }
                Ok(_) => {}
                Err(message) if self.accepts_workspace_request(&identity) => {
                    self.fail(message.to_string())
                }
                Err(_) => {}
            }
        });
    }

    pub(super) fn add_movie_keyframe(self) {
        if self.workspace_store().layers.get_untracked().len() > 1
            || self
                .workspace_store()
                .layers
                .get_untracked()
                .iter()
                .any(|l| !effective_placement(l).is_identity())
        {
            self.fail(
                "Movies do not yet capture image placements; save/share this comparison as a view",
            );
            return;
        }

        let Some(mut project) = self.presentation_store().movie().get_untracked() else {
            return;
        };
        let overlays = project
            .scene_keyframes
            .first()
            .map(|keyframe| keyframe.scene.overlays.clone())
            .unwrap_or_default();
        let at_seconds = if project.scene_keyframes.len() == 1 {
            project.duration_seconds
        } else {
            project.duration_seconds += 2.0;
            project.duration_seconds
        };
        let mut scene = self.current_scientific_scene();
        scene.overlays = overlays;
        project.scene_keyframes.push(MovieSceneKeyframe {
            id: format!(
                "kf-{}-{}",
                js_sys::Date::now() as u64,
                project.scene_keyframes.len()
            ),
            at_seconds,
            easing_to_next: MovieEasing::Smooth,
            scene,
        });
        self.save_movie(project);
    }

    pub(super) fn apply_movie_template(self, template: &str) {
        let Some(mut project) = self.presentation_store().movie().get_untracked() else {
            return;
        };
        let base = self.current_scientific_scene();
        let (duration, scenes) = match template {
            "turntable" => {
                let scenes = (0..=4)
                    .map(|step| {
                        let angle = step as f32 * std::f32::consts::FRAC_PI_2;
                        let rotation = [0.0, (angle * 0.5).sin(), 0.0, (angle * 0.5).cos()];
                        let mut scene = base.clone();
                        scene.camera.orientation =
                            quaternion_product(rotation, base.camera.orientation);
                        scene
                    })
                    .collect::<Vec<_>>();
                (8.0, scenes)
            }
            "rock" => {
                let scenes = [-20.0_f32, 20.0, -20.0]
                    .into_iter()
                    .map(|degrees| {
                        let angle = degrees.to_radians();
                        let rotation = [0.0, (angle * 0.5).sin(), 0.0, (angle * 0.5).cos()];
                        let mut scene = base.clone();
                        scene.camera.orientation =
                            quaternion_product(rotation, base.camera.orientation);
                        scene
                    })
                    .collect();
                (4.0, scenes)
            }
            "views" => {
                let Some(first) = project.scene_keyframes.first() else {
                    return;
                };
                let Some(last) = project.scene_keyframes.last() else {
                    return;
                };
                (4.0, vec![first.scene.clone(), last.scene.clone()])
            }
            "time" => {
                let mut end = base.clone();
                end.timepoint = self
                    .workspace_store()
                    .timepoint_count
                    .get_untracked()
                    .saturating_sub(1);
                (6.0, vec![base, end])
            }
            "z-slice" => {
                let mut start = base.clone();
                let mut end = base.clone();
                start.slices_xyz[2] = 0.0;
                start.camera.focus_xyz[2] = 0.0;
                end.slices_xyz[2] = self
                    .workspace_store()
                    .voxel_shape
                    .get_untracked()
                    .map_or(0.0, |shape| f64::from(shape[2].saturating_sub(1)));
                end.camera.focus_xyz[2] = end.slices_xyz[2];
                (6.0, vec![start, end])
            }
            "x-slice" | "y-slice" => {
                let axis = usize::from(template == "y-slice");
                let mut start = base.clone();
                let mut end = base.clone();
                start.slices_xyz[axis] = 0.0;
                start.camera.focus_xyz[axis] = 0.0;
                end.slices_xyz[axis] = self
                    .workspace_store()
                    .voxel_shape
                    .get_untracked()
                    .map_or(0.0, |shape| f64::from(shape[axis].saturating_sub(1)));
                end.camera.focus_xyz[axis] = end.slices_xyz[axis];
                (6.0, vec![start, end])
            }
            "hold" => (3.0, vec![base.clone(), base]),
            "round-trip" => {
                let mut scenes = project
                    .scene_keyframes
                    .iter()
                    .map(|keyframe| keyframe.scene.clone())
                    .collect::<Vec<_>>();
                scenes.extend(scenes.iter().rev().skip(1).cloned().collect::<Vec<_>>());
                (project.duration_seconds.max(1.0) * 2.0, scenes)
            }
            _ => return,
        };
        let last = scenes.len().saturating_sub(1).max(1);
        project.duration_seconds = duration;
        project.tracks.clear();
        project.scene_keyframes = scenes
            .into_iter()
            .enumerate()
            .map(|(index, scene)| MovieSceneKeyframe {
                id: format!("template-{}-{index}", js_sys::Date::now() as u64),
                at_seconds: duration * index as f64 / last as f64,
                easing_to_next: MovieEasing::Smooth,
                scene,
            })
            .collect();
        self.save_movie(project);
    }

    pub(super) fn update_movie_render_settings(
        self,
        width: u32,
        height: u32,
        fps: u32,
        format: MovieOutputFormat,
    ) {
        let Some(mut project) = self.presentation_store().movie().get_untracked() else {
            return;
        };
        project.default_render.width = width.clamp(16, 8192);
        project.default_render.height = height.clamp(16, 8192);
        project.default_render.frames_per_second = fps.clamp(1, 240);
        project.default_render.format = format;
        self.save_movie(project);
    }

    pub(super) fn update_movie_overlays(
        self,
        scale_bar: bool,
        timestamp: bool,
        title: Option<String>,
    ) {
        let Some(mut project) = self.presentation_store().movie().get_untracked() else {
            return;
        };
        let title = title.and_then(|value| {
            let value = value.trim().to_owned();
            (!value.is_empty()).then_some(value)
        });
        for keyframe in &mut project.scene_keyframes {
            let scale_unit = keyframe.scene.overlays.scale_unit.clone();
            keyframe.scene.overlays = MovieOverlayState {
                scale_bar,
                scale_unit,
                timestamp,
                title: title.clone(),
            };
        }
        self.save_movie(project);
    }

    pub(super) fn add_movie_property_track(self, kind: &str) {
        let Some(mut project) = self.presentation_store().movie().get_untracked() else {
            return;
        };
        let (Some(first), Some(last)) = (
            project.scene_keyframes.first().map(|value| &value.scene),
            project.scene_keyframes.last().map(|value| &value.scene),
        ) else {
            return;
        };
        let duration = project.duration_seconds;
        let scalar = |from, to| {
            vec![
                ScalarKeyframe {
                    at_seconds: 0.0,
                    value: from,
                    easing_to_next: MovieEasing::Smooth,
                },
                ScalarKeyframe {
                    at_seconds: duration,
                    value: to,
                    easing_to_next: MovieEasing::Smooth,
                },
            ]
        };
        let track = match kind {
            "orientation" => MovieTrack::CameraOrientation {
                keyframes: vec![
                    QuaternionKeyframe {
                        at_seconds: 0.0,
                        value: first.camera.orientation,
                        easing_to_next: MovieEasing::Smooth,
                    },
                    QuaternionKeyframe {
                        at_seconds: duration,
                        value: last.camera.orientation,
                        easing_to_next: MovieEasing::Smooth,
                    },
                ],
            },
            "focus" => MovieTrack::CameraFocus {
                keyframes: vec![
                    Vec3Keyframe {
                        at_seconds: 0.0,
                        value: first.camera.focus_xyz,
                        easing_to_next: MovieEasing::Smooth,
                    },
                    Vec3Keyframe {
                        at_seconds: duration,
                        value: last.camera.focus_xyz,
                        easing_to_next: MovieEasing::Smooth,
                    },
                ],
            },
            "zoom" => MovieTrack::CameraZoom {
                keyframes: scalar(first.camera.zoom, last.camera.zoom),
            },
            "time" => MovieTrack::Timepoint {
                keyframes: vec![
                    U32Keyframe {
                        at_seconds: 0.0,
                        value: first.timepoint,
                        easing_to_next: MovieEasing::Linear,
                    },
                    U32Keyframe {
                        at_seconds: duration,
                        value: last.timepoint,
                        easing_to_next: MovieEasing::Linear,
                    },
                ],
            },
            "depth" => MovieTrack::DepthScale {
                keyframes: scalar(first.depth_scale, last.depth_scale),
            },
            "slice-x" | "slice-y" | "slice-z" => {
                let axis = match kind {
                    "slice-x" => 0,
                    "slice-y" => 1,
                    _ => 2,
                };
                MovieTrack::SlicePosition {
                    axis,
                    keyframes: scalar(
                        first.slices_xyz[axis as usize] as f32,
                        last.slices_xyz[axis as usize] as f32,
                    ),
                }
            }
            _ => return,
        };
        project.tracks.push(track);
        self.save_movie(project);
    }

    pub(super) fn remove_movie_track(self, index: usize) {
        let Some(mut project) = self.presentation_store().movie().get_untracked() else {
            return;
        };
        if index < project.tracks.len() {
            project.tracks.remove(index);
            self.save_movie(project);
        }
    }

    pub(super) fn render_movie(self) {
        let Some(project) = self.presentation_store().movie().get_untracked() else {
            return;
        };
        let extension = match project.default_render.format {
            MovieOutputFormat::Mp4H264 => "mp4",
            MovieOutputFormat::WebmVp9 => "webm",
            MovieOutputFormat::PngSequence => "frames",
            MovieOutputFormat::TiffSequence => "tiff-frames",
            MovieOutputFormat::RoztFrames => "rozt-frames",
        };
        let stem = project
            .name
            .chars()
            .map(|value| {
                if value.is_ascii_alphanumeric() || matches!(value, '-' | '_') {
                    value
                } else {
                    '-'
                }
            })
            .collect::<String>();
        let filename = format!(
            "{}.{}",
            stem.trim_matches('-')
                .to_lowercase()
                .chars()
                .take(80)
                .collect::<String>(),
            extension
        );
        let payload = MovieRenderJobPayload {
            project_id: project.id,
            project_revision: project.revision,
            filename,
            settings: project.default_render,
            project: None,
        };
        let request = JobSubmission::typed::<RenderMovieJob>(
            project.dataset_id.clone(),
            &payload,
            JobOutputTarget::default(),
        )
        .expect("the built-in movie payload is serializable");
        let origin = self.origin.get_untracked();
        spawn_local(async move {
            let result = async {
                let empty = newvolim_protocol::NoParameters {};
                let target = api::route_target::<newvolim_api_contracts::endpoints::SubmitJob>(
                    &origin, &empty, &empty,
                )?;
                post_route(&target, &request).await
            }
            .await;
            match result {
                Ok(job) => {
                    self.job_store.clear_selection();
                    self.show_jobs();
                    self.select_job(job.id);
                }
                Err(message) => self.fail(message.to_string()),
            }
        });
    }

    pub(super) fn replace_movie_keyframe(self, id: String) {
        if self.workspace_store().layers.get_untracked().len() > 1
            || self
                .workspace_store()
                .layers
                .get_untracked()
                .iter()
                .any(|l| !effective_placement(l).is_identity())
        {
            self.fail(
                "Movies do not yet capture image placements; save/share this comparison as a view",
            );
            return;
        }

        let Some(mut project) = self.presentation_store().movie().get_untracked() else {
            return;
        };
        let overlays = project
            .scene_keyframes
            .first()
            .map(|keyframe| keyframe.scene.overlays.clone())
            .unwrap_or_default();
        let mut scene = self.current_scientific_scene();
        scene.overlays = overlays;
        if let Some(keyframe) = project
            .scene_keyframes
            .iter_mut()
            .find(|value| value.id == id)
        {
            keyframe.scene = scene;
            self.save_movie(project);
        }
    }

    pub(super) fn duplicate_movie_keyframe(self, id: String) {
        let Some(mut project) = self.presentation_store().movie().get_untracked() else {
            return;
        };
        let Some(index) = project
            .scene_keyframes
            .iter()
            .position(|value| value.id == id)
        else {
            return;
        };
        let mut duplicate = project.scene_keyframes[index].clone();
        duplicate.id = format!("kf-{}-copy", js_sys::Date::now() as u64);
        let next_time = project
            .scene_keyframes
            .get(index + 1)
            .map(|value| value.at_seconds);
        duplicate.at_seconds = next_time.map_or_else(
            || {
                project.duration_seconds += 1.0;
                project.duration_seconds
            },
            |next| (project.scene_keyframes[index].at_seconds + next) * 0.5,
        );
        project.scene_keyframes.insert(index + 1, duplicate);
        self.save_movie(project);
    }

    pub(super) fn reorder_movie_keyframe(self, dragged_id: String, target_id: String) {
        if dragged_id == target_id {
            return;
        }
        let Some(mut project) = self.presentation_store().movie().get_untracked() else {
            return;
        };
        let Some(from) = project
            .scene_keyframes
            .iter()
            .position(|value| value.id == dragged_id)
        else {
            return;
        };
        let Some(mut to) = project
            .scene_keyframes
            .iter()
            .position(|value| value.id == target_id)
        else {
            return;
        };
        let times = project
            .scene_keyframes
            .iter()
            .map(|value| value.at_seconds)
            .collect::<Vec<_>>();
        let frame = project.scene_keyframes.remove(from);
        if from < to {
            to -= 1;
        }
        project.scene_keyframes.insert(to, frame);
        for (keyframe, at_seconds) in project.scene_keyframes.iter_mut().zip(times) {
            keyframe.at_seconds = at_seconds;
        }
        self.save_movie(project);
    }

    pub(super) fn set_movie_transition(self, id: String, duration: f64, easing: MovieEasing) {
        if !duration.is_finite() || duration < 0.0 {
            self.fail("transition duration must be zero or greater");
            return;
        }
        let Some(mut project) = self.presentation_store().movie().get_untracked() else {
            return;
        };
        let Some(index) = project
            .scene_keyframes
            .iter()
            .position(|value| value.id == id)
        else {
            return;
        };
        project.scene_keyframes[index].easing_to_next = easing;
        if index + 1 < project.scene_keyframes.len() {
            let old_next = project.scene_keyframes[index + 1].at_seconds;
            let new_next = project.scene_keyframes[index].at_seconds + duration;
            let shift = new_next - old_next;
            for keyframe in &mut project.scene_keyframes[index + 1..] {
                keyframe.at_seconds = (keyframe.at_seconds + shift).max(0.0);
            }
            project.duration_seconds = (project.duration_seconds + shift)
                .max(
                    project
                        .scene_keyframes
                        .last()
                        .map_or(0.01, |value| value.at_seconds),
                )
                .max(0.01);
        }
        self.save_movie(project);
    }

    pub(super) fn delete_movie_keyframe(self, id: String) {
        let Some(mut project) = self.presentation_store().movie().get_untracked() else {
            return;
        };
        if project.scene_keyframes.len() <= 1 {
            self.fail("a movie needs at least one keyframe");
            return;
        }
        project.scene_keyframes.retain(|value| value.id != id);
        self.save_movie(project);
    }

    pub(super) fn seek_movie(self, seconds: f64) {
        let Some(project) = self.presentation_store().movie().get_untracked() else {
            return;
        };
        let seconds = seconds.clamp(0.0, project.duration_seconds);
        self.presentation_store()
            .apply(super::PresentationCommand::MovieTimeChanged(seconds));
        match project.evaluate(seconds) {
            Ok(scene) => self.apply_movie_scene(scene),
            Err(error) => self.fail(error.to_string()),
        }
    }

    pub(super) fn preview_movie(self) {
        let Some(project) = self.presentation_store().movie().get_untracked() else {
            return;
        };
        let generation = self
            .presentation_store()
            .preview_generation()
            .wrapping_add(1);
        self.presentation_store()
            .apply(super::PresentationCommand::PreviewInvalidated);
        self.presentation_store()
            .apply(super::PresentationCommand::MoviePlaybackChanged(true));
        let start = js_sys::Date::now();
        spawn_local(async move {
            loop {
                if self.presentation_store().preview_generation() != generation {
                    break;
                }
                let seconds = (js_sys::Date::now() - start) / 1000.0;
                if seconds >= project.duration_seconds {
                    self.seek_movie(project.duration_seconds);
                    break;
                }
                self.seek_movie(seconds);
                gloo_timers::future::TimeoutFuture::new(33).await;
            }
            if self.presentation_store().preview_generation() == generation {
                self.presentation_store()
                    .apply(super::PresentationCommand::MoviePlaybackChanged(false));
            }
        });
    }

    pub(super) fn stop_movie_preview(self) {
        self.presentation_store()
            .apply(super::PresentationCommand::PreviewInvalidated);
        self.presentation_store()
            .apply(super::PresentationCommand::MoviePlaybackChanged(false));
    }

    pub(super) fn delete_movie(self, id: String) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let presentation = self.presentation_store();
        spawn_local(async move {
            let result = async {
                let target = dataset_item_route::<
                    newvolim_api_contracts::endpoints::LegacyMoviesDelete,
                >(&identity.origin, &identity.route_name, &id)?;
                delete_route(&target).await
            }
            .await;
            match result {
                Ok(_) if self.accepts_workspace_request(&identity) => {
                    if presentation
                        .movie()
                        .get_untracked()
                        .is_some_and(|movie| movie.id == id)
                    {
                        presentation.apply(super::PresentationCommand::MovieLoaded(None));
                        presentation.apply(super::PresentationCommand::MovieFrameEvaluated(None));
                    }
                    self.refresh_movies();
                }
                Ok(_) => {}
                Err(message) if self.accepts_workspace_request(&identity) => {
                    self.fail(message.to_string())
                }
                Err(_) => {}
            }
        });
    }
}
