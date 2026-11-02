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
