//! Portable residency-loop capacity and iteration limits.

/// The residency map the demand route builds: 4096 slots, 16 probes.
pub const PAGE_TABLE_CAPACITY: usize = 4_096;
pub const PAGE_TABLE_PROBES: usize = 16;
/// The demand route's bound on feedback iterations per frame.
pub const MAX_ITERATIONS: usize = 24;
