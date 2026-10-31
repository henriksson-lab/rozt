use super::{DatasetResource, DatasetResourceKey, HashMap};
use crate::api::DatasetImageDescriptor;
use crate::dataset_workspace::DatasetAuthority;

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
    ) -> Option<DatasetResourceKey> {
        if authority.source_revision != descriptor.source_revision
            || authority.dataset_id.as_str() != descriptor.dataset_id
        {
            return None;
        }
        let key = DatasetResourceKey {
            authority: authority.clone(),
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
        Some(key)
    }
}
