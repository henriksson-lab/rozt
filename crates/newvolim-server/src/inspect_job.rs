//! Shared implementation for the embedded and companion-process dataset inspection job.

use std::{
    fs,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use blockflow_progress::StreamWriter;
use newvolim_protocol::{InspectDatasetJobPayload, JobManifest};
use serde::Serialize;
use serde_json::json;

pub struct Inspection {
    pub files: u64,
    pub bytes: u64,
}

/// The execution inputs shared by the embedded and companion-process implementations.
///
/// Keeping the resolved manifest, paths, memory ceiling, and cancellation boundary in one typed
/// value prevents an embedded implementation from silently omitting a resource contract that the
/// external runner receives through its environment.
pub struct JobContext<'a> {
    pub job_dir: &'a Path,
    pub progress_path: &'a Path,
    pub manifest: &'a JobManifest,
    pub input_root: &'a Path,
    pub maximum_memory_per_node: u64,
    pub cancelled: &'a dyn Fn() -> bool,
}

pub fn run(
    context: JobContext<'_>,
    payload: InspectDatasetJobPayload,
) -> Result<Inspection, String> {
    if context.maximum_memory_per_node == 0
        || context.maximum_memory_per_node != context.manifest.resources.maximum_memory_per_node
    {
        return Err("job context memory ceiling does not match the immutable manifest".into());
    }
    let started = now_ms();
    let mut progress = StreamWriter::create(
        context.progress_path,
        json!({
            "type":"run_started","schema":blockflow_progress::SCHEMA,
            "version":blockflow_progress::VERSION,"level":"blocks","run":context.manifest.id,
            "t_unix_ms":started,"strategy":context.manifest.backend,"volume":[1,1,1],"tasks":1,
            "resources":context.manifest.resources,"phases":[{"phase":0,"grid":[1,1,1],"blocks":1,
            "ops":[{"slot":0,"name":"inspect dataset"}]}]
        }),
    )
    .map_err(|error| format!("create Blockflow progress stream: {error}"))?;
    progress
        .event(json!({"type":"task_admitted","phase":0,"index":[0,0,0]}), 1)
        .map_err(|error| error.to_string())?;
    let scan = inspect_tree(
        context.input_root,
        payload.include_hidden,
        context.cancelled,
    )?;
    if (context.cancelled)() {
        return Err("cancelled".into());
    }
    progress
        .event(json!({"type":"block_written","phase":0,"index":[0,0,0]}), 2)
        .map_err(|error| error.to_string())?;
    progress
        .write(
            &json!({"type":"run_finished","t_unix_ms":now_ms(),
                "elapsed_ms":now_ms().saturating_sub(started),"outcome":"ok",
                "tasks":1,"done":[1],"events":2,"listener_faults":0}),
            true,
        )
        .map_err(|error| error.to_string())?;
    write_json_atomic(
        &context.job_dir.join("result.json"),
        &json!({"files":scan.files,"bytes":scan.bytes,"provenance":{
            "jobId":context.manifest.id,"definition":context.manifest.definition_id,
            "inputDataset":context.manifest.input_dataset,"profile":context.manifest.resources,
            "maximumMemoryPerNode":context.maximum_memory_per_node}}),
    )?;
    write_json_atomic(
        &context.job_dir.join("launch/terminal.json"),
        &json!({"atMs":now_ms(),"outcome":"succeeded","exitCode":0}),
    )?;
    Ok(scan)
}

fn inspect_tree(
    root: &Path,
    include_hidden: bool,
    cancelled: &(impl Fn() -> bool + ?Sized),
) -> Result<Inspection, String> {
    let mut result = Inspection { files: 0, bytes: 0 };
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        if cancelled() {
            return Err("cancelled".into());
        }
        for entry in fs::read_dir(&directory)
            .map_err(|error| format!("read {}: {error}", directory.display()))?
        {
            if cancelled() {
                return Err("cancelled".into());
            }
            let entry = entry.map_err(|error| format!("read directory entry: {error}"))?;
            if !include_hidden
                && entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.starts_with('.'))
            {
                continue;
            }
            let metadata = entry
                .metadata()
                .map_err(|error| format!("inspect {}: {error}", entry.path().display()))?;
            if metadata.is_dir() {
                pending.push(entry.path());
            } else if metadata.is_file() {
                result.files = result.files.saturating_add(1);
                result.bytes = result.bytes.saturating_add(metadata.len());
            }
        }
    }
    Ok(result)
}

fn write_json_atomic(path: &Path, value: &impl Serialize) -> Result<(), String> {
    let parent = path.parent().ok_or("output path has no parent")?;
    fs::create_dir_all(parent).map_err(|error| format!("create {}: {error}", parent.display()))?;
    let temporary = path.with_extension("tmp");
    let bytes = serde_json::to_vec_pretty(value).map_err(|error| error.to_string())?;
    fs::write(&temporary, bytes)
        .map_err(|error| format!("write {}: {error}", temporary.display()))?;
    fs::rename(&temporary, path).map_err(|error| format!("publish {}: {error}", path.display()))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}
