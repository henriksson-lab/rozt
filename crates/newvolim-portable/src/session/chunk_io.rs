use super::{ChunkCache, MemoryBudget, SessionError};
use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex, OnceLock},
};

#[derive(Clone)]
pub struct DatasetPixels {
    pub(super) cache: Arc<ChunkCache>,
    pub(super) budget: MemoryBudget,
    pub(super) readers: Arc<Mutex<HashMap<String, Arc<newvolim_io::LocalArrayReader>>>>,
}

impl std::fmt::Debug for DatasetPixels {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DatasetPixels")
            .field("stats", &self.cache.stats())
            .finish()
    }
}

impl Default for DatasetPixels {
    fn default() -> Self {
        static SHARED: OnceLock<(
            Arc<ChunkCache>,
            MemoryBudget,
            Arc<Mutex<HashMap<String, Arc<newvolim_io::LocalArrayReader>>>>,
        )> = OnceLock::new();
        let (cache, budget, readers) = SHARED.get_or_init(|| {
            let budget = MemoryBudget::new(8 * 1024 * 1024 * 1024);
            (
                Arc::new(ChunkCache::new(budget.clone(), 512 * 1024 * 1024)),
                budget,
                Arc::new(Mutex::new(HashMap::new())),
            )
        });
        Self {
            cache: cache.clone(),
            budget: budget.clone(),
            readers: readers.clone(),
        }
    }
}

impl DatasetPixels {
    pub fn new(total_memory_bytes: u64, cache_capacity_bytes: u64) -> Self {
        let budget = MemoryBudget::new(total_memory_bytes);
        Self {
            cache: Arc::new(ChunkCache::new(
                budget.clone(),
                cache_capacity_bytes.min(total_memory_bytes),
            )),
            budget,
            readers: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn cache(&self) -> Arc<ChunkCache> {
        self.cache.clone()
    }

    pub fn memory_budget(&self) -> MemoryBudget {
        self.budget.clone()
    }

    pub(super) fn cache_lease(&self, bytes: u64) -> Option<blockflow::budget::Lease> {
        self.budget.try_acquire_opportunistic(bytes)
    }

    pub(super) fn local_reader(
        &self,
        identity: &str,
        root: &Path,
        array_path: &str,
    ) -> Result<Arc<newvolim_io::LocalArrayReader>, SessionError> {
        if let Some(reader) = self
            .readers
            .lock()
            .map_err(|_| SessionError::LayerSource("array reader cache was poisoned".into()))?
            .get(identity)
            .cloned()
        {
            return Ok(reader);
        }
        let opened = Arc::new(
            newvolim_io::LocalArrayReader::open(root, array_path)
                .map_err(SessionError::LayerSource)?,
        );
        let mut readers = self
            .readers
            .lock()
            .map_err(|_| SessionError::LayerSource("array reader cache was poisoned".into()))?;
        Ok(readers
            .entry(identity.to_owned())
            .or_insert_with(|| opened.clone())
            .clone())
    }
}
