use super::persistence::{
    append_jsonl, now_ms, persist_summary, read_json, remove_file_durable, write_json_atomic,
};
use super::policy::MANIFEST_SCHEMA_VERSION;
use rozt_protocol::{
    JobEvent, JobLifecycleEvent, JobLifecycleState, JobManifest, JobProgress, JobStateMachine,
    JobSummary,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{fs, path::Path};

pub(crate) fn mark_summary_lost(
    root: &Path,
    summary: &mut JobSummary,
    message: &str,
) -> Result<(), String> {
    // Recovery evidence can invalidate a previously projected terminal state (for example, a
    // Succeeded projection whose publication record or result is unreadable). The interactive
    // state machine correctly forbids changing terminal states, but recovery must quarantine the
    // individual job instead of aborting recovery of every other job.
    summary.state = if summary.state.terminal() {
        JobLifecycleState::Lost
    } else {
        JobStateMachine::apply(summary.state, JobEvent::Lost).map_err(str::to_owned)?
    };
    summary.finished_at_ms = Some(now_ms());
    summary.error = Some(message.into());
    summary.progress.phase = "lost".into();
    summary.progress.message = message.into();
    commit_projection_transition(root, summary, Some("lost"), Some(message), None)
}

pub(crate) fn quarantine_corrupt_record(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Ok(());
    }
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("record");
    let quarantine = path.with_file_name(format!("{file_name}.corrupt.{}", now_ms()));
    fs::rename(path, &quarantine).map_err(|error| {
        format!(
            "quarantine corrupt record {} as {}: {error}",
            path.display(),
            quarantine.display()
        )
    })
}

pub(crate) fn lost_summary_from_manifest(manifest: &JobManifest, message: String) -> JobSummary {
    JobSummary {
        id: manifest.id.clone(),
        display_name: format!("Corrupt job — {}", manifest.input_dataset),
        definition_id: manifest.definition_id.clone(),
        definition_version: manifest.definition_version,
        input_dataset: manifest.input_dataset.clone(),
        output: manifest.output.clone(),
        backend: manifest.backend.clone(),
        state: JobLifecycleState::Lost,
        submitted_at_ms: manifest.submitted_at_ms,
        started_at_ms: None,
        finished_at_ms: Some(now_ms()),
        last_heartbeat_at_ms: None,
        worker_samples: vec![],
        submitter: manifest.submitter.clone(),
        progress: JobProgress {
            phase: "corrupt".into(),
            completed: 0,
            total: 1,
            message: message.clone(),
        },
        resources: manifest.resources.clone(),
        retry_of: manifest.retry_of.clone(),
        error: Some(message),
        capabilities: JobLifecycleState::Lost.capabilities(false),
    }
}

pub(crate) fn recovery_manifest_from_summary(summary: &JobSummary) -> JobManifest {
    JobManifest {
        schema_version: MANIFEST_SCHEMA_VERSION,
        id: summary.id.clone(),
        definition_id: summary.definition_id.clone(),
        definition_version: summary.definition_version,
        input_dataset: summary.input_dataset.clone(),
        input_dataset_version: None,
        inputs: Vec::new(),
        submitted_at_ms: summary.submitted_at_ms,
        submitter: summary.submitter.clone(),
        backend: summary.backend.clone(),
        backend_version: None,
        payload_schema: "corrupt-recovery".into(),
        payload_version: 0,
        payload: Value::Null,
        output: summary.output.clone(),
        resources: summary.resources.clone(),
        artifact: None,
        implementation_artifact: None,
        model_artifact: None,
        weights_artifact: None,
        retry_of: summary.retry_of.clone(),
    }
}

pub(crate) fn append_lifecycle_transition(
    path: &Path,
    state: JobLifecycleState,
    phase: Option<&str>,
    message: Option<&str>,
    actor: Option<&str>,
) -> Result<(), String> {
    append_jsonl(
        path,
        &JobLifecycleEvent::Transition {
            at_ms: now_ms(),
            state,
            phase: phase.map(str::to_owned),
            message: message.map(str::to_owned),
            actor: actor.map(str::to_owned),
        },
    )
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PendingProjectionCommit {
    summary: JobSummary,
    event: JobLifecycleEvent,
}

fn lifecycle_has_event(path: &Path, expected: &JobLifecycleEvent) -> bool {
    fs::read_to_string(path).is_ok_and(|contents| {
        contents.lines().any(|line| {
            serde_json::from_str::<JobLifecycleEvent>(line).is_ok_and(|event| &event == expected)
        })
    })
}

pub(crate) fn commit_projection_transition(
    root: &Path,
    summary: &JobSummary,
    phase: Option<&str>,
    message: Option<&str>,
    actor: Option<&str>,
) -> Result<(), String> {
    let directory = root.join(&summary.id);
    let pending_path = directory.join("projection-commit.json");
    let pending = PendingProjectionCommit {
        summary: summary.clone(),
        event: JobLifecycleEvent::Transition {
            at_ms: now_ms(),
            state: summary.state,
            phase: phase.map(str::to_owned),
            message: message.map(str::to_owned),
            actor: actor.map(str::to_owned),
        },
    };
    write_json_atomic(&pending_path, &pending)?;
    let lifecycle_path = directory.join("lifecycle.jsonl");
    if !lifecycle_has_event(&lifecycle_path, &pending.event) {
        append_jsonl(&lifecycle_path, &pending.event)?;
    }
    persist_summary(root, summary)?;
    // The summary and lifecycle event are durable at this point. Failure to remove the recovery
    // marker is a post-commit maintenance condition, never a reason for a caller to apply a
    // second (usually failure) transition to an already committed projection.
    if let Err(error) = remove_file_durable(&pending_path) {
        eprintln!(
            "job projection committed but its recovery marker remains at {}: {error}",
            pending_path.display()
        );
    }
    Ok(())
}

pub(crate) fn recover_projection_transition(directory: &Path, root: &Path) -> Result<(), String> {
    let pending_path = directory.join("projection-commit.json");
    if !pending_path.is_file() {
        return Ok(());
    }
    let pending: PendingProjectionCommit = read_json(&pending_path)?;
    let lifecycle_path = directory.join("lifecycle.jsonl");
    if !lifecycle_has_event(&lifecycle_path, &pending.event) {
        append_jsonl(&lifecycle_path, &pending.event)?;
    }
    persist_summary(root, &pending.summary)?;
    remove_file_durable(&pending_path)
        .map_err(|error| format!("finish recovered job projection commit: {error}"))
}
