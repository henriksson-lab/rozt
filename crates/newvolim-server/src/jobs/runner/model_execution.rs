//! External model-executable invocation and provenance validation.

use super::{
    artifact_validation::validate_implementation_artifact,
    execution_support::{now_ms, write_json_atomic},
};
use newvolim_protocol::{CellposeJobPayload, JobManifest, StardistJobPayload};
use serde_json::json;
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

pub(super) enum ModelInvocation {
    Cellpose(CellposeJobPayload),
    Stardist(StardistJobPayload),
}

struct ModelTargetLock(PathBuf);

impl Drop for ModelTargetLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

impl ModelInvocation {
    fn result_name(&self) -> &str {
        match self {
            Self::Cellpose(payload) => &payload.result_name,
            Self::Stardist(payload) => &payload.result_name,
        }
    }
}

pub(super) fn run_model_executable(
    job_dir: &Path,
    _progress_path: &Path,
    manifest: &JobManifest,
    input_root: &Path,
    invocation: ModelInvocation,
) -> Result<(), String> {
    let executable = env::var_os("ROZT_MODEL_EXECUTABLE")
        .map(PathBuf::from)
        .ok_or("ROZT_MODEL_EXECUTABLE is not set")?;
    let model = env::var_os("ROZT_MODEL_PATH")
        .map(PathBuf::from)
        .ok_or("ROZT_MODEL_PATH is not set")?;
    let weights = env::var_os("ROZT_MODEL_WEIGHTS").map(PathBuf::from);
    validate_implementation_artifact(manifest, &executable, &model, weights.as_deref())?;
    let result_name = invocation.result_name().trim().to_owned();
    let labels_root = input_root.join("labels");
    fs::create_dir_all(&labels_root).map_err(|error| error.to_string())?;
    let lock = labels_root.join(format!(".{result_name}.rozt.lock"));
    let mut lock_file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock)
        .map_err(|error| format!("lock model result {result_name}: {error}"))?;
    serde_json::to_writer(&mut lock_file, &json!({"jobId":manifest.id}))
        .map_err(|error| error.to_string())?;
    lock_file.sync_all().map_err(|error| error.to_string())?;
    let _target_lock = ModelTargetLock(lock.clone());
    let metrics_path = job_dir.join("launch/model-runtime.json");

    let mut command = Command::new(&executable);
    command
        .env("ROZT_JOB_METRICS_FILE", &metrics_path)
        .arg("--zarr")
        .arg(input_root)
        .arg("--model")
        .arg(&model)
        .arg("--layer")
        .arg(&result_name)
        .arg("--workers")
        .arg(manifest.resources.cpus_per_node.max(1).to_string());
    match &invocation {
        ModelInvocation::Cellpose(payload) => {
            command
                .arg("--channel")
                .arg(payload.channel.to_string())
                .arg("--halo")
                .arg(payload.halo.to_string())
                .arg("--blocks")
                .arg(join_u32(&payload.blocks))
                .arg("--empty-below")
                .arg(payload.empty_below.to_string())
                .arg("--cellprob-threshold")
                .arg(payload.cellprob_threshold.to_string())
                .arg("--flow-threshold")
                .arg(payload.flow_threshold.to_string())
                .arg("--min-size")
                .arg(payload.minimum_size.to_string())
                .arg("--batch-size")
                .arg(payload.batch_size.to_string());
            if let Some(diameter) = payload.diameter {
                command.arg("--diameter").arg(diameter.to_string());
            }
        }
        ModelInvocation::Stardist(payload) => {
            command
                .arg("--channel")
                .arg(payload.channel.to_string())
                .arg("--halo")
                .arg(payload.halo.to_string())
                .arg("--blocks")
                .arg(join_u32(&payload.blocks))
                .arg("--empty-below")
                .arg(payload.empty_below.to_string())
                .arg("--low")
                .arg(payload.low.to_string())
                .arg("--high")
                .arg(payload.high.to_string());
            if let Some(weights) = &weights {
                command.arg("--weights").arg(weights);
            }
            if let Some(value) = payload.probability_threshold {
                command.arg("--prob-threshold").arg(value.to_string());
            }
            if let Some(value) = payload.nms_threshold {
                command.arg("--nms-threshold").arg(value.to_string());
            }
        }
    }
    let status = command
        .status()
        .map_err(|error| format!("launch model executable {}: {error}", executable.display()))?;
    if !status.success() {
        return Err(format!("model executable exited with {status}"));
    }
    let runtime_metrics = read_model_runtime_metrics(&metrics_path, &manifest.id)?;
    for output in [
        input_root.join("labels").join(&result_name),
        input_root.join("tables").join(&result_name),
    ] {
        if output.is_dir() {
            fs::write(
                output.join(".rozt-job-owner.json"),
                serde_json::to_vec(&json!({"jobId":manifest.id})).map_err(|e| e.to_string())?,
            )
            .map_err(|error| error.to_string())?;
        }
    }
    write_json_atomic(
        &job_dir.join("result.json"),
        &json!({"label":result_name,"table":result_name,"provenance":{
            "jobId":manifest.id,"definition":manifest.definition_id,
            "implementation":manifest.implementation_artifact,"model":manifest.model_artifact,
            "weights":manifest.weights_artifact,"profile":manifest.resources,
            "runtime":runtime_metrics,
            "inputDataset":manifest.input_dataset,"payload":manifest.payload}}),
    )?;
    write_json_atomic(
        &job_dir.join("launch/terminal.json"),
        &json!({"atMs":now_ms(),"outcome":"succeeded","exitCode":0}),
    )?;
    Ok(())
}

fn read_model_runtime_metrics(path: &Path, job_id: &str) -> Result<serde_json::Value, String> {
    let metrics: serde_json::Value = serde_json::from_slice(&fs::read(path).map_err(|error| {
        format!(
            "model executable did not publish runtime metrics {}: {error}",
            path.display()
        )
    })?)
    .map_err(|error| format!("parse model runtime metrics {}: {error}", path.display()))?;
    if metrics.get("schema").and_then(serde_json::Value::as_str) != Some("rozt.model-runtime/v1")
        || metrics.get("jobId").and_then(serde_json::Value::as_str) != Some(job_id)
    {
        return Err("model runtime metrics have the wrong schema or job identity".into());
    }
    Ok(metrics)
}

fn join_u32(values: &[u32]) -> String {
    values
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",")
}
