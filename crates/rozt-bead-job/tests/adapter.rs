#![cfg(unix)]
use rozt_bead_job::{
    command, executable_artifact, run, Context, Manifest, Payload, Resources, DEFINITION_ID, LABELS,
};
use serde_json::{json, Value};
use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf};

struct Fixture {
    root: tempfile::TempDir,
    source: PathBuf,
    staging: PathBuf,
    executable: PathBuf,
    progress: PathBuf,
    manifest: Manifest,
}

impl Fixture {
    fn new(script: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let staging = root.path().join("stage with spaces.ome.zarr");
        fs::create_dir(&staging).unwrap();
        let source = root.path().join("source image.ome.zarr");
        fs::create_dir(&source).unwrap();
        fs::write(
            staging.join(".rozt-job-owner.json"),
            br#"{"jobId":"test-job"}"#,
        )
        .unwrap();
        let executable = root.path().join("workflow with spaces");
        fs::write(&executable, format!("#!/bin/sh\nset -eu\n{script}\n")).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        let manifest = Manifest {
            schema_version: 1,
            id: "test-job".into(),
            definition_id: DEFINITION_ID.into(),
            definition_version: rozt_bead_job::DEFINITION_VERSION,
            payload_version: 1,
            input_dataset: "sample".into(),
            payload: Payload::default(),
            output: json!({"kind":"separateDataset"}),
            resources: Resources {
                cpus_per_node: 2,
                maximum_memory_per_node: 4_000_000_000,
            },
            implementation_artifact: executable_artifact(&executable).unwrap(),
        };
        let progress = root.path().join("progress/events.jsonl");
        Self {
            root,
            source,
            staging,
            executable,
            progress,
            manifest,
        }
    }

    fn context(&self) -> Context<'_> {
        Context {
            job_directory: self.root.path(),
            source_dataset: &self.source,
            staging_overlay: &self.staging,
            executable: &self.executable,
            progress_file: &self.progress,
        }
    }
}

#[test]
fn validates_payload_and_rejects_paths_and_invalid_numbers() {
    let defaults: Payload = serde_json::from_value(json!({})).unwrap();
    defaults.validate().unwrap();
    assert!(serde_json::from_value::<Payload>(json!({"zarr":"/source"})).is_err());
    for value in [0.0, -1.0, f64::NAN, f64::INFINITY, 100_001.0] {
        assert!(Payload {
            distance_cap_um: value,
            ..defaults.clone()
        }
        .validate()
        .is_err());
    }
    assert!(Payload {
        max_samples: 0,
        ..defaults.clone()
    }
    .validate()
    .is_err());
    assert!(Payload {
        max_surface_nodes: 20_000_001,
        ..defaults
    }
    .validate()
    .is_err());
}

#[test]
fn constructs_arguments_and_resource_environment_without_shell_interpolation() {
    let mut f = Fixture::new("exit 0");
    f.manifest.payload.stained_epithelium = true;
    let c = command(&f.manifest, &f.context()).unwrap();
    let args = c
        .get_args()
        .map(|v| v.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    assert_eq!(args[0], "--zarr");
    assert_eq!(args[1], f.source.display().to_string());
    assert_eq!(args[2], "--output-zarr");
    assert_eq!(args[3], f.staging.display().to_string());
    assert!(args.windows(2).any(|a| a == ["--workers", "2"]));
    assert!(args.contains(&"--stained-epithelium".to_string()));
    let environment = c
        .get_envs()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.unwrap().to_string_lossy().into_owned(),
            )
        })
        .collect::<Vec<_>>();
    assert!(environment.contains(&("BLOCKFLOW_MEMORY_BUDGET_BYTES".into(), "4000000000".into())));
    assert!(environment.contains(&("ROZT_JOB_ID".into(), "test-job".into())));
}

#[test]
fn rejects_wrong_owner_unknown_output_and_changed_executable() {
    let mut f = Fixture::new("exit 0");
    f.manifest.id = "different-job".into();
    assert!(command(&f.manifest, &f.context())
        .unwrap_err()
        .contains("another job"));
    f.manifest.id = "test-job".into();
    f.manifest.output = json!({"kind":"unknown"});
    assert!(command(&f.manifest, &f.context())
        .unwrap_err()
        .contains("separate"));
    f.manifest.output = json!({"kind":"separateDataset"});
    fs::write(&f.executable, "changed").unwrap();
    assert!(command(&f.manifest, &f.context())
        .unwrap_err()
        .contains("immutable"));
}

#[test]
fn failed_or_incomplete_workflow_never_publishes_success() {
    for script in ["exit 7", "exit 0"] {
        let f = Fixture::new(script);
        assert!(run(&f.manifest, &f.context()).is_err());
        assert!(!f.root.path().join("result.json").exists());
    }
}

#[test]
fn launches_child_and_writes_result_and_portable_provenance() {
    let f = Fixture::new(
        r#"
stage=$4
report=$6
test "$BLOCKFLOW_MEMORY_BUDGET_BYTES" = 4000000000
test -n "$JOBMAN_PROGRESS_FILE"
echo '{"type":"fixture-progress"}' >> "$JOBMAN_PROGRESS_FILE"
mkdir -p "$report"
for name in beads.csv distance_summary.csv large_af488_objects.csv height_epi.npy height_mucus.npy qc_xz.png qc_xz_objects.png; do
    echo fixture > "$report/$name"
done
"#,
    );
    for name in LABELS {
        let dir = f.staging.join("labels").join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("zarr.json"), "{}").unwrap();
    }
    for name in ["bjorn-beads", "bjorn-large-af488"] {
        let dir = f.staging.join("tables").join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("zarr.json"), "{}").unwrap();
    }
    let result = run(&f.manifest, &f.context()).unwrap();
    let stored: Value =
        serde_json::from_slice(&fs::read(f.root.path().join("result.json")).unwrap()).unwrap();
    assert_eq!(stored, result);
    assert_eq!(result["reportDirectory"], "bjorn-report");
    assert!(f.staging.join("bjorn-report/job-provenance.json").is_file());
    assert!(fs::read_to_string(&f.progress)
        .unwrap()
        .contains("fixture-progress"));
    assert!(run(&f.manifest, &f.context()).is_err());
}

#[test]
fn in_place_job_writes_to_source_without_an_output_zarr_argument() {
    let mut f = Fixture::new("exit 0");
    f.manifest.output = json!({"kind":"inInputDataset"});
    let command = command(&f.manifest, &f.context()).unwrap();
    let mut args = command.get_args();
    assert_eq!(args.next(), Some(std::ffi::OsStr::new("--zarr")));
    assert_eq!(args.next(), Some(f.source.as_os_str()));
    assert!(!args.any(|arg| arg == "--output-zarr"));
}
