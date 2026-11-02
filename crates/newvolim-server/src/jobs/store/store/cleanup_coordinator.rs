use super::cleanup_port::CleanupPort;
use super::{
    JobCleanupStatus, JobDetail, JobEvent, JobLifecycleState, JobProgress, JobStateMachine,
    JobSubmission, JobSummary, OpenOptions, Ordering, PathBuf, PinnedDatasetInput,
    SAM_REVIEW_SCHEMA_VERSION, SamJobReview, SamWholeImageJobPayload, Uuid, Value,
    add_job_scratch_artifacts, append_lifecycle_transition, cleanup_model_segmentation_attempt,
    cleanup_model_training_attempt, cleanup_sam_label_attempt, cleanup_sam_object_table_attempt,
    cleanup_separate_output, commit_projection_transition, fs, marker_owned_by_job,
    publish_sam_review, publish_separate_output, read_backend_handle, rebase_sam_review,
};
use crate::jobs::store::definition_model::{JobPreviewPolicy, JobRetryPolicy};
use crate::jobs::store::legacy_result::decode_legacy_result;
use crate::jobs::store::model::lifecycle_state_name;
use crate::jobs::store::model::{
    BackendCancellationIntent, DurableClearIntent, DurableClearPhase, FailureCleanupIntent,
    OwnedArtifact, OwnedArtifactInventory, ResolvedJobInput,
};
use crate::jobs::store::persistence::{
    append_text, now_ms, read_json, remove_file_durable, sync_directory, validate_store_id,
    write_json_atomic,
};
use crate::jobs::store::store_policy::OUTPUT_OWNER_FILE;
use crate::jobs::store::upload_lease::release_upload_lease;
use crate::jobs::store::DEFINITION_REGISTRY;
use fs2::FileExt;
use newvolim_protocol::DatasetVersion;

pub(super) struct JobCleanup;

impl JobCleanup {
    pub(in super::super) fn cancel(
        store: &impl CleanupPort,
        id: &str,
    ) -> Result<JobSummary, String> {
        let (summary, prepared_review) = store.commit_summary_change(
            id,
            Some("cancelling"),
            Some("Cancellation requested"),
            None,
            |_, next| {
                if matches!(
                    next.state,
                    JobLifecycleState::Cancelling | JobLifecycleState::Cleaning
                ) {
                    return Ok((next.clone(), false));
                }
                if next.state == JobLifecycleState::Cancelled {
                    return Ok((next.clone(), false));
                }
                if next.state == JobLifecycleState::CleanupFailed {
                    return Err("cleanup failed; use Retry cleanup".into());
                }
                if next.state.terminal() {
                    return Err(format!(
                        "job is already {}; cancellation cannot replace its terminal outcome",
                        lifecycle_state_name(next.state)
                    ));
                }
                let prepared_review = next.state == JobLifecycleState::AwaitingReview;
                next.state = JobStateMachine::apply(next.state, JobEvent::CancelRequested)
                    .map_err(str::to_owned)?;
                next.progress.phase = "cancelling".into();
                next.progress.message = "Cancellation requested".into();
                Ok((next.clone(), prepared_review))
            },
        )?;
        if let Some(job) = store.lock_jobs()?.get(id) {
            job.cancel.store(true, Ordering::Release);
        }
        if !prepared_review {
            let handle_path = store.root().join(id).join("launch/backend.json");
            if let Ok(handle) = read_backend_handle(&handle_path) {
                let first_error = store
                    .backend_for_handle(&handle)
                    .and_then(|backend| backend.cancel(&handle))
                    .err();
                if let Some(error) = &first_error {
                    // Cancellation intent is already durable. Keep it authoritative and let the
                    // runner/recovery path retry or clean up when the backend exits.
                    append_text(
                        &store.root().join(id).join("stderr.log"),
                        &format!("backend cancellation will be retried: {error}\n"),
                    )?;
                }
                write_json_atomic(
                    &store.root().join(id).join("cleanup/cancel-intent.json"),
                    &BackendCancellationIntent {
                        attempts: 1,
                        last_error: first_error,
                        updated_at_ms: now_ms(),
                    },
                )?;
                store.schedule_cancellation(id.to_owned(), handle);
            }
        }
        if prepared_review {
            Self::complete_cancellation(store, id)?;
            store
                .lock_jobs()?
                .get(id)
                .map(|job| job.summary.clone())
                .ok_or_else(|| "job disappeared".into())
        } else {
            Ok(summary)
        }
    }

    pub fn pause(store: &impl CleanupPort, id: &str) -> Result<JobSummary, String> {
        {
            let jobs = store.lock_jobs()?;
            let job = jobs
                .get(id)
                .ok_or_else(|| "job does not exist".to_owned())?;
            if job.summary.state != JobLifecycleState::Running {
                return Err("only a running job can be paused".into());
            }
            if !store.backend_supports_pause(&job.manifest)? {
                return Err("this job definition does not support pause".into());
            }
        }
        let handle = read_backend_handle(&store.root().join(id).join("launch/backend.json"))?;
        store.backend_for_handle(&handle)?.pause(&handle)?;
        let summary = store.commit_summary_change(
            id,
            Some("paused"),
            Some("Execution paused"),
            None,
            |_, next| {
                if next.state != JobLifecycleState::Running {
                    let _ = store.backend_for_handle(&handle)?.resume(&handle);
                    return Err("job state changed while it was being paused".into());
                }
                next.state =
                    JobStateMachine::apply(next.state, JobEvent::Pause).map_err(str::to_owned)?;
                next.progress.phase = "paused".into();
                next.progress.message =
                    "Execution paused; reserved memory and devices are retained".into();
                Ok(next.clone())
            },
        )?;
        Ok(summary)
    }

    pub fn resume(store: &impl CleanupPort, id: &str) -> Result<JobSummary, String> {
        {
            let jobs = store.lock_jobs()?;
            let job = jobs
                .get(id)
                .ok_or_else(|| "job does not exist".to_owned())?;
            if job.summary.state != JobLifecycleState::Paused {
                return Err("only a paused job can be resumed".into());
            }
        }
        let handle = read_backend_handle(&store.root().join(id).join("launch/backend.json"))?;
        let backend = store.backend_for_handle(&handle)?;
        backend.resume(&handle)?;
        let summary = store.commit_summary_change(
            id,
            Some("running"),
            Some("Execution resumed"),
            None,
            |_, next| {
            if next.state != JobLifecycleState::Paused {
                backend.pause(&handle).map_err(|compensation| {
                    format!(
                        "job state changed while it was being resumed; failed to restore the backend pause: {compensation}"
                    )
                })?;
                return Err("job state changed while it was being resumed".into());
            }
            next.state = JobStateMachine::apply(next.state, JobEvent::Resume)
                .map_err(str::to_owned)?;
            next.progress.phase = "running".into();
            next.progress.message = "Execution resumed".into();
            Ok(next.clone())
        })?;
        Ok(summary)
    }

    pub fn approve_review(store: &impl CleanupPort, id: &str) -> Result<JobSummary, String> {
        let directory = store.root().join(id);
        let resolved: ResolvedJobInput = read_json(&directory.join("launch/input.json"))?;
        let mut review: SamJobReview = read_json(&directory.join("review/artifacts.json"))?;
        let result_path = directory.join("result.json");
        let mut result: Value = read_json(&result_path)?;
        let working_root = if let Some(output) = &resolved.separate_output {
            if output.staging_root.is_dir() {
                output.staging_root.clone()
            } else if output.destination_root.is_dir() {
                review =
                    rebase_sam_review(&review, &output.staging_root, &output.destination_root)?;
                output.destination_root.clone()
            } else {
                output.staging_root.clone()
            }
        } else {
            resolved.input_root.clone()
        };
        let mut jobs = store.lock_jobs()?;
        let job = jobs
            .get_mut(id)
            .ok_or_else(|| "job does not exist".to_owned())?;
        if job.summary.state != JobLifecycleState::AwaitingReview {
            return Err("only a result awaiting review can be approved".into());
        }
        publish_sam_review(&review, &working_root, id)?;
        if let Some(output) = &resolved.separate_output {
            let prepared = store.persist_publication_intent(id, output)?;
            publish_separate_output(store.output_root_for(output)?, output, id)?;
            store.mark_publication_installed(id, prepared)?;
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
        }
        let object = result
            .as_object_mut()
            .ok_or("job result must be a JSON object")?;
        object.insert("reviewRequired".into(), Value::Bool(false));
        object.insert("reviewedAtMs".into(), Value::from(now_ms()));
        write_json_atomic(&result_path, &result)?;
        if resolved.separate_output.is_none() {
            // The publication gate is shared with ordinary completion: invalidate the old
            // dataset epoch before a terminal success can be observed.
            let dataset = job.summary.input_dataset.clone();
            store.notify_dataset_changed(&dataset, &resolved.input_root)?;
        }
        let awaiting_publication = resolved.separate_output.is_some();
        let mut next = job.summary.clone();
        if awaiting_publication {
            next.state = JobStateMachine::apply(next.state, JobEvent::PublicationStarted)
                .map_err(str::to_owned)?;
        } else {
            next.state =
                JobStateMachine::apply(next.state, JobEvent::Succeeded).map_err(str::to_owned)?;
        }
        next.finished_at_ms = (!awaiting_publication).then(now_ms);
        next.progress = JobProgress {
            phase: if awaiting_publication {
                "publishing"
            } else {
                "complete"
            }
            .into(),
            completed: if awaiting_publication { 0 } else { 1 },
            total: 1,
            message: if awaiting_publication {
                "Reviewed output is ready; publishing it to the dataset catalog".into()
            } else {
                "Reviewed result published".into()
            },
        };
        let lifecycle_phase = if awaiting_publication {
            "publishing"
        } else {
            "complete"
        };
        let lifecycle_message = if awaiting_publication {
            "Reviewed output is ready; publishing it to the dataset catalog"
        } else {
            "Reviewed result published"
        };
        commit_projection_transition(
            &store.root(),
            &next,
            Some(lifecycle_phase),
            Some(lifecycle_message),
            None,
        )?;
        job.summary = next.clone();
        let summary = next;
        drop(jobs);
        let publication = if awaiting_publication {
            let installed = read_json(&store.root().join(id).join("publication.json"))?;
            Some(store.mark_publication_ready(id, installed)?)
        } else {
            None
        };
        if let Some(publication) = publication {
            store.notify_publication(publication);
        }
        store.notify();
        Ok(summary)
    }

    /// Resolve a running or review-pending job's hidden label without exposing its filesystem path.
    pub fn review_label_staging(
        store: &impl CleanupPort,
        id: &str,
    ) -> Result<(PathBuf, String), String> {
        let (input_dataset, state, result_name) = {
            let jobs = store.lock_jobs()?;
            let job = jobs
                .get(id)
                .ok_or_else(|| "job does not exist".to_owned())?;
            if !matches!(
                job.summary.state,
                JobLifecycleState::Starting
                    | JobLifecycleState::Running
                    | JobLifecycleState::Paused
                    | JobLifecycleState::AwaitingReview
            ) {
                return Err(
                    "only a running, paused, or review-pending result can be previewed".into(),
                );
            }
            if DEFINITION_REGISTRY
                .persisted_descriptor(&job.manifest.definition_id, job.manifest.definition_version)?
                .preview
                != JobPreviewPolicy::SamLabel
            {
                return Err("this job does not produce a SAM label preview".into());
            }
            let payload: SamWholeImageJobPayload =
                serde_json::from_value(job.manifest.payload.clone()).map_err(|error| {
                    format!("stored SAM payload is invalid for preview: {error}")
                })?;
            (
                job.summary.input_dataset.clone(),
                job.summary.state,
                payload.result_name.trim().to_owned(),
            )
        };
        let directory = store.root().join(id);
        let resolved: ResolvedJobInput = read_json(&directory.join("launch/input.json"))?;
        let working_root = resolved
            .separate_output
            .as_ref()
            .map_or(resolved.input_root.as_path(), |output| {
                output.staging_root.as_path()
            });
        let expected_parent = working_root.join("labels");
        let staging = if state == JobLifecycleState::AwaitingReview {
            let review: SamJobReview = read_json(&directory.join("review/artifacts.json"))?;
            if review.schema_version != SAM_REVIEW_SCHEMA_VERSION
                || review.job_id != id
                || review.result_name != result_name
                || review.label_staging.parent() != Some(expected_parent.as_path())
            {
                return Err("SAM review record does not match this job and output".into());
            }
            review.label_staging
        } else {
            let prefix = format!(".{result_name}.rozt-");
            let mut candidates = fs::read_dir(&expected_parent)
                .map_err(|error| format!("read live SAM staging directory: {error}"))?
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| {
                    path.is_dir()
                        && path
                            .file_name()
                            .and_then(|name| name.to_str())
                            .is_some_and(|name| {
                                name.starts_with(&prefix) && name.ends_with(".partial")
                            })
                })
                .filter(|path| {
                    marker_owned_by_job(&path.join(OUTPUT_OWNER_FILE), id).unwrap_or(false)
                });
            let staging = candidates
                .next()
                .ok_or("the SAM job has not created preview data yet")?;
            if candidates.next().is_some() {
                return Err("the SAM job has more than one owned preview staging directory".into());
            }
            staging
        };
        if !staging.is_dir() || !marker_owned_by_job(&staging.join(OUTPUT_OWNER_FILE), id)? {
            return Err("SAM preview staging is absent or not owned by this job".into());
        }
        Ok((staging, input_dataset.0))
    }

    pub fn reject_review(store: &impl CleanupPort, id: &str) -> Result<JobSummary, String> {
        if store
            .lock_jobs()?
            .get(id)
            .ok_or_else(|| "job does not exist".to_owned())?
            .summary
            .state
            != JobLifecycleState::AwaitingReview
        {
            return Err("only a result awaiting review can be rejected".into());
        }
        Self::cancel(store, id)
    }

    pub fn retry_cleanup(store: &impl CleanupPort, id: &str) -> Result<JobSummary, String> {
        read_json::<ResolvedJobInput>(&store.root().join(id).join("launch/input.json"))
            .map_err(|error| format!("cancelled job input is unavailable: {error}"))?;
        {
            let jobs = store.lock_jobs()?;
            let job = jobs
                .get(id)
                .ok_or_else(|| "job does not exist".to_owned())?;
            if job.summary.state != JobLifecycleState::CleanupFailed {
                return Err("cleanup can only be retried for a cleanup-failed job".into());
            }
        }
        let failure_marker = store.root().join(id).join("cleanup/failure.json");
        if failure_marker.is_file() {
            Self::resume_failed_cleanup(store, id)?;
        } else {
            Self::complete_cancellation(store, id)?;
        }
        store
            .lock_jobs()?
            .get(id)
            .map(|job| job.summary.clone())
            .ok_or_else(|| "job disappeared".into())
    }

    /// Resume cleanup of an unsuccessful attempt after either an explicit retry or a crash while
    /// cleanup was already in progress. The durable failure marker disambiguates this path from
    /// cancellation cleanup; recovery must not require a transient CleanupFailed transition.
    pub(in super::super) fn resume_failed_cleanup(
        store: &impl CleanupPort,
        id: &str,
    ) -> Result<(), String> {
        let failure_marker = store.root().join(id).join("cleanup/failure.json");
        let failure: FailureCleanupIntent = read_json(&failure_marker)?;
        let state = store
            .lock_jobs()?
            .get(id)
            .ok_or_else(|| "job does not exist".to_owned())?
            .summary
            .state;
        match state {
            JobLifecycleState::CleanupFailed => store.update(
                id,
                JobEvent::CleanupRetried,
                "cleaning",
                0,
                1,
                "Retrying cleanup of the failed attempt",
            )?,
            JobLifecycleState::Cleaning => {}
            _ => return Err("failed-attempt cleanup is not pending".into()),
        }
        match Self::cleanup_cancelled_outputs(store, id) {
            Ok(()) => {
                let _ = fs::remove_file(failure_marker);
                Self::finish_failed(store, id, failure.message)?;
                store.release_output_reservation(id)?;
            }
            Err(error) => Self::finish_cleanup_failed(store, id, &error)?,
        }
        Ok(())
    }

    pub fn retry_request(
        store: &impl CleanupPort,
        id: &str,
    ) -> Result<(JobSubmission, String, Vec<PinnedDatasetInput>), String> {
        let jobs = store.lock_jobs()?;
        let job = jobs
            .get(id)
            .ok_or_else(|| "job does not exist".to_owned())?;
        if !job.summary.state.terminal() {
            return Err("only a terminal job can be retried".into());
        }
        let descriptor = DEFINITION_REGISTRY
            .persisted_descriptor(&job.manifest.definition_id, job.manifest.definition_version)?;
        if descriptor.retry_policy == JobRetryPolicy::Never {
            return Err("this job definition does not support retries".into());
        }
        let additional_inputs = job
            .manifest
            .inputs
            .iter()
            .filter(|input| input.dataset_id != job.manifest.input_dataset)
            .cloned()
            .collect();
        Ok((
            JobSubmission {
                definition_id: descriptor
                    .retry_definition
                    .map(str::to_owned)
                    .unwrap_or_else(|| job.manifest.definition_id.clone()),
                input_dataset: job.manifest.input_dataset.clone(),
                input_dataset_version: job.manifest.input_dataset_version.map(DatasetVersion::from),
                payload: job.manifest.payload.clone(),
                output: job.manifest.output.clone(),
            },
            job.summary.submitter.clone(),
            additional_inputs,
        ))
    }

    /// Retire every terminal job as one logical change. Job directories are atomically moved
    /// aside, so the request does not wait for recursive deletion of potentially large logs and
    /// staging trees. The caller owns the returned paths and may remove them in the background.
    /// The returned details contain only the fields needed for the durable audit tombstone;
    /// reading logs and lifecycle history here made bulk clearing proportional to all retained
    /// diagnostic output.
    pub(in crate::jobs::store) fn completed_details_for_clear(
        store: &impl CleanupPort,
    ) -> Result<Vec<JobDetail>, String> {
        let candidates = store
            .lock_jobs()?
            .values()
            .filter(|job| job.summary.state.terminal())
            .cloned()
            .collect::<Vec<_>>();
        let mut details = Vec::with_capacity(candidates.len());
        for job in candidates {
            let directory = store.root().join(&job.summary.id);
            let result_path = directory.join("result.json");
            let result = result_path
                .is_file()
                .then(|| {
                    read_json(&result_path).and_then(|value| {
                        decode_legacy_result(
                            store.legacy_definitions(),
                            &job.manifest.definition_id,
                            value,
                        )
                    })
                })
                .transpose()?;
            details.push(JobDetail {
                summary: job.summary,
                manifest: job.manifest,
                result,
                lifecycle: Vec::new(),
                stdout: String::new(),
                stderr: String::new(),
                cleanup: None,
                viewer_links: Vec::new(),
            });
        }
        Ok(details)
    }

    /// Persist the cross-store clear authority before the audit database is changed. The caller
    /// may now commit tombstones bearing this ID, after which `commit_prepared_clear` makes the
    /// jobs invisible. Recovery compares both durable stores by the same ID.
    pub(in crate::jobs::store) fn prepare_clear(
        store: &impl CleanupPort,
        expected: &[JobDetail],
    ) -> Result<String, String> {
        if expected.is_empty() {
            return Ok(String::new());
        }
        {
            let jobs = store.lock_jobs()?;
            for detail in expected {
                let current = jobs
                    .get(&detail.summary.id)
                    .ok_or_else(|| format!("job {} disappeared before clear", detail.summary.id))?;
                if !current.summary.state.terminal() || current.summary != detail.summary {
                    return Err(format!(
                        "job {} changed before its durable clear committed",
                        detail.summary.id
                    ));
                }
            }
        }

        let clear_intents = store.root().join("clear-intents");
        fs::create_dir_all(&clear_intents)
            .map_err(|error| format!("create clear-intent directory: {error}"))?;
        let clear_id = Uuid::new_v4().to_string();
        let clear_intent_path = clear_intents.join(format!("{clear_id}.json"));
        let clear_intent = DurableClearIntent {
            id: clear_id,
            job_ids: expected
                .iter()
                .map(|detail| detail.summary.id.clone())
                .collect(),
            created_at_ms: now_ms(),
            phase: DurableClearPhase::Prepared,
        };
        write_json_atomic(&clear_intent_path, &clear_intent)?;
        Ok(clear_intent.id)
    }

    pub(in crate::jobs::store) fn abort_prepared_clear(
        store: &impl CleanupPort,
        clear_id: &str,
    ) -> Result<(), String> {
        validate_store_id(clear_id)?;
        let path = store
            .root()
            .join("clear-intents")
            .join(format!("{clear_id}.json"));
        let intent: DurableClearIntent = read_json(&path)?;
        if intent.phase != DurableClearPhase::Prepared {
            return Err("cannot abort a clear after tombstones committed".into());
        }
        remove_file_durable(&path).map_err(|error| format!("remove aborted clear intent: {error}"))
    }

    pub(in crate::jobs::store) fn commit_prepared_clear(
        store: &impl CleanupPort,
        clear_id: &str,
        expected: &[JobDetail],
    ) -> Result<(String, Vec<JobDetail>, Vec<PathBuf>), String> {
        if expected.is_empty() || clear_id.is_empty() {
            return Ok((String::new(), Vec::new(), Vec::new()));
        }
        validate_store_id(clear_id)?;
        let clear_intent_path = store
            .root()
            .join("clear-intents")
            .join(format!("{clear_id}.json"));
        let mut clear_intent: DurableClearIntent = read_json(&clear_intent_path)?;
        let expected_ids = expected
            .iter()
            .map(|detail| detail.summary.id.clone())
            .collect::<Vec<_>>();
        if clear_intent.id != clear_id || clear_intent.job_ids != expected_ids {
            return Err("prepared clear does not match the requested jobs".into());
        }
        {
            let jobs = store.lock_jobs()?;
            for detail in expected {
                let current = jobs
                    .get(&detail.summary.id)
                    .ok_or_else(|| format!("job {} disappeared before clear", detail.summary.id))?;
                if !current.summary.state.terminal() || current.summary != detail.summary {
                    return Err(format!(
                        "job {} changed before its durable clear committed",
                        detail.summary.id
                    ));
                }
            }
        }
        if !matches!(
            clear_intent.phase,
            DurableClearPhase::Prepared | DurableClearPhase::Tombstoned
        ) {
            return Err("clear intent is already past tombstone admission".into());
        }
        clear_intent.phase = DurableClearPhase::Tombstoned;
        write_json_atomic(&clear_intent_path, &clear_intent)?;

        // Keep the authoritative live projection locked across retirement. Once Retired is
        // durable there must be no fallible lock acquisition that could tempt a filesystem
        // rollback into disagreement with the journal.
        let mut jobs = store.lock_jobs()?;
        for detail in expected {
            let current = jobs.get(&detail.summary.id).ok_or_else(|| {
                format!("job {} disappeared before retirement", detail.summary.id)
            })?;
            if !current.summary.state.terminal() || current.summary != detail.summary {
                return Err(format!(
                    "job {} changed before retirement",
                    detail.summary.id
                ));
            }
        }

        let retired_root = store.root().join(".cleared");
        fs::create_dir_all(&retired_root)
            .map_err(|error| format!("create retired job directory: {error}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&retired_root, fs::Permissions::from_mode(0o700))
                .map_err(|error| format!("secure retired job directory: {error}"))?;
        }

        let mut cleared = Vec::with_capacity(expected.len());
        let mut retired = Vec::with_capacity(expected.len());
        for detail in expected {
            let id = detail.summary.id.clone();
            let directory = store.root().join(&id);
            let retired_directory = retired_root.join(&id);
            if let Err(error) = fs::rename(&directory, &retired_directory) {
                for (original, staged) in retired.iter().rev() {
                    let _ = fs::rename(staged, original);
                }
                // Tombstones already committed in the audit store.  Keep the Tombstoned
                // coordinator record so this exact operation, rather than an inverse guess,
                // is resumed live or after restart.
                return Err(format!("retire job {id}: {error}"));
            }
            retired.push((directory, retired_directory));
            cleared.push(detail.clone());
        }
        sync_directory(&retired_root)?;
        sync_directory(&store.root())?;
        clear_intent.phase = DurableClearPhase::Retired;
        write_json_atomic(&clear_intent_path, &clear_intent)?;

        for detail in &cleared {
            jobs.remove(&detail.summary.id);
        }
        drop(jobs);
        store.notify();
        Ok((
            clear_intent.id,
            cleared,
            retired.into_iter().map(|(_, staged)| staged).collect(),
        ))
    }

    pub(in crate::jobs::store) fn prepared_clear_intents(
        store: &impl CleanupPort,
    ) -> Result<Vec<(String, Vec<String>)>, String> {
        let directory = store.root().join("clear-intents");
        let Ok(entries) = fs::read_dir(directory) else {
            return Ok(Vec::new());
        };
        let mut prepared = Vec::new();
        for entry in entries.flatten().filter(|entry| {
            entry.path().extension().and_then(|value| value.to_str()) == Some("json")
        }) {
            let intent: DurableClearIntent = read_json(&entry.path())?;
            if intent.phase == DurableClearPhase::Prepared {
                prepared.push((intent.id, intent.job_ids));
            }
        }
        Ok(prepared)
    }

    #[cfg(test)]
    pub(crate) fn install_prepared_clear_fixture(
        store: &impl CleanupPort,
        clear_id: &str,
        job_ids: Vec<String>,
    ) -> Result<(), String> {
        validate_store_id(clear_id)?;
        let path = store
            .root()
            .join("clear-intents")
            .join(format!("{clear_id}.json"));
        write_json_atomic(
            &path,
            &DurableClearIntent {
                id: clear_id.into(),
                job_ids,
                created_at_ms: now_ms(),
                phase: DurableClearPhase::Prepared,
            },
        )
    }

    pub(in crate::jobs::store) fn resume_prepared_clear(
        store: &impl CleanupPort,
        clear_id: &str,
    ) -> Result<(String, Vec<JobDetail>, Vec<PathBuf>), String> {
        let intent_path = store
            .root()
            .join("clear-intents")
            .join(format!("{clear_id}.json"));
        let intent: DurableClearIntent = read_json(&intent_path)?;
        if intent.phase == DurableClearPhase::Retired {
            return Ok((
                intent.id,
                Vec::new(),
                intent
                    .job_ids
                    .iter()
                    .map(|id| store.root().join(".cleared").join(id))
                    .collect(),
            ));
        }
        let mut expected = Vec::with_capacity(intent.job_ids.len());
        for id in &intent.job_ids {
            expected.push(store.detail(id)?);
        }
        Self::commit_prepared_clear(store, clear_id, &expected)
    }

    /// Complete the asynchronous purge half of a clear transaction. Retired directories are
    /// already invisible; failures deliberately leave the Retired intent for live/restart
    /// reconciliation instead of turning an acknowledged clear back into a visible job.
    pub(in crate::jobs::store) fn finish_clear(
        store: &impl CleanupPort,
        clear_id: &str,
        retired: &[PathBuf],
    ) -> Result<(), String> {
        validate_store_id(clear_id)?;
        let intent_path = store
            .root()
            .join("clear-intents")
            .join(format!("{clear_id}.json"));
        let mut intent: DurableClearIntent = read_json(&intent_path)?;
        if intent.id != clear_id || intent.phase != DurableClearPhase::Retired {
            return Err("clear intent is not ready for purge".into());
        }
        for path in retired {
            if path.parent() != Some(store.root().join(".cleared").as_path()) {
                return Err("retired job path escapes the clear directory".into());
            }
            if path.exists() {
                fs::remove_dir_all(path)
                    .map_err(|error| format!("purge retired job {}: {error}", path.display()))?;
            }
        }
        sync_directory(&store.root().join(".cleared"))?;
        intent.phase = DurableClearPhase::Purged;
        write_json_atomic(&intent_path, &intent)?;
        remove_file_durable(&intent_path)
            .map_err(|error| format!("remove completed clear intent: {error}"))
    }

    pub(in super::super) fn finish_cancelled(
        store: &impl CleanupPort,
        id: &str,
    ) -> Result<(), String> {
        store.update(id, JobEvent::Cancelled, "cancelled", 0, 1, "Cancelled")?;
        store.release_output_reservation(id)?;
        if let Ok(input) =
            read_json::<ResolvedJobInput>(&store.root().join(id).join("launch/input.json"))
        {
            release_upload_lease(&input.input_root, id);
        }
        let intent = store.root().join(id).join("cleanup/cancel-intent.json");
        if intent.is_file() {
            let _ = remove_file_durable(&intent);
        }
        Ok(())
    }

    pub(in super::super) fn complete_cancellation(
        store: &impl CleanupPort,
        id: &str,
    ) -> Result<(), String> {
        let cleanup_lock = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(store.root().join(id).join("cleanup/operation.lock"))
            .map_err(|error| format!("open cancellation cleanup lock: {error}"))?;
        cleanup_lock
            .lock_exclusive()
            .map_err(|error| format!("lock cancellation cleanup: {error}"))?;
        let state = store
            .lock_jobs()?
            .get(id)
            .ok_or_else(|| "job does not exist".to_owned())?
            .summary
            .state;
        if state == JobLifecycleState::Cancelled {
            return Ok(());
        }
        if state != JobLifecycleState::Cleaning {
            let cleanup_event = if state == JobLifecycleState::CleanupFailed {
                JobEvent::CleanupRetried
            } else {
                JobEvent::CleanupStarted
            };
            store.update(
                id,
                cleanup_event,
                "cleaning",
                0,
                1,
                "Removing output created by this job attempt",
            )?;
        }
        match Self::cleanup_cancelled_outputs(store, id) {
            Ok(()) => Self::finish_cancelled(store, id),
            Err(error) => {
                Self::finish_cleanup_failed(store, id, &error)?;
                Ok(())
            }
        }
    }

    pub(in super::super) fn finish_cleanup_failed(
        store: &impl CleanupPort,
        id: &str,
        message: &str,
    ) -> Result<(), String> {
        let directory = store.root().join(id);
        let status_path = directory.join("cleanup/status.json");
        if !status_path.is_file() {
            let owned_artifacts =
                read_json::<OwnedArtifactInventory>(&directory.join("cleanup/ownership.json"))
                    .map(|inventory| {
                        inventory
                            .artifacts
                            .iter()
                            .map(OwnedArtifact::display_name)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
            write_json_atomic(
                &status_path,
                &JobCleanupStatus {
                    remaining_artifacts: owned_artifacts.clone(),
                    owned_artifacts,
                    removed_artifacts: Vec::new(),
                    error: Some(message.into()),
                    updated_at_ms: now_ms(),
                },
            )?;
        }
        append_text(
            &directory.join("stderr.log"),
            &format!("cleanup failed: {message}\n"),
        )?;
        store.commit_summary_change(id, Some("cleanupFailed"), Some(message), None, |_, next| {
            next.state = JobStateMachine::apply(next.state, JobEvent::CleanupFailed)
                .map_err(str::to_owned)?;
            next.finished_at_ms = None;
            next.error = Some(message.into());
            next.progress = JobProgress {
                phase: "cleanupFailed".into(),
                completed: 0,
                total: 1,
                message: message.into(),
            };
            Ok(())
        })
    }

    pub(in super::super) fn cleanup_cancelled_outputs(
        store: &impl CleanupPort,
        id: &str,
    ) -> Result<(), String> {
        let manifest = store
            .lock_jobs()?
            .get(id)
            .map(|job| job.manifest.clone())
            .ok_or("job disappeared")?;
        let descriptor = DEFINITION_REGISTRY
            .persisted_descriptor(&manifest.definition_id, manifest.definition_version)?;
        let directory = store.root().join(id);
        let resolved: ResolvedJobInput = read_json(&directory.join("launch/input.json"))?;
        let cleanup_root =
            resolved
                .separate_output
                .as_ref()
                .map_or(resolved.input_root.as_path(), |output| {
                    if output.destination_root.exists() {
                        output.destination_root.as_path()
                    } else {
                        output.staging_root.as_path()
                    }
                });
        let ownership_path = directory.join("cleanup/ownership.json");
        let mut inventory = match read_json::<OwnedArtifactInventory>(&ownership_path) {
            Ok(inventory) => inventory,
            Err(_) => {
                let inventory =
                    DEFINITION_REGISTRY.owned_artifacts(&manifest.definition_id, &manifest)?;
                fs::create_dir_all(directory.join("cleanup"))
                    .map_err(|error| format!("create cleanup directory: {error}"))?;
                write_json_atomic(&ownership_path, &inventory)?;
                inventory
            }
        };
        if inventory.job_id != id {
            return Err("cleanup ownership record belongs to another job".into());
        }
        // Job-local launch scratch is safe to add when reading an older inventory: these paths
        // are beneath this immutable job ID and can never refer to source data. Keeping the
        // migration here makes cancellation cleanup complete after a server upgrade too.
        if add_job_scratch_artifacts(&mut inventory) {
            write_json_atomic(&ownership_path, &inventory)?;
        }
        let owned = inventory
            .artifacts
            .iter()
            .map(OwnedArtifact::display_name)
            .collect::<Vec<_>>();
        let mut removed = Vec::new();
        for (index, artifact) in inventory.artifacts.iter().enumerate() {
            let result = match artifact {
                OwnedArtifact::JobFile { relative_path }
                    if matches!(
                        relative_path.as_str(),
                        "result.json"
                            | "launch/terminal.json"
                            | "launch/terminal.tmp"
                            | "launch/slurm.sh"
                            | "launch/model-runtime.json"
                            | "launch/model-runtime.tmp"
                            | "review/artifacts.json"
                            | "review/artifacts.tmp"
                            | "result.tmp"
                    ) =>
                {
                    let path = directory.join(relative_path);
                    match fs::remove_file(&path) {
                        Ok(()) => Ok(()),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                        Err(error) => Err(format!("remove {}: {error}", path.display())),
                    }
                }
                OwnedArtifact::JobFile { relative_path } => Err(format!(
                    "cleanup ownership record contains unsupported job path {relative_path}"
                )),
                OwnedArtifact::JobDirectory { relative_path }
                    if relative_path == "training"
                        || (relative_path == "artifacts"
                            && descriptor.owns_artifacts_directory) =>
                {
                    let path = directory.join(relative_path);
                    match fs::remove_dir_all(&path) {
                        Ok(()) => Ok(()),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                        Err(error) => Err(format!("remove {}: {error}", path.display())),
                    }
                }
                OwnedArtifact::JobDirectory { relative_path } => Err(format!(
                    "cleanup ownership record contains unsupported job directory {relative_path}"
                )),
                OwnedArtifact::SeparateDatasetAttempt { configured_root_id } => resolved
                    .separate_output
                    .as_ref()
                    .filter(|output| output.configured_root_id == *configured_root_id)
                    .ok_or_else(|| {
                        "separate-output cleanup ownership does not match resolved paths".into()
                    })
                    .and_then(|output| {
                        cleanup_separate_output(store.output_root_for(output)?, output, id)
                    }),
                OwnedArtifact::SamLabelAttempt { result_name } => {
                    cleanup_sam_label_attempt(&manifest, cleanup_root, result_name, id).map(|_| ())
                }
                OwnedArtifact::SamObjectTableAttempt { result_name } => {
                    cleanup_sam_object_table_attempt(cleanup_root, result_name, id).map(|_| ())
                }
                OwnedArtifact::ObjectTableAttempt { result_name } => {
                    cleanup_sam_object_table_attempt(cleanup_root, result_name, id).map(|_| ())
                }
                OwnedArtifact::ModelSegmentationAttempt { result_name } => {
                    cleanup_model_segmentation_attempt(cleanup_root, result_name, id)
                }
                OwnedArtifact::ModelTrainingAttempt { model_id } => {
                    cleanup_model_training_attempt(&store.model_registry_root(), model_id, id)
                }
                // Unlisted level directories and the lock of an in-place pyramid build, as
                // recorded in the job's own `launch/pyramid-attempt.json`.
                OwnedArtifact::PyramidLevelsAttempt => {
                    crate::pyramid_job::cleanup_attempt(&directory, cleanup_root, id)
                }
            };
            if let Err(error) = result {
                let status = JobCleanupStatus {
                    owned_artifacts: owned,
                    removed_artifacts: removed,
                    remaining_artifacts: inventory.artifacts[index..]
                        .iter()
                        .map(OwnedArtifact::display_name)
                        .collect(),
                    error: Some(error.clone()),
                    updated_at_ms: now_ms(),
                };
                write_json_atomic(&directory.join("cleanup/status.json"), &status)?;
                return Err(error);
            }
            removed.push(artifact.display_name());
        }
        write_json_atomic(
            &directory.join("cleanup/status.json"),
            &JobCleanupStatus {
                owned_artifacts: owned,
                removed_artifacts: removed.clone(),
                remaining_artifacts: Vec::new(),
                error: None,
                updated_at_ms: now_ms(),
            },
        )?;
        append_lifecycle_transition(
            &directory.join("lifecycle.jsonl"),
            JobLifecycleState::Cleaning,
            Some("cleanupComplete"),
            Some(&format!("Removed {} owned artifacts", removed.len())),
            None,
        )
    }

    pub(in super::super) fn complete_failed_attempt(
        store: &impl CleanupPort,
        id: &str,
        message: String,
    ) -> Result<(), String> {
        let marker = store.root().join(id).join("cleanup/failure.json");
        write_json_atomic(
            &marker,
            &FailureCleanupIntent {
                message: message.clone(),
            },
        )?;
        store.update(
            id,
            JobEvent::FailureCleanupStarted,
            "cleaning",
            0,
            1,
            "Removing output from the failed attempt",
        )?;
        match Self::cleanup_cancelled_outputs(store, id) {
            Ok(()) => {
                let _ = fs::remove_file(marker);
                Self::finish_failed(store, id, message)?;
                store.release_output_reservation(id)?;
            }
            Err(cleanup) => {
                Self::finish_cleanup_failed(
                    store,
                    id,
                    &format!("job failed: {message}; cleanup failed: {cleanup}"),
                )?;
            }
        }
        Ok(())
    }

    pub(in super::super) fn finish_failed(
        store: &impl CleanupPort,
        id: &str,
        message: String,
    ) -> Result<(), String> {
        if message == "cancelled" {
            return Ok(());
        }
        let directory = store.root().join(id);
        append_text(&directory.join("stderr.log"), &(message.clone() + "\n"))?;
        store.commit_summary_change(id, Some("failed"), Some(&message), None, |_, next| {
            next.state =
                JobStateMachine::apply(next.state, JobEvent::Failed).map_err(str::to_owned)?;
            next.finished_at_ms = Some(now_ms());
            next.error = Some(message.clone());
            next.progress.phase = "failed".into();
            next.progress.message = message.clone();
            Ok(())
        })?;
        if let Ok(input) = read_json::<ResolvedJobInput>(&directory.join("launch/input.json")) {
            release_upload_lease(&input.input_root, id);
        }
        Ok(())
    }
}
