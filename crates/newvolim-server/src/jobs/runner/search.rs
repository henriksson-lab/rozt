//! Runner side of the external search job: start the configured search executable and wait.

use std::{env, path::PathBuf, process::Command};

use newvolim_search_status::api::SearchJobPayload;
use serde_json::json;

use super::artifact_validation::validate_executable_implementation;
use super::execution_support::write_json_atomic;
use crate::jobs::execution_contract::RunnerContext;

pub(crate) fn execute_external_search(
    context: &RunnerContext<'_>,
    payload: SearchJobPayload,
) -> Result<(), String> {
    payload.validate()?;
    let executable = env::var_os("ROZT_SEARCH_EXECUTABLE")
        .map(PathBuf::from)
        .ok_or("ROZT_SEARCH_EXECUTABLE is not set")?;
    validate_executable_implementation(context.manifest, &executable)?;
    let catalog = context.input_root;
    let status = catalog.join("status");
    let run = payload
        .run
        .clone()
        .unwrap_or_else(|| format!("rozt-{}", context.manifest.id));
    let args = payload.expand_args(
        &catalog.to_string_lossy(),
        &status.to_string_lossy(),
        &run,
        &context.job_dir.to_string_lossy(),
    );
    println!(
        "search: {} {} (catalog {}, run {run})",
        executable.display(),
        args.join(" "),
        catalog.display()
    );
    let started = std::time::Instant::now();
    // stdout and stderr are inherited: they are the job's logs.
    let status_code = Command::new(&executable)
        .args(&args)
        .current_dir(context.job_dir)
        .env("ROZT_SEARCH_CATALOG", catalog)
        .env("ROZT_SEARCH_STATUS_DIR", &status)
        .env("ROZT_SEARCH_RUN_ID", &run)
        .env("ROZT_SEARCH_SOURCE", &payload.source)
        .env("ROZT_JOB_DIR", context.job_dir)
        .status()
        .map_err(|error| format!("start {}: {error}", executable.display()))?;
    let seconds = started.elapsed().as_secs_f64();
    if !status_code.success() {
        return Err(format!(
            "search executable exited with {status_code} after {seconds:.1} s"
        ));
    }
    write_json_atomic(
        &context.job_dir.join("result.json"),
        &json!({"searchRun": run, "source": payload.source, "seconds": seconds}),
    )
}
