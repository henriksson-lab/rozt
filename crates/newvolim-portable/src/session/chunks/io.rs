use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};

use blockflow::{
    budget::MemoryBudget,
    cache::{ChunkCache, ChunkFetcher},
    region::Region,
};

use crate::session::model::SessionError;

const LOCAL_ARRAY_READER_CACHE_ENTRIES: usize = 256;

#[derive(Default)]
struct LocalArrayReaderCache {
    entries: HashMap<String, Arc<newvolim_io::LocalArrayReader>>,
    order: VecDeque<String>,
}

#[derive(Clone, Default)]
pub(in crate::session) struct LocalArrayReaderPool(Arc<Mutex<LocalArrayReaderCache>>);

/// Fetches one admitted local array through the session-shared reader pool.
pub(in crate::session) struct LocalArrayFetcher {
    pub(in crate::session) readers: LocalArrayReaderPool,
    pub(in crate::session) identity: String,
    pub(in crate::session) root: PathBuf,
    pub(in crate::session) array_path: String,
}

impl ChunkFetcher for LocalArrayFetcher {
    fn fetch(&self, region: &Region) -> blockflow::Result<Vec<u8>> {
        let start = region
            .start
            .iter()
            .map(|&value| value as u64)
            .collect::<Vec<_>>();
        let shape = region
            .shape
            .iter()
            .map(|&value| value as u64)
            .collect::<Vec<_>>();
        self.readers
            .read_region(&self.identity, &self.root, &self.array_path, &start, &shape)
            .map_err(|error| blockflow::Error::backend(error.to_string()))
    }
}

impl LocalArrayReaderPool {
    fn reader(
        &self,
        identity: &str,
        root: &Path,
        array_path: &str,
    ) -> Result<Arc<newvolim_io::LocalArrayReader>, SessionError> {
        if let Some(reader) = self
            .0
            .lock()
            .map_err(|_| SessionError::LayerSource("array reader cache was poisoned".into()))?
            .get(identity)
        {
            return Ok(reader);
        }
        let opened = Arc::new(
            newvolim_io::LocalArrayReader::open(root, array_path)
                .map_err(SessionError::LayerSource)?,
        );
        let mut readers = self
            .0
            .lock()
            .map_err(|_| SessionError::LayerSource("array reader cache was poisoned".into()))?;
        Ok(readers.insert(identity.to_owned(), opened))
    }

    pub(in crate::session) fn read_region(
        &self,
        identity: &str,
        root: &Path,
        array_path: &str,
        start: &[u64],
        shape: &[u64],
    ) -> Result<Vec<u8>, String> {
        self.reader(identity, root, array_path)
            .map_err(|error| error.to_string())?
            .read_region(start, shape)
    }
}

impl LocalArrayReaderCache {
    fn get(&mut self, identity: &str) -> Option<Arc<newvolim_io::LocalArrayReader>> {
        let reader = self.entries.get(identity).cloned()?;
        self.order.retain(|candidate| candidate != identity);
        self.order.push_back(identity.to_owned());
        Some(reader)
    }

    fn insert(
        &mut self,
        identity: String,
        reader: Arc<newvolim_io::LocalArrayReader>,
    ) -> Arc<newvolim_io::LocalArrayReader> {
        if let Some(existing) = self.get(&identity) {
            return existing;
        }
        self.entries.insert(identity.clone(), reader.clone());
        self.order.push_back(identity);
        while self.entries.len() > LOCAL_ARRAY_READER_CACHE_ENTRIES {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.entries.remove(&oldest);
        }
        reader
    }
}

#[derive(Clone)]
pub struct DatasetPixels {
    pub(in crate::session) cache: Arc<ChunkCache>,
    pub(in crate::session) budget: MemoryBudget,
    readers: LocalArrayReaderPool,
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
        static SHARED: OnceLock<(Arc<ChunkCache>, MemoryBudget, LocalArrayReaderPool)> =
            OnceLock::new();
        let (cache, budget, readers) = SHARED.get_or_init(|| {
            let budget = MemoryBudget::new(8 * 1024 * 1024 * 1024);
            (
                Arc::new(ChunkCache::new(budget.clone(), 512 * 1024 * 1024)),
                budget,
                LocalArrayReaderPool::default(),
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
            readers: LocalArrayReaderPool::default(),
        }
    }

    pub fn cache(&self) -> Arc<ChunkCache> {
        self.cache.clone()
    }

    pub fn memory_budget(&self) -> MemoryBudget {
        self.budget.clone()
    }

    pub(in crate::session) fn cache_lease(&self, bytes: u64) -> Option<blockflow::budget::Lease> {
        self.budget.try_acquire_opportunistic(bytes)
    }

    pub(in crate::session) fn local_fetcher(
        &self,
        identity: &str,
        root: &Path,
        array_path: &str,
    ) -> LocalArrayFetcher {
        LocalArrayFetcher {
            readers: self.readers.clone(),
            identity: identity.to_owned(),
            root: PathBuf::from(root),
            array_path: array_path.to_owned(),
        }
    }
}
