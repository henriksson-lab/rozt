use newvolim_protocol::JobManifest;
use std::path::Path;

/// Immutable worker inputs shared by typed job definitions and the runner adapter.
///
/// Keeping this record below both modules prevents job definitions from depending on the runner
/// implementation merely to receive their already-admitted execution context.
pub(crate) struct RunnerContext<'a> {
    pub(crate) job_dir: &'a Path,
    pub(crate) progress_path: &'a Path,
    pub(crate) manifest: &'a JobManifest,
    pub(crate) input_root: &'a Path,
}
