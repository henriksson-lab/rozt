//! Adapter between ROZT job manifests and Blockflow's bead-layer-distance executable.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::Command,
};

pub const DEFINITION_ID: &str = "analysis.bead-layer-distance";
pub const DEFINITION_VERSION: u32 = 2;
pub const REPORT_DIRECTORY: &str = "bjorn-report";
pub const LABELS: &[&str] = &[
    "bjorn-layers",
    "bjorn-surfaces",
    "bjorn-beads",
    "bjorn-large-af488",
];

/// Deliberately excludes paths, command strings, worker counts and replacement flags.
/// The server resolves paths and allocates resources. The normal batch contract publishes the
/// derived labels and tables into the input image; a separate compact overlay remains supported
/// for explicit export workflows.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Payload {
    pub distance_cap_um: f64,
    pub bead_min_distance_um: f64,
    pub bead_k_mad: f64,
    pub bead_min_response: Option<f64>,
    pub tissue_margin_um: f64,
    pub stained_epithelium: bool,
    pub max_surface_nodes: u64,
    pub max_samples: u64,
}

impl Default for Payload {
    fn default() -> Self {
        Self {
            distance_cap_um: 600.0,
            bead_min_distance_um: 6.0,
            bead_k_mad: 12.0,
            bead_min_response: None,
            tissue_margin_um: 5.0,
            stained_epithelium: false,
            max_surface_nodes: 20_000_000,
            max_samples: 16_000_000,
        }
    }
}

impl Payload {
    pub fn validate(&self) -> Result<(), String> {
        for (name, value, maximum, allow_zero) in [
            ("distanceCapUm", self.distance_cap_um, 100_000.0, false),
            (
                "beadMinDistanceUm",
                self.bead_min_distance_um,
                100_000.0,
                false,
            ),
            ("beadKMad", self.bead_k_mad, 1000.0, false),
            ("tissueMarginUm", self.tissue_margin_um, 100_000.0, true),
        ] {
            if !value.is_finite() || value < 0.0 || (!allow_zero && value == 0.0) || value > maximum
            {
                return Err(format!("invalid {name}"));
            }
        }
        if self
            .bead_min_response
            .is_some_and(|v| !v.is_finite() || v < 0.0)
        {
            return Err("invalid beadMinResponse".into());
        }
        if !(1..=20_000_000).contains(&self.max_surface_nodes)
            || !(1..=16_000_000).contains(&self.max_samples)
        {
            return Err("surface node and sample budgets must be positive and no larger than workflow defaults".into());
        }
        Ok(())
    }
}

pub fn payload_schema() -> Value {
    serde_json::to_value(schemars::schema_for!(Payload)).expect("serializable payload schema")
}

/// Subset of the immutable ROZT manifest. Other standard manifest fields are ignored.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub schema_version: u32,
    pub id: String,
    pub definition_id: String,
    pub definition_version: u32,
    pub payload_version: u32,
    pub input_dataset: String,
    pub payload: Payload,
    pub output: Value,
    pub resources: Resources,
    pub implementation_artifact: Artifact,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Resources {
    pub cpus_per_node: u32,
    pub maximum_memory_per_node: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Artifact {
    pub kind: String,
    pub identity: String,
    pub sha256: String,
}

pub fn executable_artifact(path: &Path) -> Result<Artifact, String> {
    let mut file = fs::File::open(path).map_err(|e| format!("open executable: {e}"))?;
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buffer).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    Ok(Artifact {
        kind: "executable".into(),
        identity: path.display().to_string(),
        sha256: format!("{:x}", hash.finalize()),
    })
}

pub struct Context<'a> {
    pub job_directory: &'a Path,
    /// Immutable image read by the workflow.
    pub source_dataset: &'a Path,
    /// ROZT-owned compact overlay receiving labels, tables and reports.
    pub staging_overlay: &'a Path,
    pub progress_file: &'a Path,
    /// Fixed server configuration, never a path supplied in the payload.
    pub executable: &'a Path,
}

fn validate_context(manifest: &Manifest, context: &Context<'_>) -> Result<(), String> {
    manifest.payload.validate()?;
    if manifest.schema_version != 1
        || manifest.definition_id != DEFINITION_ID
        || manifest.definition_version != DEFINITION_VERSION
        || manifest.payload_version != 1
    {
        return Err("unsupported bead job manifest version or definition".into());
    }
    let output_kind = manifest.output.get("kind").and_then(Value::as_str);
    if !matches!(output_kind, Some("separateDataset" | "inInputDataset")) {
        return Err("bead jobs require an input-dataset or separate-dataset output".into());
    }
    if manifest.resources.cpus_per_node == 0 || manifest.resources.maximum_memory_per_node == 0 {
        return Err("CPU and memory allocations must be positive".into());
    }
    if output_kind == Some("separateDataset") {
        let marker: Value = serde_json::from_slice(
            &fs::read(context.staging_overlay.join(".rozt-job-owner.json"))
                .map_err(|e| format!("read staged output ownership: {e}"))?,
        )
        .map_err(|e| e.to_string())?;
        if marker.get("jobId").and_then(Value::as_str) != Some(manifest.id.as_str()) {
            return Err("staged dataset belongs to another job".into());
        }
    }
    let expected = &manifest.implementation_artifact;
    let actual = executable_artifact(context.executable)?;
    if expected.kind != actual.kind
        || expected.identity != actual.identity
        || expected.sha256 != actual.sha256
    {
        return Err("workflow executable differs from immutable manifest artifact".into());
    }
    Ok(())
}

/// Build a process without changing the launcher's environment. The child inherits ROZT's
/// process group, stdout and stderr, so backend pause/cancel and log capture include it.
pub fn command(manifest: &Manifest, context: &Context<'_>) -> Result<Command, String> {
    validate_context(manifest, context)?;
    let p = &manifest.payload;
    let mut command = Command::new(context.executable);
    command.arg("--zarr").arg(context.source_dataset);
    if manifest.output.get("kind").and_then(Value::as_str) == Some("separateDataset") {
        command.arg("--output-zarr").arg(context.staging_overlay);
    }
    command
        .arg("--out")
        .arg(context.staging_overlay.join(REPORT_DIRECTORY))
        .arg("--workers")
        .arg(manifest.resources.cpus_per_node.to_string())
        .arg("--distance-cap-um")
        .arg(p.distance_cap_um.to_string())
        .arg("--bead-min-distance-um")
        .arg(p.bead_min_distance_um.to_string())
        .arg("--bead-k-mad")
        .arg(p.bead_k_mad.to_string())
        .arg("--tissue-margin-um")
        .arg(p.tissue_margin_um.to_string())
        .arg("--max-surface-nodes")
        .arg(p.max_surface_nodes.to_string())
        .arg("--max-samples")
        .arg(p.max_samples.to_string())
        .env(
            "BLOCKFLOW_MEMORY_BUDGET_BYTES",
            manifest.resources.maximum_memory_per_node.to_string(),
        )
        .env("JOBMAN_PROGRESS_FILE", context.progress_file)
        .env("ROZT_JOB_ID", &manifest.id);
    if let Some(value) = p.bead_min_response {
        command.arg("--bead-min-response").arg(value.to_string());
    }
    if p.stained_epithelium {
        command.arg("--stained-epithelium");
    }
    Ok(command)
}

/// Run the workflow using the output mode specified in the job manifest.
pub fn run(manifest: &Manifest, context: &Context<'_>) -> Result<Value, String> {
    let report = context.staging_overlay.join(REPORT_DIRECTORY);
    let mut child = command(manifest, context)?;
    if report.exists() {
        if manifest.output.get("kind").and_then(Value::as_str) == Some("inInputDataset") {
            fs::remove_dir_all(&report)
                .map_err(|e| format!("replace previous bead report: {e}"))?;
        } else {
            return Err("staged overlay already contains bjorn-report".into());
        }
    }
    fs::create_dir_all(context.job_directory).map_err(|e| e.to_string())?;
    if context.job_directory.join("result.json").exists() {
        return Err("job already has a result; retries require a new job directory".into());
    }
    if let Some(parent) = context.progress_file.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let status = child
        .status()
        .map_err(|e| format!("launch bead workflow: {e}"))?;
    if !status.success() {
        return Err(format!("bead workflow exited with {status}"));
    }
    for name in LABELS.iter().copied().chain(
        manifest
            .payload
            .stained_epithelium
            .then_some("bjorn-epithelium"),
    ) {
        require_file(
            &context
                .staging_overlay
                .join("labels")
                .join(name)
                .join("zarr.json"),
        )?;
    }
    for name in ["bjorn-beads", "bjorn-large-af488"] {
        require_file(
            &context
                .staging_overlay
                .join("tables")
                .join(name)
                .join("zarr.json"),
        )?;
    }
    let reports = [
        "beads.csv",
        "distance_summary.csv",
        "large_af488_objects.csv",
        "height_epi.npy",
        "height_mucus.npy",
        "qc_xz.png",
        "qc_xz_objects.png",
    ];
    for name in reports {
        require_file(&report.join(name))?;
    }
    let result = json!({
        "kind": "beadLayerDistance", "inputDataset": manifest.input_dataset,
        "labels": LABELS, "tables": ["bjorn-beads", "bjorn-large-af488"],
        "stainedEpithelium": manifest.payload.stained_epithelium,
        "reportDirectory": REPORT_DIRECTORY, "reports": reports,
        "provenance": {"jobId": manifest.id, "definition": manifest.definition_id,
            "implementation": manifest.implementation_artifact, "parameters": manifest.payload,
            "resources": manifest.resources}
    });
    write_json_atomic(&report.join("job-provenance.json"), &result)?;
    write_json_atomic(&context.job_directory.join("result.json"), &result)?;
    Ok(result)
}

fn require_file(path: &Path) -> Result<(), String> {
    if path.is_file() {
        Ok(())
    } else {
        Err(format!("workflow did not produce {}", path.display()))
    }
}

fn write_json_atomic(path: &Path, value: &Value) -> Result<(), String> {
    let temporary = PathBuf::from(format!("{}.tmp", path.display()));
    fs::write(
        &temporary,
        serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    fs::rename(&temporary, path).map_err(|e| e.to_string())
}
