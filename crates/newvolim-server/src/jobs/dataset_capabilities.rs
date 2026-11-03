//! Narrow dataset coordination capabilities shared with non-job application paths.
//!
//! The job subsystem owns the underlying lease graph and projection stream, but viewers and
//! dataset mutations must not receive the complete [`JobStore`](super::store::owner::JobStore).

use super::{
    admission::leases::{DatasetLeaseGuard, DatasetLeaseManager},
    repository::owner::{JobRepository, ProjectionPublicationError},
};
use newvolim_protocol::{DatasetChangeEvent, DatasetId};

/// Read-only access to the dataset lease graph.
#[derive(Clone)]
pub(crate) struct DatasetReadLeaseService {
    leases: DatasetLeaseManager,
}

impl DatasetReadLeaseService {
    pub(in crate::jobs) fn new(leases: DatasetLeaseManager) -> Self {
        Self { leases }
    }

    pub(crate) async fn acquire(
        &self,
        datasets: impl IntoIterator<Item = DatasetId>,
    ) -> Result<Vec<DatasetLeaseGuard>, String> {
        self.leases.acquire_reads(datasets).await
    }
}

/// Publication-only access to the dataset-change projection stream.
#[derive(Clone)]
pub(crate) struct DatasetChangePublisher {
    repository: JobRepository,
}

impl DatasetChangePublisher {
    pub(in crate::jobs) fn new(repository: JobRepository) -> Self {
        Self { repository }
    }

    pub(crate) fn publish(
        &self,
        change: DatasetChangeEvent,
    ) -> Result<(), ProjectionPublicationError> {
        self.repository.publish_dataset_change(change)
    }
}
