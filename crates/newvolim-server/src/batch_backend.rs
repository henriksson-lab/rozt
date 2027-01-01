//! Backend boundary for durable ROZT jobs.
//!
//! The store owns manifests and lifecycle state. A backend owns launch, scheduler/process
//! identity, polling, cancellation, and restart reconciliation. Handles are tagged on disk so a
//! future scheduler backend does not change the browser or manifest contracts.

use std::collections::HashSet;

#[cfg(all(test, target_os = "linux"))]
use newvolim_protocol::JobManifest;
#[cfg(all(test, target_os = "linux"))]
use std::path::{Path, PathBuf};

mod contracts;
pub use contracts::*;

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

mod local;
pub use local::LocalProcessBackend;
mod slurm;
pub use slurm::{SlurmBackend, SlurmBackendConfig};

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::slurm::{parse_sacct_state, SlurmSchedulerState};
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    #[cfg(unix)]
    use std::os::unix::process::CommandExt;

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
    #[cfg(feature = "backend-local")]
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
    #[cfg(feature = "backend-local")]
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

        signal_process_if_same(&handle, ProcessSignal::Stop).unwrap();
        let paused = wait_for_state(pid, |state| state == 'T' || state == 't');
        signal_process_if_same(&handle, ProcessSignal::Continue).unwrap();
        let resumed = wait_for_state(pid, |state| state != 'T' && state != 't');
        // Exercise the exact cancellation order used by LocalProcessBackend.
        signal_process_if_same(&handle, ProcessSignal::Continue).unwrap();
        signal_process_if_same(&handle, ProcessSignal::Terminate).unwrap();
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
    #[cfg(feature = "backend-slurm")]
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
