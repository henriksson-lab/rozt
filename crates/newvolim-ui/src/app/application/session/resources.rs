//! Dataset-tab lifetimes and authority-keyed decoded-resource ownership.

use crate::app::services::dataset_resource_pool::DatasetResourcePool;
use crate::app::services::dataset_tab_session::DatasetTabRegistry;
use leptos::prelude::{LocalStorage, StoredValue, UpdateValue, WithValue};

/// The independently lived resource bundle composed by a browser session.
///
/// Registry and cache mutations stay behind closure boundaries so views cannot replace either
/// owner or retain mutable references beyond one synchronous operation.
#[derive(Clone, Copy)]
pub(in crate::app) struct SessionResources {
    tabs: StoredValue<DatasetTabRegistry, LocalStorage>,
    datasets: StoredValue<DatasetResourcePool, LocalStorage>,
}

impl SessionResources {
    pub(in crate::app) fn new() -> Self {
        Self {
            tabs: StoredValue::new_local(DatasetTabRegistry::default()),
            datasets: StoredValue::new_local(DatasetResourcePool::default()),
        }
    }

    pub(in crate::app) fn with_tabs<R>(self, f: impl FnOnce(&DatasetTabRegistry) -> R) -> R {
        self.tabs.with_value(f)
    }

    pub(in crate::app) fn update_tabs(self, f: impl FnOnce(&mut DatasetTabRegistry)) {
        self.tabs.update_value(f)
    }

    pub(in crate::app) fn with_datasets<R>(self, f: impl FnOnce(&DatasetResourcePool) -> R) -> R {
        self.datasets.with_value(f)
    }

    pub(in crate::app) fn update_datasets(self, f: impl FnOnce(&mut DatasetResourcePool)) {
        self.datasets.update_value(f)
    }

    pub(in crate::app) fn try_update_datasets<R>(
        self,
        f: impl FnOnce(&mut DatasetResourcePool) -> R,
    ) -> Option<R> {
        self.datasets.try_update_value(f)
    }
}
