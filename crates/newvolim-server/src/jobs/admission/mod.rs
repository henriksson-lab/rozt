//! Job admission and dataset lease ownership.

pub(crate) mod leases;
mod service;

pub(crate) use service::*;
