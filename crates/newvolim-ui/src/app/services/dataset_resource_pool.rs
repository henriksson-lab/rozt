//! Authority-keyed shared decoded resource service.
use crate::api::DatasetImageDescriptor;
use crate::dataset_workspace::DatasetAuthority;
use crate::plane_loading::LABEL_TILE_CACHE_BYTES;
use crate::plane_loading::{
    RawChunkCache, RawLabelTileCache, RawSourcePlanCache, SharedPlaneCaches,
};
use std::collections::HashMap;

const RAW_CHUNK_CACHE_BYTES: usize = 256 * 1024 * 1024;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(in crate::app) struct DatasetResourceKey {
    authority: DatasetAuthority,
}

#[derive(Clone)]
struct DatasetResource {
    descriptor: Option<DatasetImageDescriptor>,
    raw_chunks: RawChunkCache,
    label_tiles: RawLabelTileCache,
    source_plans: RawSourcePlanCache,
}

pub(in crate::app) struct DatasetResourcePool {
    resources: HashMap<DatasetResourceKey, DatasetResource>,
    current_by_authority: HashMap<DatasetAuthority, DatasetResourceKey>,
    policy: newvolim_cache::BoundedCachePolicy<DatasetResourceKey>,
    plane_caches: SharedPlaneCaches,
}

#[cfg(test)]
mod tests {
    use crate::app::*;
    use crate::dataset_workspace::DatasetAuthority;
    use std::num::NonZeroU64;
    use std::rc::Rc;
    fn authority(name: &str) -> DatasetAuthority {
        DatasetAuthority {
            origin: "https://example.test".into(),
            source_id: "source".into(),
            dataset_id: newvolim_protocol::CanonicalDatasetId::new(name.into()).unwrap(),
            publication: newvolim_protocol::PinnedDatasetVersion::new(NonZeroU64::new(1).unwrap()),
            source_revision: "r1".into(),
        }
    }
    #[test]
    fn main_and_analysis_get_the_same_authority_cache_handles() {
        let mut pool = DatasetResourcePool::default();
        let first = pool.caches_or_create(authority("ds_one"));
        let second = pool.caches_or_create(authority("ds_one"));
        assert!(Rc::ptr_eq(&first.0 .0, &second.0 .0));
        assert!(Rc::ptr_eq(&first.1 .0, &second.1 .0));
        assert!(Rc::ptr_eq(&first.2 .0, &second.2 .0));
    }

    #[test]
    fn dataset_resources_share_one_aggregate_pixel_and_label_budget() {
        let mut pool = DatasetResourcePool::default();
        let first = pool.caches_or_create(authority("ds_one"));
        let second = pool.caches_or_create(authority("ds_two"));
        assert!(Rc::ptr_eq(&first.0 .0, &second.0 .0));
        assert!(Rc::ptr_eq(&first.1 .0, &second.1 .0));
        assert!(!Rc::ptr_eq(&first.2 .0, &second.2 .0));
    }
}

impl Default for DatasetResourcePool {
    fn default() -> Self {
        Self {
            resources: HashMap::new(),
            current_by_authority: HashMap::new(),
            policy: newvolim_cache::BoundedCachePolicy::new(12),
            plane_caches: SharedPlaneCaches::new(RAW_CHUNK_CACHE_BYTES, LABEL_TILE_CACHE_BYTES),
        }
    }
}

impl DatasetResourcePool {
    pub(in crate::app) fn bind(
        &mut self,
        authority: DatasetAuthority,
        descriptor: DatasetImageDescriptor,
    ) -> Option<DatasetResourceKey> {
        if !authority.matches_descriptor(&descriptor) {
            return None;
        }
        let key = DatasetResourceKey {
            authority: authority.clone(),
        };
        self.current_by_authority
            .insert(authority.clone(), key.clone());
        let (raw_chunks, label_tiles) = self.plane_caches.for_authority(authority.clone());
        self.resources
            .entry(key.clone())
            .and_modify(|resource| {
                resource.descriptor = Some(descriptor.clone());
            })
            .or_insert_with(|| DatasetResource {
                descriptor: Some(descriptor),
                raw_chunks,
                label_tiles,
                source_plans: RawSourcePlanCache::default(),
            });
        for evict in self.policy.preload(key.clone(), 1) {
            self.resources.remove(&evict);
            self.current_by_authority
                .retain(|_, current| current != &evict);
        }
        Some(key)
    }

    pub(in crate::app) fn caches(
        &mut self,
        authority: &DatasetAuthority,
    ) -> Option<(RawChunkCache, RawLabelTileCache, RawSourcePlanCache)> {
        let key = self.current_by_authority.get(authority)?.clone();
        let resource = self.resources.get(&key)?;
        let _ = self.policy.preload(key, 0);
        Some((
            resource.raw_chunks.clone(),
            resource.label_tiles.clone(),
            resource.source_plans.clone(),
        ))
    }

    pub(in crate::app) fn caches_or_create(
        &mut self,
        authority: DatasetAuthority,
    ) -> (RawChunkCache, RawLabelTileCache, RawSourcePlanCache) {
        let key = DatasetResourceKey {
            authority: authority.clone(),
        };
        self.current_by_authority
            .insert(authority.clone(), key.clone());
        let (raw_chunks, label_tiles) = self.plane_caches.for_authority(authority.clone());
        let resource = self
            .resources
            .entry(key.clone())
            .or_insert_with(|| DatasetResource {
                descriptor: None,
                raw_chunks,
                label_tiles,
                source_plans: RawSourcePlanCache::default(),
            });
        let caches = (
            resource.raw_chunks.clone(),
            resource.label_tiles.clone(),
            resource.source_plans.clone(),
        );
        for evict in self.policy.preload(key, 1) {
            self.resources.remove(&evict);
            self.current_by_authority
                .retain(|_, current| current != &evict);
        }
        caches
    }
}
