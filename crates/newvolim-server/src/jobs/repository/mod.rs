//! Durable job records, filesystem transactions, projections, and artifact ownership.

pub(crate) mod artifact_identity;
pub(crate) mod artifact_ownership;
pub(crate) mod domain;
pub(crate) mod legacy_result;
pub(crate) mod lifecycle;
pub(crate) mod monitor;
mod operations;
pub(crate) mod output_reservation;
pub(crate) mod owner;
pub(crate) mod persistence;
pub(crate) mod policy;
pub(crate) mod records;
pub(crate) mod upload_lease;
