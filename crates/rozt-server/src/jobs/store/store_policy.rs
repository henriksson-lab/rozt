//! Local execution admission policy.

const MEMORY_ADMISSION_UNIT: u64 = 1024 * 1024;

pub(super) fn memory_permits(bytes: u64) -> Result<u32, String> {
    bytes
        .max(1)
        .div_ceil(MEMORY_ADMISSION_UNIT)
        .try_into()
        .map_err(|_| "local memory admission exceeds the semaphore capacity".into())
}
