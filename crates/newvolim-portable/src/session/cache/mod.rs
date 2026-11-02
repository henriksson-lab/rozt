//! Immutable packed-page cache identity and session cache operations.

mod storage;

pub(in crate::session) use storage::{PackedPageKey, SessionPageCache};
