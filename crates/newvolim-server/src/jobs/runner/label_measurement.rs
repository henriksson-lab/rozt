//! Label-object measurement runner.

use super::execution_support::{now_ms, write_json_atomic};
use newvolim_protocol::{JobManifest, MeasureLabelsJobPayload};
use serde_json::json;
use std::path::Path;

pub(super) fn run_label_measurement(
    job_dir: &Path,
    progress_path: &Path,
    manifest: &JobManifest,
    input_root: &Path,
    payload: MeasureLabelsJobPayload,
) -> Result<(), String> {
    let started = now_ms();
    let mut progress = blockflow_progress::StreamWriter::create(
        progress_path,
        json!({
            "type":"run_started","schema":blockflow_progress::SCHEMA,
            "version":blockflow_progress::VERSION,"level":"blocks","run":manifest.id,
            "t_unix_ms":started,"strategy":"label-measurement-local-process",
            "resources":manifest.resources,"volume":[1,1,1],"tasks":1,
            "phases":[{"phase":0,"grid":[1,1,1],"blocks":1,
                "ops":[{"slot":0,"name":"measure label objects"}]}]
        }),
    )
    .map_err(|error| error.to_string())?;
    progress
        .event(json!({"type":"task_admitted","phase":0,"index":[0,0,0]}), 1)
        .map_err(|error| error.to_string())?;
    let pyramid = blockflow::ome_zarr::OmeVolumePyramid::open(
        input_root,
        payload.channel as usize,
        payload.timepoint as usize,
    )
    .map_err(|error| error.to_string())?;
    let published = blockflow::label_publish::publish_object_table_for_label(
        &pyramid,
        payload.label_name.trim(),
        payload.result_name.trim(),
        &manifest.id,
        payload.replace,
    )
    .map_err(|error| error.to_string())?;
    progress
        .event(json!({"type":"block_written","phase":0,"index":[0,0,0]}), 2)
        .map_err(|error| error.to_string())?;
    progress
        .write(
            &json!({"type":"run_finished","t_unix_ms":now_ms(),
                "elapsed_ms":now_ms().saturating_sub(started),"outcome":"ok","tasks":1,
                "done":[1],"events":2,"listener_faults":0}),
            true,
        )
        .map_err(|error| error.to_string())?;
    write_json_atomic(
        &job_dir.join("result.json"),
        &json!({"table":published.name,"objects":published.objects,"provenance":{
            "jobId":manifest.id,"definition":manifest.definition_id,
            "inputDataset":manifest.input_dataset,"profile":manifest.resources,
            "payload":payload}}),
    )?;
    write_json_atomic(
        &job_dir.join("launch/terminal.json"),
        &json!({"atMs":now_ms(),"outcome":"succeeded","exitCode":0}),
    )?;
    println!("table={}\nobjects={}", published.name, published.objects);
    Ok(())
}
