use std::sync::{Arc, Mutex};

use newvolim_render::PortableScalarType;

use super::SessionError;
#[cfg(feature = "gpu-runtime")]
use crate::session::renderer_context::PortableRendererContext;
#[cfg(not(feature = "gpu-runtime"))]
use crate::session::renderer_context_disabled::PortableRendererContext;
use crate::session::{
    cache::{PackedPageKey, SessionPageCache},
    chunks::DatasetPixels,
};

/// Runtime resources shared by chunk decoding, packed-page reuse, and portable rendering.
///
/// These values have one lifetime: source pixels and renderer pages must be invalidated together
/// when a session opens another dataset, while the renderer context itself remains shared across
/// cloned sessions. Keeping their behavior here prevents cache ownership from leaking into every
/// route-oriented `LocalSession` implementation.
#[derive(Clone, Debug)]
pub(in crate::session) struct ChunkRuntime {
    pixels: DatasetPixels,
    packed_pages: Arc<Mutex<SessionPageCache>>,
    renderer: PortableRendererContext,
}

impl Default for ChunkRuntime {
    fn default() -> Self {
        Self::new(DatasetPixels::default(), PortableRendererContext::default())
    }
}

impl ChunkRuntime {
    pub(in crate::session) fn new(
        pixels: DatasetPixels,
        renderer: PortableRendererContext,
    ) -> Self {
        Self {
            pixels,
            packed_pages: Arc::new(Mutex::new(SessionPageCache::default())),
            renderer,
        }
    }

    pub(in crate::session) fn pixels(&self) -> &DatasetPixels {
        &self.pixels
    }

    pub(in crate::session) fn cloned_pixels(&self) -> DatasetPixels {
        self.pixels.clone()
    }

    pub(in crate::session) fn renderer(&self) -> &PortableRendererContext {
        &self.renderer
    }

    /// Packed renderer pages are dataset-specific, unlike the process-wide decoded cache and
    /// shared renderer context. Opening another source therefore replaces only this lane.
    pub(in crate::session) fn reset_packed_pages(&mut self) {
        self.packed_pages = Arc::new(Mutex::new(SessionPageCache::default()));
    }

    pub(in crate::session) fn invalidate_layer(&self, layer_id: u64) -> Result<(), SessionError> {
        self.packed_pages
            .lock()
            .map_err(|_| SessionError::LayerSource("page cache lock was poisoned".into()))?
            .invalidate_layer(layer_id);
        Ok(())
    }

    pub(in crate::session) fn chunk_cache_stats(&self) -> (u64, u64, usize, usize) {
        let stats = self.pixels.cache.stats();
        (
            stats.hits(),
            stats.misses,
            stats.resident_chunks as usize,
            (stats.resident_bytes / 4) as usize,
        )
    }

    pub(in crate::session) fn packed_pages_for_plan(
        &self,
        key: &PackedPageKey,
        plan: &palace_core::gpu::PortableChunkPlan,
    ) -> Result<Option<Vec<palace_core::gpu::PortableTensorPage>>, SessionError> {
        self.packed_pages
            .lock()
            .map_err(|_| SessionError::LayerSource("page cache lock was poisoned".into()))
            .map(|mut cache| cache.get(key, plan))
    }

    pub(in crate::session) fn most_recent_packed_plan(
        &self,
        key: &PackedPageKey,
    ) -> Result<Option<palace_core::gpu::PortableChunkPlan>, SessionError> {
        self.packed_pages
            .lock()
            .map_err(|_| SessionError::LayerSource("page cache lock was poisoned".into()))
            .map(|cache| cache.most_recent_plan(key))
    }

    pub(in crate::session) fn packed_plan_scalar_ranges(
        &self,
        key: &PackedPageKey,
        plan: &palace_core::gpu::PortableChunkPlan,
        pages: &[palace_core::gpu::PortableTensorPage],
        scalar_type: PortableScalarType,
    ) -> Result<Vec<Option<[f32; 2]>>, SessionError> {
        self.packed_pages
            .lock()
            .map_err(|_| SessionError::LayerSource("page cache lock was poisoned".into()))?
            .scalar_ranges_for_plan(key, plan, pages, scalar_type)
    }

    pub(in crate::session) fn remember_packed_pages(
        &self,
        key: PackedPageKey,
        plan: &palace_core::gpu::PortableChunkPlan,
        pages: &[palace_core::gpu::PortableTensorPage],
    ) -> Result<(), SessionError> {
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

    pub(in crate::session) fn page_cache_stats(&self) -> (u64, u64, usize, usize) {
        self.packed_pages
            .lock()
            .map(|cache| cache.stats())
            .unwrap_or((0, 0, 0, 0))
    }
}
