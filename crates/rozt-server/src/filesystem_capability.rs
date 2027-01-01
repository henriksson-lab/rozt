//! Retained directory capabilities for browser-selected writable paths.
//!
//! Two implementations share one interface:
//!
//! - [`descriptor`] (Linux, and every target unless `desktop-path-capability` is enabled)
//!   validates and mutates through the same open directory descriptors. This avoids the
//!   `canonicalize -> check -> mutate by pathname` race in which another process swaps a checked
//!   component for a symlink. ROZT's multi-user deployment target is Linux; other targets fail
//!   closed for the operations that need Linux-only descriptor APIs.
//! - [`path_checked`] (macOS and Windows with `desktop-path-capability`, enabled by the
//!   single-user desktop app) checks every component by pathname, rejecting symbolic links and
//!   Windows reparse points, and compares file identities before destructive steps. It is not
//!   race-free against another local process swapping components between check and use, which
//!   is acceptable only where the server is private to the one user who owns the data.

#[cfg(any(target_os = "linux", not(feature = "desktop-path-capability")))]
mod descriptor;
#[cfg(any(target_os = "linux", not(feature = "desktop-path-capability")))]
pub(crate) use descriptor::RetainedDirectory;

#[cfg(any(
    all(not(target_os = "linux"), feature = "desktop-path-capability"),
    all(test, target_os = "linux")
))]
#[cfg_attr(target_os = "linux", allow(dead_code))]
mod path_checked;
#[cfg(all(not(target_os = "linux"), feature = "desktop-path-capability"))]
pub(crate) use path_checked::RetainedDirectory;
