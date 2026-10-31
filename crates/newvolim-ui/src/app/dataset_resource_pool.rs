use super::{DatasetResource, DatasetResourceKey, HashMap};
use crate::api::DatasetImageDescriptor;
use crate::dataset_workspace::DatasetAuthority;
use leptos::prelude::*;
use wasm_bindgen::prelude::*;

pub(super) struct DatasetResourcePool {
    pub(super) resources: HashMap<DatasetResourceKey, DatasetResource>,
    pub(super) current_by_authority: HashMap<DatasetAuthority, DatasetResourceKey>,
    policy: newvolim_cache::BoundedCachePolicy<DatasetResourceKey>,
}

impl Default for DatasetResourcePool {
    fn default() -> Self {
        Self {
            resources: HashMap::new(),
            current_by_authority: HashMap::new(),
            policy: newvolim_cache::BoundedCachePolicy::new(12),
        }
    }
}

impl DatasetResourcePool {
    pub(super) fn bind(
        &mut self,
        authority: DatasetAuthority,
        descriptor: DatasetImageDescriptor,
    ) -> DatasetResourceKey {
        let key = DatasetResourceKey {
            authority: authority.clone(),
            source_revision: descriptor.source_revision.clone(),
        };
        self.current_by_authority.insert(authority, key.clone());
        self.resources
            .entry(key.clone())
            .and_modify(|resource| {
                resource.descriptor = descriptor.clone();
            })
            .or_insert(DatasetResource { descriptor });
        for evict in self.policy.preload(key.clone(), 1) {
            self.resources.remove(&evict);
            self.current_by_authority
                .retain(|_, current| current != &evict);
        }
        key
    }

    pub(super) fn descriptor(
        &mut self,
        authority: &DatasetAuthority,
    ) -> Option<DatasetImageDescriptor> {
        let key = self.current_by_authority.get(authority)?.clone();
        self.policy.touch(&key);
        let resource = self.resources.get(&key)?;
        Some(resource.descriptor.clone())
    }
}
