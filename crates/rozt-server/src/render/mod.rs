pub(crate) mod admission;
pub(crate) mod allocation_probe;
pub(crate) mod dispatcher;

pub(crate) mod frame;
#[cfg(test)]
mod lease_tests;

pub(crate) mod native;

pub(crate) mod routes;

pub(crate) mod encoding;

pub(crate) mod completion;
pub(crate) mod context;
pub(crate) mod socket_state;
pub(crate) mod source_chunks;
pub(crate) mod telemetry;
pub(crate) mod validation;

#[cfg(test)]
mod ownership_tests;
