use super::legacy_result::{decode_legacy_result, viewer_links};
use super::lifecycle::commit_projection_transition;
use super::owner::JobRepository;
use super::persistence::{
    now_ms, read_json, read_log_slice, remove_file_durable, validate_store_id, write_json_atomic,
};
use super::policy::LAUNCH_DRAFT_LIFETIME_MS;
use super::records::{
    BatchAdmissionEvent, BatchAdmissionState, BatchCancellationIntent, PersistedJobBatch,
    PersistedLaunchDraft, StoredJob,
};
use fs2::FileExt;
use rozt_protocol::{
    CreateJobLaunchDraftRequest, DatasetId, JobBatchChild, JobBatchId, JobBatchMode, JobBatchState,
    JobBatchSubmissionResult, JobBatchSummary, JobCompatibilityResult, JobDefinitionId,
    JobDefinitionVersion, JobDetail, JobEvent, JobEventPage, JobId, JobLaunchDraft,
    JobLaunchDraftId, JobLifecycleState, JobLogSlice, JobPhaseProgress, JobProgress,
    JobProgressTile, JobRunProgress, JobStateMachine, JobSummary, JobTileState,
    PatchJobLaunchDraftRequest, SequencedJobExecutionEvent,
};
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    path::{Component, Path, PathBuf},
    sync::atomic::Ordering,
};

use crate::versioned_document::next_durable_revision;
use uuid::Uuid;

impl JobRepository {
    /// Hold this guard across every launch-draft or batch read/modify/write transaction. The
    /// in-process mutex provides cheap thread exclusion; the file lock extends the same critical
    /// section to other ROZT processes sharing this job-state root.
    pub(in crate::jobs) fn durable_launch_state_lock(&self) -> Result<File, String> {
        let path = self.root().join("launch-state.lock");
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .map_err(|error| format!("open {}: {error}", path.display()))?;
        file.lock_exclusive()
            .map_err(|error| format!("lock {}: {error}", path.display()))?;
        Ok(file)
    }

    /// Persist a principal-scoped launch draft next to durable job state. Drafts deliberately
    /// live outside job directories so recovery never mistakes them for executable work.
    pub fn create_launch_draft(
        &self,
        owner: &str,
        request: CreateJobLaunchDraftRequest,
        compatibility: JobCompatibilityResult,
    ) -> Result<JobLaunchDraft, String> {
        let _guard = self
            .launch_state_lock()
            .lock()
            .map_err(|_| "launch state lock was poisoned".to_owned())?;
        let _durable_guard = self.durable_launch_state_lock()?;
        let id = JobLaunchDraftId(Uuid::new_v4().to_string());
        let created_at_ms = now_ms();
        let draft = JobLaunchDraft {
            id: id.clone(),
            revision: 1,
            definition_id: request.definition_id,
            definition_version: request.definition_version,
            inputs: request.inputs,
            source: request.source,
            payload: request.payload,
            output: request.output,
            compatibility,
            created_at_ms,
            expires_at_ms: created_at_ms.saturating_add(LAUNCH_DRAFT_LIFETIME_MS),
            submitted_batch_id: None,
        };
        self.write_launch_draft(owner, &draft)?;
        Ok(draft)
    }

    pub fn launch_draft(&self, owner: &str, id: &str) -> Result<JobLaunchDraft, String> {
        let stored = self.read_launch_draft(id)?;
        if stored.owner != owner {
            return Err("launch draft does not exist".into());
        }
        if stored.draft.expires_at_ms < now_ms() {
            return Err("launch draft has expired".into());
        }
        Ok(stored.draft)
    }

    pub fn patch_launch_draft(
        &self,
        owner: &str,
        id: &str,
        patch: PatchJobLaunchDraftRequest,
        compatibility: JobCompatibilityResult,
    ) -> Result<JobLaunchDraft, String> {
        let _guard = self
            .launch_state_lock()
            .lock()
            .map_err(|_| "launch state lock was poisoned".to_owned())?;
        let _durable_guard = self.durable_launch_state_lock()?;
        let mut draft = self.launch_draft(owner, id)?;
        if draft.revision != patch.expected_revision {
            return Err(format!(
                "launch draft revision changed: expected {}, current {}",
                patch.expected_revision, draft.revision
            ));
        }
        if draft.submitted_batch_id.is_some() {
            return Err("submitted launch drafts are immutable".into());
        }
        if let Some(inputs) = patch.inputs {
            draft.inputs = inputs;
        }
        if let Some(payload) = patch.payload {
            draft.payload = payload;
        }
        if let Some(output) = patch.output {
            draft.output = Some(output);
        }
        draft.compatibility = compatibility;
        draft.revision =
            next_durable_revision(draft.revision).map_err(|error| error.to_string())?;
        self.write_launch_draft(owner, &draft)?;
        Ok(draft)
    }

    pub fn delete_launch_draft(&self, owner: &str, id: &str) -> Result<(), String> {
        let _guard = self
            .launch_state_lock()
            .lock()
            .map_err(|_| "launch state lock was poisoned".to_owned())?;
        let _durable_guard = self.durable_launch_state_lock()?;
        let _ = self.launch_draft(owner, id)?;
        let path = self.launch_draft_path(id)?;
        remove_file_durable(&path).map_err(|error| format!("delete launch draft: {error}"))
    }

    pub fn mark_launch_draft_submitted(
        &self,
        owner: &str,
        id: &str,
        revision: u64,
        batch_id: JobBatchId,
    ) -> Result<(), String> {
        let _guard = self
            .launch_state_lock()
            .lock()
            .map_err(|_| "launch state lock was poisoned".to_owned())?;
        let _durable_guard = self.durable_launch_state_lock()?;
        let mut draft = self.launch_draft(owner, id)?;
        if draft.revision != revision {
            return Err(format!(
                "launch draft revision changed: expected {revision}, current {}",
                draft.revision
            ));
        }
        draft.submitted_batch_id = Some(batch_id);
        draft.revision =
            next_durable_revision(draft.revision).map_err(|error| error.to_string())?;
        self.write_launch_draft(owner, &draft)
    }

    #[cfg(test)]
    pub fn save_batch(
        &self,
        owner: &str,
        definition_id: &str,
        definition_version: u32,
        mode: JobBatchMode,
        children: Vec<(String, Option<String>)>,
    ) -> Result<JobBatchSubmissionResult, String> {
        let _guard = self
            .launch_state_lock()
            .lock()
            .map_err(|_| "launch state lock was poisoned".to_owned())?;
        let _durable_guard = self.durable_launch_state_lock()?;
        let batch_id = JobBatchId(Uuid::new_v4().to_string());
        let result = JobBatchSubmissionResult {
            batch_id: batch_id.clone(),
            mode,
            jobs: children
                .into_iter()
                .map(|(job_id, dataset_id)| JobBatchChild {
                    job_id: JobId(job_id),
                    input_dataset_id: dataset_id.map(rozt_protocol::DatasetId),
                })
                .collect(),
        };
        let persisted = PersistedJobBatch {
            owner: owner.to_owned(),
            definition_id: definition_id.to_owned(),
            definition_version,
            admission: BatchAdmissionState::Committed,
            cancellation: None,
            result: result.clone(),
        };
        let directory = self.root().join("launch-batches");
        fs::create_dir_all(&directory)
            .map_err(|error| format!("create launch batch directory: {error}"))?;
        let path = directory.join(format!("{}.json", batch_id.0));
        if let Err(error) = write_json_atomic(&path, &persisted) {
            // As with later checkpoints, an atomic replacement can become visible before a final
            // directory sync reports failure. Recover the generated identity instead of leaving a
            // live orphan journal which the coordinator cannot compensate.
            if let Ok(observed) = self.read_batch(&batch_id.0) {
                if observed.owner == owner && observed.admission == BatchAdmissionState::Planned {
                    return Ok(observed.result);
                }
            }
            return Err(error);
        }
        Ok(result)
    }

    /// Persist the complete child identity set before creating any child directory. Until commit,
    /// recovery removes every listed directory and launches none, making admission atomic across a
    /// process crash even though the filesystem cannot rename several sibling directories at once.
    pub fn begin_batch_admission(
        &self,
        owner: &str,
        definition_id: &str,
        definition_version: u32,
        mode: JobBatchMode,
        children: Vec<(String, Option<String>)>,
    ) -> Result<JobBatchSubmissionResult, String> {
        let _guard = self
            .launch_state_lock()
            .lock()
            .map_err(|_| "launch state lock was poisoned".to_owned())?;
        let _durable_guard = self.durable_launch_state_lock()?;
        let batch_id = JobBatchId(Uuid::new_v4().to_string());
        let result = JobBatchSubmissionResult {
            batch_id: batch_id.clone(),
            mode,
            jobs: children
                .into_iter()
                .map(|(job_id, dataset_id)| JobBatchChild {
                    job_id: JobId(job_id),
                    input_dataset_id: dataset_id.map(DatasetId),
                })
                .collect(),
        };
        let persisted = PersistedJobBatch {
            owner: owner.to_owned(),
            definition_id: definition_id.to_owned(),
            definition_version,
            admission: BatchAdmissionState::Planned,
            cancellation: None,
            result: result.clone(),
        };
        let directory = self.root().join("launch-batches");
        fs::create_dir_all(&directory)
            .map_err(|error| format!("create launch batch directory: {error}"))?;
        write_json_atomic(&directory.join(format!("{}.json", batch_id.0)), &persisted)?;
        Ok(result)
    }

    pub fn commit_batch_admission(
        &self,
        owner: &str,
        batch_id: &str,
    ) -> Result<JobBatchSubmissionResult, String> {
        self.advance_batch_admission(owner, batch_id, BatchAdmissionEvent::Commit)
    }

    pub fn mark_batch_outputs_reserved(
        &self,
        owner: &str,
        batch_id: &str,
    ) -> Result<JobBatchSubmissionResult, String> {
        self.advance_batch_admission(owner, batch_id, BatchAdmissionEvent::OutputsReserved)
    }

    pub fn mark_batch_children_admitted(
        &self,
        owner: &str,
        batch_id: &str,
    ) -> Result<JobBatchSubmissionResult, String> {
        self.advance_batch_admission(owner, batch_id, BatchAdmissionEvent::ChildrenAdmitted)
    }

    fn advance_batch_admission(
        &self,
        owner: &str,
        batch_id: &str,
        event: BatchAdmissionEvent,
    ) -> Result<JobBatchSubmissionResult, String> {
        let _guard = self
            .launch_state_lock()
            .lock()
            .map_err(|_| "launch state lock was poisoned".to_owned())?;
        let _durable_guard = self.durable_launch_state_lock()?;
        let mut persisted = self.read_batch(batch_id)?;
        if persisted.owner != owner {
            return Err("job batch does not exist".into());
        }
        let next = persisted.admission.apply(event).map_err(str::to_owned)?;
        persisted.admission = next;
        let path = self
            .root()
            .join("launch-batches")
            .join(format!("{batch_id}.json"));
        if let Err(error) = write_json_atomic(&path, &persisted) {
            // Atomic replacement may have reached durable storage before a directory sync reports
            // an error. Observe the authoritative record before telling the caller to compensate;
            // a committed batch must never be reported as failed and submitted twice.
            if let Ok(observed) = self.read_batch(batch_id) {
                if observed.owner == owner && observed.admission == next {
                    return Ok(observed.result);
                }
            }
            return Err(error);
        }
        Ok(persisted.result)
    }

    pub(in super::super) fn prepare_batch_cancellation(
        &self,
        owner: &str,
        id: &str,
    ) -> Result<Vec<String>, String> {
        let _guard = self
            .launch_state_lock()
            .lock()
            .map_err(|_| "launch state lock was poisoned".to_owned())?;
        let _durable_guard = self.durable_launch_state_lock()?;
        let mut stored = self.read_batch(id)?;
        if stored.owner != owner || !stored.admission.committed() {
            return Err("job batch does not exist".into());
        }
        if stored.cancellation.is_none() {
            stored.cancellation = Some(BatchCancellationIntent {
                remaining_job_ids: stored
                    .result
                    .jobs
                    .iter()
                    .map(|child| child.job_id.0.clone())
                    .collect(),
                requested_at_ms: now_ms(),
            });
            write_json_atomic(
                &self
                    .root()
                    .join("launch-batches")
                    .join(format!("{id}.json")),
                &stored,
            )?;
        }
        Ok(stored
            .cancellation
            .map(|intent| intent.remaining_job_ids)
            .unwrap_or_default())
    }

    pub(in super::super) fn record_batch_cancellation_dispatched(
        &self,
        id: &str,
        child_id: &str,
    ) -> Result<(), String> {
        let _guard = self
            .launch_state_lock()
            .lock()
            .map_err(|_| "launch state lock was poisoned".to_owned())?;
        let _durable_guard = self.durable_launch_state_lock()?;
        let mut stored = self.read_batch(id)?;
        if let Some(intent) = &mut stored.cancellation {
            intent
                .remaining_job_ids
                .retain(|candidate| candidate != child_id);
            if intent.remaining_job_ids.is_empty() {
                stored.cancellation = None;
            }
            write_json_atomic(
                &self
                    .root()
                    .join("launch-batches")
                    .join(format!("{id}.json")),
                &stored,
            )?;
        }
        Ok(())
    }

    /// Fold a batch from the in-memory job projection. This never opens child manifests, logs or
    /// progress streams, so polling a batch is O(children) over cheap lifecycle summaries.
    pub fn batch_summary(&self, owner: &str, id: &str) -> Result<JobBatchSummary, String> {
        let stored = self.read_batch(id)?;
        if stored.owner != owner {
            return Err("job batch does not exist".into());
        }
        if !stored.admission.committed() {
            return Err("job batch admission is incomplete".into());
        }
        let jobs = self.lock()?;
        let mut queued = 0_u32;
        let mut running = 0_u32;
        let mut succeeded = 0_u32;
        let mut failed = 0_u32;
        let mut cancelled = 0_u32;
        let mut cancelling = false;
        for child in &stored.result.jobs {
            let state = jobs
                .get(&child.job_id.0)
                .ok_or_else(|| format!("batch child {} does not exist", child.job_id.0))?
                .summary
                .state;
            match state {
                JobLifecycleState::Accepted => queued += 1,
                JobLifecycleState::Starting
                | JobLifecycleState::Running
                | JobLifecycleState::Paused
                | JobLifecycleState::AwaitingReview
                | JobLifecycleState::Cleaning => running += 1,
                JobLifecycleState::Cancelling => {
                    running += 1;
                    cancelling = true;
                }
                JobLifecycleState::Succeeded => succeeded += 1,
                JobLifecycleState::Cancelled => cancelled += 1,
                JobLifecycleState::Failed
                | JobLifecycleState::Lost
                | JobLifecycleState::CleanupFailed => failed += 1,
            }
        }
        let total = stored.result.jobs.len().try_into().unwrap_or(u32::MAX);
        let state = if cancelling {
            JobBatchState::Cancelling
        } else if succeeded == total {
            JobBatchState::Succeeded
        } else if cancelled == total {
            JobBatchState::Cancelled
        } else if failed == total {
            JobBatchState::Failed
        } else if succeeded + failed + cancelled == total {
            JobBatchState::PartialFailure
        } else if running > 0 {
            JobBatchState::Running
        } else {
            JobBatchState::Accepted
        };
        Ok(JobBatchSummary {
            batch_id: stored.result.batch_id,
            definition_id: JobDefinitionId(stored.definition_id),
            definition_version: JobDefinitionVersion(stored.definition_version),
            mode: stored.result.mode,
            state,
            total,
            queued,
            running,
            succeeded,
            failed,
            cancelled,
        })
    }

    pub(in super::super) fn read_batch(&self, id: &str) -> Result<PersistedJobBatch, String> {
        validate_store_id(id)?;
        let path = self
            .root()
            .join("launch-batches")
            .join(format!("{id}.json"));
        let bytes = fs::read(&path).map_err(|_| "job batch does not exist".to_owned())?;
        serde_json::from_slice(&bytes).map_err(|error| format!("decode job batch: {error}"))
    }

    pub(in super::super) fn write_launch_draft(
        &self,
        owner: &str,
        draft: &JobLaunchDraft,
    ) -> Result<(), String> {
        let directory = self.root().join("launch-drafts");
        fs::create_dir_all(&directory)
            .map_err(|error| format!("create launch draft directory: {error}"))?;
        let path = self.launch_draft_path(&draft.id.0)?;
        write_json_atomic(
            &path,
            &PersistedLaunchDraft {
                owner: owner.to_owned(),
                draft: draft.clone(),
            },
        )
    }

    pub(in super::super) fn read_launch_draft(
        &self,
        id: &str,
    ) -> Result<PersistedLaunchDraft, String> {
        let path = self.launch_draft_path(id)?;
        let bytes = fs::read(&path).map_err(|_| "launch draft does not exist".to_owned())?;
        serde_json::from_slice(&bytes).map_err(|error| format!("decode launch draft: {error}"))
    }

    pub(in super::super) fn launch_draft_path(&self, id: &str) -> Result<PathBuf, String> {
        validate_store_id(id)?;
        Ok(self.root().join("launch-drafts").join(format!("{id}.json")))
    }

    pub fn list(&self) -> Result<Vec<JobSummary>, String> {
        // A slow filesystem must not hold up admission or cancellation.
        let snapshots: Vec<_> = self
            .lock()?
            .values()
            .map(|job| (job.summary.clone(), job.monitor.clone()))
            .collect();
        let mut jobs = Vec::with_capacity(snapshots.len());
        for (mut summary, monitor) in snapshots {
            if let Ok(mut monitor) = monitor.lock() {
                let _ = monitor.poll();
                summary.last_heartbeat_at_ms = monitor.last_heartbeat_at_ms;
            }
            jobs.push(self.projected_summary(summary));
        }
        jobs.sort_by_key(|job| std::cmp::Reverse(job.submitted_at_ms));
        Ok(jobs)
    }

    pub fn active_job_ids(&self) -> Result<HashSet<String>, String> {
        Ok(self
            .lock()?
            .iter()
            .filter(|(_, job)| !job.summary.state.terminal())
            .map(|(id, _)| id.clone())
            .collect())
    }

    pub fn detail(&self, id: &str) -> Result<JobDetail, String> {
        let job = self
            .lock()?
            .get(id)
            .cloned()
            .ok_or_else(|| "job does not exist".to_owned())?;
        let directory = self.root().join(id);
        let result_path = directory.join("result.json");
        let result = result_path
            .is_file()
            .then(|| {
                read_json(&result_path).and_then(|value| {
                    decode_legacy_result(
                        self.legacy_definitions(),
                        &job.manifest.definition_id,
                        value,
                    )
                })
            })
            .transpose()?;
        let viewer_links = viewer_links(self.legacy_definitions(), &job.summary, result.as_ref());
        Ok(JobDetail {
            summary: self.projected_summary(job.summary),
            manifest: job.manifest,
            result,
            // Diagnostics have dedicated paged endpoints. Keeping them out of ordinary detail
            // makes selection cheap and ensures collapsed browser panels are genuinely lazy.
            lifecycle: Vec::new(),
            stdout: String::new(),
            stderr: String::new(),
            cleanup: directory
                .join("cleanup/status.json")
                .is_file()
                .then(|| read_json(&directory.join("cleanup/status.json")))
                .transpose()?,
            viewer_links,
        })
    }

    pub fn progress(&self, id: &str) -> Result<Option<JobRunProgress>, String> {
        let monitor = self
            .lock()?
            .get(id)
            .map(|job| job.monitor.clone())
            .ok_or_else(|| "job does not exist".to_owned())?;
        let mut monitor = monitor
            .lock()
            .map_err(|_| "job progress monitor lock was poisoned".to_owned())?;
        monitor.poll()?;
        let offset = monitor.tail.offset();
        let corrupt_lines = monitor.tail.corrupt_lines();
        let Some(progress) = monitor.fold.progress() else {
            return Ok(None);
        };
        let phases = progress
            .phases
            .into_iter()
            .map(|phase| {
                let tiles = phase
                    .tiles
                    .into_iter()
                    .map(|tile| {
                        Ok(JobProgressTile {
                            index: tile.index.map(|index| index as u64),
                            state: match tile.state {
                                blockflow_progress::TileState::Pending => JobTileState::Pending,
                                blockflow_progress::TileState::Running => JobTileState::Running,
                                blockflow_progress::TileState::Computed => JobTileState::Computed,
                                blockflow_progress::TileState::ShortCircuited => {
                                    JobTileState::ShortCircuited
                                }
                            },
                            operations: tile.ops,
                        })
                    })
                    .collect::<Result<Vec<_>, String>>()?;
                Ok(JobPhaseProgress {
                    phase: u32::try_from(phase.phase)
                        .map_err(|_| "job progress phase exceeds the wire contract")?,
                    admitted: phase.admitted,
                    completed: phase.done,
                    total: phase.total,
                    percent: phase.percent,
                    tiles,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(Some(JobRunProgress {
            stream_offset: offset,
            corrupt_lines,
            percent: progress.percent,
            work: progress.work,
            elapsed_ms: progress.elapsed_ms,
            eta_ms: progress.eta_ms,
            outcome: progress.outcome.map(|outcome| format!("{outcome:?}")),
            events_dropped: progress.events_dropped,
            detail_complete: progress.detail_complete,
            phases,
        }))
    }

    pub fn events(&self, id: &str, since: u64, limit: usize) -> Result<JobEventPage, String> {
        let monitor = self
            .lock()?
            .get(id)
            .map(|job| job.monitor.clone())
            .ok_or_else(|| "job does not exist".to_owned())?;
        let mut monitor = monitor
            .lock()
            .map_err(|_| "job progress monitor lock was poisoned".to_owned())?;
        monitor.poll()?;
        let events = monitor
            .events
            .iter()
            .filter(|(sequence, _)| *sequence >= since)
            .take(limit.clamp(1, 1_000))
            .cloned()
            .collect::<Vec<_>>();
        let next_sequence = events
            .last()
            .map_or(since, |(sequence, _)| sequence.saturating_add(1));
        Ok(JobEventPage {
            events: events
                .into_iter()
                .map(|(sequence, event)| SequencedJobExecutionEvent { sequence, event })
                .collect(),
            next_sequence,
        })
    }

    pub fn log(
        &self,
        id: &str,
        stream: &str,
        offset: u64,
        limit: usize,
    ) -> Result<JobLogSlice, String> {
        if !self.lock()?.contains_key(id) {
            return Err("job does not exist".into());
        }
        let filename = match stream {
            "stdout" => "stdout.log",
            "stderr" => "stderr.log",
            _ => return Err("unknown job log stream".into()),
        };
        read_log_slice(
            &self.root().join(id).join(filename),
            offset,
            limit.clamp(1, 1024 * 1024),
        )
    }

    pub fn artifact_path(&self, id: &str, name: &str) -> Result<PathBuf, String> {
        if !self.lock()?.contains_key(id) {
            return Err("job does not exist".into());
        }
        let relative = Path::new(name);
        if name.is_empty()
            || relative.components().count() != 1
            || !matches!(relative.components().next(), Some(Component::Normal(_)))
        {
            return Err("invalid job artifact name".into());
        }
        let path = self.root().join(id).join("artifacts").join(relative);
        if !path.is_file() {
            return Err("job artifact does not exist".into());
        }
        Ok(path)
    }

    /// Claim the single Accepted -> Starting transition, or continue an already claimed deferred
    /// launch. This is the only entry to execution, so task creation and backend submission cannot
    /// race through independent check-then-act paths.
    pub(crate) fn claim_execution_start(&self, id: &str, message: &str) -> Result<(), String> {
        let state = self
            .lock()?
            .get(id)
            .map(|job| job.summary.state)
            .ok_or("job disappeared")?;
        match state {
            JobLifecycleState::Accepted => {
                self.update(id, JobEvent::Start, "admission", 0, 1, message)
            }
            JobLifecycleState::Starting => self.update_progress(id, "admission", 0, 1, message),
            _ => Err(format!("job cannot enter execution from {state:?}")),
        }
    }

    /// The sole in-memory projection mutation boundary. The next projection is constructed on a
    /// clone and committed while the per-store state lock serializes transitions; memory becomes
    /// visible only after the durable projection and lifecycle event are complete.
    pub(crate) fn commit_summary_change<R>(
        &self,
        id: &str,
        phase: Option<&str>,
        message: Option<&str>,
        actor: Option<&str>,
        mutate: impl FnOnce(&StoredJob, &mut JobSummary) -> Result<R, String>,
    ) -> Result<R, String> {
        let mut jobs = self.lock()?;
        let job = jobs.get_mut(id).ok_or("job disappeared")?;
        let mut next = job.summary.clone();
        let result = mutate(job, &mut next)?;
        if next == job.summary {
            // A preceding durable transition may have committed while its projection publication
            // failed. Re-publish even a no-op retry so the snapshot can catch up instead of
            // remaining stale forever.
            drop(jobs);
            self.notify().map_err(|error| error.to_string())?;
            return Ok(result);
        }
        commit_projection_transition(&self.root(), &next, phase, message, actor)?;
        job.summary = next;
        drop(jobs);
        self.notify().map_err(|error| error.to_string())?;
        Ok(result)
    }

    pub(in super::super) fn update(
        &self,
        id: &str,
        event: JobEvent,
        phase: &str,
        completed: u64,
        total: u64,
        message: &str,
    ) -> Result<(), String> {
        self.commit_summary_change(id, Some(phase), Some(message), None, |job, next| {
            if matches!(event, JobEvent::Start | JobEvent::ExecutionStarted)
                && job.cancel.load(Ordering::Acquire)
            {
                return Err("cancelled".into());
            }
            let state = JobStateMachine::apply(next.state, event)
                .map_err(|error| format!("{error}: {:?} cannot apply {:?}", next.state, event))?;
            next.state = state;
            if matches!(
                state,
                JobLifecycleState::Starting | JobLifecycleState::Running
            ) && next.started_at_ms.is_none()
            {
                next.started_at_ms = Some(now_ms());
            }
            if state.terminal() {
                next.finished_at_ms = Some(now_ms());
            }
            if !matches!(
                state,
                JobLifecycleState::Failed
                    | JobLifecycleState::Lost
                    | JobLifecycleState::CleanupFailed
            ) {
                next.error = None;
            }
            next.progress = JobProgress {
                phase: phase.into(),
                completed,
                total,
                message: message.into(),
            };
            Ok(())
        })
    }

    /// Persist frequently changing progress without turning each sample into a lifecycle event.
    /// Lifecycle entries describe state/phase transitions; progress is the latest snapshot.
    pub(in super::super) fn update_progress(
        &self,
        id: &str,
        phase: &str,
        completed: u64,
        total: u64,
        message: &str,
    ) -> Result<(), String> {
        self.commit_summary_change(id, None, None, None, |job, next| {
            if job.cancel.load(Ordering::Acquire) {
                return Err("cancelled".into());
            }
            next.progress = JobProgress {
                phase: phase.into(),
                completed,
                total,
                message: message.into(),
            };
            Ok(())
        })
    }
}
