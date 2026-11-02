// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use super::*;

#[derive(Debug)]
pub(super) struct SessionPageCache {
    /// Several camera working sets may exist for the same source channel. Keeping the plan in
    /// the entry identity lets an orbit return to a recently visible set without repacking and
    /// re-uploading it; the previous map keyed only by source silently replaced that set on every
    /// camera change.
    pub(super) entries: std::collections::VecDeque<(
        (PathBuf, u64, u32, u32, u32),
        palace_core::gpu::PortableChunkPlan,
        Vec<palace_core::gpu::PortableTensorPage>,
        blockflow::budget::Lease,
    )>,
    pub(super) scalar_ranges: HashMap<((PathBuf, u64, u32, u32, u32), u32), [f32; 2]>,
    pub(super) total_words: usize,
    pub(super) hits: u64,
    pub(super) misses: u64,
}

impl SessionPageCache {
    pub(super) const BUDGET_WORDS: usize = 64 * 1024 * 1024; // 256 MiB, separate from decoded chunks.

    pub(super) fn get(
        &mut self,
        key: &(PathBuf, u64, u32, u32, u32),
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

    pub(super) fn most_recent_plan(
        &self,
        key: &(PathBuf, u64, u32, u32, u32),
    ) -> Option<palace_core::gpu::PortableChunkPlan> {
        self.entries
            .iter()
            .rev()
            .find(|(cached_key, _, _, _)| cached_key == key)
            .map(|(_, plan, _, _)| plan.clone())
    }

    pub(super) fn insert(
        &mut self,
        key: (PathBuf, u64, u32, u32, u32),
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
        while self.total_words > Self::BUDGET_WORDS && self.entries.len() > 1 {
            let Some((_, _, oldest, _)) = self.entries.pop_front() else {
                break;
            };
            self.total_words -= oldest.iter().map(|page| page.words().len()).sum::<usize>();
        }
    }

    pub(super) fn stats(&self) -> (u64, u64, usize, usize) {
        (self.hits, self.misses, self.entries.len(), self.total_words)
    }

    pub(super) fn scalar_ranges_for_plan(
        &mut self,
        key: &(PathBuf, u64, u32, u32, u32),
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
