//! Local-process compute backend.

use super::contracts::{
    executable_artifact, linux_process_start_ticks, now_ms, process_identity_alive,
    signal_process_if_same, BackendExit, BackendHandle, BackendLaunch, BackendState, BatchBackend,
    ComputeBackendId, ComputeBackendIdentity, LaunchedJob, LocalProcessHandle,
};
use newvolim_protocol::{JobArtifact, JobManifest};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::Stdio;
use tokio::process::Command;

pub struct LocalProcessBackend {
    runner: PathBuf,
}

impl LocalProcessBackend {
    pub fn new(runner: PathBuf) -> Self {
        Self { runner }
    }
}

#[cfg(feature = "backend-local")]
impl BatchBackend for LocalProcessBackend {
    fn identity(&self) -> ComputeBackendIdentity {
        ComputeBackendIdentity::new(ComputeBackendId::LOCAL_PROCESS)
    }

    fn uses_local_admission(&self) -> bool {
        true
    }

    fn running_message(&self) -> &'static str {
        "Local process is running"
    }

    fn validate(&self, manifest: &JobManifest) -> Result<(), String> {
        if manifest.backend != self.id() || manifest.resources.backend != self.id() {
            return Err(
                "manifest compute profile does not select the local process backend".into(),
            );
        }
        if !self.runner.is_file() {
            return Err(format!(
                "registered ROZT job runner is missing: {}",
                self.runner.display()
            ));
        }
        if manifest.artifact.as_ref() != Some(&self.artifact()?) {
            return Err("registered local runner changed after the manifest was created".into());
        }
        Ok(())
    }

    fn artifact(&self) -> Result<JobArtifact, String> {
        executable_artifact(&self.runner)
    }

    fn submit(&self, launch: BackendLaunch) -> Result<LaunchedJob, String> {
        let stdout = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&launch.stdout_path)
            .map_err(|error| format!("open {}: {error}", launch.stdout_path.display()))?;
        let stderr = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&launch.stderr_path)
            .map_err(|error| format!("open {}: {error}", launch.stderr_path.display()))?;
        let mut command = Command::new(&self.runner);
        command
            .env_clear()
            .env("ROZT_JOB_MANIFEST", &launch.manifest_path)
            .env("ROZT_INPUT_DATASET_ROOT", &launch.input_root)
            .env("JOBMAN_PROGRESS_FILE", &launch.progress_path)
            .env("JOBMAN_PROGRESS_LEVEL", "blocks")
            .envs(launch.environment)
            .stdin(Stdio::null())
            .stdout(Stdio::from(stdout))
            .stderr(Stdio::from(stderr))
            .kill_on_drop(false);
        #[cfg(unix)]
        command.as_std_mut().process_group(0);
        let mut child = command
            .spawn()
            .map_err(|error| format!("launch {}: {error}", self.runner.display()))?;
        let pid = child
            .id()
            .ok_or("local runner did not expose a process ID")?;
        Ok(LaunchedJob {
            handle: BackendHandle::LocalProcess(LocalProcessHandle {
                pid,
                linux_start_ticks: linux_process_start_ticks(pid),
                launched_at_ms: now_ms(),
                executable: self.runner.clone(),
                input_root: Some(launch.input_root),
            }),
            completion: Box::pin(async move {
                let status = child
                    .wait()
                    .await
                    .map_err(|error| format!("wait for local runner: {error}"))?;
                Ok(BackendExit {
                    success: status.success(),
                    description: status.to_string(),
                })
            }),
        })
    }

    fn poll(&self, handle: &BackendHandle) -> Result<BackendState, String> {
        match handle {
            BackendHandle::LocalProcess(handle) => Ok(if process_identity_alive(handle) {
                BackendState::Running
            } else {
                BackendState::Exited
            }),
            BackendHandle::Slurm(_) => Err("SLURM handle belongs to another backend".into()),
        }
    }

    fn cancel(&self, handle: &BackendHandle) -> Result<(), String> {
        match handle {
            BackendHandle::LocalProcess(handle) => {
                // A stopped process cannot act on SIGTERM until it continues. Continue first so
                // cancellation of a paused job reaches the ordinary two-phase cleanup path.
                signal_process_if_same(handle, libc::SIGCONT)?;
                signal_process_if_same(handle, libc::SIGTERM)
            }
            BackendHandle::Slurm(_) => Err("SLURM handle belongs to another backend".into()),
        }
    }

    fn pause(&self, handle: &BackendHandle) -> Result<(), String> {
        match handle {
            BackendHandle::LocalProcess(handle) => signal_process_if_same(handle, libc::SIGSTOP),
            BackendHandle::Slurm(_) => Err("SLURM handle belongs to another backend".into()),
        }
    }

    fn resume(&self, handle: &BackendHandle) -> Result<(), String> {
        match handle {
            BackendHandle::LocalProcess(handle) => signal_process_if_same(handle, libc::SIGCONT),
            BackendHandle::Slurm(_) => Err("SLURM handle belongs to another backend".into()),
        }
    }
}
