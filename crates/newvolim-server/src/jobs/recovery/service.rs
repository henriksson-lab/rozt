use super::port::RecoveryPort;
use crate::batch_backend::{read_backend_handle, BackendHandle, BackendState};
use crate::jobs::repository::artifact_ownership::{
    cleanup_separate_output, publish_separate_output,
};
use crate::jobs::repository::domain::{
    BackendCancellationIntent, DatasetChangeHook, DatasetPublication, DatasetPublicationPhase,
    DatasetVersionValidator, DurableClearIntent, DurableClearPhase, ResolvedJobInput,
};
use crate::jobs::repository::lifecycle::{
    commit_projection_transition, lost_summary_from_manifest, mark_summary_lost,
    quarantine_corrupt_record, recover_projection_transition, recovery_manifest_from_summary,
};
use crate::jobs::repository::output_reservation::{
    canonical_reservation_record, quarantine_output_reservation, DurableOutputReservation,
    ORPHAN_GRACE_MS as OUTPUT_RESERVATION_ORPHAN_GRACE_MS,
};
use crate::jobs::repository::persistence::{
    append_text, now_ms, read_json, remove_file_durable, sync_directory, validate_store_id,
    write_json_atomic,
};
use crate::jobs::repository::policy::MANIFEST_SCHEMA_VERSION;
use crate::jobs::repository::records::JobMonitor;
use crate::jobs::repository::records::{PersistedJobBatch, StoredJob};
use crate::jobs::repository::upload_lease::{release_upload_lease, try_release_upload_lease};
use newvolim_protocol::{
    DatasetId, JobEvent, JobLifecycleState, JobManifest, JobOutputTarget, JobStateMachine,
    JobSummary,
};
use serde_json::Value;
use std::{
    collections::HashSet,
    fs,
    sync::{atomic::AtomicBool, Arc, Mutex},
};

pub(crate) struct JobRecovery;

#[derive(Clone)]
enum TerminalProjection {
    Succeeded,
    Cancelled,
    Lost(String),
}

impl JobRecovery {
    /// Load durable jobs and only then restart/reconcile work. Callers must install dataset-change
    /// hooks and the input-version validator before invoking this method.
    pub fn recover(
        store: &impl RecoveryPort,
        validator: DatasetVersionValidator,
        dataset_change_hooks: Vec<DatasetChangeHook>,
    ) -> Result<(), String> {
        store.install_recovery_dependencies(validator, dataset_change_hooks)?;
        Self::recover_incomplete_batch_admissions(store)?;
        Self::recover_clear_intents(store)?;
        Self::reap_retired_jobs(store)?;
        let entries = fs::read_dir(store.root())
            .map_err(|error| format!("read job root {}: {error}", store.root().display()))?;
        let mut jobs = store.lock_jobs()?;
        let mut reconcile = Vec::new();
        let mut restart = Vec::new();
        let mut recover_cancelled = Vec::new();
        let mut recover_succeeded = Vec::new();
        let mut recover_publication_finalization = Vec::new();
        for entry in entries.flatten().filter(|entry| {
            entry.path().is_dir()
                && entry.file_name().to_str().is_some_and(|name| {
                    !name.starts_with('.')
                        && !matches!(
                            name,
                            "clear-intents"
                                | "launch-batches"
                                | "launch-drafts"
                                | "model-registry"
                                | "output-reservations"
                        )
                })
        }) {
            let directory = entry.path();
            recover_projection_transition(&directory, &store.root())?;
            let manifest_path = directory.join("manifest.json");
            let status_path = directory.join("status.json");
            let manifest_result = read_json::<JobManifest>(&manifest_path);
            let summary_result = read_json::<JobSummary>(&status_path);
            let (manifest, mut summary) = match (manifest_result, summary_result) {
                (Ok(manifest), Ok(summary)) => (manifest, summary),
                (Ok(manifest), Err(error)) => {
                    quarantine_corrupt_record(&status_path)?;
                    let summary = lost_summary_from_manifest(
                        &manifest,
                        format!("Job status record is corrupt: {error}"),
                    );
                    commit_projection_transition(
                        &store.root(),
                        &summary,
                        Some("corrupt"),
                        summary.error.as_deref(),
                        None,
                    )?;
                    (manifest, summary)
                }
                (Err(error), Ok(mut summary)) => {
                    quarantine_corrupt_record(&manifest_path)?;
                    let message = format!("Job manifest record is corrupt: {error}");
                    summary.state = JobLifecycleState::Lost;
                    summary.finished_at_ms = Some(now_ms());
                    summary.error = Some(message.clone());
                    summary.progress.phase = "corrupt".into();
                    summary.progress.message = message;
                    let manifest = recovery_manifest_from_summary(&summary);
                    write_json_atomic(&manifest_path, &manifest)?;
                    commit_projection_transition(
                        &store.root(),
                        &summary,
                        Some("corrupt"),
                        summary.error.as_deref(),
                        None,
                    )?;
                    (manifest, summary)
                }
                (Err(manifest_error), Err(status_error)) => {
                    let Some(id) = directory.file_name().and_then(|name| name.to_str()) else {
                        continue;
                    };
                    if validate_store_id(id).is_err() {
                        continue;
                    }
                    quarantine_corrupt_record(&manifest_path)?;
                    quarantine_corrupt_record(&status_path)?;
                    let manifest = JobManifest {
                        schema_version: MANIFEST_SCHEMA_VERSION,
                        id: id.to_owned(),
                        definition_id: "corrupt-recovery".into(),
                        definition_version: 0,
                        input_dataset: DatasetId("unavailable".into()),
                        input_dataset_version: None,
                        inputs: Vec::new(),
                        submitted_at_ms: now_ms(),
                        submitter: "recovery".into(),
                        backend: "unknown".into(),
                        backend_version: None,
                        payload_schema: "corrupt-recovery".into(),
                        payload_version: 0,
                        payload: Value::Null,
                        output: JobOutputTarget::default(),
                        resources: store.profile(),
                        artifact: None,
                        implementation_artifact: None,
                        model_artifact: None,
                        weights_artifact: None,
                        retry_of: None,
                    };
                    let summary = lost_summary_from_manifest(
                        &manifest,
                        format!(
                            "Job manifest and status are corrupt: {manifest_error}; {status_error}"
                        ),
                    );
                    write_json_atomic(&manifest_path, &manifest)?;
                    commit_projection_transition(
                        &store.root(),
                        &summary,
                        Some("corrupt"),
                        summary.error.as_deref(),
                        None,
                    )?;
                    (manifest, summary)
                }
            };
            let publication_path = directory.join("publication.json");
            let mut installed_publication = None;
            let publication_recovery = (|| -> Result<(), String> {
                if !publication_path.is_file() {
                    return Ok(());
                }
                let mut publication: DatasetPublication = read_json(&publication_path)?;
                if publication.phase == DatasetPublicationPhase::Prepared {
                    let resolved: ResolvedJobInput =
                        read_json(&directory.join("launch/input.json"))?;
                    let output = resolved.separate_output.as_ref().ok_or_else(|| {
                        "prepared publication has no immutable separate-output plan".to_owned()
                    })?;
                    publish_separate_output(store.output_root_for(output)?, output, &summary.id)?;
                    publication = store.mark_publication_installed(&summary.id, publication)?;
                }
                if publication.phase == DatasetPublicationPhase::Installed {
                    // A crash may occur after installation but before result augmentation. Repair
                    // that idempotently before the lifecycle projection and Ready marker.
                    let resolved: ResolvedJobInput =
                        read_json(&directory.join("launch/input.json"))?;
                    let output = resolved.separate_output.as_ref().ok_or_else(|| {
                        "installed publication has no immutable separate-output plan".to_owned()
                    })?;
                    let result_path = directory.join("result.json");
                    if !output.destination_root.is_dir() || !result_path.is_file() {
                        cleanup_separate_output(
                            store.output_root_for(output)?,
                            output,
                            &summary.id,
                        )?;
                        remove_file_durable(&publication_path).map_err(|error| {
                            format!("retire incomplete installed publication: {error}")
                        })?;
                        return Err("installed publication is incomplete after restart".into());
                    }
                    let mut result: Value = read_json(&result_path)?;
                    let object = result
                        .as_object_mut()
                        .ok_or("job result must be a JSON object")?;
                    object.insert(
                        "outputDataset".into(),
                        Value::String(output.dataset_name.clone()),
                    );
                    object.insert(
                        "outputRootId".into(),
                        Value::String(output.configured_root_id.clone()),
                    );
                    write_json_atomic(&result_path, &result)?;
                    installed_publication = Some(publication);
                }
                Ok(())
            })();
            let publication_recovery_failed = if let Err(error) = publication_recovery {
                let mut message = format!("publication recovery failed: {error}");
                if publication_path.is_file() {
                    if let Err(quarantine) = quarantine_corrupt_record(&publication_path) {
                        message.push_str(&format!("; quarantine failed: {quarantine}"));
                    }
                }
                mark_summary_lost(&store.root(), &mut summary, &message)?;
                true
            } else {
                false
            };
            if !publication_recovery_failed
                && directory.join("publication-finalization.json").is_file()
            {
                if summary.state != JobLifecycleState::Succeeded {
                    summary.finished_at_ms = None;
                    summary.progress.phase = "finalizingPublication".into();
                    summary.progress.message =
                        "Recovered acknowledged publication finalization".into();
                    commit_projection_transition(
                        &store.root(),
                        &summary,
                        Some("finalizingPublication"),
                        Some("Recovered acknowledged publication finalization"),
                        None,
                    )?;
                }
                recover_publication_finalization.push(summary.id.clone());
            } else if !summary.state.terminal() {
                if directory.join("publication.json").is_file() {
                    summary.state =
                        JobStateMachine::apply(summary.state, JobEvent::RecoverPublishing)
                            .map_err(str::to_owned)?;
                    summary.finished_at_ms = None;
                    summary.progress.phase = "publishing".into();
                    summary.progress.message =
                        "Recovered output awaiting catalog publication".into();
                    commit_projection_transition(
                        &store.root(),
                        &summary,
                        Some("publishing"),
                        Some("Recovered output awaiting catalog publication"),
                        None,
                    )?;
                    if let Some(publication) = installed_publication.take() {
                        store.mark_publication_ready(&summary.id, publication)?;
                    }
                } else if summary.state == JobLifecycleState::AwaitingReview {
                    if !directory.join("review/artifacts.json").is_file()
                        || !directory.join("result.json").is_file()
                    {
                        mark_summary_lost(
                            &store.root(),
                            &mut summary,
                            "Prepared review artifacts are unavailable after restart",
                        )?;
                    }
                } else if matches!(
                    summary.state,
                    JobLifecycleState::Cleaning | JobLifecycleState::CleanupFailed
                ) {
                    match read_json::<ResolvedJobInput>(&directory.join("launch/input.json")) {
                        Ok(_) => recover_cancelled.push(summary.id.clone()),
                        Err(error) => mark_summary_lost(
                            &store.root(),
                            &mut summary,
                            &format!("Cleanup input is unavailable after restart: {error}"),
                        )?,
                    }
                } else {
                    let handle = read_backend_handle(&directory.join("launch/backend.json"));
                    let terminal = read_json::<Value>(&directory.join("launch/terminal.json"));
                    if terminal
                        .as_ref()
                        .ok()
                        .and_then(|value| value.get("outcome"))
                        .and_then(Value::as_str)
                        .is_some_and(|outcome| outcome == "succeeded" || outcome == "review")
                        && summary.state != JobLifecycleState::Cancelling
                    {
                        recover_succeeded.push(summary.id.clone());
                    } else if let Ok(handle) = handle {
                        let backend = match store.backend_for_handle(&handle) {
                            Ok(backend) => Some(backend),
                            Err(error) => {
                                // Availability is a property of this server incarnation, not a
                                // terminal fact about the persisted job. Keep its lifecycle and
                                // durable handle intact so installing the backend can reconcile it
                                // on a later restart.
                                let cancellation = summary.state == JobLifecycleState::Cancelling;
                                let phase = if cancellation {
                                    "cancellationUnavailable"
                                } else {
                                    "unavailableBackend"
                                };
                                let message = format!(
                                    "Persisted backend is unavailable; reconciliation deferred: {error}"
                                );
                                summary.progress.phase = phase.into();
                                summary.progress.message = message.clone();
                                summary.error = Some(message.clone());
                                commit_projection_transition(
                                    &store.root(),
                                    &summary,
                                    Some(phase),
                                    Some(&message),
                                    None,
                                )?;
                                None
                            }
                        };
                        if let Some(backend) = backend {
                            match backend.reconcile(&handle) {
                                Ok(BackendState::Running) => {
                                    summary.error = None;
                                    summary.progress.phase = "running".into();
                                    summary.progress.message =
                                        "Reattached to running backend job".into();
                                    commit_projection_transition(
                                        &store.root(),
                                        &summary,
                                        Some("running"),
                                        Some("Reattached to running backend job"),
                                        None,
                                    )?;
                                    reconcile.push((summary.id.clone(), handle));
                                }
                                Ok(BackendState::Exited)
                                    if summary.state == JobLifecycleState::Cancelling =>
                                {
                                    if handle.input_root().is_some()
                                        || directory.join("launch/input.json").is_file()
                                    {
                                        recover_cancelled.push(summary.id.clone());
                                    } else {
                                        mark_summary_lost(
                                            &store.root(),
                                            &mut summary,
                                            "Cancelled backend ended but its output location is unavailable",
                                        )?;
                                    }
                                }
                                Ok(BackendState::Exited) => {
                                    mark_summary_lost(
                                        &store.root(),
                                        &mut summary,
                                        "Backend job ended without durable terminal evidence",
                                    )?;
                                }
                                Err(error) => {
                                    let message = format!(
                                        "Backend status temporarily unavailable; reconciliation will retry: {error}"
                                    );
                                    summary.progress.phase = "backendUnavailable".into();
                                    summary.progress.message = message.clone();
                                    summary.error = Some(message.clone());
                                    commit_projection_transition(
                                        &store.root(),
                                        &summary,
                                        Some("backendUnavailable"),
                                        Some(&message),
                                        None,
                                    )?;
                                    reconcile.push((summary.id.clone(), handle));
                                }
                            }
                        }
                    } else if store.backend_is_embedded(&manifest)
                        && summary.state == JobLifecycleState::Cancelling
                    {
                        match read_json::<ResolvedJobInput>(&directory.join("launch/input.json")) {
                            Ok(_) => recover_cancelled.push(summary.id.clone()),
                            Err(error) => mark_summary_lost(
                                &store.root(),
                                &mut summary,
                                &format!("Cancelled embedded job input is unavailable: {error}"),
                            )?,
                        }
                    } else if !directory.join("launch/intent.json").exists()
                        && summary.state == JobLifecycleState::Cancelling
                    {
                        match read_json::<ResolvedJobInput>(&directory.join("launch/input.json")) {
                            Ok(_) => recover_cancelled.push(summary.id.clone()),
                            Err(error) => mark_summary_lost(
                                &store.root(),
                                &mut summary,
                                &format!("Cancelled queued job input is unavailable: {error}"),
                            )?,
                        }
                    } else if !directory.join("launch/intent.json").exists()
                        && matches!(
                            summary.state,
                            JobLifecycleState::Accepted | JobLifecycleState::Starting
                        )
                    {
                        match read_json::<ResolvedJobInput>(&directory.join("launch/input.json")) {
                            Ok(input) => {
                                summary.state =
                                    JobStateMachine::apply(summary.state, JobEvent::RecoverQueued)
                                        .map_err(str::to_owned)?;
                                summary.started_at_ms = None;
                                summary.progress.phase = "accepted".into();
                                summary.progress.message = "Recovered queued job".into();
                                commit_projection_transition(
                                    &store.root(),
                                    &summary,
                                    Some("accepted"),
                                    Some("Recovered queued job"),
                                    None,
                                )?;
                                restart.push((summary.id.clone(), input));
                            }
                            Err(error) => mark_summary_lost(
                                &store.root(),
                                &mut summary,
                                &format!("Queued job input is unavailable after restart: {error}"),
                            )?,
                        }
                    } else {
                        mark_summary_lost(
                            &store.root(),
                            &mut summary,
                            "Local process handle is missing after restart",
                        )?;
                    }
                }
            }
            let cancelled = matches!(
                summary.state,
                JobLifecycleState::Cancelling
                    | JobLifecycleState::Cleaning
                    | JobLifecycleState::CleanupFailed
            );
            let monitor_definition = manifest.definition_id.clone();
            jobs.insert(
                summary.id.clone(),
                StoredJob {
                    manifest,
                    summary,
                    cancel: Arc::new(AtomicBool::new(cancelled)),
                    monitor: Arc::new(Mutex::new(JobMonitor::new(
                        directory.join("progress/blockflow.jsonl"),
                        &monitor_definition,
                        store.definition_is_registered(&monitor_definition),
                    ))),
                },
            );
        }
        drop(jobs);
        Self::recover_batch_cancellations(store)?;
        // A crash may happen after committing a terminal projection but before releasing its
        // upload lease. Recovery makes that release idempotent before accepting new deletions.
        if let Ok(jobs) = store.lock_jobs() {
            for (id, _job) in jobs.iter().filter(|(_, job)| job.summary.state.terminal()) {
                if let Ok(input) =
                    read_json::<ResolvedJobInput>(&store.root().join(id).join("launch/input.json"))
                {
                    release_upload_lease(&input.input_root, id);
                }
            }
        }
        // Reservations are durable through the resolved launch input. Reconstruct them before
        // restarting any queued or reattached work so a new submission cannot claim the same
        // destination during recovery.
        {
            let jobs = store.lock_jobs()?;
            let active_ids = jobs
                .iter()
                .filter(|(_, job)| !job.summary.state.terminal())
                .map(|(id, _)| id.clone())
                .collect::<HashSet<_>>();
            if let Ok(entries) = fs::read_dir(store.output_reservation_root()) {
                for entry in entries {
                    let entry =
                        entry.map_err(|error| format!("read output reservation entry: {error}"))?;
                    if !entry
                        .file_type()
                        .map_err(|error| format!("inspect output reservation: {error}"))?
                        .is_file()
                    {
                        continue;
                    }
                    if !canonical_reservation_record(&entry.path()) {
                        continue;
                    }
                    // Reservation creation intentionally precedes durable job creation. Another
                    // process recovering during that admission window must not steal the output.
                    // Orphans from a crashed submitter are reclaimed only after a bounded grace.
                    let stale = match read_json::<DurableOutputReservation>(&entry.path()) {
                        Ok(reservation) => {
                            !active_ids.contains(&reservation.job_id)
                                && now_ms().saturating_sub(reservation.created_at_ms)
                                    >= OUTPUT_RESERVATION_ORPHAN_GRACE_MS
                        }
                        Err(error) => {
                            quarantine_output_reservation(
                                store.output_reservation_root(),
                                &entry.path(),
                            )?;
                            eprintln!(
                                "quarantined corrupt output reservation {}: {error}",
                                entry.path().display()
                            );
                            continue;
                        }
                    };
                    if stale {
                        fs::remove_file(entry.path())
                            .map_err(|error| format!("remove stale output reservation: {error}"))?;
                    }
                }
            }
            for (id, _job) in jobs.iter().filter(|(_, job)| !job.summary.state.terminal()) {
                if let Ok(input) =
                    read_json::<ResolvedJobInput>(&store.root().join(id).join("launch/input.json"))
                {
                    if let Some(output) = input.separate_output {
                        store.restore_output_reservation(output.destination_root, id.clone())?;
                    }
                }
            }
        }
        for (id, handle) in reconcile {
            let store = store.clone();
            tokio::spawn(async move { Self::reconcile_backend(&store, id, handle).await });
        }
        for (id, input) in restart {
            store.schedule_job_restart(id, input);
        }
        for id in recover_cancelled {
            if store
                .root()
                .join(&id)
                .join("cleanup/failure.json")
                .is_file()
            {
                let _ = store.resume_failed_cleanup(&id);
            } else {
                let _ = store.complete_cancellation(&id);
            }
        }
        for id in recover_succeeded {
            let _ = store.finish_succeeded_from_result(&id);
        }
        for id in recover_publication_finalization {
            if let Err(error) = store.finalize_acknowledged_publication(&id) {
                let _ = append_text(
                    &store.root().join(&id).join("stderr.log"),
                    &format!("publication finalization recovery failed: {error}\n"),
                );
            }
        }
        store.start_output_reservation_reaper();
        store.notify()?;
        Ok(())
    }

    pub(crate) fn recover_clear_intents(store: &impl RecoveryPort) -> Result<(), String> {
        let intents = store.root().join("clear-intents");
        let Ok(entries) = fs::read_dir(&intents) else {
            return Ok(());
        };
        let retired = store.root().join(".cleared");
        fs::create_dir_all(&retired)
            .map_err(|error| format!("create recovered clear directory: {error}"))?;
        for entry in entries.flatten().filter(|entry| {
            entry.path().is_file()
                && entry.path().extension().and_then(|value| value.to_str()) == Some("json")
        }) {
            let path = entry.path();
            let mut intent: DurableClearIntent = match read_json(&path) {
                Ok(intent) => intent,
                Err(error) => {
                    quarantine_corrupt_record(&path)?;
                    eprintln!(
                        "quarantined corrupt clear intent {}: {error}",
                        path.display()
                    );
                    continue;
                }
            };
            let file_identity_matches =
                path.file_stem().and_then(|name| name.to_str()) == Some(intent.id.as_str());
            if !file_identity_matches
                || validate_store_id(&intent.id).is_err()
                || intent
                    .job_ids
                    .iter()
                    .any(|id| validate_store_id(id).is_err())
            {
                quarantine_corrupt_record(&path)?;
                eprintln!(
                    "quarantined clear intent with invalid identity {}",
                    path.display()
                );
                continue;
            }
            // Prepared means the audit transaction has not been proven.  It must remain
            // visible until the cross-store coordinator either finds matching tombstones or
            // aborts it; retiring here would recreate the original split-brain bug.
            if intent.phase == DurableClearPhase::Prepared {
                continue;
            }
            for id in &intent.job_ids {
                let source = store.root().join(&id);
                let destination = retired.join(&id);
                if source.is_dir() && !destination.exists() {
                    fs::rename(&source, &destination)
                        .map_err(|error| format!("resume retirement of job {id}: {error}"))?;
                }
            }
            sync_directory(&retired)?;
            sync_directory(&store.root())?;
            intent.phase = DurableClearPhase::Retired;
            write_json_atomic(&path, &intent)?;
            let paths = intent
                .job_ids
                .iter()
                .map(|id| retired.join(id))
                .collect::<Vec<_>>();
            for retired_path in &paths {
                if retired_path.is_dir() {
                    fs::remove_dir_all(retired_path).map_err(|error| {
                        format!(
                            "complete recovered purge {}: {error}",
                            retired_path.display()
                        )
                    })?;
                }
            }
            sync_directory(&retired)?;
            intent.phase = DurableClearPhase::Purged;
            write_json_atomic(&path, &intent)?;
            remove_file_durable(&path)
                .map_err(|error| format!("complete recovered clear intent: {error}"))?;
        }
        Ok(())
    }

    fn reap_retired_jobs(store: &impl RecoveryPort) -> Result<(), String> {
        let retired = store.root().join(".cleared");
        let Ok(entries) = fs::read_dir(&retired) else {
            return Ok(());
        };
        for entry in entries {
            let entry = entry.map_err(|error| format!("read retired job: {error}"))?;
            if entry
                .file_type()
                .map_err(|error| format!("inspect retired job: {error}"))?
                .is_dir()
            {
                fs::remove_dir_all(entry.path())
                    .map_err(|error| format!("purge retired job: {error}"))?;
            }
        }
        sync_directory(&retired)
    }

    pub(crate) fn recover_incomplete_batch_admissions(
        store: &impl RecoveryPort,
    ) -> Result<(), String> {
        let directory = store.root().join("launch-batches");
        let Ok(entries) = fs::read_dir(&directory) else {
            return Ok(());
        };
        for entry in entries.flatten().filter(|entry| {
            entry.path().extension().and_then(|value| value.to_str()) == Some("json")
        }) {
            let path = entry.path();
            let persisted = read_json::<PersistedJobBatch>(&path)?;
            if persisted.admission.committed() {
                continue;
            }
            Self::rollback_incomplete_batch_admission(store, &path)?;
        }
        sync_directory(&directory)?;
        sync_directory(&store.root())
    }

    /// The only compensation path for a journaled-but-uncommitted batch. It is safe both during
    /// live admission and startup recovery: predeclared children are deferred, so none can have
    /// executed before the journal reaches `Committed`.
    pub(crate) fn rollback_incomplete_batch_admission(
        store: &impl RecoveryPort,
        path: &std::path::Path,
    ) -> Result<(), String> {
        let _admission_guard = store.lock_batch_admission()?;
        let persisted = read_json::<PersistedJobBatch>(path)?;
        if persisted.admission.committed() {
            return Err("committed batch admission cannot be rolled back".into());
        }
        let child_ids = persisted
            .result
            .jobs
            .iter()
            .map(|child| child.job_id.0.clone())
            .collect::<Vec<_>>();
        let mut failures = Vec::new();
        match store.lock_jobs() {
            Ok(mut jobs) => {
                for id in &child_ids {
                    jobs.remove(id);
                }
            }
            Err(error) => failures.push(format!("remove deferred child projections: {error}")),
        }
        for child_id in &child_ids {
            let child_directory = store.root().join(child_id);
            let input_path = child_directory.join("launch/input.json");
            if input_path.is_file() {
                match read_json::<ResolvedJobInput>(&input_path) {
                    Ok(input) => {
                        if let Err(error) = try_release_upload_lease(&input.input_root, child_id) {
                            failures.push(error);
                            // Keep the child input record so the retained batch journal can retry
                            // the exact lease cleanup after a transient filesystem failure.
                            continue;
                        }
                    }
                    Err(error) => {
                        failures.push(format!(
                            "read deferred child input {} for rollback: {error}",
                            input_path.display()
                        ));
                        continue;
                    }
                }
            }
            if child_directory.is_dir() {
                if let Err(error) = fs::remove_dir_all(&child_directory) {
                    failures.push(format!(
                        "rollback incomplete batch child {}: {error}",
                        child_directory.display()
                    ));
                }
            }
        }
        if let Err(error) = store.release_batch_capacity(&child_ids) {
            failures.push(format!("release batch capacity: {error}"));
        }
        if let Err(error) = store.release_batch_output_reservations(&child_ids) {
            failures.push(format!("release batch output reservations: {error}"));
        }
        if !failures.is_empty() {
            // Retain the journal as the durable retry authority until every compensation succeeds.
            return Err(failures.join("; "));
        }
        remove_file_durable(path)
            .map_err(|error| format!("remove incomplete batch {}: {error}", path.display()))?;
        sync_directory(&store.root().join("launch-batches"))?;
        sync_directory(store.root())?;
        store.notify()?;
        Ok(())
    }

    pub(crate) fn rollback_batch_admission(
        store: &impl RecoveryPort,
        batch_id: &str,
    ) -> Result<(), String> {
        validate_store_id(batch_id)?;
        let path = store
            .root()
            .join("launch-batches")
            .join(format!("{batch_id}.json"));
        Self::rollback_incomplete_batch_admission(store, &path)
    }

    fn recover_batch_cancellations(store: &impl RecoveryPort) -> Result<(), String> {
        let directory = store.root().join("launch-batches");
        let Ok(entries) = fs::read_dir(&directory) else {
            return Ok(());
        };
        let pending = entries
            .flatten()
            .filter(|entry| {
                entry.path().extension().and_then(|value| value.to_str()) == Some("json")
            })
            .filter_map(|entry| read_json::<PersistedJobBatch>(&entry.path()).ok())
            .filter_map(|batch| {
                batch
                    .cancellation
                    .map(|intent| (batch.result.batch_id.0, intent.remaining_job_ids))
            })
            .collect::<Vec<_>>();
        for (batch_id, children) in pending {
            for child_id in children {
                if store
                    .detail(&child_id)
                    .is_ok_and(|detail| !detail.summary.state.terminal())
                {
                    store.cancel(&child_id)?;
                }
                store.record_batch_cancellation_dispatched(&batch_id, &child_id)?;
            }
        }
        Ok(())
    }

    pub(in super::super) async fn reconcile_backend(
        store: &impl RecoveryPort,
        id: String,
        handle: BackendHandle,
    ) {
        let backend = match store.backend_for_handle(&handle) {
            Ok(backend) => backend,
            Err(error) => {
                let _ = Self::finish_lost(store, &id, &error);
                return;
            }
        };
        let cancelling_now = store
            .lock_jobs()
            .ok()
            .and_then(|jobs| jobs.get(&id).map(|job| job.summary.state))
            == Some(JobLifecycleState::Cancelling);
        if cancelling_now {
            Self::supervise_cancellation(store, id, handle).await;
            return;
        }
        let mut unavailable_attempts = 0_u32;
        loop {
            match backend.poll(&handle) {
                Ok(BackendState::Running) => unavailable_attempts = 0,
                Ok(BackendState::Exited) => break,
                Err(error) => {
                    unavailable_attempts = unavailable_attempts.saturating_add(1);
                    let message = format!(
                        "Backend status temporarily unavailable; reconciliation will retry: {error}"
                    );
                    let _ = append_text(
                        &store.root().join(&id).join("stderr.log"),
                        &format!("{message}\n"),
                    );
                    if let Ok(mut jobs) = store.lock_jobs() {
                        if let Some(job) = jobs.get_mut(&id) {
                            let mut next = job.summary.clone();
                            next.progress.phase = "backendUnavailable".into();
                            next.progress.message = message.clone();
                            next.error = Some(message.clone());
                            if commit_projection_transition(
                                &store.root(),
                                &next,
                                Some("backendUnavailable"),
                                Some(&message),
                                None,
                            )
                            .is_ok()
                            {
                                job.summary = next;
                            }
                        }
                    }
                }
            }
            let delay = 750_u64
                .saturating_mul(1_u64 << unavailable_attempts.min(5))
                .min(30_000);
            tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
        }
        let terminal = read_json::<Value>(&store.root().join(&id).join("launch/terminal.json"));
        let cancelling = store
            .lock_jobs()
            .ok()
            .and_then(|jobs| {
                jobs.get(&id).map(|job| {
                    matches!(
                        job.summary.state,
                        JobLifecycleState::Cancelling
                            | JobLifecycleState::Cleaning
                            | JobLifecycleState::CleanupFailed
                    )
                })
            })
            .unwrap_or(false);
        let projection = if !cancelling
            && terminal
                .as_ref()
                .ok()
                .and_then(|value| value.get("outcome"))
                .and_then(Value::as_str)
                .is_some_and(|outcome| outcome == "succeeded" || outcome == "review")
        {
            TerminalProjection::Succeeded
        } else if cancelling {
            TerminalProjection::Cancelled
        } else {
            TerminalProjection::Lost(
                "Reattached local process ended without terminal evidence".into(),
            )
        };
        Self::retry_terminal_projection(store, &id, projection).await;
    }

    /// Drive a durable cancellation intent until the backend has actually exited.  Retrying is
    /// harmless for the supported backends and closes the gap where one failed signal left a job
    /// in `Cancelling` forever.
    pub(crate) async fn supervise_cancellation(
        store: &impl RecoveryPort,
        id: String,
        handle: BackendHandle,
    ) {
        let backend = match store.backend_for_handle(&handle) {
            Ok(backend) => backend,
            Err(error) => {
                let _ = append_text(
                    &store.root().join(&id).join("stderr.log"),
                    &format!("cannot supervise backend cancellation: {error}\n"),
                );
                return;
            }
        };
        let intent_path = store.root().join(&id).join("cleanup/cancel-intent.json");
        let mut intent = read_json::<BackendCancellationIntent>(&intent_path).unwrap_or_default();
        loop {
            let state = store
                .lock_jobs()
                .ok()
                .and_then(|jobs| jobs.get(&id).map(|job| job.summary.state));
            if state != Some(JobLifecycleState::Cancelling) {
                return;
            }
            match backend.poll(&handle) {
                Ok(BackendState::Exited) => {
                    Self::retry_terminal_projection(store, &id, TerminalProjection::Cancelled)
                        .await;
                    return;
                }
                Ok(BackendState::Running) => {
                    intent.attempts = intent.attempts.saturating_add(1);
                    intent.updated_at_ms = now_ms();
                    intent.last_error = backend.cancel(&handle).err();
                    let _ = write_json_atomic(&intent_path, &intent);
                    if let Some(error) = &intent.last_error {
                        let _ = append_text(
                            &store.root().join(&id).join("stderr.log"),
                            &format!(
                                "backend cancellation attempt {} failed: {error}\n",
                                intent.attempts
                            ),
                        );
                    }
                }
                Err(error) => {
                    intent.attempts = intent.attempts.saturating_add(1);
                    intent.updated_at_ms = now_ms();
                    intent.last_error = Some(format!("poll backend during cancellation: {error}"));
                    let _ = write_json_atomic(&intent_path, &intent);
                }
            }
            let shift = intent.attempts.min(4);
            let delay_ms = 250_u64.saturating_mul(1_u64 << shift).min(5_000);
            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
        }
    }

    /// Terminal evidence is durable, therefore projection into the in-memory summary must be
    /// retried live until it succeeds or another actor has already made the job terminal.  A
    /// transient filesystem/lock failure can no longer strand a completed backend indefinitely.
    async fn retry_terminal_projection(
        store: &impl RecoveryPort,
        id: &str,
        projection: TerminalProjection,
    ) {
        let mut attempts = 0_u32;
        loop {
            let already_terminal = store
                .lock_jobs()
                .ok()
                .and_then(|jobs| jobs.get(id).map(|job| job.summary.state.terminal()))
                .unwrap_or(true);
            if already_terminal {
                return;
            }
            let result = match &projection {
                TerminalProjection::Succeeded => store.finish_succeeded_from_result(id),
                TerminalProjection::Cancelled => store.complete_cancellation(id),
                TerminalProjection::Lost(message) => Self::finish_lost(store, id, message),
            };
            match result {
                Ok(()) => return,
                Err(error) => {
                    attempts = attempts.saturating_add(1);
                    let _ = append_text(
                        &store.root().join(id).join("stderr.log"),
                        &format!(
                            "terminal projection attempt {attempts} failed; retrying: {error}\n"
                        ),
                    );
                    let delay_ms = 100_u64.saturating_mul(1_u64 << attempts.min(6)).min(5_000);
                    tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                }
            }
        }
    }

    pub(in super::super) fn finish_lost(
        store: &impl RecoveryPort,
        id: &str,
        message: &str,
    ) -> Result<(), String> {
        let mut jobs = store.lock_jobs()?;
        let job = jobs.get_mut(id).ok_or("job disappeared")?;
        let mut next = job.summary.clone();
        mark_summary_lost(&store.root(), &mut next, message)?;
        job.summary = next;
        drop(jobs);
        store.notify()?;
        Ok(())
    }
}
