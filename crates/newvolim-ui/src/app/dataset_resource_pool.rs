// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use super::*;

#[derive(Default)]
pub(super) struct DatasetResourcePool {
    pub(super) resources: HashMap<DatasetResourceKey, DatasetResource>,
    pub(super) current_by_dataset: HashMap<String, DatasetResourceKey>,
    pub(super) clock: u64,
}

impl DatasetResourcePool {
    pub(super) fn bind(&mut self, descriptor: DatasetImageDescriptor) -> DatasetResourceKey {
        self.clock = self.clock.wrapping_add(1);
        let key = DatasetResourceKey {
            dataset_id: descriptor.dataset_id.clone(),
            source_revision: descriptor.source_revision.clone(),
        };
        self.current_by_dataset
            .insert(descriptor.dataset_id.clone(), key.clone());
        self.resources
            .entry(key.clone())
            .and_modify(|resource| {
                resource.descriptor = descriptor.clone();
                resource.last_used = self.clock;
            })
            .or_insert(DatasetResource {
                descriptor,
                last_used: self.clock,
            });
        while self.resources.len() > 12 {
            let Some(evict) = self
                .resources
                .iter()
                .filter(|(candidate, _)| *candidate != &key)
                .min_by_key(|(_, resource)| resource.last_used)
                .map(|(candidate, _)| candidate.clone())
            else {
                break;
            };
            self.resources.remove(&evict);
            self.current_by_dataset
                .retain(|_, current| current != &evict);
        }
        key
    }

    pub(super) fn descriptor(&mut self, dataset: &str) -> Option<DatasetImageDescriptor> {
        let key = self.current_by_dataset.get(dataset)?.clone();
        self.clock = self.clock.wrapping_add(1);
        let resource = self.resources.get_mut(&key)?;
        resource.last_used = self.clock;
        Some(resource.descriptor.clone())
    }
}
