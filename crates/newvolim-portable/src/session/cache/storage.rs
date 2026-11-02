use std::{collections::HashMap, path::PathBuf};

use newvolim_render::PortableScalarType;

use crate::session::model::SessionError;

/// Complete immutable identity of packed scalar pages. Mutable display state is deliberately
/// absent; every source/publication/array/scalar field that can change page bytes is present.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(in crate::session) struct PackedPageKey {
    pub root: PathBuf,
    pub layer_id: u64,
    pub instance_id: String,
    pub dataset_id: String,
    pub publication: u64,
    pub source_revision: String,
    pub array_path: String,
    pub dtype: String,
    pub level: u32,
    pub timepoint: u32,
    pub channel: u32,
}

#[derive(Debug)]
pub(in crate::session) struct SessionPageCache {
    /// Several camera working sets may exist for the same source channel. Keeping the plan in
    /// the entry identity lets an orbit return to a recently visible set without repacking and
    /// re-uploading it; the previous map keyed only by source silently replaced that set on every
    /// camera change.
    pub(in crate::session) entries: std::collections::VecDeque<(
        PackedPageKey,
        palace_core::gpu::PortableChunkPlan,
        Vec<palace_core::gpu::PortableTensorPage>,
        blockflow::budget::Lease,
    )>,
    pub(in crate::session) scalar_ranges: HashMap<(PackedPageKey, u32), [f32; 2]>,
    pub(in crate::session) total_words: usize,
    pub(in crate::session) hits: u64,
    pub(in crate::session) misses: u64,
}

impl SessionPageCache {
    pub(in crate::session) const BUDGET_WORDS: usize = 64 * 1024 * 1024; // 256 MiB, separate from decoded chunks.

    pub(in crate::session) fn get(
        &mut self,
        key: &PackedPageKey,
        plan: &palace_core::gpu::PortableChunkPlan,
    ) -> Option<Vec<palace_core::gpu::PortableTensorPage>> {
        let index = self
            .entries
            .iter()
            .position(|(cached_key, cached_plan, _, _)| cached_key == key && cached_plan == plan);
        if let Some(index) = index {
            self.hits += 1;
            let entry = self.entries.remove(index).expect("found packed page plan");
            let pages = entry.2.clone();
            self.entries.push_back(entry);
            Some(pages)
        } else {
            self.misses += 1;
            None
        }
    }

    pub(in crate::session) fn most_recent_plan(
        &self,
        key: &PackedPageKey,
    ) -> Option<palace_core::gpu::PortableChunkPlan> {
        self.entries
            .iter()
            .rev()
            .find(|(cached_key, _, _, _)| cached_key == key)
            .map(|(_, plan, _, _)| plan.clone())
    }

    pub(in crate::session) fn insert(
        &mut self,
        key: PackedPageKey,
        plan: &palace_core::gpu::PortableChunkPlan,
        pages: &[palace_core::gpu::PortableTensorPage],
        lease: blockflow::budget::Lease,
    ) {
        if let Some(index) = self
            .entries
            .iter()
            .position(|(cached_key, cached_plan, _, _)| cached_key == &key && cached_plan == plan)
        {
            let (_, _, old, _) = self.entries.remove(index).expect("found packed page plan");
            self.total_words -= old.iter().map(|page| page.words().len()).sum::<usize>();
        }
        self.total_words += pages.iter().map(|page| page.words().len()).sum::<usize>();
        self.entries
            .push_back((key, plan.clone(), pages.to_vec(), lease));
        // Packed pages have no presentation pins.  Keep the declared 256 MiB limit hard even
        // when one camera working set is larger than the entire cache; its lease is then dropped
        // with the self-evicted entry and the caller may still use its local page copy.
        while self.total_words > Self::BUDGET_WORDS && !self.entries.is_empty() {
            let Some((oldest_key, _, oldest, _)) = self.entries.pop_front() else {
                break;
            };
            self.total_words -= oldest.iter().map(|page| page.words().len()).sum::<usize>();
            if !self.entries.iter().any(|(key, _, _, _)| key == &oldest_key) {
                self.scalar_ranges.retain(|(key, _), _| key != &oldest_key);
            }
        }
    }

    pub(in crate::session) fn invalidate_layer(&mut self, layer_id: u64) {
        self.entries.retain(|(key, _, pages, _)| {
            if key.layer_id == layer_id {
                self.total_words -= pages.iter().map(|page| page.words().len()).sum::<usize>();
                false
            } else {
                true
            }
        });
        self.scalar_ranges
            .retain(|(key, _), _| key.layer_id != layer_id);
    }

    pub(in crate::session) fn stats(&self) -> (u64, u64, usize, usize) {
        (self.hits, self.misses, self.entries.len(), self.total_words)
    }

    pub(in crate::session) fn scalar_ranges_for_plan(
        &mut self,
        key: &PackedPageKey,
        plan: &palace_core::gpu::PortableChunkPlan,
        pages: &[palace_core::gpu::PortableTensorPage],
        scalar_type: PortableScalarType,
    ) -> Result<Vec<Option<[f32; 2]>>, SessionError> {
        plan.chunks()
            .iter()
            .map(|chunk| {
                let range_key = (key.clone(), chunk.chunk_index);
                if let Some(range) = self.scalar_ranges.get(&range_key) {
                    return Ok(Some(*range));
                }
                let page = pages.get(chunk.page as usize).ok_or_else(|| {
                    SessionError::LayerSource("planned chunk names a missing scalar page".into())
                })?;
                let length = chunk
                    .logical_xyz
                    .iter()
                    .try_fold(1_usize, |total, extent| total.checked_mul(*extent as usize))
                    .ok_or_else(|| {
                        SessionError::LayerSource("planned chunk scalar count overflows".into())
                    })?;
                let first = chunk.first_word as usize;
                let words = page.words().get(first..first + length).ok_or_else(|| {
                    SessionError::LayerSource("planned chunk exceeds its scalar page".into())
                })?;
                let mut minimum = f32::INFINITY;
                let mut maximum = f32::NEG_INFINITY;
                for word in words {
                    let value = match scalar_type {
                        PortableScalarType::Float32 => f32::from_bits(*word),
                        PortableScalarType::Uint8
                        | PortableScalarType::Uint16
                        | PortableScalarType::Uint32 => *word as f32,
                    };
                    if value.is_finite() {
                        minimum = minimum.min(value);
                        maximum = maximum.max(value);
                    }
                }
                let range = minimum.is_finite().then_some([minimum, maximum]);
                if let Some(range) = range {
                    self.scalar_ranges.insert(range_key, range);
                }
                Ok(range)
            })
            .collect()
    }
}

impl Default for SessionPageCache {
    fn default() -> Self {
        Self {
            entries: Default::default(),
            scalar_ranges: Default::default(),
            total_words: 0,
            hits: 0,
            misses: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(layer_id: u64) -> PackedPageKey {
        PackedPageKey {
            root: PathBuf::from("/immutable/source"),
            layer_id,
            instance_id: "instance".into(),
            dataset_id: "dataset".into(),
            publication: 7,
            source_revision: "etag-1".into(),
            array_path: "0".into(),
            dtype: "uint16".into(),
            level: 0,
            timepoint: 0,
            channel: 0,
        }
    }

    #[test]
    fn layer_invalidation_co_evicts_scalar_ranges() {
        let mut cache = SessionPageCache::default();
        cache.scalar_ranges.insert((key(3), 4), [1.0, 2.0]);
        cache.scalar_ranges.insert((key(8), 4), [3.0, 4.0]);
        cache.invalidate_layer(3);
        assert!(!cache.scalar_ranges.contains_key(&(key(3), 4)));
        assert_eq!(cache.scalar_ranges.get(&(key(8), 4)), Some(&[3.0, 4.0]));
    }
}
