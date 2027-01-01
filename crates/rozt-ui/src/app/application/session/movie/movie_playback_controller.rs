//! Revisioned movie-preview playback independent of workspace coordination.
//! Part of the movie feature boundary.

use super::requests::WorkspaceRequestController;
use super::resources::RenderContextAuthority;
use crate::app::services::presentation_store::PresentationCommand;
use leptos::prelude::{Callable, Callback, GetUntracked};
use leptos::task::spawn_local;

#[derive(Clone, Copy)]
pub(in crate::app) struct MoviePlaybackController {
    contexts: RenderContextAuthority,
    requests: WorkspaceRequestController,
}

impl MoviePlaybackController {
    pub(in crate::app) fn new(
        contexts: RenderContextAuthority,
        requests: WorkspaceRequestController,
    ) -> Self {
        Self { contexts, requests }
    }

    pub(in crate::app) fn preview(self, seek: Callback<f64>) {
        let Some(context) = self.requests.context() else {
            return;
        };
        let presentation = self.contexts.capture().presentation();
        let Some(project) = presentation.movie().get_untracked() else {
            return;
        };
        presentation.apply(PresentationCommand::PreviewInvalidated);
        let generation = presentation.preview_generation();
        presentation.apply(PresentationCommand::MoviePlaybackChanged(true));
        let start = js_sys::Date::now();
        spawn_local(async move {
            loop {
                if presentation.preview_generation() != generation || !context.accepts() {
                    break;
                }
                let seconds = (js_sys::Date::now() - start) / 1000.0;
                if seconds >= project.duration_seconds {
                    seek.run(project.duration_seconds);
                    break;
                }
                seek.run(seconds);
                gloo_timers::future::TimeoutFuture::new(33).await;
            }
            if presentation.preview_generation() == generation {
                presentation.apply(PresentationCommand::MoviePlaybackChanged(false));
            }
        });
    }

    pub(in crate::app) fn stop(self) {
        let presentation = self.contexts.capture().presentation();
        presentation.apply(PresentationCommand::PreviewInvalidated);
        presentation.apply(PresentationCommand::MoviePlaybackChanged(false));
    }
}
