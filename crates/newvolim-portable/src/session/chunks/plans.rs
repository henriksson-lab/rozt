use std::path::Path;

use newvolim_io::DatasetMetadata;
use newvolim_render::{
    native_layer_descriptors, ImageLayerRenderRequest, LayerRenderLimits, LayerRenderPlan,
    NativeLayerDescriptor, NativePortableFrameInput, NativePortableSceneInput,
    NativePortableVolumeInput, PortableChannelTransfer, PortablePageSubmission, PortablePageUpload,
    PortableSceneLayerInput, PortableVolumeChannel, SelectedChannel,
};
use newvolim_scene::{LayerId, LayerTransform};

use super::model::{
    assemble_portable_xyz_tiles, chunk_address, portable_dimensions_xyz, portable_scalar_type,
    portable_words_xyz, LoadedLocalChunk, LocalLayerChunkPlan, LocalLayerRenderRequest,
    SpatialChunkRegion,
};
use super::ChunkSessionView;
use crate::session::{
    model::SessionError,
    open::{portable_axis_aligned_transform, LocalOmeZarrSource},
};

impl ChunkSessionView<'_> {
    /// One layer's source at a pyramid level. Reading a level re-reads and stats its array
    /// metadata, which on a network filesystem dominated scene and source planning for many
    /// layers (each plan resolved every layer's level several times). A layer bound to an immutable
    /// source revision is cached by root, level and that revision; a republished dataset has a
    /// new revision and is read again.
    pub(in crate::session) fn layer_level_source(
        &self,
        layer_id: LayerId,
        level: u32,
    ) -> Result<LocalOmeZarrSource, SessionError> {
        use std::collections::HashMap;
        use std::sync::{Mutex, OnceLock};
        type Key = (std::path::PathBuf, u32, String);
        static CACHE: OnceLock<Mutex<HashMap<Key, LocalOmeZarrSource>>> = OnceLock::new();
        let (root, metadata) = self.layer_dataset(layer_id)?;
        let revision = self
            .layers
            .datasets
            .get(&layer_id)
            .map(|dataset| dataset.source_revision.clone())
            .filter(|revision| !revision.is_empty());
        let Some(revision) = revision else {
            return LocalOmeZarrSource::for_level(root, metadata, level);
        };
        let key = (root.to_path_buf(), level, revision);
        let cache = CACHE.get_or_init(Default::default);
        if let Some(source) = cache.lock().ok().and_then(|cache| cache.get(&key).cloned()) {
            return Ok(source);
        }
        let source = LocalOmeZarrSource::for_level(root, metadata, level)?;
        if let Ok(mut cache) = cache.lock() {
            if cache.len() >= 4096 {
                cache.clear();
            }
            cache.insert(key, source.clone());
        }
        Ok(source)
    }

    pub(in crate::session) fn layer_dataset(
        &self,
        layer_id: LayerId,
    ) -> Result<(&Path, &DatasetMetadata), SessionError> {
        if let Some(dataset) = self.layers.datasets.get(&layer_id) {
            return Ok((&dataset.root, &dataset.metadata));
        }
        let root = self.dataset.root().ok_or_else(|| {
            SessionError::LayerSource("open a local OME-Zarr dataset before rendering".into())
        })?;
        let metadata = self.dataset.metadata().ok_or_else(|| {
            SessionError::LayerSource("opened dataset has no parsed metadata".into())
        })?;
        Ok((root, metadata))
    }

    /// Translate the session-owned scene state into the bounded request consumed by a local
    /// renderer.  The host owns this policy boundary so the webview cannot quietly select a
    /// different layer order or channel page from the persisted scene.
    pub fn layer_render_plan(
        &self,
        limits: LayerRenderLimits,
    ) -> Result<LayerRenderPlan, SessionError> {
        let mut scene = self.annotations.scene.clone();
        for (id, dataset) in &self.layers.datasets {
            if !dataset.time_visible {
                if let Some(layer) = scene.layer_mut(*id) {
                    layer.visible = false;
                }
            }
        }
        Ok(LayerRenderPlan::from_scene(&scene, limits)?)
    }

    /// Produce renderer-ready image requests coupled to their authorized local OME-Zarr array.
    /// A selected C index is checked against the source's C axis here, after scene policy has
    /// selected visible/enabled content but before any renderer allocates or reads a chunk.
    pub fn local_layer_render_requests(
        &self,
        limits: LayerRenderLimits,
    ) -> Result<Vec<LocalLayerRenderRequest>, SessionError> {
        let plan = self.layer_render_plan(limits)?;
        plan.image_layers
            .into_iter()
            .map(|layer| {
                let source = self.layers.sources.get(&layer.layer_id).cloned().ok_or_else(|| {
                    SessionError::LayerSource(format!(
                        "image layer {} has no bound local OME-Zarr source",
                        layer.layer_id.0
                    ))
                })?;
                let channel_count = source
                    .channel_axis
                    .map(|axis| source.shape[axis as usize])
                    .unwrap_or(1);
                for channel in &layer.channels {
                    if u64::from(channel.source_index) >= channel_count {
                        return Err(SessionError::LayerSource(format!(
                            "image layer {} selected C={} but its source has {channel_count} channel(s)",
                            layer.layer_id.0, channel.source_index
                        )));
                    }
                }
                Ok(LocalLayerRenderRequest { layer, source })
            })
            .collect()
    }

    /// The same bound layer requests, but reading a chosen pyramid level.
    ///
    /// Level *selection* is a per-frame decision; re-admitting the layer is not.
    /// `prepare_portable_image_layer_at_level` takes `&mut self` and requires an empty scene, so
    /// driving a level switch through it would destroy the user's scene every frame. Nothing about
    /// a level is session state though: the source array and its physical transform are both pure
    /// functions of the dataset metadata and the level index, so a renderer can ask for a level
    /// without the session changing at all.
    ///
    /// The layer's own channel selection, transform authority and visibility are untouched; only
    /// the array being read moves.
    pub fn local_layer_render_requests_at_level(
        &self,
        limits: LayerRenderLimits,
        level: u32,
    ) -> Result<Vec<LocalLayerRenderRequest>, SessionError> {
        self.local_layer_render_requests(limits)?
            .into_iter()
            .map(|request| {
                let mut source = self.layer_level_source(request.layer.layer_id, level)?;
                source.timepoint = request.source.timepoint;
                let channel_count = source
                    .channel_axis
                    .map(|axis| source.shape[axis as usize])
                    .unwrap_or(1);
                for channel in &request.layer.channels {
                    if u64::from(channel.source_index) >= channel_count {
                        return Err(SessionError::LayerSource(format!(
                            "image layer {} selected C={} but level {level} has {channel_count} channel(s)",
                            request.layer.layer_id.0, channel.source_index
                        )));
                    }
                }
                Ok(LocalLayerRenderRequest {
                    layer: request.layer,
                    source,
                })
            })
            .collect()
    }

    /// Resolve one immutable source channel without consulting its current display visibility or
    /// enabled state. Chunk transport is source-data access: toggling a channel in WebGL must not
    /// mutate the server scene merely to make that source readable.
    pub fn local_layer_source_request_at_level(
        &self,
        layer_id: LayerId,
        level: u32,
        source_index: u32,
    ) -> Result<LocalLayerRenderRequest, SessionError> {
        let layer = self.annotations.scene.layer(layer_id).ok_or_else(|| {
            SessionError::LayerSource(format!("scene has no layer {}", layer_id.0))
        })?;
        if layer.kind != newvolim_scene::LayerKind::Image {
            return Err(SessionError::LayerSource(format!(
                "layer {} is not an image layer",
                layer_id.0
            )));
        }
        let state = layer
            .channels
            .get(source_index as usize)
            .cloned()
            .ok_or_else(|| {
                SessionError::LayerSource(format!(
                    "image layer {} has no source channel {source_index}",
                    layer_id.0
                ))
            })?;
        let mut source = self.layer_level_source(layer_id, level)?;
        source.timepoint = self
            .layers
            .sources
            .get(&layer_id)
            .map_or(0, |bound| bound.timepoint);
        let channel_count = source
            .channel_axis
            .map(|axis| source.shape[axis as usize])
            .unwrap_or(1);
        if u64::from(source_index) >= channel_count {
            return Err(SessionError::LayerSource(format!(
                    "image layer {} selected C={source_index} but level {level} has {channel_count} channel(s)",
                    layer_id.0
                )));
        }
        Ok(LocalLayerRenderRequest {
            layer: ImageLayerRenderRequest {
                layer_id,
                transform: layer.transform,
                channels: vec![SelectedChannel {
                    source_index,
                    state,
                }],
            },
            source,
        })
    }

    /// Render requests with one level per image layer, in plan order. A scene of layers at
    /// different spacings selects a different pyramid level per layer.
    pub fn local_layer_render_requests_at_levels(
        &self,
        limits: LayerRenderLimits,
        levels: &[u32],
    ) -> Result<Vec<LocalLayerRenderRequest>, SessionError> {
        let requests = self.local_layer_render_requests(limits)?;
        if requests.len() != levels.len() {
            return Err(SessionError::LayerSource(format!(
                "{} levels were given for {} image layers",
                levels.len(),
                requests.len()
            )));
        }
        requests
            .into_iter()
            .zip(levels)
            .map(|(request, &level)| {
                let mut source = self.layer_level_source(request.layer.layer_id, level)?;
                source.timepoint = request.source.timepoint;
                let channel_count = source
                    .channel_axis
                    .map(|axis| source.shape[axis as usize])
                    .unwrap_or(1);
                for channel in &request.layer.channels {
                    if u64::from(channel.source_index) >= channel_count {
                        return Err(SessionError::LayerSource(format!(
                            "image layer {} selected C={} but level {level} has {channel_count} channel(s)",
                            request.layer.layer_id.0, channel.source_index
                        )));
                    }
                }
                Ok(LocalLayerRenderRequest {
                    layer: request.layer,
                    source,
                })
            })
            .collect()
    }

    /// One layer's chunk plan at its own level for the chunks its residency demanded.
    pub fn layer_chunk_plan_for_chunks_at_level(
        &self,
        limits: LayerRenderLimits,
        layer_id: LayerId,
        level: u32,
        chunks_xyz: &[[u64; 3]],
        max_chunk_addresses: usize,
    ) -> Result<LocalLayerChunkPlan, SessionError> {
        let requests = self.local_layer_render_requests(limits)?;
        let levels = requests
            .iter()
            .map(|request| {
                if request.layer.layer_id == layer_id {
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
        let mut plans =
            self.chunk_plan_for_chunks(vec![request], chunks_xyz, max_chunk_addresses)?;
        plans.pop().ok_or_else(|| {
            SessionError::LayerSource("layer chunk planning produced no plan".into())
        })
    }

    /// One source channel's chunk plan at one level, for the browser chunk routes. Unlike
    /// [`Self::layer_chunk_plan_for_chunks_at_level`] this resolves only the named layer and
    /// channel: planning every layer of a 41-instance scene (and re-reading each layer's level
    /// metadata) cost tens of milliseconds per request. Source access does not depend on display
    /// visibility or enablement (see [`Self::local_layer_source_request_at_level`]).
    pub fn source_chunk_plan_at_level(
        &self,
        layer_id: LayerId,
        level: u32,
        channel: u32,
        chunks_xyz: &[[u64; 3]],
        max_chunk_addresses: usize,
    ) -> Result<LocalLayerChunkPlan, SessionError> {
        let request = self.local_layer_source_request_at_level(layer_id, level, channel)?;
        self.chunk_plan_for_chunks(vec![request], chunks_xyz, max_chunk_addresses)?
            .pop()
            .ok_or_else(|| {
                SessionError::LayerSource("layer chunk planning produced no plan".into())
            })
    }

    /// Plan an explicit chunk set against a chosen pyramid level.
    pub fn local_layer_chunk_plan_for_chunks_at_level(
        &self,
        limits: LayerRenderLimits,
        level: u32,
        chunks_xyz: &[[u64; 3]],
        max_chunk_addresses: usize,
    ) -> Result<Vec<LocalLayerChunkPlan>, SessionError> {
        self.chunk_plan_for_chunks(
            self.local_layer_render_requests_at_level(limits, level)?,
            chunks_xyz,
            max_chunk_addresses,
        )
    }

    /// The physical transform of one pyramid level, for a renderer choosing a level per frame.
    pub fn portable_level_transform(&self, level: u32) -> Result<LayerTransform, SessionError> {
        let metadata = self.dataset.metadata().ok_or_else(|| {
            SessionError::LayerSource("opened dataset has no parsed metadata".into())
        })?;
        let multiscale = metadata.multiscales.first().ok_or_else(|| {
            SessionError::LayerSource("dataset has no multiscale metadata".into())
        })?;
        portable_axis_aligned_transform(multiscale, level as usize)
    }

    /// One image layer's transform at a pyramid level, from the dataset that layer reads.
    pub fn portable_layer_level_transform(
        &self,
        layer_id: LayerId,
        level: u32,
    ) -> Result<LayerTransform, SessionError> {
        let (_, metadata) = self.layer_dataset(layer_id)?;
        let multiscale = metadata.multiscales.first().ok_or_else(|| {
            SessionError::LayerSource("dataset has no multiscale metadata".into())
        })?;
        let mut transform = portable_axis_aligned_transform(multiscale, level as usize)?;
        if let Some(layer) = self.annotations.scene.layer(layer_id) {
            if let Some(source) = self.layers.datasets.get(&layer_id) {
                for d in 0..3 {
                    transform.scale[d] *= source.scene_unit_scale[d];
                    transform.translation[d] *= source.scene_unit_scale[d];
                }
                // Legacy translation edits changed the level-zero effective origin.
                // Carry that physical delta to every level without scaling it by LOD.
                for d in 0..3 {
                    transform.translation[d] +=
                        layer.transform.translation[d] - source.source_transform.translation[d];
                }
            }
            transform.placement = layer.transform.placement;
        }
        Ok(transform)
    }

    /// One image layer's voxel spacings per pyramid level, from the dataset that layer reads.
    pub fn portable_layer_level_spacings(
        &self,
        layer_id: LayerId,
    ) -> Result<Vec<[f32; 3]>, SessionError> {
        let (_, metadata) = self.layer_dataset(layer_id)?;
        let multiscale = metadata.multiscales.first().ok_or_else(|| {
            SessionError::LayerSource("dataset has no multiscale metadata".into())
        })?;
        (0..multiscale.datasets.len())
            .map(|level| {
                let transform = self.portable_layer_level_transform(layer_id, level as u32)?;
                Ok(transform.scale.map(|value| value.abs() as f32))
            })
            .collect()
    }

    /// Shared physical unit of an image layer's X and Y axes, when both declare the same unit.
    pub fn portable_layer_xy_unit(
        &self,
        layer_id: LayerId,
    ) -> Result<Option<String>, SessionError> {
        self.portable_layer_plane_unit(layer_id, 0, 1)
    }

    /// Shared physical unit of two spatial axes, when both declare the same unit.
    pub fn portable_layer_plane_unit(
        &self,
        layer_id: LayerId,
        horizontal_axis: usize,
        vertical_axis: usize,
    ) -> Result<Option<String>, SessionError> {
        let (_, metadata) = self.layer_dataset(layer_id)?;
        let multiscale = metadata.multiscales.first().ok_or_else(|| {
            SessionError::LayerSource("dataset has no multiscale metadata".into())
        })?;
        let unit = |name: &str| {
            multiscale
                .axes
                .iter()
                .find(|axis| axis.name.eq_ignore_ascii_case(name))
                .and_then(|axis| axis.unit.as_deref())
        };
        let names = ["x", "y", "z"];
        let Some(horizontal) = names.get(horizontal_axis) else {
            return Ok(None);
        };
        let Some(vertical) = names.get(vertical_axis) else {
            return Ok(None);
        };
        Ok(match (unit(horizontal), unit(vertical)) {
            (Some(x), Some(y)) if x.eq_ignore_ascii_case(y) => Some(x.to_owned()),
            _ => None,
        })
    }

    /// Native portable-renderer admission: descriptors and local source bindings are derived
    /// from the same ordered scene plan, so page allocation cannot diverge from chunk selection.
    pub fn native_layer_admission(
        &self,
        limits: LayerRenderLimits,
    ) -> Result<(Vec<NativeLayerDescriptor>, Vec<LocalLayerRenderRequest>), SessionError> {
        let plan = self.layer_render_plan(limits)?;
        let descriptors = native_layer_descriptors(&plan)?;
        let requests = self.local_layer_render_requests(limits)?;
        if descriptors.len() != requests.len()
            || descriptors
                .iter()
                .zip(&requests)
                .any(|(descriptor, request)| descriptor.layer_id != request.layer.layer_id)
        {
            return Err(SessionError::LayerSource(
                "native layer descriptor order does not match local source bindings".into(),
            ));
        }
        Ok((descriptors, requests))
    }

    /// Turns ordered local chunk reads into the exact four-page input used by the portable wgpu
    /// recorder.  A descriptor page is assigned to its corresponding enabled channel, preserving
    /// scene order and the descriptor's physical transform for the later draw step.
    pub fn native_portable_page_admission(
        &self,
        descriptors: Vec<NativeLayerDescriptor>,
        plans: &[LocalLayerChunkPlan],
        loaded: &[LoadedLocalChunk],
    ) -> Result<NativePortableVolumeInput, SessionError> {
        if descriptors.len() != plans.len() {
            return Err(SessionError::LayerSource(
                "native descriptors do not match local chunk plans".into(),
            ));
        }
        if let ([descriptor], [plan]) = (descriptors.as_slice(), plans) {
            if descriptor.layer_id != plan.request.layer.layer_id {
                return Err(SessionError::LayerSource(
                    "native descriptor does not match its local layer request".into(),
                ));
            }
            if loaded.len() != plan.chunks.len()
                || loaded
                    .iter()
                    .zip(&plan.chunks)
                    .any(|(loaded, planned)| loaded.address != *planned)
            {
                return Err(SessionError::LayerSource(
                    "loaded chunks are not in the approved local chunk-plan order".into(),
                ));
            }
            let page_words = (PortablePageSubmission::PAGE_BYTES / 4) as usize;
            let mut dimensions_xyz = None;
            let mut uploads = Vec::new();
            let mut channels = Vec::new();
            let mut next_page = 0_u32;
            for channel in &plan.request.layer.channels {
                let tiles = loaded
                    .iter()
                    .filter(|loaded| loaded.address.channel == channel.source_index)
                    .map(|loaded| {
                        Ok((
                            loaded.address.clone(),
                            portable_words_xyz(
                                &loaded.bytes,
                                &loaded.address,
                                &plan.request.source,
                            )?,
                        ))
                    })
                    .collect::<Result<Vec<_>, SessionError>>()?;
                let (words, dimensions, _) =
                    assemble_portable_xyz_tiles(&tiles, &plan.request.source)?;
                if dimensions_xyz
                    .replace(dimensions)
                    .is_some_and(|previous| previous != dimensions)
                {
                    return Err(SessionError::LayerSource(
                        "selected portable channels do not share one XYZ extent".into(),
                    ));
                }
                let page_count = u32::try_from(words.chunks(page_words).len()).map_err(|_| {
                    SessionError::LayerSource("portable channel page count overflows u32".into())
                })?;
                let end = next_page.checked_add(page_count).ok_or_else(|| {
                    SessionError::LayerSource("portable channel pages overflow u32".into())
                })?;
                if page_count == 0 || end > PortablePageSubmission::PAGE_COUNT {
                    return Err(SessionError::LayerSource(
                        "selected portable channels exceed four static pages".into(),
                    ));
                }
                uploads.extend(words.chunks(page_words).enumerate().map(|(offset, words)| {
                    PortablePageUpload {
                        page: next_page + offset as u32,
                        words: words.to_vec(),
                    }
                }));
                channels.push(PortableVolumeChannel {
                    page_offset: next_page,
                    page_count,
                    transfer: PortableChannelTransfer::from(channel),
                });
                next_page = end;
            }
            let frame = NativePortableFrameInput::new(
                vec![NativeLayerDescriptor {
                    page_offset: 0,
                    page_count: next_page,
                    ..descriptor.clone()
                }],
                PortablePageSubmission::from_uploads(uploads)?,
            )?;
            return NativePortableVolumeInput::new_channels(
                frame,
                dimensions_xyz.ok_or_else(|| {
                    SessionError::LayerSource(
                        "direct portable volume has no channel dimensions".into(),
                    )
                })?,
                portable_scalar_type(&plan.request.source.dtype)?,
                channels,
            )
            .map_err(SessionError::from);
        }
        let mut dimensions_xyz = None;
        let mut scalar_type = None;
        let mut transfer = None;
        let mut loaded_offset = 0_usize;
        let mut uploads = Vec::new();
        for (descriptor, plan) in descriptors.iter().zip(plans) {
            if descriptor.layer_id != plan.request.layer.layer_id
                || descriptor.page_count as usize != plan.request.layer.channels.len()
            {
                return Err(SessionError::LayerSource(
                    "native descriptor does not match its local layer request".into(),
                ));
            }
            for (channel_offset, channel) in plan.request.layer.channels.iter().enumerate() {
                let chunk = plan
                    .chunks
                    .iter()
                    .find(|chunk| chunk.channel == channel.source_index)
                    .ok_or_else(|| {
                        SessionError::LayerSource(format!(
                            "layer {} has no chunk for selected channel {}",
                            descriptor.layer_id.0, channel.source_index
                        ))
                    })?;
                if plan
                    .chunks
                    .iter()
                    .filter(|candidate| candidate.channel == channel.source_index)
                    .count()
                    != 1
                {
                    return Err(SessionError::LayerSource(format!(
                            "layer {} channel {} needs multiple chunks; portable page admission accepts one spatial chunk per channel",
                            descriptor.layer_id.0, channel.source_index
                        )));
                }
                let loaded_chunk = loaded.get(loaded_offset).ok_or_else(|| {
                    SessionError::LayerSource(
                        "loaded chunk list is shorter than its local chunk plan".into(),
                    )
                })?;
                loaded_offset += 1;
                if loaded_chunk.address != *chunk {
                    return Err(SessionError::LayerSource(
                        "loaded chunks are not in the approved local chunk-plan order".into(),
                    ));
                }
                let words = portable_words_xyz(
                    &loaded_chunk.bytes,
                    &loaded_chunk.address,
                    &plan.request.source,
                )?;
                let chunk_dimensions = portable_dimensions_xyz(
                    &loaded_chunk.address,
                    &plan.request.source,
                    descriptor.layer_id,
                )?;
                let chunk_scalar = portable_scalar_type(&plan.request.source.dtype)?;
                let chunk_transfer = PortableChannelTransfer::from(channel);
                if dimensions_xyz.replace(chunk_dimensions).is_some()
                    || scalar_type.replace(chunk_scalar).is_some()
                    || transfer.replace(chunk_transfer).is_some()
                {
                    return Err(SessionError::LayerSource(
                        "direct portable admission currently accepts one selected image layer; ordered multi-layer composition needs its own scene packet".into(),
                    ));
                }
                uploads.push(PortablePageUpload {
                    page: descriptor.page_offset + channel_offset as u32,
                    words,
                });
            }
        }
        if loaded_offset != loaded.len() {
            return Err(SessionError::LayerSource(
                "loaded chunk list contains entries outside its approved local chunk plan".into(),
            ));
        }
        let submission = PortablePageSubmission::from_uploads(uploads)?;
        let frame = NativePortableFrameInput::new(descriptors, submission)?;
        NativePortableVolumeInput::new(
            frame,
            dimensions_xyz.ok_or_else(|| {
                SessionError::LayerSource("direct portable volume has no chunk dimensions".into())
            })?,
            scalar_type.ok_or_else(|| {
                SessionError::LayerSource("direct portable volume has no scalar type".into())
            })?,
            transfer.ok_or_else(|| {
                SessionError::LayerSource("direct portable volume has no channel transfer".into())
            })?,
        )
        .map_err(SessionError::from)
    }

    /// Admit every selected local image layer into one ordered scene packet for the world-ray
    /// recorder. Unlike the direct-volume specialization, each layer retains its own XYZ extent,
    /// voxel origin, transform, and channel ranges while all payloads share four static pages.
    pub fn native_portable_scene_page_admission(
        &self,
        descriptors: Vec<NativeLayerDescriptor>,
        plans: &[LocalLayerChunkPlan],
        loaded: &[LoadedLocalChunk],
    ) -> Result<NativePortableSceneInput, SessionError> {
        if descriptors.len() != plans.len() {
            return Err(SessionError::LayerSource(
                "native descriptors do not match local chunk plans".into(),
            ));
        }
        let page_words = (PortablePageSubmission::PAGE_BYTES / 4) as usize;
        let mut loaded_offset = 0_usize;
        let mut next_page = 0_u32;
        let mut uploads = Vec::new();
        let mut scene_descriptors = Vec::new();
        let mut layers = Vec::new();
        for (descriptor, plan) in descriptors.iter().zip(plans) {
            let plan_loaded = loaded
                .get(loaded_offset..loaded_offset + plan.chunks.len())
                .ok_or_else(|| {
                    SessionError::LayerSource(
                        "loaded chunk list is shorter than its approved local chunk plan".into(),
                    )
                })?;
            loaded_offset += plan.chunks.len();
            if descriptor.layer_id != plan.request.layer.layer_id
                || plan_loaded
                    .iter()
                    .zip(&plan.chunks)
                    .any(|(loaded, planned)| loaded.address != *planned)
            {
                return Err(SessionError::LayerSource(
                    "loaded chunks are not in approved local layer-plan order".into(),
                ));
            }
            let first_chunk = plan.chunks.first().ok_or_else(|| {
                SessionError::LayerSource("portable scene layer has no chunks".into())
            })?;
            let voxel_origin_xyz = std::array::from_fn(|axis| {
                first_chunk.spatial_chunk_xyz[axis]
                    .checked_mul(plan.request.source.spatial_chunk_shape(axis))
                    .ok_or_else(|| {
                        SessionError::LayerSource(
                            "portable scene voxel origin overflows u64".into(),
                        )
                    })
            });
            let [origin_x, origin_y, origin_z] = voxel_origin_xyz;
            let voxel_origin_xyz = [origin_x?, origin_y?, origin_z?];
            let mut dimensions_xyz = None;
            let mut channels = Vec::new();
            for channel in &plan.request.layer.channels {
                let tiles = plan_loaded
                    .iter()
                    .filter(|loaded| loaded.address.channel == channel.source_index)
                    .map(|loaded| {
                        Ok((
                            loaded.address.clone(),
                            portable_words_xyz(
                                &loaded.bytes,
                                &loaded.address,
                                &plan.request.source,
                            )?,
                        ))
                    })
                    .collect::<Result<Vec<_>, SessionError>>()?;
                let (words, dimensions, _) =
                    assemble_portable_xyz_tiles(&tiles, &plan.request.source)?;
                if dimensions_xyz
                    .replace(dimensions)
                    .is_some_and(|previous| previous != dimensions)
                {
                    return Err(SessionError::LayerSource(
                        "portable scene channels do not share one XYZ extent".into(),
                    ));
                }
                let page_count = u32::try_from(words.chunks(page_words).len()).map_err(|_| {
                    SessionError::LayerSource(
                        "portable scene channel page count overflows u32".into(),
                    )
                })?;
                let end = next_page.checked_add(page_count).ok_or_else(|| {
                    SessionError::LayerSource("portable scene pages overflow u32".into())
                })?;
                if page_count == 0 || end > PortablePageSubmission::PAGE_COUNT {
                    return Err(SessionError::LayerSource(
                        "selected portable scene exceeds four static pages".into(),
                    ));
                }
                uploads.extend(words.chunks(page_words).enumerate().map(|(offset, words)| {
                    PortablePageUpload {
                        page: next_page + offset as u32,
                        words: words.to_vec(),
                    }
                }));
                channels.push(PortableVolumeChannel {
                    page_offset: next_page,
                    page_count,
                    transfer: PortableChannelTransfer::from(channel),
                });
                next_page = end;
            }
            let dimensions_xyz = dimensions_xyz.ok_or_else(|| {
                SessionError::LayerSource("portable scene layer has no channel dimensions".into())
            })?;
            scene_descriptors.push(NativeLayerDescriptor {
                layer_id: descriptor.layer_id,
                page_offset: channels
                    .first()
                    .map(|channel| channel.page_offset)
                    .unwrap_or(next_page),
                page_count: channels.iter().map(|channel| channel.page_count).sum(),
                transform: descriptor.transform,
            });
            layers.push(PortableSceneLayerInput {
                layer_id: descriptor.layer_id,
                transform: descriptor.transform,
                voxel_origin_xyz,
                dimensions_xyz,
                scalar_type: portable_scalar_type(&plan.request.source.dtype)?,
                channels,
            });
        }
        if loaded_offset != loaded.len() {
            return Err(SessionError::LayerSource(
                "loaded chunks contain entries outside approved local chunk plans".into(),
            ));
        }
        NativePortableSceneInput::new(
            NativePortableFrameInput::new(
                scene_descriptors,
                PortablePageSubmission::from_uploads(uploads)?,
            )?,
            layers,
        )
        .map_err(SessionError::from)
    }

    /// Expand bound layer requests into a bounded set of concrete Zarr chunk assets.  `region`
    /// is expressed in XYZ chunk coordinates, while every resulting `coordinates` vector keeps
    /// the dataset's original axis order for direct use by a v2/v3 store adapter.
    pub fn local_layer_chunk_plan(
        &self,
        limits: LayerRenderLimits,
        region: SpatialChunkRegion,
        max_chunk_addresses: usize,
    ) -> Result<Vec<LocalLayerChunkPlan>, SessionError> {
        if region.extent_xyz.contains(&0) {
            return Err(SessionError::LayerSource(
                "spatial chunk region extent must be non-zero".into(),
            ));
        }
        if max_chunk_addresses == 0 {
            return Err(SessionError::LayerSource(
                "chunk-address capacity must be non-zero".into(),
            ));
        }
        let requests = self.local_layer_render_requests(limits)?;
        let mut remaining = max_chunk_addresses;
        requests
            .into_iter()
            .map(|request| {
                let source = &request.source;
                let spatial_counts: [u64; 3] = std::array::from_fn(|xyz| {
                    source.spatial_shape(xyz).div_ceil(source.spatial_chunk_shape(xyz))
                });
                let end_xyz = [
                    region.origin_xyz[0]
                        .checked_add(u64::from(region.extent_xyz[0]))
                        .ok_or_else(|| {
                            SessionError::LayerSource("spatial chunk region overflows u64".into())
                        })?,
                    region.origin_xyz[1]
                        .checked_add(u64::from(region.extent_xyz[1]))
                        .ok_or_else(|| {
                            SessionError::LayerSource("spatial chunk region overflows u64".into())
                        })?,
                    region.origin_xyz[2]
                        .checked_add(u64::from(region.extent_xyz[2]))
                        .ok_or_else(|| {
                            SessionError::LayerSource("spatial chunk region overflows u64".into())
                        })?,
                ];
                if region
                    .origin_xyz
                    .iter()
                    .zip(end_xyz.iter().zip(spatial_counts.iter()))
                    .any(|(origin, (end, count))| *origin >= *count || *end > *count)
                {
                    return Err(SessionError::LayerSource(format!(
                        "spatial chunk region {:?}+{:?} is outside source chunk grid {:?}",
                        region.origin_xyz, region.extent_xyz, spatial_counts
                    )));
                }
                let count = usize::try_from(region.extent_xyz[0])
                    .ok()
                    .and_then(|count| count.checked_mul(region.extent_xyz[1] as usize))
                    .and_then(|count| count.checked_mul(region.extent_xyz[2] as usize))
                    .and_then(|count| count.checked_mul(request.layer.channels.len()))
                    .ok_or_else(|| SessionError::LayerSource("chunk address count overflows usize".into()))?;
                if count > remaining {
                    return Err(SessionError::LayerSource(format!(
                        "chunk request needs {count} addresses but only {remaining} remain in its bound"
                    )));
                }
                remaining -= count;
                let mut chunks = Vec::with_capacity(count);
                for channel in &request.layer.channels {
                    for z in region.origin_xyz[2]..end_xyz[2] {
                        for y in region.origin_xyz[1]..end_xyz[1] {
                            for x in region.origin_xyz[0]..end_xyz[0] {
                                chunks.push(chunk_address(&request, channel, [x, y, z])?);
                            }
                        }
                    }
                }
                Ok(LocalLayerChunkPlan { request, chunks })
            })
            .collect()
    }

    /// Expand bound layer requests over an **explicit** set of XYZ chunk coordinates.
    ///
    /// The region planner can only describe a box, which is why the desktop scene route had to be
    /// told which chunks to render by its caller. Demand-driven planning produces whatever set the
    /// renderer actually missed, which is generally not a box. Both planners build their addresses
    /// through the same `chunk_address` helper, so path construction, axis order, channel and
    /// timepoint placement, and edge-aware logical extents cannot drift apart.
    pub fn local_layer_chunk_plan_for_chunks(
        &self,
        limits: LayerRenderLimits,
        chunks_xyz: &[[u64; 3]],
        max_chunk_addresses: usize,
    ) -> Result<Vec<LocalLayerChunkPlan>, SessionError> {
        if max_chunk_addresses == 0 {
            return Err(SessionError::LayerSource(
                "chunk-address capacity must be non-zero".into(),
            ));
        }
        if chunks_xyz.is_empty() {
            return Err(SessionError::LayerSource(
                "explicit chunk plan needs at least one chunk".into(),
            ));
        }
        self.chunk_plan_for_chunks(
            self.local_layer_render_requests(limits)?,
            chunks_xyz,
            max_chunk_addresses,
        )
    }

    pub(super) fn chunk_plan_for_chunks(
        &self,
        requests: Vec<LocalLayerRenderRequest>,
        chunks_xyz: &[[u64; 3]],
        max_chunk_addresses: usize,
    ) -> Result<Vec<LocalLayerChunkPlan>, SessionError> {
        if max_chunk_addresses == 0 {
            return Err(SessionError::LayerSource(
                "chunk-address capacity must be non-zero".into(),
            ));
        }
        if chunks_xyz.is_empty() {
            return Err(SessionError::LayerSource(
                "explicit chunk plan needs at least one chunk".into(),
            ));
        }
        let mut remaining = max_chunk_addresses;
        requests
            .into_iter()
            .map(|request| {
                let source = &request.source;
                let spatial_counts: [u64; 3] = std::array::from_fn(|xyz| {
                    source.spatial_shape(xyz).div_ceil(source.spatial_chunk_shape(xyz))
                });
                let mut unique: Vec<[u64; 3]> = Vec::with_capacity(chunks_xyz.len());
                for chunk in chunks_xyz {
                    if chunk
                        .iter()
                        .zip(spatial_counts.iter())
                        .any(|(coordinate, count)| *coordinate >= *count)
                    {
                        return Err(SessionError::LayerSource(format!(
                            "chunk {chunk:?} is outside source chunk grid {spatial_counts:?}"
                        )));
                    }
                    if !unique.contains(chunk) {
                        unique.push(*chunk);
                    }
                }
                // Ascending order keeps this plan a pure function of the demanded set, matching
                // `PortableChunkPlan`, whose page ordinals are static binding slots.
                unique.sort_unstable();
                let count = unique
                    .len()
                    .checked_mul(request.layer.channels.len())
                    .ok_or_else(|| {
                        SessionError::LayerSource("chunk address count overflows usize".into())
                    })?;
                if count > remaining {
                    return Err(SessionError::LayerSource(format!(
                        "chunk request needs {count} addresses but only {remaining} remain in its bound"
                    )));
                }
                remaining -= count;
                let mut addresses = Vec::with_capacity(count);
                for channel in &request.layer.channels {
                    for chunk in &unique {
                        addresses.push(chunk_address(&request, channel, *chunk)?);
                    }
                }
                Ok(LocalLayerChunkPlan {
                    request,
                    chunks: addresses,
                })
            })
            .collect()
    }

    /// Physical voxel spacing of every declared pyramid level, finest first.
    ///
    /// This is the input `palace_core::gpu::select_portable_level` needs, and it must come from
    /// each dataset's own NGFF coordinate transformations: a pyramid can downsample its axes by
    /// different factors per level, which is exactly the case the committed anisotropic fixture
    /// covers, so reusing level zero's spacing would choose the wrong level.
    pub fn portable_level_spacings(&self) -> Result<Vec<[f32; 3]>, SessionError> {
        let metadata = self.dataset.metadata().ok_or_else(|| {
            SessionError::LayerSource("open a local OME-Zarr dataset before reading levels".into())
        })?;
        let multiscale = metadata.multiscales.first().ok_or_else(|| {
            SessionError::LayerSource("dataset has no multiscale metadata".into())
        })?;
        (0..multiscale.datasets.len())
            .map(|level| {
                let transform = portable_axis_aligned_transform(multiscale, level)?;
                Ok(transform.scale.map(|value| value.abs() as f32))
            })
            .collect()
    }
}
