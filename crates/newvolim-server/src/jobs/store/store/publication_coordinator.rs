use super::{
    HashSet, JobEvent, JobOutputConflictPolicy, JobOutputTarget, JobProgress, JobStateMachine,
    JobStore, JobSubmission, Ordering, Path, PathBuf, Value, cleanup_separate_output,
    commit_projection_transition, fs, publish_separate_output, stable_output_dataset_name,
    validate_output_paths,
};
use crate::jobs::store::definition_model::JobDefinitionDescriptor;
use crate::jobs::store::definition_registry::{DEFINITION_REGISTRY, definition_descriptor};
use crate::jobs::store::model::{
    DatasetPublication, DatasetPublicationPhase, JobOutputRoot, ResolvedJobInput,
    ResolvedSeparateOutput,
};
use crate::jobs::store::output_reservation::{
    DurableOutputReservation, ORPHAN_GRACE_MS as OUTPUT_RESERVATION_ORPHAN_GRACE_MS,
    OutputReservationGuard, canonical_reservation_record, create_durable_reservation,
    durable_reservation_path, quarantine_output_reservation,
};
use crate::jobs::store::persistence::{now_ms, read_json, remove_file_durable, write_json_atomic};
use newvolim_protocol::JobLifecycleState;
use std::ops::Deref;
use std::path::Component;

pub(super) struct JobOutputPublication<'a>(&'a JobStore);

impl<'a> JobOutputPublication<'a> {
    pub(super) fn new(store: &'a JobStore) -> Self {
        Self(store)
    }
}

impl Deref for JobOutputPublication<'_> {
    type Target = JobStore;

    fn deref(&self) -> &Self::Target {
        self.0
    }
}

impl<'a> JobOutputPublication<'a> {
    pub(in super::super) fn resolve_separate_output(
        &self,
        descriptor: JobDefinitionDescriptor,
        target: &JobOutputTarget,
        job_id: &str,
        input_root: &Path,
    ) -> Result<Option<ResolvedSeparateOutput>, String> {
        let JobOutputTarget::SeparateDataset {
            configured_root_id,
            relative_name,
            conflict_policy,
        } = target
        else {
            return Ok(None);
        };
        if !descriptor.allows_separate_output {
            return Err("dataset inspection does not publish a dataset output".into());
        }
        let configured_root = self.output_roots.get(configured_root_id).ok_or_else(|| {
            format!("job output root {configured_root_id:?} is not configured on this server")
        })?;
        let relative = Path::new(relative_name);
        if relative_name.is_empty()
            || relative.is_absolute()
            || relative
                .components()
                .any(|component| !matches!(component, Component::Normal(_)))
        {
            return Err("separate output name must be a non-empty relative path".into());
        }
        let leaf = relative
            .file_name()
            .and_then(|value| value.to_str())
            .ok_or("separate output name must end in valid UTF-8")?;
        let valid_suffix = leaf.ends_with(descriptor.separate_output_suffix);
        if !valid_suffix {
            return Err(format!(
                "separate output name must end in {}",
                descriptor.separate_output_suffix
            ));
        }
        let destination_root = configured_root.path.join(relative);
        if destination_root.starts_with(input_root) || input_root.starts_with(&destination_root) {
            return Err(
                "separate output must not contain or be contained by its input dataset".into(),
            );
        }
        if *conflict_policy == JobOutputConflictPolicy::Fail && destination_root.exists() {
            return Err(format!(
                "separate output already exists: {configured_root_id}/{relative_name}"
            ));
        }
        let parent = destination_root
            .parent()
            .ok_or("separate output has no parent directory")?;
        let staging_root = parent.join(format!(".{leaf}.rozt-{job_id}.partial"));
        let backup_root = parent.join(format!(".{leaf}.rozt-{job_id}.backup"));
        let capability = validate_output_paths(
            configured_root,
            parent,
            [&destination_root, &staging_root, &backup_root],
            false,
        )?;
        let occupied = match capability.as_ref() {
            Some(capability) => {
                capability.child_exists(
                    staging_root
                        .file_name()
                        .ok_or("separate output staging has no child name")?,
                )? || capability.child_exists(
                    backup_root
                        .file_name()
                        .ok_or("separate output backup has no child name")?,
                )?
            }
            None => staging_root.exists() || backup_root.exists(),
        };
        if occupied {
            return Err("separate output staging for this job already exists".into());
        }
        Ok(Some(ResolvedSeparateOutput {
            configured_root_id: configured_root_id.clone(),
            staging_root,
            destination_root,
            backup_root,
            // Dataset discovery names datasets relative to each configured root. Keep job links
            // under that same identity rule so a freshly published output opens immediately.
            dataset_name: stable_output_dataset_name(relative_name),
            conflict_policy: *conflict_policy,
        }))
    }

    pub(in super::super) fn reserve_output(
        &self,
        job_id: &str,
        output: Option<&ResolvedSeparateOutput>,
    ) -> Result<OutputReservationGuard, String> {
        let path = output.map(|output| output.destination_root.clone());
        let mut already_reserved = false;
        let mut reservation_file = None;
        if let Some(path) = &path {
            let mut reservations = self
                .output_reservations
                .lock()
                .map_err(|_| "output reservation lock was poisoned".to_owned())?;
            if let Some(owner) = reservations.get(path) {
                if owner != job_id {
                    return Err(format!(
                        "output {} is already reserved by job {owner}",
                        path.display()
                    ));
                }
                already_reserved = true;
            } else {
                let (file, existing) =
                    create_durable_reservation(&self.output_reservation_root, path, job_id)?;
                reservation_file = Some(file);
                already_reserved = existing;
                reservations.insert(path.clone(), job_id.to_owned());
            }
        }
        Ok(OutputReservationGuard {
            reservations: self.output_reservations.clone(),
            path,
            reservation_file,
            job_id: job_id.to_owned(),
            committed: already_reserved,
        })
    }

    /// Resolve and reserve every separate output under one mutex before any child is persisted.
    /// A later child cannot observe a partially reserved batch.
    pub fn reserve_batch_outputs(
        &self,
        children: &[(String, JobSubmission, PathBuf)],
    ) -> Result<(), String> {
        let mut planned = Vec::new();
        for (job_id, request, input_root) in children {
            let descriptor = definition_descriptor(&request.definition_id)?;
            if let Some(output) =
                self.resolve_separate_output(descriptor, &request.output, job_id, input_root)?
            {
                planned.push((output.destination_root, job_id.clone()));
            }
        }
        planned.sort_by(|left, right| left.0.cmp(&right.0));
        if planned.windows(2).any(|pair| pair[0].0 == pair[1].0) {
            return Err("two batch children resolve to the same output destination".into());
        }
        let mut reservations = self
            .output_reservations
            .lock()
            .map_err(|_| "output reservation lock was poisoned".to_owned())?;
        for (path, _) in &planned {
            if let Some(owner) = reservations.get(path) {
                return Err(format!(
                    "output {} is already reserved by job {owner}",
                    path.display()
                ));
            }
        }
        let mut created_files = Vec::new();
        for (path, job_id) in &planned {
            match create_durable_reservation(&self.output_reservation_root, path, job_id) {
                Ok((file, false)) => created_files.push(file),
                Ok((_, true)) => {}
                Err(message) => {
                    for file in created_files {
                        let _ = fs::remove_file(file);
                    }
                    return Err(message);
                }
            }
        }
        reservations.extend(planned);
        Ok(())
    }

    pub fn release_batch_output_reservations(&self, ids: &[String]) -> Result<(), String> {
        let owners = ids.iter().map(String::as_str).collect::<HashSet<_>>();
        self.release_output_reservations_matching(|owner| owners.contains(owner))
    }

    pub(in super::super) fn release_output_reservation(&self, id: &str) -> Result<(), String> {
        self.release_output_reservations_matching(|owner| owner == id)
    }

    fn release_output_reservations_matching(
        &self,
        matches: impl Fn(&str) -> bool,
    ) -> Result<(), String> {
        let mut reservations = self
            .output_reservations
            .lock()
            .map_err(|_| "output reservation lock was poisoned".to_owned())?;
        let mut released = reservations
            .iter()
            .filter(|(_, owner)| matches(owner))
            .map(|(path, _)| path.clone())
            .collect::<Vec<_>>();
        // Recovery can run before the in-memory reservation index is reconstructed. Treat the
        // durable records as authoritative and fold matching owners into the same release.
        if let Ok(entries) = fs::read_dir(self.output_reservation_root.as_ref()) {
            for entry in entries
                .flatten()
                .filter(|entry| canonical_reservation_record(&entry.path()))
            {
                if let Ok(record) = read_json::<DurableOutputReservation>(&entry.path()) {
                    if matches(&record.job_id) && !released.contains(&record.destination) {
                        released.push(record.destination);
                    }
                }
            }
        }
        for destination in &released {
            let durable = durable_reservation_path(&self.output_reservation_root, destination);
            match remove_file_durable(&durable) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(format!(
                        "durably release output reservation {}: {error}",
                        destination.display()
                    ));
                }
            }
        }
        for destination in released {
            reservations.remove(&destination);
        }
        Ok(())
    }

    /// Reap only reservations whose durable owner is no longer active and whose admission grace
    /// has elapsed. Corrupt records are quarantined visibly instead of being treated as live or
    /// silently ignored. This operation is idempotent and safe to run periodically.
    pub fn reap_stale_output_reservations(&self) -> Result<usize, String> {
        let active_ids = self
            .lock()?
            .iter()
            .filter(|(_, job)| !job.summary.state.terminal())
            .map(|(id, _)| id.clone())
            .collect::<HashSet<_>>();
        let entries = fs::read_dir(self.output_reservation_root.as_ref())
            .map_err(|error| format!("read output reservations: {error}"))?;
        let mut removed = 0;
        for entry in entries {
            let entry = entry.map_err(|error| format!("read output reservation entry: {error}"))?;
            let path = entry.path();
            if !entry
                .file_type()
                .map_err(|error| format!("inspect output reservation: {error}"))?
                .is_file()
            {
                continue;
            }
            if !canonical_reservation_record(&path) {
                continue;
            }
            let reservation = match read_json::<DurableOutputReservation>(&path) {
                Ok(reservation) => reservation,
                Err(error) => {
                    quarantine_output_reservation(&self.output_reservation_root, &path)?;
                    eprintln!(
                        "quarantined corrupt output reservation {}: {error}",
                        path.display()
                    );
                    continue;
                }
            };
            if active_ids.contains(&reservation.job_id)
                || now_ms().saturating_sub(reservation.created_at_ms)
                    < OUTPUT_RESERVATION_ORPHAN_GRACE_MS
            {
                continue;
            }
            remove_file_durable(&path)
                .map_err(|error| format!("remove stale output reservation: {error}"))?;
            if let Ok(mut in_memory) = self.output_reservations.lock() {
                if in_memory.get(&reservation.destination) == Some(&reservation.job_id) {
                    in_memory.remove(&reservation.destination);
                }
            }
            removed += 1;
        }
        Ok(removed)
    }

    pub(super) fn start_output_reservation_reaper(&self) {
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let store = self.0.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
            interval.tick().await;
            loop {
                interval.tick().await;
                if let Err(error) = store.reap_stale_output_reservations() {
                    eprintln!("output reservation maintenance failed: {error}");
                }
            }
        });
    }

    pub(in super::super) fn output_root_for(
        &'_ self,
        output: &ResolvedSeparateOutput,
    ) -> Result<&'a JobOutputRoot, String> {
        self.0
            .output_roots
            .get(&output.configured_root_id)
            .ok_or_else(|| {
                format!(
                    "separate output root {:?} is no longer configured",
                    output.configured_root_id
                )
            })
    }

    pub(in super::super) fn finish_succeeded_from_result(&self, id: &str) -> Result<(), String> {
        let result_path = self.root().join(id).join("result.json");
        let mut result: Value = read_json(&result_path)?;
        let resolved: ResolvedJobInput =
            read_json(&self.root().join(id).join("launch/input.json"))?;
        let message = match (result.get("files"), result.get("bytes")) {
            (Some(files), Some(bytes)) => format!("{files} files, {bytes} bytes"),
            _ => match result.get("addedLevels").and_then(Value::as_array) {
                Some(added) if added.is_empty() => {
                    "The image already has a renderable pyramid; nothing was added".into()
                }
                Some(added) => format!(
                    "Added {} pyramid level{} ({} levels in total)",
                    added.len(),
                    if added.len() == 1 { "" } else { "s" },
                    result.get("levels").and_then(Value::as_u64).unwrap_or(0)
                ),
                None => "Job completed".into(),
            },
        };
        let changed_in_place = resolved.separate_output.is_none()
            && self.lock()?.get(id).is_some_and(|job| {
                DEFINITION_REGISTRY
                    .persisted_descriptor(
                        &job.manifest.definition_id,
                        job.manifest.definition_version,
                    )
                    .is_ok_and(|definition| definition.mutates_input(&job.manifest.output))
            });
        let review_required = result
            .get("reviewRequired")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if changed_in_place && !review_required {
            // Evict cached sessions before anyone can observe the success and reload.
            let dataset = self
                .lock()?
                .get(id)
                .map(|job| job.manifest.input_dataset.clone())
                .ok_or("job disappeared before dataset publication")?;
            let hooks = self.dataset_change_hooks.get().cloned().unwrap_or_default();
            for hook in hooks {
                hook(&dataset, &resolved.input_root)?;
            }
        }
        let mut jobs = self.lock()?;
        let job = jobs.get_mut(id).ok_or("job disappeared")?;
        if job.cancel.load(Ordering::Acquire)
            || matches!(
                job.summary.state,
                JobLifecycleState::Cancelling
                    | JobLifecycleState::Cleaning
                    | JobLifecycleState::CleanupFailed
            )
        {
            return Err("cancelled".into());
        }
        if review_required {
            let mut next = job.summary.clone();
            next.state =
                JobStateMachine::apply(next.state, JobEvent::ReviewReady).map_err(str::to_owned)?;
            next.finished_at_ms = None;
            next.progress = JobProgress {
                phase: "review".into(),
                completed: 1,
                total: 1,
                message: "Result is ready for review before publication".into(),
            };
            commit_projection_transition(
                &self.root(),
                &next,
                Some("review"),
                Some("Result is ready for review before publication"),
                None,
            )?;
            job.summary = next;
            drop(jobs);
            self.notify();
            return Ok(());
        }
        if let Some(output) = &resolved.separate_output {
            let prepared = self.persist_publication_intent(id, output)?;
            publish_separate_output(self.output_root_for(output)?, output, id)?;
            self.mark_publication_installed(id, prepared)?;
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
            if let Err(error) = write_json_atomic(&result_path, &result) {
                self.rollback_installed_publication(id, output)?;
                return Err(error);
            }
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
                "Output is ready; publishing it to the dataset catalog".into()
            } else {
                message.clone()
            },
        };
        let phase = if awaiting_publication {
            "publishing"
        } else {
            "complete"
        };
        let transition_message = if awaiting_publication {
            "Output is ready; publishing it to the dataset catalog"
        } else {
            &message
        };
        if let Err(error) = commit_projection_transition(
            &self.root(),
            &next,
            Some(phase),
            Some(transition_message),
            None,
        ) {
            if let Some(output) = &resolved.separate_output {
                self.rollback_installed_publication(id, output)?;
            }
            return Err(error);
        }
        job.summary = next;
        drop(jobs);
        let publication = if awaiting_publication {
            let installed = read_json(&self.root().join(id).join("publication.json"))?;
            Some(self.mark_publication_ready(id, installed)?)
        } else {
            None
        };
        if let Some(publication) = publication {
            self.notify_publication(publication);
        }
        self.notify();
        Ok(())
    }

    /// Roll back the filesystem installation and its durable intent as one ordered operation.
    /// The intent remains when output cleanup fails, so recovery never mistakes a partially
    /// cleaned destination for a fresh attempt.  Once cleanup is durable, retaining `Installed`
    /// would instead resurrect a failed publication on restart, so retire it before returning.
    pub(in crate::jobs::store) fn rollback_installed_publication(
        &self,
        id: &str,
        output: &ResolvedSeparateOutput,
    ) -> Result<(), String> {
        let intent = self.root().join(id).join("publication.json");
        let publication: DatasetPublication = read_json(&intent)?;
        if publication.phase != DatasetPublicationPhase::Installed {
            return Err("only an installed publication can be rolled back".into());
        }
        cleanup_separate_output(self.output_root_for(output)?, output, id)?;
        if intent.is_file() {
            remove_file_durable(&intent)
                .map_err(|error| format!("retire rolled-back publication intent: {error}"))?;
        }
        Ok(())
    }
}
