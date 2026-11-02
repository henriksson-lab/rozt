//! Pyramid construction runner adapter.

use super::execution_support::{now_ms, write_json_atomic};
use crate::pyramid_job;
use newvolim_protocol::{BuildPyramidJobPayload, JobManifest};
use serde_json::json;
use std::path::Path;

pub(super) fn run_build_pyramid(
    job_dir: &Path,
    progress_path: &Path,
    manifest: &JobManifest,
    input_root: &Path,
    payload: BuildPyramidJobPayload,
) -> Result<(), String> {
    let outcome = pyramid_job::run(
        pyramid_job::RunContext {
            job_dir,
            progress_path,
            manifest,
            input_root,
        },
        &payload,
    )?;
    let image_group = match outcome.image_group.strip_prefix(input_root) {
        Ok(relative) if relative.as_os_str().is_empty() => ".".to_owned(),
        Ok(relative) => relative.display().to_string(),
        Err(_) => outcome.image_group.display().to_string(),
    };
    write_json_atomic(
        &job_dir.join("result.json"),
        &json!({"addedLevels":outcome.added,"levels":outcome.levels,
            "imageGroup":image_group,"layout":outcome.layout,"uncompressedBytes":outcome.bytes,
            "provenance":{"jobId":manifest.id,"definition":manifest.definition_id,
            "inputDataset":manifest.input_dataset,"profile":manifest.resources,
            "payload":payload}}),
    )?;
    write_json_atomic(
        &job_dir.join("launch/terminal.json"),
        &json!({"atMs":now_ms(),"outcome":"succeeded","exitCode":0}),
    )?;
    println!(
        "added_levels={:?}\nlevels={}\nlayout={}",
        outcome.added, outcome.levels, outcome.layout
    );
    Ok(())
}
