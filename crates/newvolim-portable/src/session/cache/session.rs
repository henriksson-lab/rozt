use super::super::{
    CachePublicationProof, LayerId, LocalSession, PackedPageKey, PortableScalarType, SessionError,
    SessionPageCache,
};

impl LocalSession {
    fn packed_page_key(
        &self,
        layer_id: LayerId,
        level: u32,
        channel: u32,
    ) -> Result<Option<PackedPageKey>, SessionError> {
        let source = self.layer_scene.sources.get(&layer_id).ok_or_else(|| {
            SessionError::LayerSource(format!("image layer {} has no admitted source", layer_id.0))
        })?;
        let dataset = self.layer_scene.datasets.get(&layer_id).ok_or_else(|| {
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
        if dataset.cache_publication != CachePublicationProof::PinnedPublication {
            return Ok(None);
        }
        Ok(Some(PackedPageKey {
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
        }))
    }

    /// The chunk cache's `(hits, misses, chunks, words)`.
    pub fn chunk_cache_stats(&self) -> (u64, u64, usize, usize) {
        self.chunk_runtime.chunk_cache_stats()
    }

    pub fn packed_pages_for_plan(
        &self,
        layer_id: LayerId,
        level: u32,
        channel: u32,
        plan: &palace_core::gpu::PortableChunkPlan,
    ) -> Result<Option<Vec<palace_core::gpu::PortableTensorPage>>, SessionError> {
        let Some(key) = self.packed_page_key(layer_id, level, channel)? else {
            return Ok(None);
        };
        self.chunk_runtime.packed_pages_for_plan(&key, plan)
    }

    pub fn most_recent_packed_plan(
        &self,
        layer_id: LayerId,
        level: u32,
        channel: u32,
    ) -> Result<Option<palace_core::gpu::PortableChunkPlan>, SessionError> {
        let Some(key) = self.packed_page_key(layer_id, level, channel)? else {
            return Ok(None);
        };
        self.chunk_runtime.most_recent_packed_plan(&key)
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
        let Some(key) = self.packed_page_key(layer_id, level, channel)? else {
            let fallback_key = PackedPageKey {
                root: std::path::PathBuf::new(),
                layer_id: layer_id.0,
                instance_id: String::new(),
                dataset_id: String::new(),
                publication: 0,
                source_revision: String::new(),
                array_path: String::new(),
                dtype: String::new(),
                level,
                timepoint: 0,
                channel,
            };
            return SessionPageCache::default().scalar_ranges_for_plan(
                &fallback_key,
                plan,
                pages,
                scalar_type,
            );
        };
        self.chunk_runtime
            .packed_plan_scalar_ranges(&key, plan, pages, scalar_type)
    }

    pub fn remember_packed_pages(
        &self,
        layer_id: LayerId,
        level: u32,
        channel: u32,
        plan: &palace_core::gpu::PortableChunkPlan,
        pages: &[palace_core::gpu::PortableTensorPage],
    ) -> Result<(), SessionError> {
        let Some(key) = self.packed_page_key(layer_id, level, channel)? else {
            return Ok(());
        };
        self.chunk_runtime.remember_packed_pages(key, plan, pages)
    }

    pub fn page_cache_stats(&self) -> (u64, u64, usize, usize) {
        self.chunk_runtime.page_cache_stats()
    }
}
