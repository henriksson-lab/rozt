//! Backend boundary for durable ROZT jobs.
//!
//! The store owns manifests and lifecycle state. A backend owns launch, scheduler/process
//! identity, polling, cancellation, and restart reconciliation. Handles are tagged on disk so a
//! future scheduler backend does not change the browser or manifest contracts.

use std::{
    collections::HashSet,
    ffi::OsString,
    future::Future,
    io::Read,
    path::{Path, PathBuf},
    pin::Pin,
    process::Stdio,
};

use newvolim_protocol::{JobArtifact, JobArtifactKind, JobManifest};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use tokio::process::Command;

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

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UnavailableComputeBackend {
    pub persisted_id: String,
    /// Old manifests did not persist a backend implementation version. Keeping that absence
    /// explicit prevents recovery from silently treating an unknown backend as the current one.
    pub persisted_version: Option<u32>,
}

#[derive(Clone)]
pub struct ComputeBackendRegistry {
    entries: Vec<(ComputeBackendIdentity, std::sync::Arc<dyn BatchBackend>)>,
    advertised: ComputeBackendIdentity,
}

pub enum ComputeBackendResolution {
    Installed(std::sync::Arc<dyn BatchBackend>),
    Unavailable(UnavailableComputeBackend),
}

#[derive(Clone)]
pub enum JobExecutionBackend {
    Embedded(ComputeBackendIdentity),
    Batch(std::sync::Arc<dyn BatchBackend>),
}

impl JobExecutionBackend {
    pub fn identity(&self) -> ComputeBackendIdentity {
        match self {
            Self::Embedded(identity) => *identity,
            Self::Batch(backend) => backend.identity(),
        }
    }
}

impl ComputeBackendRegistry {
    pub fn new(
        entries: Vec<std::sync::Arc<dyn BatchBackend>>,
        advertised: ComputeBackendId,
    ) -> Result<Self, String> {
        let mut ids = HashSet::new();
        let mut registered = Vec::with_capacity(entries.len());
        for backend in entries {
            let identity = backend.identity();
            if identity.id.as_str().is_empty() || identity.version == 0 {
                return Err("compute backend identity must have a non-empty ID and version".into());
            }
            if !ids.insert(identity.id) {
                return Err(format!(
                    "duplicate compute backend ID/version {}@{}",
                    identity.id.as_str(),
                    identity.version
                ));
            }
            registered.push((identity, backend));
        }
        let advertised = registered
            .iter()
            .find(|(identity, _)| identity.id == advertised)
            .map(|(identity, _)| *identity)
            .ok_or_else(|| {
                format!(
                    "advertised compute backend {} has no dispatch registration",
                    advertised.as_str()
                )
            })?;
        Ok(Self {
            entries: registered,
            advertised,
        })
    }

    pub fn advertised(&self) -> std::sync::Arc<dyn BatchBackend> {
        self.require(self.advertised.id.as_str(), Some(self.advertised.version))
            .expect("advertised backend was validated at registry construction")
    }

    pub fn resolve(
        &self,
        persisted_id: &str,
        persisted_version: Option<u32>,
    ) -> ComputeBackendResolution {
        self.entries
            .iter()
            .find(|(identity, _)| {
                identity.id.as_str() == persisted_id
                    && persisted_version.is_none_or(|version| version == identity.version)
            })
            .map(|(_, backend)| ComputeBackendResolution::Installed(backend.clone()))
            .unwrap_or_else(|| {
                ComputeBackendResolution::Unavailable(UnavailableComputeBackend {
                    persisted_id: persisted_id.to_owned(),
                    persisted_version,
                })
            })
    }

    pub fn resolve_execution(
        &self,
        persisted_id: &str,
        persisted_version: Option<u32>,
    ) -> Result<JobExecutionBackend, String> {
        let id = ComputeBackendId::from_persisted(persisted_id).ok_or_else(|| {
            format!(
                "persisted compute backend {persisted_id}@{} is unavailable on this server",
                persisted_version.map_or_else(|| "unknown".into(), |version| version.to_string())
            )
        })?;
        if id == ComputeBackendId::EMBEDDED_LOCAL {
            let identity = ComputeBackendIdentity::new(id);
            if persisted_version.is_none_or(|version| version == identity.version) {
                return Ok(JobExecutionBackend::Embedded(identity));
            }
            return Err(format!(
                "persisted compute backend {persisted_id}@{} is unavailable on this server",
                persisted_version.map_or_else(|| "unknown".into(), |version| version.to_string())
            ));
        }
        self.require(persisted_id, persisted_version)
            .map(JobExecutionBackend::Batch)
    }

    pub fn require(
        &self,
        persisted_id: &str,
        persisted_version: Option<u32>,
    ) -> Result<std::sync::Arc<dyn BatchBackend>, String> {
        match self.resolve(persisted_id, persisted_version) {
            ComputeBackendResolution::Installed(backend) => Ok(backend),
            ComputeBackendResolution::Unavailable(identity) => Err(format!(
                "persisted compute backend {}@{} is unavailable on this server",
                identity.persisted_id,
                identity
                    .persisted_version
                    .map_or_else(|| "unknown".into(), |version| version.to_string())
            )),
        }
    }

    pub fn for_handle(
        &self,
        handle: &BackendHandle,
    ) -> Result<std::sync::Arc<dyn BatchBackend>, String> {
        self.require(
            handle.backend_id().as_str(),
            Some(ComputeBackendIdentity::VERSION_1),
        )
    }

    #[cfg(test)]
    fn identities(&self) -> impl Iterator<Item = ComputeBackendIdentity> + '_ {
        self.entries.iter().map(|(identity, _)| *identity)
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
    completion: Pin<Box<dyn Future<Output = Result<BackendExit, String>> + Send>>,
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

#[derive(Clone, Debug)]
pub struct SlurmBackendConfig {
    pub runner: PathBuf,
    pub sbatch: PathBuf,
    pub squeue: PathBuf,
    pub sacct: PathBuf,
    pub scancel: PathBuf,
    pub scontrol: PathBuf,
    pub cluster: Option<String>,
    pub partition: Option<String>,
    pub account: Option<String>,
    pub qos: Option<String>,
    pub script_preamble: Option<PathBuf>,
    pub poll_interval_ms: u64,
}

#[derive(Clone)]
pub struct SlurmBackend {
    config: SlurmBackendConfig,
}

impl SlurmBackend {
    pub fn new(config: SlurmBackendConfig) -> Self {
        Self { config }
    }

    fn scheduler_command(&self, executable: &Path) -> std::process::Command {
        let mut command = std::process::Command::new(executable);
        if let Some(cluster) = &self.config.cluster {
            command.arg("--clusters").arg(cluster);
        }
        command
    }

    fn scheduler_state(&self, handle: &SlurmHandle) -> Result<SlurmSchedulerState, String> {
        if let Some(outcome) = terminal_outcome(&handle.job_dir)? {
            return Ok(SlurmSchedulerState::Terminal(outcome));
        }
        let output = self
            .scheduler_command(&self.config.squeue)
            .args(["--noheader", "--jobs", &handle.job_id, "--format", "%T"])
            .output()
            .map_err(|error| format!("run squeue: {error}"))?;
        if !output.status.success() {
            return Err(format!("squeue exited with {}", output.status));
        }
        let queue_state =
            parse_sacct_state(&String::from_utf8_lossy(&output.stdout), &handle.job_id);
        if queue_state != SlurmSchedulerState::Unknown {
            return Ok(queue_state);
        }
        let output = self
            .scheduler_command(&self.config.sacct)
            .args([
                "--noheader",
                "--parsable2",
                "--jobs",
                &handle.job_id,
                "--format",
                "JobIDRaw,State",
            ])
            .output()
            .map_err(|error| format!("run sacct: {error}"))?;
        if !output.status.success() {
            return Err(format!("sacct exited with {}", output.status));
        }
        Ok(parse_sacct_state(
            &String::from_utf8_lossy(&output.stdout),
            &handle.job_id,
        ))
    }

    fn control(&self, handle: &BackendHandle, action: &str) -> Result<(), String> {
        let BackendHandle::Slurm(handle) = handle else {
            return Err("local process handle belongs to another backend".into());
        };
        let status = self
            .scheduler_command(&self.config.scontrol)
            .arg(action)
            .arg(&handle.job_id)
            .status()
            .map_err(|error| format!("run scontrol {action}: {error}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("scontrol {action} exited with {status}"))
        }
    }
}

/// Scheduler observations deliberately distinguish an active allocation from absence in both
/// queues. Absence is not terminal evidence and must surface as unavailable to durable recovery.
#[derive(Clone, Debug, Eq, PartialEq)]
enum SlurmSchedulerState {
    Running(String),
    Terminal(String),
    Unknown,
}

fn normalized_slurm_state(value: &str) -> &str {
    value
        .split('|')
        .next()
        .unwrap_or(value)
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim_end_matches('+')
}

fn classify_slurm_state(value: &str) -> SlurmSchedulerState {
    let state = normalized_slurm_state(value).to_ascii_uppercase();
    if matches!(
        state.as_str(),
        "PENDING"
            | "RUNNING"
            | "CONFIGURING"
            | "COMPLETING"
            | "SUSPENDED"
            | "RESIZING"
            | "REQUEUED"
            | "REQUEUE_FED"
            | "REQUEUE_HOLD"
            | "RESV_DEL_HOLD"
            | "SIGNALING"
            | "STAGE_OUT"
            | "STOPPED"
    ) {
        return SlurmSchedulerState::Running(state);
    }
    if matches!(
        state.as_str(),
        "BOOT_FAIL"
            | "CANCELLED"
            | "COMPLETED"
            | "DEADLINE"
            | "FAILED"
            | "NODE_FAIL"
            | "OUT_OF_MEMORY"
            | "PREEMPTED"
            | "REVOKED"
            | "SPECIAL_EXIT"
            | "TIMEOUT"
    ) {
        return SlurmSchedulerState::Terminal(state);
    }
    SlurmSchedulerState::Unknown
}

fn parse_sacct_state(output: &str, requested_job_id: &str) -> SlurmSchedulerState {
    let mut parent = None;
    let mut running_step = None;
    let mut terminal = None;
    for row in output.lines().map(str::trim).filter(|row| !row.is_empty()) {
        let mut columns = row.split('|');
        let first = columns.next().unwrap_or("");
        let second = columns.next().filter(|state| !state.is_empty());
        let (row_job_id, state_text) = second.map_or((None, first), |state| (Some(first), state));
        let state = classify_slurm_state(state_text);
        if row_job_id == Some(requested_job_id) {
            parent = Some(state);
            continue;
        }
        match state {
            SlurmSchedulerState::Running(_) if running_step.is_none() => running_step = Some(state),
            SlurmSchedulerState::Terminal(_) if terminal.is_none() => terminal = Some(state),
            _ => {}
        }
    }
    parent
        .or(running_step)
        .or(terminal)
        .unwrap_or(SlurmSchedulerState::Unknown)
}

#[cfg(feature = "backend-slurm")]
impl BatchBackend for SlurmBackend {
    fn identity(&self) -> ComputeBackendIdentity {
        ComputeBackendIdentity::new(ComputeBackendId::SLURM)
    }

    fn running_message(&self) -> &'static str {
        "SLURM job is queued or running"
    }

    fn validate(&self, manifest: &JobManifest) -> Result<(), String> {
        if manifest.backend != self.id() || manifest.resources.backend != self.id() {
            return Err("manifest compute profile does not select the SLURM backend".into());
        }
        for (name, path) in [
            ("runner", &self.config.runner),
            ("sbatch", &self.config.sbatch),
            ("squeue", &self.config.squeue),
            ("sacct", &self.config.sacct),
            ("scancel", &self.config.scancel),
            ("scontrol", &self.config.scontrol),
        ] {
            if !path.is_file() {
                return Err(format!(
                    "configured SLURM {name} is missing: {}",
                    path.display()
                ));
            }
        }
        if let Some(path) = &self.config.script_preamble {
            if !path.is_file() {
                return Err(format!(
                    "SLURM script preamble is missing: {}",
                    path.display()
                ));
            }
        }
        if manifest.artifact.as_ref() != Some(&self.artifact()?) {
            return Err("registered SLURM runner changed after the manifest was created".into());
        }
        Ok(())
    }

    fn artifact(&self) -> Result<JobArtifact, String> {
        executable_artifact(&self.config.runner)
    }

    fn submit(&self, launch: BackendLaunch) -> Result<LaunchedJob, String> {
        let manifest: JobManifest = serde_json::from_slice(
            &std::fs::read(&launch.manifest_path)
                .map_err(|error| format!("read {}: {error}", launch.manifest_path.display()))?,
        )
        .map_err(|error| format!("parse {}: {error}", launch.manifest_path.display()))?;
        self.validate(&manifest)?;
        let job_dir = launch
            .manifest_path
            .parent()
            .ok_or("job manifest has no parent directory")?
            .to_owned();
        let script_path = job_dir.join("launch/slurm.sh");
        let mut script = String::from("#!/bin/sh\nset -eu\n");
        if let Some(path) = &self.config.script_preamble {
            script.push_str(
                &std::fs::read_to_string(path)
                    .map_err(|error| format!("read {}: {error}", path.display()))?,
            );
            script.push('\n');
        }
        for (name, value) in [
            (
                OsString::from("ROZT_JOB_MANIFEST"),
                launch.manifest_path.as_os_str().to_owned(),
            ),
            (
                OsString::from("ROZT_INPUT_DATASET_ROOT"),
                launch.input_root.as_os_str().to_owned(),
            ),
            (
                OsString::from("JOBMAN_PROGRESS_FILE"),
                launch.progress_path.as_os_str().to_owned(),
            ),
            (OsString::from("JOBMAN_PROGRESS_LEVEL"), "blocks".into()),
        ]
        .into_iter()
        .chain(launch.environment)
        {
            let name = name
                .to_str()
                .ok_or("SLURM environment variable names must be valid UTF-8")?;
            script.push_str("export ");
            script.push_str(name);
            script.push('=');
            script.push_str(&shell_quote(&value)?);
            script.push('\n');
        }
        let terminal = job_dir.join("launch/terminal.json");
        let terminal_tmp = job_dir.join("launch/terminal.tmp");
        script.push_str(
            "cancelled() { printf '%s\\n' '{\"outcome\":\"cancelled\",\"exitCode\":143}' > ",
        );
        script.push_str(&shell_quote(terminal_tmp.as_os_str())?);
        script.push_str("; mv ");
        script.push_str(&shell_quote(terminal_tmp.as_os_str())?);
        script.push(' ');
        script.push_str(&shell_quote(terminal.as_os_str())?);
        script.push_str("; exit 143; }\ntrap cancelled TERM INT\nset +e\n");
        script.push_str(&shell_quote(self.config.runner.as_os_str())?);
        script.push_str("\nstatus=$?\nset -e\nif [ \"$status\" -ne 0 ]; then printf '%s\\n' \"{\\\"outcome\\\":\\\"failed\\\",\\\"exitCode\\\":$status}\" > ");
        script.push_str(&shell_quote(terminal_tmp.as_os_str())?);
        script.push_str("; mv ");
        script.push_str(&shell_quote(terminal_tmp.as_os_str())?);
        script.push(' ');
        script.push_str(&shell_quote(terminal.as_os_str())?);
        script.push_str("; fi\nexit \"$status\"\n");
        std::fs::write(&script_path, script)
            .map_err(|error| format!("write {}: {error}", script_path.display()))?;

        let memory_mib = manifest
            .resources
            .maximum_memory_per_node
            .div_ceil(1024 * 1024);
        let mut command = self.scheduler_command(&self.config.sbatch);
        command
            .arg("--parsable")
            .arg("--job-name")
            .arg(format!(
                "rozt-{}",
                &manifest.id[..manifest.id.len().min(12)]
            ))
            .arg("--cpus-per-task")
            .arg(manifest.resources.cpus_per_node.to_string())
            .arg("--mem")
            .arg(format!("{memory_mib}M"))
            .arg("--time")
            .arg(slurm_time(manifest.resources.wall_time_seconds))
            .arg("--output")
            .arg(&launch.stdout_path)
            .arg("--error")
            .arg(&launch.stderr_path);
        if manifest.resources.gpus_per_node > 0 {
            let gres = manifest.resources.gpu_kind.as_ref().map_or_else(
                || format!("gpu:{}", manifest.resources.gpus_per_node),
                |kind| format!("gpu:{kind}:{}", manifest.resources.gpus_per_node),
            );
            command.arg("--gres").arg(gres);
        }
        for (flag, value) in [
            ("--partition", self.config.partition.as_ref()),
            ("--account", self.config.account.as_ref()),
            ("--qos", self.config.qos.as_ref()),
        ] {
            if let Some(value) = value {
                command.arg(flag).arg(value);
            }
        }
        command.arg(&script_path);
        let output = command
            .output()
            .map_err(|error| format!("run sbatch: {error}"))?;
        if !output.status.success() {
            return Err(format!(
                "sbatch failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        let submitted = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        let (job_id, reported_cluster) = submitted.split_once(';').unwrap_or((&submitted, ""));
        if job_id.is_empty() || !job_id.chars().all(|ch| ch.is_ascii_digit() || ch == '_') {
            return Err(format!("sbatch returned an invalid job ID: {submitted}"));
        }
        let handle = SlurmHandle {
            job_id: job_id.to_owned(),
            cluster: (!reported_cluster.is_empty())
                .then(|| reported_cluster.to_owned())
                .or_else(|| self.config.cluster.clone()),
            submitted_at_ms: now_ms(),
            job_dir,
            input_root: launch.input_root,
        };
        let completion_backend = self.clone();
        let completion_handle = handle.clone();
        Ok(LaunchedJob {
            handle: BackendHandle::Slurm(handle),
            completion: Box::pin(async move {
                let mut unavailable_attempts = 0_u32;
                loop {
                    match completion_backend.scheduler_state(&completion_handle) {
                        Ok(SlurmSchedulerState::Terminal(state)) => {
                            let normalized = state.to_ascii_uppercase();
                            return Ok(BackendExit {
                                success: normalized == "SUCCEEDED"
                                    || normalized.starts_with("COMPLETED"),
                                description: state,
                            });
                        }
                        Ok(SlurmSchedulerState::Running(_)) => unavailable_attempts = 0,
                        Ok(SlurmSchedulerState::Unknown) => {
                            unavailable_attempts = unavailable_attempts.saturating_add(1);
                            let line = format!(
                                "SLURM status unknown (attempt {unavailable_attempts}): job is absent from squeue and sacct\n"
                            );
                            let _ = std::fs::OpenOptions::new()
                                .create(true)
                                .append(true)
                                .open(completion_handle.job_dir.join("stderr.log"))
                                .and_then(|mut file| {
                                    std::io::Write::write_all(&mut file, line.as_bytes())
                                });
                        }
                        Err(error) => {
                            unavailable_attempts = unavailable_attempts.saturating_add(1);
                            // Scheduler control-plane availability is not terminal evidence about
                            // the compute job.  Keep the durable handle and retry; in particular,
                            // never let a transient `squeue`/`sacct` outage enter output cleanup.
                            let line = format!(
                                "SLURM status temporarily unavailable (attempt {unavailable_attempts}): {error}\n"
                            );
                            let _ = std::fs::OpenOptions::new()
                                .create(true)
                                .append(true)
                                .open(completion_handle.job_dir.join("stderr.log"))
                                .and_then(|mut file| {
                                    std::io::Write::write_all(&mut file, line.as_bytes())
                                });
                        }
                    }
                    let base = completion_backend.config.poll_interval_ms.max(250);
                    let multiplier = 1_u64 << unavailable_attempts.min(5);
                    tokio::time::sleep(std::time::Duration::from_millis(
                        base.saturating_mul(multiplier).min(30_000),
                    ))
                    .await;
                }
            }),
        })
    }

    fn poll(&self, handle: &BackendHandle) -> Result<BackendState, String> {
        let BackendHandle::Slurm(handle) = handle else {
            return Err("local process handle belongs to another backend".into());
        };
        match self.scheduler_state(handle)? {
            SlurmSchedulerState::Running(_) => Ok(BackendState::Running),
            SlurmSchedulerState::Terminal(_) => Ok(BackendState::Exited),
            SlurmSchedulerState::Unknown => Err(
                "SLURM job is absent from both squeue and sacct; terminal state is unknown".into(),
            ),
        }
    }

    fn cancel(&self, handle: &BackendHandle) -> Result<(), String> {
        let BackendHandle::Slurm(handle) = handle else {
            return Err("local process handle belongs to another backend".into());
        };
        let status = self
            .scheduler_command(&self.config.scancel)
            .arg(&handle.job_id)
            .status()
            .map_err(|error| format!("run scancel: {error}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("scancel exited with {status}"))
        }
    }

    fn pause(&self, handle: &BackendHandle) -> Result<(), String> {
        self.control(handle, "suspend")
    }

    fn resume(&self, handle: &BackendHandle) -> Result<(), String> {
        self.control(handle, "resume")
    }
}

fn terminal_outcome(job_dir: &Path) -> Result<Option<String>, String> {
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

fn shell_quote(value: &std::ffi::OsStr) -> Result<String, String> {
    let value = value
        .to_str()
        .ok_or("SLURM paths and environment values must be valid UTF-8")?;
    Ok(format!("'{}'", value.replace('\'', "'\"'\"'")))
}

fn slurm_time(seconds: u64) -> String {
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
    // Version-one job directories stored the local handle without the tagged envelope.
    serde_json::from_slice::<LocalProcessHandle>(&bytes)
        .map(BackendHandle::LocalProcess)
        .map_err(|error| format!("parse {}: {error}", path.display()))
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

fn linux_process_start_ticks(pid: u32) -> Option<u64> {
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

fn process_identity_alive(handle: &LocalProcessHandle) -> bool {
    #[cfg(target_os = "linux")]
    {
        linux_process_start_ticks(handle.pid).is_some_and(|ticks| {
            handle
                .linux_start_ticks
                .is_none_or(|expected| expected == ticks)
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = handle;
        false
    }
}

fn signal_process_if_same(handle: &LocalProcessHandle, signal: i32) -> Result<(), String> {
    if !process_identity_alive(handle) {
        return Ok(());
    }
    #[cfg(unix)]
    {
        // Check the persisted start identity immediately before signalling so a recycled PID
        // cannot terminate an unrelated process.
        // The launcher is a process-group leader and model executables inherit that group, so
        // cancellation cannot orphan a Cellpose/StarDist child after stopping the ROZT wrapper.
        let result = unsafe { libc::kill(-(handle.pid as libc::pid_t), signal) };
        if result != 0 {
            let group_error = std::io::Error::last_os_error();
            // Handles persisted by older ROZT versions may identify a process that was not a
            // group leader. The start-tick identity check above still makes a direct fallback
            // safe for those jobs.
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
    }
    #[cfg(not(unix))]
    {
        let _ = signal;
        return Err("local process cancellation is not implemented on this platform".into());
    }
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn write_executable(path: &Path, body: &str) {
        std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        let mut permissions = std::fs::metadata(path).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(path, permissions).unwrap();
    }

    fn process_state(pid: u32) -> Option<char> {
        std::fs::read_to_string(format!("/proc/{pid}/status"))
            .ok()?
            .lines()
            .find_map(|line| line.strip_prefix("State:"))?
            .trim_start()
            .chars()
            .next()
    }

    fn wait_for_state(pid: u32, wanted: impl Fn(char) -> bool) -> bool {
        for _ in 0..50 {
            if process_state(pid).is_some_and(&wanted) {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        false
    }

    #[test]
    fn compute_registry_rejects_duplicate_ids_and_missing_advertised_dispatch() {
        let first: std::sync::Arc<dyn BatchBackend> =
            std::sync::Arc::new(LocalProcessBackend::new(PathBuf::from("runner-a")));
        let duplicate: std::sync::Arc<dyn BatchBackend> =
            std::sync::Arc::new(LocalProcessBackend::new(PathBuf::from("runner-b")));
        let error = match ComputeBackendRegistry::new(
            vec![first, duplicate],
            ComputeBackendId::LOCAL_PROCESS,
        ) {
            Ok(_) => panic!("duplicate backend IDs were accepted"),
            Err(error) => error,
        };
        assert!(error.contains("duplicate compute backend ID/version"));

        let local: std::sync::Arc<dyn BatchBackend> =
            std::sync::Arc::new(LocalProcessBackend::new(PathBuf::from("runner")));
        let error = match ComputeBackendRegistry::new(vec![local], ComputeBackendId::SLURM) {
            Ok(_) => panic!("advertised backend without dispatch was accepted"),
            Err(error) => error,
        };
        assert!(error.contains("has no dispatch registration"));
    }

    #[test]
    fn compute_registry_preserves_unavailable_persisted_backend_identity() {
        let local: std::sync::Arc<dyn BatchBackend> =
            std::sync::Arc::new(LocalProcessBackend::new(PathBuf::from("runner")));
        let registry =
            ComputeBackendRegistry::new(vec![local], ComputeBackendId::LOCAL_PROCESS).unwrap();
        assert_eq!(registry.identities().count(), 1);
        assert!(matches!(
            registry.resolve("localProcess", None),
            ComputeBackendResolution::Installed(_)
        ));
        match registry.resolve("localProcess", Some(99)) {
            ComputeBackendResolution::Unavailable(identity) => {
                assert_eq!(identity.persisted_id, "localProcess");
                assert_eq!(identity.persisted_version, Some(99));
            }
            ComputeBackendResolution::Installed(_) => {
                panic!("mismatched persisted backend version was guessed")
            }
        }

        assert!(matches!(
            registry.resolve_execution(
                ComputeBackendId::EMBEDDED_LOCAL.as_str(),
                Some(ComputeBackendIdentity::VERSION_1),
            ),
            Ok(JobExecutionBackend::Embedded(identity))
                if identity.id == ComputeBackendId::EMBEDDED_LOCAL
        ));
        match registry.resolve_execution(ComputeBackendId::EMBEDDED_LOCAL.as_str(), Some(99)) {
            Err(error) => assert!(error.contains("unavailable")),
            Ok(_) => panic!("mismatched embedded backend version was guessed"),
        }
    }

    #[test]
    fn local_process_group_can_pause_resume_and_cancel_while_paused() {
        let mut command = std::process::Command::new("sleep");
        command.arg("30").process_group(0);
        let mut child = command.spawn().unwrap();
        let pid = child.id();
        let handle = LocalProcessHandle {
            pid,
            linux_start_ticks: linux_process_start_ticks(pid),
            launched_at_ms: now_ms(),
            executable: PathBuf::from("sleep"),
            input_root: None,
        };

        signal_process_if_same(&handle, libc::SIGSTOP).unwrap();
        let paused = wait_for_state(pid, |state| state == 'T' || state == 't');
        signal_process_if_same(&handle, libc::SIGCONT).unwrap();
        let resumed = wait_for_state(pid, |state| state != 'T' && state != 't');
        // Exercise the exact cancellation order used by LocalProcessBackend.
        signal_process_if_same(&handle, libc::SIGCONT).unwrap();
        signal_process_if_same(&handle, libc::SIGTERM).unwrap();
        let status = child.wait().unwrap();

        assert!(paused, "process did not enter a stopped state");
        assert!(resumed, "process did not leave its stopped state");
        assert!(!status.success(), "cancelled process exited successfully");
    }

    #[test]
    fn sacct_rows_distinguish_active_terminal_and_unknown_scheduler_states() {
        assert_eq!(
            parse_sacct_state("42|RUNNING|\n42.batch|COMPLETED|\n", "42"),
            SlurmSchedulerState::Running("RUNNING".into())
        );
        assert_eq!(
            parse_sacct_state("42|COMPLETED|\n42.batch|RUNNING|\n", "42"),
            SlurmSchedulerState::Terminal("COMPLETED".into())
        );
        assert_eq!(
            parse_sacct_state("42|CANCELLED by 1000|\n", "42"),
            SlurmSchedulerState::Terminal("CANCELLED".into())
        );
        assert_eq!(
            parse_sacct_state("42|MYSTERY|\n", "42"),
            SlurmSchedulerState::Unknown
        );
        assert_eq!(parse_sacct_state("", "42"), SlurmSchedulerState::Unknown);
        for state in ["REQUEUE_HOLD", "RESV_DEL_HOLD", "STOPPED"] {
            assert_eq!(
                parse_sacct_state(&format!("42|{state}|\n"), "42"),
                SlurmSchedulerState::Running(state.into())
            );
        }
        assert_eq!(
            parse_sacct_state("COMPLETED\nRUNNING\n", "42"),
            SlurmSchedulerState::Running("RUNNING".into())
        );
    }

    #[test]
    fn slurm_adapter_submits_tracks_controls_and_reconciles_durable_terminal_state() {
        let root = tempfile::tempdir().unwrap();
        let commands = root.path().join("commands");
        std::fs::create_dir_all(&commands).unwrap();
        let arguments = root.path().join("sbatch.args");
        let controls = root.path().join("controls.log");
        let runner = root.path().join("runner");
        let sbatch = commands.join("sbatch");
        let squeue = commands.join("squeue");
        let sacct = commands.join("sacct");
        let scancel = commands.join("scancel");
        let scontrol = commands.join("scontrol");
        write_executable(&runner, "exit 0");
        write_executable(
            &sbatch,
            &format!(
                "printf '%s' \"$*\" > '{}'; printf '12345;test-cluster\\n'",
                arguments.display()
            ),
        );
        write_executable(&squeue, "printf 'RUNNING\\n'");
        write_executable(&sacct, "printf '12345|COMPLETED|\\n'");
        write_executable(
            &scancel,
            &format!("printf 'cancel %s\\n' \"$*\" >> '{}'", controls.display()),
        );
        write_executable(
            &scontrol,
            &format!("printf 'control %s\\n' \"$*\" >> '{}'", controls.display()),
        );
        let backend = SlurmBackend::new(SlurmBackendConfig {
            runner: runner.clone(),
            sbatch,
            squeue,
            sacct,
            scancel,
            scontrol,
            cluster: None,
            partition: Some("compute".into()),
            account: None,
            qos: None,
            script_preamble: None,
            poll_interval_ms: 250,
        });
        let job_dir = root.path().join("job");
        std::fs::create_dir_all(job_dir.join("launch")).unwrap();
        std::fs::create_dir_all(job_dir.join("progress")).unwrap();
        let manifest_path = job_dir.join("manifest.json");
        let manifest = JobManifest {
            schema_version: 1,
            id: "job-test-slurm".into(),
            definition_id: "dataset.inspect-process".into(),
            definition_version: 1,
            input_dataset: "fixture".into(),
            input_dataset_version: None,
            inputs: Vec::new(),
            submitted_at_ms: 1,
            submitter: "test".into(),
            backend: "slurm".into(),
            backend_version: Some(ComputeBackendIdentity::VERSION_1),
            payload_schema: "rozt.inspect/v1".into(),
            payload_version: 1,
            payload: serde_json::json!({}),
            output: newvolim_protocol::JobOutputTarget::default(),
            resources: newvolim_protocol::JobResources {
                profile_id: "slurm-test".into(),
                backend: "slurm".into(),
                cpus_per_node: 3,
                maximum_memory_per_node: 5 * 1024 * 1024,
                gpus_per_node: 1,
                gpu_kind: Some("a100".into()),
                wall_time_seconds: 3661,
                scratch_bytes: 0,
                local_concurrency: 0,
            },
            artifact: Some(backend.artifact().unwrap()),
            implementation_artifact: None,
            model_artifact: None,
            weights_artifact: None,
            retry_of: None,
        };
        std::fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
        let launched = backend
            .submit(BackendLaunch {
                manifest_path,
                input_root: root.path().join("input.ome.zarr"),
                progress_path: job_dir.join("progress/blockflow.jsonl"),
                stdout_path: job_dir.join("stdout.log"),
                stderr_path: job_dir.join("stderr.log"),
                environment: vec![("ROZT_TYPED_PAYLOAD".into(), "payload.json".into())],
            })
            .unwrap();
        let BackendHandle::Slurm(handle) = &launched.handle else {
            panic!("SLURM submission returned a local handle")
        };
        assert_eq!(handle.job_id, "12345");
        assert_eq!(handle.cluster.as_deref(), Some("test-cluster"));
        let arguments = std::fs::read_to_string(arguments).unwrap();
        for expected in [
            "--cpus-per-task 3",
            "--mem 5M",
            "--time 01:01:01",
            "--gres gpu:a100:1",
            "--partition compute",
        ] {
            assert!(
                arguments.contains(expected),
                "missing {expected}: {arguments}"
            );
        }
        assert_eq!(
            backend.poll(&launched.handle).unwrap(),
            BackendState::Running
        );
        backend.pause(&launched.handle).unwrap();
        backend.resume(&launched.handle).unwrap();
        backend.cancel(&launched.handle).unwrap();
        let controls = std::fs::read_to_string(controls).unwrap();
        assert!(controls.contains("control suspend 12345"));
        assert!(controls.contains("control resume 12345"));
        assert!(controls.contains("cancel 12345"));
        write_executable(&backend.config.squeue, "exit 0");
        write_executable(&backend.config.sacct, "exit 0");
        let unknown = backend.poll(&launched.handle).unwrap_err();
        assert!(unknown.contains("absent from both squeue and sacct"));
        std::fs::write(
            job_dir.join("launch/terminal.json"),
            br#"{"outcome":"succeeded","exitCode":0}"#,
        )
        .unwrap();
        assert_eq!(
            backend.reconcile(&launched.handle).unwrap(),
            BackendState::Exited
        );
    }
}
