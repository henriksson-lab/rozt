//! Backend-neutral contracts and durable handle representations.

use newvolim_protocol::{JobArtifact, JobArtifactKind, JobManifest};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    future::Future,
    io::Read,
    path::{Path, PathBuf},
    pin::Pin,
};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", content = "handle", rename_all = "camelCase")]
pub enum BackendHandle {
    LocalProcess(LocalProcessHandle),
    Slurm(SlurmHandle),
}

impl BackendHandle {
    pub fn backend_id(&self) -> ComputeBackendId {
        match self {
            Self::LocalProcess(_) => ComputeBackendId::LOCAL_PROCESS,
            Self::Slurm(_) => ComputeBackendId::SLURM,
        }
    }
    pub fn input_root(&self) -> Option<&Path> {
        match self {
            Self::LocalProcess(handle) => handle.input_root.as_deref(),
            Self::Slurm(handle) => Some(&handle.input_root),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ComputeBackendId(&'static str);
impl ComputeBackendId {
    pub const EMBEDDED_LOCAL: Self = Self("embeddedLocal");
    pub const LOCAL_PROCESS: Self = Self("localProcess");
    pub const SLURM: Self = Self("slurm");
    pub const fn as_str(self) -> &'static str {
        self.0
    }
    pub fn from_persisted(value: &str) -> Option<Self> {
        [Self::EMBEDDED_LOCAL, Self::LOCAL_PROCESS, Self::SLURM]
            .into_iter()
            .find(|id| id.as_str() == value)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ComputeBackendIdentity {
    pub id: ComputeBackendId,
    pub version: u32,
}
impl ComputeBackendIdentity {
    pub const VERSION_1: u32 = 1;
    pub const fn new(id: ComputeBackendId) -> Self {
        Self {
            id,
            version: Self::VERSION_1,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LocalProcessHandle {
    pub pid: u32,
    pub linux_start_ticks: Option<u64>,
    pub launched_at_ms: u64,
    pub executable: PathBuf,
    #[serde(default)]
    pub input_root: Option<PathBuf>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SlurmHandle {
    pub job_id: String,
    pub cluster: Option<String>,
    pub submitted_at_ms: u64,
    pub job_dir: PathBuf,
    pub input_root: PathBuf,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BackendState {
    Running,
    Exited,
}

pub struct BackendLaunch {
    pub manifest_path: PathBuf,
    pub input_root: PathBuf,
    pub progress_path: PathBuf,
    pub stdout_path: PathBuf,
    pub stderr_path: PathBuf,
    pub environment: Vec<(OsString, OsString)>,
}
pub struct LaunchedJob {
    pub handle: BackendHandle,
    pub(super) completion: Pin<Box<dyn Future<Output = Result<BackendExit, String>> + Send>>,
}
impl LaunchedJob {
    pub async fn wait(&mut self) -> Result<BackendExit, String> {
        self.completion.as_mut().await
    }
}
pub struct BackendExit {
    pub success: bool,
    pub description: String,
}

pub trait BatchBackend: Send + Sync {
    fn identity(&self) -> ComputeBackendIdentity;
    fn id(&self) -> &'static str {
        self.identity().id.as_str()
    }
    fn validate(&self, manifest: &JobManifest) -> Result<(), String>;
    fn artifact(&self) -> Result<JobArtifact, String>;
    fn submit(&self, launch: BackendLaunch) -> Result<LaunchedJob, String>;
    fn poll(&self, handle: &BackendHandle) -> Result<BackendState, String>;
    fn cancel(&self, handle: &BackendHandle) -> Result<(), String>;
    fn pause(&self, handle: &BackendHandle) -> Result<(), String>;
    fn resume(&self, handle: &BackendHandle) -> Result<(), String>;
    fn uses_local_admission(&self) -> bool {
        false
    }
    fn running_message(&self) -> &'static str;
    fn reconcile(&self, handle: &BackendHandle) -> Result<BackendState, String> {
        self.poll(handle)
    }
}

pub(super) fn terminal_outcome(job_dir: &Path) -> Result<Option<String>, String> {
    let path = job_dir.join("launch/terminal.json");
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("read {}: {error}", path.display())),
    };
    let value: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|error| format!("parse {}: {error}", path.display()))?;
    Ok(value
        .get("outcome")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned))
}

pub fn executable_artifact(path: &Path) -> Result<JobArtifact, String> {
    let mut file = std::fs::File::open(path)
        .map_err(|error| format!("open executable {}: {error}", path.display()))?;
    let mut digest = Sha256::new();
    let mut buffer = [0_u8; 1024 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("hash executable {}: {error}", path.display()))?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok(JobArtifact {
        kind: JobArtifactKind::Executable,
        identity: path.display().to_string(),
        sha256: format!("{:x}", digest.finalize()),
    })
}

pub(super) fn shell_quote(value: &std::ffi::OsStr) -> Result<String, String> {
    let value = value
        .to_str()
        .ok_or("SLURM paths and environment values must be valid UTF-8")?;
    Ok(format!("'{}'", value.replace('\'', "'\"'\"'")))
}
pub(super) fn slurm_time(seconds: u64) -> String {
    let days = seconds / 86_400;
    let remaining = seconds % 86_400;
    let hours = remaining / 3_600;
    let minutes = remaining % 3_600 / 60;
    let seconds = remaining % 60;
    if days > 0 {
        format!("{days}-{hours:02}:{minutes:02}:{seconds:02}")
    } else {
        format!("{hours:02}:{minutes:02}:{seconds:02}")
    }
}

pub fn read_backend_handle(path: &Path) -> Result<BackendHandle, String> {
    let bytes = std::fs::read(path).map_err(|error| format!("read {}: {error}", path.display()))?;
    if let Ok(handle) = serde_json::from_slice(&bytes) {
        return Ok(handle);
    }
    serde_json::from_slice::<LocalProcessHandle>(&bytes)
        .map(BackendHandle::LocalProcess)
        .map_err(|error| format!("parse {}: {error}", path.display()))
}

pub(super) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}
pub(super) fn linux_process_start_ticks(pid: u32) -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let after_command = stat.rsplit_once(") ")?.1;
        after_command.split_whitespace().nth(19)?.parse().ok()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        None
    }
}
/// A request to a local job process tree.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ProcessSignal {
    /// Suspend the process group (unix `SIGSTOP`).
    Stop,
    /// Resume a suspended process group (unix `SIGCONT`).
    Continue,
    /// Ask the process group to terminate (unix `SIGTERM`; Windows terminates the process tree).
    Terminate,
}

pub(super) fn process_identity_alive(handle: &LocalProcessHandle) -> bool {
    #[cfg(target_os = "linux")]
    {
        linux_process_start_ticks(handle.pid).is_some_and(|ticks| {
            handle
                .linux_start_ticks
                .is_none_or(|expected| expected == ticks)
        })
    }
    // Other unix targets have no cheap start-time identity, so a recycled PID cannot be told
    // apart from the launched runner. `kill(pid, 0)` still distinguishes a live process from an
    // exited one, which job supervision needs to observe completion and cancellation.
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        let Ok(pid) = libc::pid_t::try_from(handle.pid) else {
            return false;
        };
        if unsafe { libc::kill(pid, 0) } == 0 {
            return true;
        }
        std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(windows)]
    {
        windows_process::alive(handle.pid)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = handle;
        false
    }
}

pub(super) fn signal_process_if_same(
    handle: &LocalProcessHandle,
    signal: ProcessSignal,
) -> Result<(), String> {
    if !process_identity_alive(handle) {
        return Ok(());
    }
    #[cfg(unix)]
    {
        let signal = match signal {
            ProcessSignal::Stop => libc::SIGSTOP,
            ProcessSignal::Continue => libc::SIGCONT,
            ProcessSignal::Terminate => libc::SIGTERM,
        };
        let result = unsafe { libc::kill(-(handle.pid as libc::pid_t), signal) };
        if result != 0 {
            let group_error = std::io::Error::last_os_error();
            let direct = unsafe { libc::kill(handle.pid as libc::pid_t, signal) };
            if direct != 0 {
                let direct_error = std::io::Error::last_os_error();
                if direct_error.raw_os_error() != Some(libc::ESRCH) {
                    return Err(format!(
                        "signal local job process {} (group: {group_error}): {direct_error}",
                        handle.pid
                    ));
                }
            }
        }
        Ok(())
    }
    #[cfg(windows)]
    {
        match signal {
            // Windows has no process-group stop signal. Suspending threads of a foreign process
            // tree is not reliable, so pause/resume is reported as unavailable instead.
            ProcessSignal::Stop | ProcessSignal::Continue => Err(
                "pausing and resuming local jobs is not available on Windows; cancel the job instead"
                    .into(),
            ),
            ProcessSignal::Terminate => windows_process::terminate_tree(handle.pid),
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = signal;
        Err("local process control is not implemented on this platform".into())
    }
}

#[cfg(windows)]
mod windows_process {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, STILL_ACTIVE},
        System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    };

    pub(super) fn alive(pid: u32) -> bool {
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return false;
        }
        let mut code = 0_u32;
        let queried = unsafe { GetExitCodeProcess(handle, &mut code) } != 0;
        unsafe { CloseHandle(handle) };
        queried && code == STILL_ACTIVE as u32
    }

    /// Terminate the runner and every process it started. The runner is launched without a
    /// console, so there is no Ctrl-Break equivalent of `SIGTERM`; `taskkill /T /F` ends the
    /// whole tree, and the job's two-phase cleanup then reconciles its outputs.
    pub(super) fn terminate_tree(pid: u32) -> Result<(), String> {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let output = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|error| format!("run taskkill for local job process {pid}: {error}"))?;
        if output.status.success() || !alive(pid) {
            Ok(())
        } else {
            Err(format!(
                "terminate local job process {pid}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ))
        }
    }
}
