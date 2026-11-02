//! Process-scoped render authorities.
//!
//! Keeping these handles behind one owner prevents route modules from inventing parallel caches
//! or view scopes. They are process authorities, not general crate-root utilities.

use std::sync::{Mutex, OnceLock};

pub(crate) static MOVIE_THUMBNAIL_RENDER_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

tokio::task_local! {
    pub(crate) static REQUEST_VIEW_SCOPE: Option<newvolim_protocol::ViewSessionId>;
}

pub(crate) fn current_view_scope() -> Option<newvolim_protocol::ViewSessionId> {
    REQUEST_VIEW_SCOPE.try_with(Clone::clone).ok().flatten()
}
