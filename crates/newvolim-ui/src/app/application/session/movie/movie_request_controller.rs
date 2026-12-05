//! Bookmark, shared-view, and movie persistence request lifecycle.
//! Part of the movie feature boundary.

use super::requests::WorkspaceRequestController;
use super::resources::RenderContextAuthority;
use super::shell_controller::SessionShellController;
use crate::app::services::http_client::{delete_route, get_route, post_route, put_route};
use crate::app::services::presentation_store::PresentationCommand;
use crate::transport::core::{route_target, RouteTarget};
use crate::workspace_route::show_share_link;
use leptos::prelude::{
    Callable, Callback, GetUntracked, GetValue, LocalStorage, SetValue, StoredValue,
};
use leptos::task::spawn_local;
use newvolim_api_contracts::endpoints::{DatasetItemPath, DatasetPath, TokenPath};
use newvolim_api_contracts::RouteContract;
use newvolim_protocol::{
    BookmarkCreate, BookmarkUpdate, MovieProject, MovieProjectCreate, MovieProjectUpdate,
    NoParameters, SceneSnapshot, ShareCurrentView, ViewerSnapshot,
};

fn dataset_route<R>(origin: &str, dataset: &str) -> Result<RouteTarget<R>, String>
where
    R: RouteContract<Path = DatasetPath, Query = NoParameters>,
{
    route_target::<R>(
        origin,
        &DatasetPath {
            dataset: dataset.to_owned(),
        },
        &NoParameters {},
    )
}

fn dataset_item_route<R>(origin: &str, dataset: &str, id: &str) -> Result<RouteTarget<R>, String>
where
    R: RouteContract<Path = DatasetItemPath, Query = NoParameters>,
{
    route_target::<R>(
        origin,
        &DatasetItemPath {
            dataset: dataset.to_owned(),
            id: id.to_owned(),
        },
        &NoParameters {},
    )
}

#[derive(Clone, Copy)]
struct RequestLane(StoredValue<u64, LocalStorage>);

impl RequestLane {
    fn new() -> Self {
        Self(StoredValue::new_local(0))
    }

    fn begin(self) -> u64 {
        let generation = self.0.get_value().wrapping_add(1).max(1);
        self.0.set_value(generation);
        generation
    }

    fn accepts(self, generation: u64) -> bool {
        self.0.get_value() == generation
    }
}

#[derive(Clone, Copy)]
pub(in crate::app) struct MovieRequestController {
    contexts: RenderContextAuthority,
    requests: WorkspaceRequestController,
    shell: SessionShellController,
    bookmark_list: RequestLane,
    bookmark_open: RequestLane,
    bookmark_mutation: RequestLane,
    movie_list: RequestLane,
    movie_open: RequestLane,
    movie_mutation: RequestLane,
    comparison_restore: RequestLane,
    comparison_pending: StoredValue<bool>,
}

impl MovieRequestController {
    pub(in crate::app) fn new(
        contexts: RenderContextAuthority,
        requests: WorkspaceRequestController,
        shell: SessionShellController,
    ) -> Self {
        Self {
            contexts,
            requests,
            shell,
            bookmark_list: RequestLane::new(),
            bookmark_open: RequestLane::new(),
            bookmark_mutation: RequestLane::new(),
            movie_list: RequestLane::new(),
            movie_open: RequestLane::new(),
            movie_mutation: RequestLane::new(),
            comparison_restore: RequestLane::new(),
            comparison_pending: StoredValue::new(false),
        }
    }

    pub(in crate::app) fn refresh_bookmarks(self, apply_default: Option<Callback<ViewerSnapshot>>) {
        let Some(context) = self.requests.context() else {
            return;
        };
        let generation = self.bookmark_list.begin();
        let presentation = self.contexts.capture().presentation();
        spawn_local(async move {
            let bookmarks = match dataset_route::<newvolim_api_contracts::endpoints::BookmarksList>(
                &context.identity().origin,
                &context.identity().route_name,
            ) {
                Ok(target) => get_route(&target).await,
                Err(error) => Err(error.into()),
            };
            let shares = match dataset_route::<newvolim_api_contracts::endpoints::SharedViewsList>(
                &context.identity().origin,
                &context.identity().route_name,
            ) {
                Ok(target) => get_route(&target).await,
                Err(error) => Err(error.into()),
            };
            if !context.accepts() || !self.bookmark_list.accepts(generation) {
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
                    presentation.apply(PresentationCommand::DefaultViewPending(false));
                    presentation.apply(PresentationCommand::BookmarksLoaded(bookmarks));
                    presentation.apply(PresentationCommand::SharedViewsLoaded(shares));
                    if let (Some(id), Some(apply)) = (default, apply_default) {
                        self.shell.status("Opening default view…");
                        self.open_bookmark(id, apply);
                    }
                }
                (Err(message), _) | (_, Err(message)) => self.shell.fail(message.to_string()),
            }
        });
    }

    pub(in crate::app) fn create_bookmark(self, name: String, snapshot: ViewerSnapshot) {
        let Some(context) = self.requests.context() else {
            return;
        };
        let generation = self.bookmark_mutation.begin();
        let presentation = self.contexts.capture().presentation();
        spawn_local(async move {
            let result = async {
                let target = dataset_route::<newvolim_api_contracts::endpoints::BookmarksCreate>(
                    &context.identity().origin,
                    &context.identity().route_name,
                )?;
                post_route(&target, &BookmarkCreate { name, snapshot }).await
            }
            .await;
            if !context.accepts() || !self.bookmark_mutation.accepts(generation) {
                return;
            }
            match result {
                Ok(value) => {
                    presentation.apply(PresentationCommand::BookmarkActivated(Some(value)));
                    self.refresh_bookmarks(None);
                    self.shell.status("View bookmarked");
                }
                Err(message) => self.shell.fail(message.to_string()),
            }
        });
    }

    pub(in crate::app) fn open_bookmark(self, id: String, apply: Callback<ViewerSnapshot>) {
        let Some(context) = self.requests.context() else {
            return;
        };
        let generation = self.bookmark_open.begin();
        let presentation = self.contexts.capture().presentation();
        spawn_local(async move {
            let result = async {
                let target = dataset_item_route::<newvolim_api_contracts::endpoints::BookmarksGet>(
                    &context.identity().origin,
                    &context.identity().route_name,
                    &id,
                )?;
                get_route(&target).await
            }
            .await;
            if !context.accepts() || !self.bookmark_open.accepts(generation) {
                return;
            }
            match result {
                Ok(value) => {
                    apply.run(value.snapshot.clone());
                    presentation.apply(PresentationCommand::BookmarkActivated(Some(value)));
                }
                Err(message) => self.shell.fail(message.to_string()),
            }
        });
    }

    pub(in crate::app) fn update_bookmark(self, id: String, snapshot: ViewerSnapshot) {
        let Some(context) = self.requests.context() else {
            return;
        };
        let generation = self.bookmark_mutation.begin();
        let Some(current) = self
            .contexts
            .capture()
            .presentation()
            .active_bookmark()
            .get_untracked()
            .filter(|bookmark| bookmark.id == id)
        else {
            return;
        };
        let presentation = self.contexts.capture().presentation();
        let request = BookmarkUpdate {
            expected_revision: current.revision,
            name: current.name,
            snapshot,
        };
        spawn_local(async move {
            let result = async {
                let target =
                    dataset_item_route::<newvolim_api_contracts::endpoints::BookmarksUpdate>(
                        &context.identity().origin,
                        &context.identity().route_name,
                        &id,
                    )?;
                put_route(&target, &request).await
            }
            .await;
            if !context.accepts() || !self.bookmark_mutation.accepts(generation) {
                return;
            }
            match result {
                Ok(value) => {
                    presentation.apply(PresentationCommand::BookmarkActivated(Some(value)));
                    self.refresh_bookmarks(None);
                    self.shell.status("Bookmark updated");
                }
                Err(message) => self.shell.fail(message.to_string()),
            }
        });
    }

    pub(in crate::app) fn delete_bookmark(self, id: String) {
        let Some(context) = self.requests.context() else {
            return;
        };
        let generation = self.bookmark_mutation.begin();
        let presentation = self.contexts.capture().presentation();
        spawn_local(async move {
            let result = async {
                let target =
                    dataset_item_route::<newvolim_api_contracts::endpoints::BookmarksDelete>(
                        &context.identity().origin,
                        &context.identity().route_name,
                        &id,
                    )?;
                delete_route(&target).await
            }
            .await;
            if !context.accepts() || !self.bookmark_mutation.accepts(generation) {
                return;
            }
            match result {
                Ok(_) => {
                    if presentation
                        .active_bookmark()
                        .get_untracked()
                        .is_some_and(|bookmark| bookmark.id == id)
                    {
                        presentation.apply(PresentationCommand::BookmarkActivated(None));
                    }
                    self.refresh_bookmarks(None);
                }
                Err(message) => self.shell.fail(message.to_string()),
            }
        });
    }

    pub(in crate::app) fn share_bookmark(self, id: String) {
        let Some(context) = self.requests.context() else {
            return;
        };
        let generation = self.bookmark_mutation.begin();
        spawn_local(async move {
            let result =
                async {
                    let target =
                        dataset_item_route::<newvolim_api_contracts::endpoints::BookmarksShare>(
                            &context.identity().origin,
                            &context.identity().route_name,
                            &id,
                        )?;
                    post_route(&target, &()).await
                }
                .await;
            if !context.accepts() || !self.bookmark_mutation.accepts(generation) {
                return;
            }
            match result {
                Ok(link) => {
                    show_share_link(&link.relative_url);
                    self.refresh_bookmarks(None);
                }
                Err(message) => self.shell.fail(message.to_string()),
            }
        });
    }

    pub(in crate::app) fn share_current(self, snapshot: ViewerSnapshot) {
        let Some(context) = self.requests.context() else {
            return;
        };
        let generation = self.bookmark_mutation.begin();
        spawn_local(async move {
            let result = async {
                let target = dataset_route::<newvolim_api_contracts::endpoints::SharedViewsCreate>(
                    &context.identity().origin,
                    &context.identity().route_name,
                )?;
                post_route(&target, &ShareCurrentView { snapshot }).await
            }
            .await;
            if !context.accepts() || !self.bookmark_mutation.accepts(generation) {
                return;
            }
            match result {
                Ok(link) => {
                    show_share_link(&link.relative_url);
                    self.refresh_bookmarks(None);
                }
                Err(message) => self.shell.fail(message.to_string()),
            }
        });
    }

    pub(in crate::app) fn revoke_shared(self, token: String) {
        let Some(context) = self.requests.context() else {
            return;
        };
        let generation = self.bookmark_mutation.begin();
        spawn_local(async move {
            let result = async {
                let target = route_target::<newvolim_api_contracts::endpoints::SharedViewsRevoke>(
                    &context.identity().origin,
                    &TokenPath { token },
                    &NoParameters {},
                )?;
                delete_route(&target).await
            }
            .await;
            if !context.accepts() || !self.bookmark_mutation.accepts(generation) {
                return;
            }
            match result {
                Ok(_) => {
                    self.refresh_bookmarks(None);
                    self.shell.status("Shared link revoked");
                }
                Err(message) => self.shell.fail(message.to_string()),
            }
        });
    }

    pub(in crate::app) fn refresh_movies(self) {
        let Some(context) = self.requests.context() else {
            return;
        };
        let generation = self.movie_list.begin();
        let presentation = self.contexts.capture().presentation();
        spawn_local(async move {
            let result = async {
                let target = dataset_route::<newvolim_api_contracts::endpoints::MoviesList>(
                    &context.identity().origin,
                    &context.identity().route_name,
                )?;
                get_route(&target).await
            }
            .await;
            if !context.accepts() || !self.movie_list.accepts(generation) {
                return;
            }
            match result {
                Ok(movies) => presentation.apply(PresentationCommand::MoviesLoaded(movies)),
                Err(message) => self.shell.fail(message.to_string()),
            }
        });
    }

    pub(in crate::app) fn create_movie(
        self,
        name: String,
        initial_scene: SceneSnapshot,
        apply: Callback<SceneSnapshot>,
    ) {
        let Some(context) = self.requests.context() else {
            return;
        };
        let generation = self.movie_mutation.begin();
        let presentation = self.contexts.capture().presentation();
        let request = MovieProjectCreate {
            name,
            duration_seconds: 4.0,
            initial_scene,
            default_render: Default::default(),
        };
        spawn_local(async move {
            let result = async {
                let target = dataset_route::<newvolim_api_contracts::endpoints::MoviesCreate>(
                    &context.identity().origin,
                    &context.identity().route_name,
                )?;
                post_route(&target, &request).await
            }
            .await;
            if !context.accepts() || !self.movie_mutation.accepts(generation) {
                return;
            }
            match result {
                Ok(project) => {
                    presentation.apply(PresentationCommand::MovieLoaded(Some(project.clone())));
                    if let Ok(scene) = project.evaluate(0.0) {
                        apply.run(scene);
                    }
                    presentation.apply(PresentationCommand::MovieTimeChanged(0.0));
                    self.refresh_movies();
                }
                Err(message) => self.shell.fail(message.to_string()),
            }
        });
    }

    pub(in crate::app) fn open_movie(self, id: String, apply: Callback<SceneSnapshot>) {
        let Some(context) = self.requests.context() else {
            return;
        };
        let generation = self.movie_open.begin();
        let presentation = self.contexts.capture().presentation();
        spawn_local(async move {
            let result = async {
                let target = dataset_item_route::<newvolim_api_contracts::endpoints::MoviesGet>(
                    &context.identity().origin,
                    &context.identity().route_name,
                    &id,
                )?;
                get_route(&target).await
            }
            .await;
            if !context.accepts() || !self.movie_open.accepts(generation) {
                return;
            }
            match result {
                Ok(project) => {
                    presentation.apply(PresentationCommand::MovieTimeChanged(0.0));
                    presentation.apply(PresentationCommand::MovieLoaded(Some(project.clone())));
                    if let Ok(scene) = project.evaluate(0.0) {
                        apply.run(scene);
                    }
                }
                Err(message) => self.shell.fail(message.to_string()),
            }
        });
    }

    pub(in crate::app) fn save_movie(self, project: MovieProject) {
        let Some(context) = self.requests.context() else {
            return;
        };
        let generation = self.movie_mutation.begin();
        let presentation = self.contexts.capture().presentation();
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
                let target = dataset_item_route::<newvolim_api_contracts::endpoints::MoviesUpdate>(
                    &context.identity().origin,
                    &context.identity().route_name,
                    &id,
                )?;
                put_route(&target, &request).await
            }
            .await;
            if !context.accepts() || !self.movie_mutation.accepts(generation) {
                return;
            }
            match result {
                Ok(project) => {
                    presentation.apply(PresentationCommand::MovieLoaded(Some(project)));
                    self.refresh_movies();
                }
                Err(message) => self.shell.fail(message.to_string()),
            }
        });
    }

    pub(in crate::app) fn delete_movie(self, id: String) {
        let Some(context) = self.requests.context() else {
            return;
        };
        let generation = self.movie_mutation.begin();
        let presentation = self.contexts.capture().presentation();
        spawn_local(async move {
            let result = async {
                let target = dataset_item_route::<newvolim_api_contracts::endpoints::MoviesDelete>(
                    &context.identity().origin,
                    &context.identity().route_name,
                    &id,
                )?;
                delete_route(&target).await
            }
            .await;
            if !context.accepts() || !self.movie_mutation.accepts(generation) {
                return;
            }
            match result {
                Ok(_) => {
                    if presentation
                        .movie()
                        .get_untracked()
                        .is_some_and(|movie| movie.id == id)
                    {
                        presentation.apply(PresentationCommand::MovieLoaded(None));
                        presentation.apply(PresentationCommand::MovieFrameEvaluated(None));
                    }
                    self.refresh_movies();
                }
                Err(message) => self.shell.fail(message.to_string()),
            }
        });
    }

    pub(in crate::app) fn comparison_pending(self) -> bool {
        self.comparison_pending.get_value()
    }

    pub(in crate::app) fn restore_comparison(
        self,
        snapshot: ViewerSnapshot,
        done: leptos::prelude::UnsyncCallback<
            Result<(Vec<newvolim_protocol::LayerChannelSummary>, ViewerSnapshot), String>,
        >,
    ) {
        let Some(context) = self.requests.context() else {
            return;
        };
        // Views saved with a rotated reference image restore as the same scene with an unrotated
        // reference (every placement composed with its inverse); the caller applies this snapshot.
        let snapshot = snapshot.with_unrotated_reference();
        let token = self.comparison_restore.begin();
        self.comparison_pending.set_value(true);
        let target = dataset_route::<newvolim_api_contracts::endpoints::DisplayComparisonRestore>(
            context.origin(),
            context.dataset(),
        );
        let origin = context.origin().to_owned();
        spawn_local(async move {
            let result = match target {
                Ok(target) => {
                    let first = post_route(&target, &snapshot)
                        .await
                        .map(|layers| (layers, snapshot.clone()))
                        .map_err(|error| error.to_string());
                    match first {
                        // The view pins exact source revisions. A catalog republication bumps
                        // a dataset's publication version even when nothing about its pixels
                        // changed, so a pinned view would lose every peer image. Rebase once
                        // onto the current revisions; the caller reports the change.
                        Err(message) if message.contains("source revision changed") => {
                            match current_revisions(&origin, &snapshot).await {
                                Ok(rebased) => post_route(&target, &rebased)
                                    .await
                                    .map(|layers| (layers, rebased))
                                    .map_err(|error| error.to_string()),
                                Err(error) => Err(format!("{message} (rebasing failed: {error})")),
                            }
                        }
                        other => other,
                    }
                }
                Err(error) => Err(error),
            };
            if self.comparison_restore.accepts(token) {
                self.comparison_pending.set_value(false);
                if context.accepts() {
                    done.run(result);
                }
            }
        });
    }
}

/// `snapshot` with every image instance pinned to its current catalog source revision.
async fn current_revisions(origin: &str, snapshot: &ViewerSnapshot) -> Result<ViewerSnapshot, String> {
    let mut rebased = snapshot.clone();
    for image in &mut rebased.image_instances {
        let target = route_target::<newvolim_api_contracts::endpoints::ResolveDatasetCatalog>(
            origin,
            &DatasetPath { dataset: image.dataset_id.clone() },
            &NoParameters {},
        )?;
        let list: newvolim_protocol::DatasetList = get_route(&target).await.map_err(|error| error.to_string())?;
        let record = list
            .records
            .first()
            .ok_or_else(|| format!("{} is not in the catalog", image.dataset_id))?;
        image.source_revision = record.source_revision();
    }
    Ok(rebased)
}
