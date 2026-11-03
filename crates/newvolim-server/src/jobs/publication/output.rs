use crate::jobs::definitions::model::JobDefinitionDescriptor;
use crate::jobs::definitions::registry::DefinitionRegistry;
use crate::jobs::repository::artifact_ownership::{
    cleanup_separate_output, publish_separate_output, stable_output_dataset_name,
    validate_output_paths,
};
use crate::jobs::repository::domain::{
    DatasetPublication, DatasetPublicationPhase, JobOutputRoot, ResolvedJobInput,
    ResolvedSeparateOutput,
};
use crate::jobs::repository::lifecycle::commit_projection_transition;
use crate::jobs::repository::output_reservation::{
    canonical_reservation_record, create_durable_reservation, durable_reservation_path,
    quarantine_output_reservation, DurableOutputReservation, OutputReservationGuard,
    ORPHAN_GRACE_MS as OUTPUT_RESERVATION_ORPHAN_GRACE_MS,
};
use crate::jobs::repository::persistence::{
    now_ms, read_json, remove_file_durable, write_json_atomic,
};
use newvolim_protocol::{
    JobEvent, JobOutputConflictPolicy, JobOutputTarget, JobProgress, JobStateMachine, JobSubmission,
};
use newvolim_protocol::{JobLifecycleState, JobManifest, JobSummary};
use serde_json::Value;
use std::collections::HashMap;
use std::path::Component;
use std::sync::{atomic::AtomicBool, Arc, Mutex};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    sync::atomic::Ordering,
};

use super::embedded::{JobPublication, PublicationPort};

/// Definition metadata needed to resolve and publish job outputs. Publication orchestration
/// receives this capability explicitly rather than reaching into store composition.
#[derive(Clone, Copy)]
pub(crate) struct PublicationDefinitionAuthority {
    registry: &'static DefinitionRegistry,
}

impl PublicationDefinitionAuthority {
    pub(crate) const fn new(registry: &'static DefinitionRegistry) -> Self {
        Self { registry }
    }

    fn output_descriptor(self, definition_id: &str) -> Result<JobDefinitionDescriptor, String> {
        self.registry.descriptor(definition_id)
    }

    fn persisted_job_mutates_input(self, manifest: &JobManifest) -> bool {
        self.registry
            .persisted_descriptor(&manifest.definition_id, manifest.definition_version)
            .is_ok_and(|definition| definition.mutates_input(&manifest.output))
    }
}

pub(crate) trait OutputPublicationPort:
    PublicationPort + Clone + Send + Sync + 'static
{
    fn publication_definitions(&self) -> PublicationDefinitionAuthority;
    fn configured_output_root(&self, id: &str) -> Option<&JobOutputRoot>;
    fn output_reservations(&self) -> Arc<Mutex<HashMap<PathBuf, String>>>;
    fn output_reservation_root(&self) -> &Path;
    fn active_job_ids(&self) -> Result<HashSet<String>, String>;
    fn notify_dataset_changed(&self, manifest: &JobManifest, root: &Path) -> Result<(), String>;
    fn with_publication_job<R>(
        &self,
        id: &str,
        action: impl FnOnce(&JobManifest, &AtomicBool, &mut JobSummary) -> Result<R, String>,
    ) -> Result<R, String>;
}

pub(crate) struct JobOutputPublication<'a, P>(&'a P);

impl<'a, P> JobOutputPublication<'a, P> {
    pub(crate) fn new(store: &'a P) -> Self {
        Self(store)
    }
}

impl<'a, P: OutputPublicationPort> JobOutputPublication<'a, P> {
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
        let configured_root = self
            .0
            .configured_output_root(configured_root_id)
            .ok_or_else(|| {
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
            let output_reservations = self.0.output_reservations();
            let mut reservations = output_reservations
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
                    create_durable_reservation(self.0.output_reservation_root(), path, job_id)?;
                reservation_file = Some(file);
                already_reserved = existing;
                reservations.insert(path.clone(), job_id.to_owned());
            }
        }
        Ok(OutputReservationGuard {
            reservations: self.0.output_reservations(),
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
            let descriptor = self
                .0
                .publication_definitions()
                .output_descriptor(&request.definition_id)?;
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
        let output_reservations = self.0.output_reservations();
        let mut reservations = output_reservations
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
            match create_durable_reservation(self.0.output_reservation_root(), path, job_id) {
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
        let output_reservations = self.0.output_reservations();
        let mut reservations = output_reservations
            .lock()
            .map_err(|_| "output reservation lock was poisoned".to_owned())?;
        let mut released = reservations
            .iter()
            .filter(|(_, owner)| matches(owner))
            .map(|(path, _)| path.clone())
            .collect::<Vec<_>>();
        // Recovery can run before the in-memory reservation index is reconstructed. Treat the
        // durable records as authoritative and fold matching owners into the same release.
        if let Ok(entries) = fs::read_dir(self.0.output_reservation_root()) {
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
            let durable = durable_reservation_path(self.0.output_reservation_root(), destination);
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
        let active_ids = self.0.active_job_ids()?;
        let entries = fs::read_dir(self.0.output_reservation_root())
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
                    quarantine_output_reservation(self.0.output_reservation_root(), &path)?;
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
            if let Ok(mut in_memory) = self.0.output_reservations().lock() {
                if in_memory.get(&reservation.destination) == Some(&reservation.job_id) {
                    in_memory.remove(&reservation.destination);
                }
            }
            removed += 1;
        }
        Ok(removed)
    }

    pub(crate) fn start_output_reservation_reaper(&self) {
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let store = self.0.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
            interval.tick().await;
            loop {
                interval.tick().await;
                if let Err(error) =
                    JobOutputPublication::new(&store).reap_stale_output_reservations()
                {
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
            .configured_output_root(&output.configured_root_id)
            .ok_or_else(|| {
                format!(
                    "separate output root {:?} is no longer configured",
                    output.configured_root_id
                )
            })
    }

    pub(in super::super) fn finish_succeeded_from_result(&self, id: &str) -> Result<(), String> {
        let result_path = self.0.root().join(id).join("result.json");
        let mut result: Value = read_json(&result_path)?;
        let resolved: ResolvedJobInput =
            read_json(&self.0.root().join(id).join("launch/input.json"))?;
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
            && self.0.with_publication_job(id, |manifest, _, _| {
                Ok(self
                    .0
                    .publication_definitions()
                    .persisted_job_mutates_input(manifest))
            })?;
        let review_required = result
            .get("reviewRequired")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if changed_in_place && !review_required {
            // Evict cached sessions before anyone can observe the success and reload.
            self.0.with_publication_job(id, |manifest, _, _| {
                self.0
                    .notify_dataset_changed(manifest, &resolved.input_root)
            })?;
        }
        if review_required {
            self.0.with_publication_job(id, |_, cancel, summary| {
                ensure_publishable(cancel, summary)?;
                let mut next = summary.clone();
                next.state = JobStateMachine::apply(next.state, JobEvent::ReviewReady)
                    .map_err(str::to_owned)?;
                next.finished_at_ms = None;
                next.progress = JobProgress {
                    phase: "review".into(),
                    completed: 1,
                    total: 1,
                    message: "Result is ready for review before publication".into(),
                };
                commit_projection_transition(
                    self.0.root(),
                    &next,
                    Some("review"),
                    Some("Result is ready for review before publication"),
                    None,
                )?;
                *summary = next;
                Ok(())
            })?;
            self.0.notify()?;
            return Ok(());
        }
        let awaiting_publication = resolved.separate_output.is_some();
        self.0.with_publication_job(id, |_, cancel, summary| {
            ensure_publishable(cancel, summary)?;
            if let Some(output) = &resolved.separate_output {
                let prepared = JobPublication::persist_publication_intent(self.0, id, output)?;
                publish_separate_output(self.output_root_for(output)?, output, id)?;
                JobPublication::mark_publication_installed(self.0, id, prepared)?;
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
            let mut next = summary.clone();
            if awaiting_publication {
                next.state = JobStateMachine::apply(next.state, JobEvent::PublicationStarted)
                    .map_err(str::to_owned)?;
            } else {
                next.state = JobStateMachine::apply(next.state, JobEvent::Succeeded)
                    .map_err(str::to_owned)?;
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
                self.0.root(),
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
            *summary = next;
            Ok(())
        })?;
        let publication = if awaiting_publication {
            let installed = read_json(&self.0.root().join(id).join("publication.json"))?;
            Some(JobPublication::mark_publication_ready(
                self.0, id, installed,
            )?)
        } else {
            None
        };
        if let Some(publication) = publication {
            JobPublication::notify_publication(self.0, publication);
        }
        self.0.notify()?;
        Ok(())
    }

    /// Roll back the filesystem installation and its durable intent as one ordered operation.
    /// The intent remains when output cleanup fails, so recovery never mistakes a partially
    /// cleaned destination for a fresh attempt.  Once cleanup is durable, retaining `Installed`
    /// would instead resurrect a failed publication on restart, so retire it before returning.
    pub(crate) fn rollback_installed_publication(
        &self,
        id: &str,
        output: &ResolvedSeparateOutput,
    ) -> Result<(), String> {
        let intent = self.0.root().join(id).join("publication.json");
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

fn ensure_publishable(cancel: &AtomicBool, summary: &JobSummary) -> Result<(), String> {
    if cancel.load(Ordering::Acquire)
        || matches!(
            summary.state,
            JobLifecycleState::Cancelling
                | JobLifecycleState::Cleaning
                | JobLifecycleState::CleanupFailed
        )
    {
        Err("cancelled".into())
    } else {
        Ok(())
    }
}
