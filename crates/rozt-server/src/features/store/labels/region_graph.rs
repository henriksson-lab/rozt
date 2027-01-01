use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::SystemTime,
};

use blockflow::ops::{rag::Rag, segment_split::RagIndex};

/// A loaded region graph with its adjacency index.
pub(super) struct RegionGraph {
    pub(super) rag: Rag,
    pub(super) index: RagIndex,
    stamp: (u64, Option<SystemTime>),
}

type GraphSlot = Arc<Mutex<Option<Arc<RegionGraph>>>>;

/// Region graphs by file. Each has its own lock, so loading one does not block another layer; a
/// changed file (size or mtime) is reloaded on next use.
#[derive(Clone, Default)]
pub(in crate::features::store) struct RegionGraphCache {
    slots: Arc<Mutex<HashMap<PathBuf, GraphSlot>>>,
}

impl RegionGraphCache {
    pub(in crate::features::store) fn remove_roots(
        &self,
        roots: &std::collections::HashSet<PathBuf>,
    ) -> Result<(), String> {
        self.slots
            .lock()
            .map_err(|_| "region graph cache lock was poisoned")?
            .retain(|path, _| !roots.iter().any(|root| path.starts_with(root)));
        Ok(())
    }

    pub(super) fn get(&self, path: &Path) -> Result<Arc<RegionGraph>, String> {
        let slot = self
            .slots
            .lock()
            .map_err(|_| "region graph cache lock was poisoned")?
            .entry(path.to_owned())
            .or_default()
            .clone();
        let mut graph = slot.lock().map_err(|_| "region graph lock was poisoned")?;
        let metadata = std::fs::metadata(path)
            .map_err(|error| format!("region graph {}: {error}", path.display()))?;
        let stamp = (metadata.len(), metadata.modified().ok());
        if let Some(loaded) = graph.as_ref().filter(|graph| graph.stamp == stamp) {
            return Ok(loaded.clone());
        }
        let started = std::time::Instant::now();
        let bytes = std::fs::read(path)
            .map_err(|error| format!("region graph {}: {error}", path.display()))?;
        let rag = Rag::from_bytes(&bytes)
            .map_err(|error| format!("region graph {}: {error}", path.display()))?;
        drop(bytes);
        let index = RagIndex::new(&rag).map_err(|error| error.to_string())?;
        eprintln!(
            "region graph {}: {} nodes, {} edges loaded in {:.1} s",
            path.display(),
            rag.node_count(),
            rag.edge_count(),
            started.elapsed().as_secs_f64()
        );
        let loaded = Arc::new(RegionGraph { rag, index, stamp });
        *graph = Some(loaded.clone());
        Ok(loaded)
    }
}
