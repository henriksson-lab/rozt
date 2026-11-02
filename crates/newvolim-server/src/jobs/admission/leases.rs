use newvolim_protocol::{DatasetAccess, DatasetId, PinnedDatasetInput};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tokio::sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock};

pub(crate) enum DatasetLeaseGuard {
    Read { _guard: OwnedRwLockReadGuard<()> },
    Write { _guard: OwnedRwLockWriteGuard<()> },
}

#[derive(Clone, Default)]
pub(crate) struct DatasetLeaseManager {
    pub(crate) locks: Arc<Mutex<HashMap<DatasetId, Arc<RwLock<()>>>>>,
}

impl DatasetLeaseManager {
    pub(crate) async fn acquire_reads(
        &self,
        datasets: impl IntoIterator<Item = DatasetId>,
    ) -> Result<Vec<DatasetLeaseGuard>, String> {
        let mut datasets = datasets.into_iter().collect::<Vec<_>>();
        datasets.sort();
        datasets.dedup();
        let locks = {
            let mut known = self
                .locks
                .lock()
                .map_err(|_| "dataset lease registry lock was poisoned".to_owned())?;
            datasets
                .into_iter()
                .map(|id| known.entry(id).or_default().clone())
                .collect::<Vec<_>>()
        };
        let mut guards = Vec::with_capacity(locks.len());
        for lock in locks {
            guards.push(DatasetLeaseGuard::Read {
                _guard: lock.read_owned().await,
            });
        }
        Ok(guards)
    }

    pub(crate) async fn acquire(
        &self,
        inputs: &[PinnedDatasetInput],
    ) -> Result<Vec<DatasetLeaseGuard>, String> {
        let mut access = inputs
            .iter()
            .map(|input| (input.dataset_id.clone(), input.access.clone()))
            .collect::<Vec<_>>();
        access.sort_by(|left, right| left.0.cmp(&right.0));
        let mut merged = Vec::<(DatasetId, DatasetAccess)>::new();
        for (id, requested) in access {
            if let Some((_, existing)) = merged.last_mut().filter(|(known, _)| *known == id) {
                if matches!(requested, DatasetAccess::Write { .. }) {
                    *existing = requested;
                }
            } else {
                merged.push((id, requested));
            }
        }
        let locks = {
            let mut known = self
                .locks
                .lock()
                .map_err(|_| "dataset lease registry lock was poisoned".to_owned())?;
            merged
                .into_iter()
                .map(|(id, access)| {
                    let lock = known.entry(id).or_default().clone();
                    (lock, access)
                })
                .collect::<Vec<_>>()
        };
        let mut guards = Vec::with_capacity(locks.len());
        for (lock, access) in locks {
            guards.push(match access {
                DatasetAccess::Read => DatasetLeaseGuard::Read {
                    _guard: lock.read_owned().await,
                },
                DatasetAccess::Write { .. } => DatasetLeaseGuard::Write {
                    _guard: lock.write_owned().await,
                },
            });
        }
        Ok(guards)
    }
}
