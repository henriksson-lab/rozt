//! Durable repository schema and ownership constants.

pub(crate) const MANIFEST_SCHEMA_VERSION: u32 = 2;
pub(crate) const LAUNCH_DRAFT_LIFETIME_MS: u64 = 24 * 60 * 60 * 1_000;
pub(crate) const OUTPUT_OWNER_FILE: &str = ".rozt-job-owner.json";
