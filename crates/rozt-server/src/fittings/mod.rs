//! Fittings (`rozt.fitting/1`): members, arrangements and link sets of a fitting / registration attempt, published
//! by external producers and extended by users who save arrangements from the viewer.

pub(crate) mod routes;
pub(crate) mod store;

pub(crate) use store::FittingStore;
