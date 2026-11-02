//! Process-scoped render authorities.
//!
//! Keeping these handles behind one owner prevents route modules from inventing parallel caches
//! or view scopes. They are process authorities, not general crate-root utilities.

use std::sync::{Mutex, OnceLock};

use crate::session_store::SessionStore;

pub(crate) static MOVIE_THUMBNAIL_RENDER_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
pub(crate) static SCIENTIFIC_SESSION_STORE: OnceLock<SessionStore> = OnceLock::new();

tokio::task_local! {
    pub(crate) static REQUEST_VIEW_SCOPE: Option<newvolim_protocol::ViewSessionId>;
}
