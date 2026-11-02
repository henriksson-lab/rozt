//! Durable store schema constants and local admission policy.

pub(super) const MANIFEST_SCHEMA_VERSION: u32 = 2;
pub(super) const LAUNCH_DRAFT_LIFETIME_MS: u64 = 24 * 60 * 60 * 1_000;
pub(super) const OUTPUT_OWNER_FILE: &str = ".rozt-job-owner.json";

const MEMORY_ADMISSION_UNIT: u64 = 1024 * 1024;

pub(super) fn memory_permits(bytes: u64) -> Result<u32, String> {
    bytes
        .max(1)
        .div_ceil(MEMORY_ADMISSION_UNIT)
        .try_into()
        .map_err(|_| "local memory admission exceeds the semaphore capacity".into())
}
