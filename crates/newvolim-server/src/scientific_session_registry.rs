//! Process-wide scientific session authority.

use std::sync::OnceLock;

use crate::session_store::SessionStore;

static SCIENTIFIC_SESSIONS: OnceLock<SessionStore> = OnceLock::new();

pub(crate) fn install(store: SessionStore) -> Result<(), &'static str> {
    SCIENTIFIC_SESSIONS
        .set(store)
        .map_err(|_| "scientific session store was initialized twice")
}

pub(crate) fn get_or_default() -> &'static SessionStore {
    SCIENTIFIC_SESSIONS.get_or_init(SessionStore::default)
}

#[cfg(test)]
mod ownership_tests {
    #[test]
    fn movie_execution_depends_on_session_authority_not_server_adapters() {
        let movie = include_str!("movie_job.rs");
        let services = include_str!("server_services.rs");
        assert!(movie.contains("scientific_session_registry::get_or_default()"));
        assert!(!movie.contains("server_services"));
        assert!(!movie.contains("crate::published_scientific_"));
        assert!(!services.contains("movie_job"));
    }
}
