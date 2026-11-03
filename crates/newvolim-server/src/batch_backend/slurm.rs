//! SLURM compute backend.

use super::contracts::{
    executable_artifact, now_ms, shell_quote, slurm_time, terminal_outcome, BackendExit,
    BackendHandle, BackendLaunch, BackendState, BatchBackend, ComputeBackendId,
    ComputeBackendIdentity, LaunchedJob, SlurmHandle,
};
use newvolim_protocol::{JobArtifact, JobManifest};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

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
    pub(super) config: SlurmBackendConfig,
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
pub(super) enum SlurmSchedulerState {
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

pub(super) fn parse_sacct_state(output: &str, requested_job_id: &str) -> SlurmSchedulerState {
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
