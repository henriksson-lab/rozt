//! Canonical durable job repository and projection-notification state.

use super::persistence::write_json_atomic;
use super::records::StoredJob;
use crate::jobs::definitions::registry::DefinitionRegistry;
use crate::jobs::repository::legacy_result::LegacyDefinitionAuthority;
use crate::versioned_document::next_durable_revision;
use newvolim_protocol::{JobId, JobProjectionEvent, JobSummary};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
};
use tokio::sync::broadcast;

#[derive(Debug)]
pub(crate) enum ProjectionPublicationError {
    LockPoisoned(&'static str),
    RevisionExhausted,
    Persist(String),
}

impl std::fmt::Display for ProjectionPublicationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::LockPoisoned(owner) => write!(formatter, "{owner} lock was poisoned"),
            Self::RevisionExhausted => formatter.write_str("projection revision is exhausted"),
            Self::Persist(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for ProjectionPublicationError {}

/// Definition capabilities used by durable repository projections and compatibility decoding.
/// The repository receives this authority from composition instead of discovering the global
/// registry through its parent module.
#[derive(Clone, Copy)]
pub(crate) struct RepositoryDefinitionAuthority {
    registry: &'static DefinitionRegistry,
}

impl RepositoryDefinitionAuthority {
    pub(crate) const fn new(registry: &'static DefinitionRegistry) -> Self {
        Self { registry }
    }

    fn supports_pause(self, definition_id: &str) -> bool {
        self.registry
            .descriptor(definition_id)
            .map(|descriptor| descriptor.supports_pause)
            .unwrap_or(false)
    }

    fn legacy(self) -> LegacyDefinitionAuthority {
        LegacyDefinitionAuthority::new(self.registry)
    }
}

#[derive(Clone)]
pub(crate) struct JobRepository {
    definitions: RepositoryDefinitionAuthority,
    root: Arc<PathBuf>,
    jobs: Arc<Mutex<HashMap<String, StoredJob>>>,
    launch_state_lock: Arc<Mutex<()>>,
    notification_revision: Arc<AtomicU64>,
    notification_lock: Arc<Mutex<()>>,
    projection_events: broadcast::Sender<JobProjectionEvent>,
    projection_snapshot: Arc<Mutex<HashMap<String, JobSummary>>>,
}

impl JobRepository {
    pub(crate) fn new(
        definitions: RepositoryDefinitionAuthority,
        root: PathBuf,
        projection_revision: u64,
        projection_events: broadcast::Sender<JobProjectionEvent>,
    ) -> Self {
        Self {
            definitions,
            root: Arc::new(root),
            jobs: Default::default(),
            launch_state_lock: Default::default(),
            notification_revision: Arc::new(AtomicU64::new(projection_revision)),
            notification_lock: Default::default(),
            projection_events,
            projection_snapshot: Default::default(),
        }
    }

    pub(crate) fn root(&self) -> &Path {
        self.root.as_ref()
    }

    pub(crate) fn launch_state_lock(&self) -> &Mutex<()> {
        self.launch_state_lock.as_ref()
    }

    pub(crate) fn legacy_definitions(&self) -> LegacyDefinitionAuthority {
        self.definitions.legacy()
    }

    pub(crate) fn lock(
        &self,
    ) -> Result<std::sync::MutexGuard<'_, HashMap<String, StoredJob>>, String> {
        self.jobs
            .lock()
            .map_err(|_| "job store lock was poisoned".into())
    }

    pub(crate) fn projected_summary(&self, mut summary: JobSummary) -> JobSummary {
        let supports_pause = self.definitions.supports_pause(&summary.definition_id);
        summary.capabilities = summary.state.capabilities(supports_pause);
        summary
    }

    pub(crate) fn subscribe_projection(&self) -> broadcast::Receiver<JobProjectionEvent> {
        self.projection_events.subscribe()
    }

    pub(crate) fn job_projection(&self) -> Result<JobProjectionEvent, String> {
        let jobs = self.lock()?;
        let mut upserts = jobs
            .values()
            .map(|job| self.projected_summary(job.summary.clone()))
            .collect::<Vec<_>>();
        drop(jobs);
        upserts.sort_by_key(|job| std::cmp::Reverse(job.submitted_at_ms));
        Ok(JobProjectionEvent {
            revision: self.notification_revision(),
            upserts,
            removals: Vec::new(),
            dataset_changes: Vec::new(),
        })
    }

    pub(crate) fn notification_revision(&self) -> u64 {
        self.notification_revision.load(Ordering::Acquire)
    }

    pub(crate) fn notify(&self) -> Result<(), ProjectionPublicationError> {
        let _notification_guard = self
            .notification_lock
            .lock()
            .map_err(|_| ProjectionPublicationError::LockPoisoned("projection notification"))?;
        let current = self
            .lock()
            .map_err(|_| ProjectionPublicationError::LockPoisoned("job repository"))
            .map(|jobs| {
                jobs.iter()
                    .map(|(id, job)| (id.clone(), self.projected_summary(job.summary.clone())))
                    .collect::<HashMap<_, _>>()
            })?;
        let mut previous = self
            .projection_snapshot
            .lock()
            .map_err(|_| ProjectionPublicationError::LockPoisoned("projection snapshot"))?;
        let mut upserts = current
            .iter()
            .filter(|(id, summary)| previous.get(*id) != Some(*summary))
            .map(|(_, summary)| summary.clone())
            .collect::<Vec<_>>();
        upserts.sort_by_key(|summary| std::cmp::Reverse(summary.submitted_at_ms));
        let mut removals = previous
            .keys()
            .filter(|id| !current.contains_key(*id))
            .cloned()
            .map(JobId)
            .collect::<Vec<_>>();
        removals.sort_by(|left, right| left.0.cmp(&right.0));
        let revision = next_durable_revision(self.notification_revision.load(Ordering::Acquire))
            .map_err(|_| ProjectionPublicationError::RevisionExhausted)?;
        write_json_atomic(&self.root().join("projection-revision.json"), &revision)
            .map_err(ProjectionPublicationError::Persist)?;
        self.notification_revision
            .store(revision, Ordering::Release);
        *previous = current;
        let _ = self.projection_events.send(JobProjectionEvent {
            revision,
            upserts,
            removals,
            dataset_changes: Vec::new(),
        });
        Ok(())
    }

    pub(crate) fn publish_dataset_change(
        &self,
        change: newvolim_protocol::DatasetChangeEvent,
    ) -> Result<(), ProjectionPublicationError> {
        let _notification_guard = self
            .notification_lock
            .lock()
            .map_err(|_| ProjectionPublicationError::LockPoisoned("projection notification"))?;
        let revision = next_durable_revision(self.notification_revision.load(Ordering::Acquire))
            .map_err(|_| ProjectionPublicationError::RevisionExhausted)?;
        write_json_atomic(&self.root().join("projection-revision.json"), &revision)
            .map_err(ProjectionPublicationError::Persist)?;
        self.notification_revision
            .store(revision, Ordering::Release);
        let _ = self.projection_events.send(JobProjectionEvent {
            revision,
            upserts: Vec::new(),
            removals: Vec::new(),
            dataset_changes: vec![change],
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static EMPTY_DEFINITIONS: DefinitionRegistry = DefinitionRegistry { entries: &[] };

    fn repository(root: PathBuf, revision: u64) -> JobRepository {
        let (events, _) = broadcast::channel(4);
        JobRepository::new(
            RepositoryDefinitionAuthority::new(&EMPTY_DEFINITIONS),
            root,
            revision,
            events,
        )
    }

    #[test]
    fn projection_revision_exhaustion_is_explicit_and_does_not_wrap() {
        let temp = tempfile::tempdir().unwrap();
        let repository = repository(temp.path().to_owned(), u64::MAX);
        assert!(matches!(
            repository.notify(),
            Err(ProjectionPublicationError::RevisionExhausted)
        ));
        assert_eq!(repository.notification_revision(), u64::MAX);
    }

    #[test]
    fn projection_persist_failure_does_not_publish_or_advance_memory() {
        let temp = tempfile::tempdir().unwrap();
        let blocker = temp.path().join("not-a-directory");
        std::fs::write(&blocker, b"block projection directory creation").unwrap();
        let repository = repository(blocker.join("jobs"), 41);
        let mut events = repository.subscribe_projection();
        assert!(matches!(
            repository.notify(),
            Err(ProjectionPublicationError::Persist(_))
        ));
        assert_eq!(repository.notification_revision(), 41);
        assert!(events.try_recv().is_err());
    }
}
