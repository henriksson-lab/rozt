//! Status of external search jobs (`search-status/1`): registered sources, read endpoints and the decision inbox.

pub(crate) mod routes;
pub(crate) mod store;

pub(crate) use store::SearchStatusStore;
