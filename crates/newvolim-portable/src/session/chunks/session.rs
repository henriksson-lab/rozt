use std::sync::Arc;

use blockflow::{cache::ArrayPolicy, region::Region};
use newvolim_io::read_array_region;
use newvolim_render::LayerRenderLimits;
use newvolim_scene::LayerId;

use super::model::{
    blockflow_dtype, linear_chunk_index, native_chunk_scalar, native_chunk_words,
    portable_dtype_width, portable_native_bytes_xyz, portable_words_xyz, ChunkTransportBudget,
    LoadedLocalChunk, LocalLayerChunkPlan, NativeChunkScalar,
};
use super::ChunkSessionView;
use crate::session::model::{CachePublicationProof, SessionError};

impl ChunkSessionView<'_> {
    /// Native-width X-fastest XYZ chunks from the shared decoded source cache.
    pub fn layer_chunk_native_cached(
        &self,
        limits: LayerRenderLimits,
        layer_id: LayerId,
        level: u32,
        channel: u32,
        chunk_indices: &[u32],
    ) -> Result<(NativeChunkScalar, Vec<Arc<Vec<u8>>>), SessionError> {
        let requests = self.local_layer_render_requests(limits)?;
        let levels = requests
            .iter()
            .map(|r| {
                if r.layer.layer_id == layer_id {
                    level
                } else {
                    0
                }
            })
            .collect::<Vec<_>>();
        let request = self
            .local_layer_render_requests_at_levels(limits, &levels)?
            .into_iter()
            .find(|request| request.layer.layer_id == layer_id)
            .ok_or_else(|| {
                SessionError::LayerSource(format!("layer {} is not in the render plan", layer_id.0))
            })?;
        let source = &request.source;
        let scalar = native_chunk_scalar(&source.dtype)?;
        let counts: [u64; 3] = std::array::from_fn(|axis| {
            source
                .spatial_shape(axis)
                .div_ceil(source.spatial_chunk_shape(axis).max(1))
        });
        let coordinates = chunk_indices
            .iter()
            .map(|&index| {
                let index = u64::from(index);
                [
                    index % counts[0],
                    (index / counts[0]) % counts[1],
                    index / (counts[0] * counts[1]),
                ]
            })
            .collect::<Vec<_>>();
        let plan = self.layer_chunk_plan_for_chunks_at_level(
            limits,
            layer_id,
            level,
            &coordinates,
            4_096,
        )?;
        let root = self.layer_dataset(layer_id)?.0.to_path_buf();
        let cache_publication = self
            .layers
            .datasets
            .get(&layer_id)
            .map(|dataset| dataset.cache_publication)
            .ok_or_else(|| {
                SessionError::LayerSource(format!("scene has no image layer {}", layer_id.0))
            })?;
        if cache_publication != CachePublicationProof::PinnedPublication {
            let chunks = coordinates
                .iter()
                .map(|coordinate| {
                    let address = plan
                        .chunks
                        .iter()
                        .find(|address| {
                            address.channel == channel && address.spatial_chunk_xyz == *coordinate
                        })
                        .ok_or_else(|| {
                            SessionError::LayerSource(format!(
                                "chunk {coordinate:?} of channel {channel} was not planned"
                            ))
                        })?;
                    let start = address
                        .coordinates
                        .iter()
                        .zip(&source.chunk_shape)
                        .map(|(coordinate, chunk)| coordinate.checked_mul(*chunk))
                        .collect::<Option<Vec<_>>>()
                        .ok_or_else(|| {
                            SessionError::LayerSource("chunk origin overflows u64".into())
                        })?;
                    let shape = address.logical_extent.clone();
                    let bytes = read_array_region(&root, &source.array_path, &start, &shape)
                        .map_err(|error| {
                            SessionError::LayerSource(format!(
                                "uncached chunk {}: {error}",
                                address.asset_path
                            ))
                        })?;
                    portable_native_bytes_xyz(&bytes, address, source, scalar).map(Arc::new)
                })
                .collect::<Result<Vec<_>, _>>()?;
            return Ok((scalar, chunks));
        }
        // A path is not a content identity. Jobs may atomically replace an array in place while
        // retaining its shape, chunks and dtype; the registry's source revision is the explicit
        // invalidation boundary shared with browser caches. Include it here so neither an opened
        // codec pipeline nor decoded chunks can survive such a replacement under the old key.
        let source_revision = self
            .layers
            .datasets
            .get(&layer_id)
            .map_or("", |dataset| dataset.source_revision.as_str());
        let dtype = blockflow_dtype(&source.dtype)?;
        let identity = format!(
            "{}::{}::{source_revision}::{:?}::{:?}::{}",
            root.display(),
            source.array_path,
            source.shape,
            source.chunk_shape,
            source.dtype
        );
        let fetcher = self
            .runtime
            .pixels()
            .local_fetcher(&identity, &root, &source.array_path);
        let array = self
            .runtime
            .pixels()
            .cache
            .register_shared(
                &identity,
                &source
                    .shape
                    .iter()
                    .map(|&value| value as usize)
                    .collect::<Vec<_>>(),
                &source
                    .chunk_shape
                    .iter()
                    .map(|&value| value as usize)
                    .collect::<Vec<_>>(),
                dtype,
                ArrayPolicy::default(),
                Arc::new(fetcher),
            )
            .map_err(|error| SessionError::LayerSource(error.to_string()))?;
        let chunks = coordinates
            .iter()
            .map(|coordinate| {
                let address = plan
                    .chunks
                    .iter()
                    .find(|address| {
                        address.channel == channel && address.spatial_chunk_xyz == *coordinate
                    })
                    .ok_or_else(|| {
                        SessionError::LayerSource(format!(
                            "chunk {coordinate:?} of channel {channel} was not planned"
                        ))
                    })?;
                let start = address
                    .coordinates
                    .iter()
                    .zip(&source.chunk_shape)
                    .map(|(coordinate, chunk)| (coordinate * chunk) as usize)
                    .collect::<Vec<_>>();
                let shape = address
                    .logical_extent
                    .iter()
                    .map(|&value| value as usize)
                    .collect::<Vec<_>>();
                let region = Region::new(&start, &shape);
                let bytes = self
                    .runtime
                    .pixels()
                    .cache
                    .read_region_bytes(array, &region)
                    .map_err(|error| SessionError::LayerSource(error.to_string()))?;
                portable_native_bytes_xyz(&bytes, address, source, scalar).map(Arc::new)
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok((scalar, chunks))
    }

    /// Plan and charge source chunks before any asset IO or decoding. This shares the same address
    /// planner as `layer_chunk_native_cached`, so resource admission cannot underestimate edge
    /// chunks, channel/time chunks, or non-spatial axes through a second coordinate model.
    pub fn layer_chunk_transport_budget(
        &self,
        layer_id: LayerId,
        level: u32,
        channel: u32,
        chunks_xyz: &[[u64; 3]],
    ) -> Result<ChunkTransportBudget, SessionError> {
        let limits = LayerRenderLimits::new(usize::MAX, usize::MAX);
        let requests = self.local_layer_render_requests(limits)?;
        let levels = requests
            .iter()
            .map(|request| u32::from(request.layer.layer_id == layer_id) * level)
            .collect::<Vec<_>>();
        let request = self
            .local_layer_render_requests_at_levels(limits, &levels)?
            .into_iter()
            .find(|request| request.layer.layer_id == layer_id)
            .ok_or_else(|| {
                SessionError::LayerSource(format!("layer {} is not in the render plan", layer_id.0))
            })?;
        let scalar = native_chunk_scalar(&request.source.dtype)?;
        let plan =
            self.layer_chunk_plan_for_chunks_at_level(limits, layer_id, level, chunks_xyz, 4_096)?;
        let mut decoded_bytes = 0_usize;
        // Both binary chunk routes carry a fixed envelope plus a per-chunk length record. Charge
        // a conservative common framing bound in addition to the widest scalar representation.
        let mut response_bytes = newvolim_protocol::SOURCE_CHUNK_BUDGET_HEADER_BYTES;
        for coordinate in chunks_xyz {
            let address = plan
                .chunks
                .iter()
                .find(|address| {
                    address.channel == channel && address.spatial_chunk_xyz == *coordinate
                })
                .ok_or_else(|| {
                    SessionError::LayerSource(format!(
                        "chunk {coordinate:?} of channel {channel} was not planned"
                    ))
                })?;
            let decoded_scalars = address
                .logical_extent
                .iter()
                .try_fold(1_usize, |count, value| {
                    count.checked_mul(usize::try_from(*value).ok()?)
                })
                .ok_or_else(|| {
                    SessionError::LayerSource("decoded source-chunk size overflow".into())
                })?;
            let spatial_scalars = (0..3)
                .try_fold(1_usize, |count, axis| {
                    count.checked_mul(
                        usize::try_from(
                            request
                                .source
                                .logical_extent_xyz(&address.logical_extent, axis),
                        )
                        .ok()?,
                    )
                })
                .ok_or_else(|| {
                    SessionError::LayerSource("source-chunk response size overflow".into())
                })?;
            decoded_bytes = decoded_bytes
                .checked_add(decoded_scalars.checked_mul(scalar.bytes()).ok_or_else(|| {
                    SessionError::LayerSource("decoded source-chunk byte size overflow".into())
                })?)
                .ok_or_else(|| {
                    SessionError::LayerSource("decoded source request overflow".into())
                })?;
            response_bytes = response_bytes
                .checked_add(
                    spatial_scalars
                        .checked_mul(4)
                        .and_then(|bytes| {
                            bytes.checked_add(newvolim_protocol::SOURCE_CHUNK_BUDGET_RECORD_BYTES)
                        })
                        .ok_or_else(|| {
                            SessionError::LayerSource("source response byte size overflow".into())
                        })?,
                )
                .ok_or_else(|| SessionError::LayerSource("source response size overflow".into()))?;
        }
        Ok(ChunkTransportBudget {
            decoded_bytes,
            response_bytes,
        })
    }

    /// The words of the named chunks (grid indices, X fastest) of one layer, level and source
    /// channel, in request order. Palace consumes one `u32` per scalar; the raw 2D path calls
    /// [`Self::layer_chunk_native_cached`] directly and never pays this widening cost.
    pub fn layer_chunk_words_cached(
        &self,
        limits: LayerRenderLimits,
        layer_id: LayerId,
        level: u32,
        channel: u32,
        chunk_indices: &[u32],
    ) -> Result<Vec<Arc<Vec<u32>>>, SessionError> {
        let (scalar, chunks) =
            self.layer_chunk_native_cached(limits, layer_id, level, channel, chunk_indices)?;
        chunks
            .iter()
            .map(|bytes| native_chunk_words(bytes, scalar).map(Arc::new))
            .collect()
    }

    /// One loaded chunk as X-fastest XYZ words: what a page holds for it. For the client
    /// residency route, which ships chunk words instead of pages.
    pub fn chunk_words_xyz(
        &self,
        plan: &LocalLayerChunkPlan,
        loaded: &LoadedLocalChunk,
    ) -> Result<Vec<u32>, SessionError> {
        portable_words_xyz(&loaded.bytes, &loaded.address, &plan.request.source)
    }

    pub fn portable_chunk_plan_pages(
        &self,
        plan: &LocalLayerChunkPlan,
        loaded: &[LoadedLocalChunk],
        chunk_plan: &palace_core::gpu::PortableChunkPlan,
        channel: u32,
    ) -> Result<Vec<Vec<u32>>, SessionError> {
        let source = &plan.request.source;
        let dimensions: [u32; 3] = std::array::from_fn(|axis| source.spatial_shape(axis) as u32);
        let chunk_shape: [u32; 3] =
            std::array::from_fn(|axis| source.spatial_chunk_shape(axis) as u32);
        if chunk_plan.grid().dimensions_xyz() != dimensions
            || chunk_plan.grid().chunk_shape_xyz() != chunk_shape
        {
            return Err(SessionError::LayerSource(format!(
                    "portable chunk plan grid {:?}/{:?} does not match source grid {dimensions:?}/{chunk_shape:?}",
                    chunk_plan.grid().dimensions_xyz(),
                    chunk_plan.grid().chunk_shape_xyz()
                )));
        }
        let [x_count, y_count, _] = chunk_plan.grid().counts_xyz();
        let mut pages: Vec<Vec<u32>> = vec![Vec::new(); chunk_plan.page_words().len()];
        for planned in chunk_plan.chunks() {
            let located = loaded
                .iter()
                .find(|entry| {
                    entry.address.channel == channel
                        && linear_chunk_index(entry.address.spatial_chunk_xyz, x_count, y_count)
                            == Some(planned.chunk_index)
                })
                .ok_or_else(|| {
                    SessionError::LayerSource(format!(
                        "planned chunk {} of channel {channel} was not read",
                        planned.chunk_index
                    ))
                })?;
            let words = portable_words_xyz(&located.bytes, &located.address, source)?;
            let expected = planned
                .logical_xyz
                .iter()
                .try_fold(1_usize, |count, extent| count.checked_mul(*extent as usize))
                .ok_or_else(|| {
                    SessionError::LayerSource("planned chunk word count overflows usize".into())
                })?;
            if words.len() != expected {
                return Err(SessionError::LayerSource(format!(
                    "chunk {} holds {} words but the plan sized it at {expected}",
                    planned.chunk_index,
                    words.len()
                )));
            }
            let page = pages.get_mut(planned.page as usize).ok_or_else(|| {
                SessionError::LayerSource(format!(
                    "chunk {} names page {} outside the plan",
                    planned.chunk_index, planned.page
                ))
            })?;
            if page.len() != planned.first_word as usize {
                return Err(SessionError::LayerSource(format!(
                    "chunk {} starts at word {} of page {} but the plan placed it at {}",
                    planned.chunk_index,
                    page.len(),
                    planned.page,
                    planned.first_word
                )));
            }
            page.extend(words);
        }
        for (page, expected) in pages.iter().zip(chunk_plan.page_words()) {
            if page.len() != *expected as usize {
                return Err(SessionError::LayerSource(format!(
                    "assembled page holds {} words but the plan sized it at {expected}",
                    page.len()
                )));
            }
        }
        Ok(pages)
    }

    /// Read only addresses emitted by [`Self::local_layer_chunk_plan`].  The plan remains the
    /// authority for both path traversal protection and the edge-aware byte count expected from
    /// an uncompressed scalar chunk.
    pub fn read_local_layer_chunks(
        &self,
        plans: &[LocalLayerChunkPlan],
        max_asset_bytes: u64,
        max_total_bytes: u64,
    ) -> Result<Vec<LoadedLocalChunk>, SessionError> {
        if max_asset_bytes == 0 || max_total_bytes == 0 {
            return Err(SessionError::LayerSource(
                "chunk byte budgets must be non-zero".into(),
            ));
        }
        let mut remaining = max_total_bytes;
        let mut loaded = Vec::new();
        for plan in plans {
            let (root, _) = self.layer_dataset(plan.request.layer.layer_id)?;
            if plan.request.source.root != root.display().to_string() {
                return Err(SessionError::LayerSource(
                    "chunk plan source does not match its layer's canonical dataset root".into(),
                ));
            }
            let bytes_per_element = portable_dtype_width(&plan.request.source.dtype)? as u64;
            for address in &plan.chunks {
                let expected = address
                    .logical_extent
                    .iter()
                    .try_fold(bytes_per_element, |bytes, extent| {
                        bytes.checked_mul(*extent)
                    })
                    .ok_or_else(|| {
                        SessionError::LayerSource("chunk byte length overflows u64".into())
                    })?;
                if expected > max_asset_bytes || expected > remaining {
                    return Err(SessionError::LayerSource(format!(
                            "chunk {} requires {expected} bytes, exceeding remaining budget {} or per-asset budget {max_asset_bytes}",
                            address.asset_path, remaining
                        )));
                }
                // Decoded through `zarrs`: the array's own codec chain, whatever it is, and
                // exactly the chunk's logical region — so compressed stores read like raw ones.
                let start = address
                    .coordinates
                    .iter()
                    .zip(&plan.request.source.chunk_shape)
                    .map(|(coordinate, extent)| {
                        coordinate.checked_mul(*extent).ok_or_else(|| {
                            SessionError::LayerSource("chunk origin overflows u64".into())
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                let bytes = read_array_region(
                    root,
                    &plan.request.source.array_path,
                    &start,
                    &address.logical_extent,
                )
                .map_err(|error| {
                    SessionError::LayerSource(format!("chunk {}: {error}", address.asset_path))
                })?;
                if bytes.len() as u64 != expected {
                    return Err(SessionError::LayerSource(format!(
                        "chunk {} has {} bytes, expected edge-aware {expected}",
                        address.asset_path,
                        bytes.len()
                    )));
                }
                remaining -= expected;
                loaded.push(LoadedLocalChunk {
                    address: address.clone(),
                    bytes,
                });
            }
        }
        Ok(loaded)
    }
}
