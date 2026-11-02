//! Immutable packed-page cache identity and session cache operations.

mod session;
mod storage;

pub(in crate::session) use storage::{PackedPageKey, SessionPageCache};
