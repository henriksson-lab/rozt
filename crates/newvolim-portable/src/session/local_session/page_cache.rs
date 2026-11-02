use super::{LayerId, LocalSession, PackedPageKey, PortableScalarType, SessionError};

impl LocalSession {
    fn packed_page_key(
        &self,
        layer_id: LayerId,
        level: u32,
        channel: u32,
    ) -> Result<PackedPageKey, SessionError> {
        let source = self.layer_sources.get(&layer_id).ok_or_else(|| {
            SessionError::LayerSource(format!("image layer {} has no admitted source", layer_id.0))
        })?;
        let dataset = self.layer_datasets.get(&layer_id).ok_or_else(|| {
            SessionError::LayerSource(format!(
                "image layer {} has no dataset identity",
                layer_id.0
            ))
        })?;
        if dataset.dataset_id.is_empty() || dataset.source_revision.is_empty() {
            return Err(SessionError::LayerSource(format!(
                "image layer {} lacks immutable dataset/source identity",
                layer_id.0
            )));
        }
        Ok(PackedPageKey {
            root: dataset.root.clone(),
            layer_id: layer_id.0,
            instance_id: dataset.instance_id.clone(),
            dataset_id: dataset.dataset_id.clone(),
            publication: dataset.publication.get(),
            source_revision: dataset.source_revision.clone(),
            array_path: source.array_path.clone(),
            dtype: source.dtype.clone(),
            level,
            timepoint: source.timepoint,
            channel,
        })
    }

    /// The chunk cache's `(hits, misses, chunks, words)`.
    pub fn chunk_cache_stats(&self) -> (u64, u64, usize, usize) {
        let stats = self.pixels.cache.stats();
        (
            stats.hits(),
            stats.misses,
            stats.resident_chunks as usize,
            (stats.resident_bytes / 4) as usize,
        )
    }

    pub fn packed_pages_for_plan(
        &self,
        layer_id: LayerId,
        level: u32,
        channel: u32,
        plan: &palace_core::gpu::PortableChunkPlan,
    ) -> Result<Option<Vec<palace_core::gpu::PortableTensorPage>>, SessionError> {
        let key = self.packed_page_key(layer_id, level, channel)?;
        self.packed_pages
            .lock()
            .map_err(|_| SessionError::LayerSource("page cache lock was poisoned".into()))
            .map(|mut cache| cache.get(&key, plan))
    }

    pub fn most_recent_packed_plan(
        &self,
        layer_id: LayerId,
        level: u32,
        channel: u32,
    ) -> Result<Option<palace_core::gpu::PortableChunkPlan>, SessionError> {
        let key = self.packed_page_key(layer_id, level, channel)?;
        self.packed_pages
            .lock()
            .map_err(|_| SessionError::LayerSource("page cache lock was poisoned".into()))
            .map(|cache| cache.most_recent_plan(&key))
    }

    pub fn packed_plan_scalar_ranges(
        &self,
        layer_id: LayerId,
        level: u32,
        channel: u32,
        plan: &palace_core::gpu::PortableChunkPlan,
        pages: &[palace_core::gpu::PortableTensorPage],
        scalar_type: PortableScalarType,
    ) -> Result<Vec<Option<[f32; 2]>>, SessionError> {
        let key = self.packed_page_key(layer_id, level, channel)?;
        self.packed_pages
            .lock()
            .map_err(|_| SessionError::LayerSource("page cache lock was poisoned".into()))?
            .scalar_ranges_for_plan(&key, plan, pages, scalar_type)
    }

    pub fn remember_packed_pages(
        &self,
        layer_id: LayerId,
        level: u32,
        channel: u32,
        plan: &palace_core::gpu::PortableChunkPlan,
        pages: &[palace_core::gpu::PortableTensorPage],
    ) -> Result<(), SessionError> {
        let key = self.packed_page_key(layer_id, level, channel)?;
        let mut cache = self
            .packed_pages
            .lock()
            .map_err(|_| SessionError::LayerSource("page cache lock was poisoned".into()))?;
        let bytes = pages.iter().map(|page| page.words().len() as u64 * 4).sum();
        if let Some(lease) = self.pixels.cache_lease(bytes) {
            cache.insert(key, plan, pages, lease);
        }
        Ok(())
    }

    pub fn page_cache_stats(&self) -> (u64, u64, usize, usize) {
        self.packed_pages
            .lock()
            .map(|cache| cache.stats())
            .unwrap_or((0, 0, 0, 0))
    }
}
