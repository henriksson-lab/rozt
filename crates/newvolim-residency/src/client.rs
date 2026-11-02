use std::collections::HashMap;

use newvolim_protocol::{ScenePlan, Xyz};
use palace_core::gpu::{
    scene_dvr_dispatch, PortableChunkGrid, PortableDvrPageFrameInput, PortableDvrSceneChannel,
    PortableDvrSceneFrameInput, PortableDvrSceneLayer, PortableDvrSceneResidency,
    PortableDvrVolumeLevel, PortableFeedbackKey, PortablePageTable, PortableRayInterval,
    PortableResidencyLoop, PortableResidencyStep, PortableResidencyTag, PortableSurfaceEvent,
    PortableTensorPage, PortableTransferFunction, SceneDvrDispatch,
};

use crate::chunk_cache::ChunkCache;
use crate::limits::{MAX_ITERATIONS, PAGE_TABLE_CAPACITY, PAGE_TABLE_PROBES};
use crate::page_assembly::assemble_pages;
use crate::rays::rays_from_words;
use crate::request::{ChunkRequest, StepOutcome};

struct ChannelLoop {
    layer: usize,
    channel: usize,
    residency: PortableResidencyLoop,
}

/// One frame's residency: the plan, its rays, one loop per channel, and the cache.
pub struct ClientResidency {
    plan: ScenePlan,
    rays: Vec<PortableRayInterval>,
    surface_events: Vec<Option<PortableSurfaceEvent>>,
    loops: Vec<ChannelLoop>,
    cache: ChunkCache,
}

impl ClientResidency {
    /// Start a frame from a plan and its rays (as the wire words), over a cache from earlier
    /// frames. Every loop starts empty, exactly as the server's do.
    pub fn new(mut plan: ScenePlan, ray_words: &[u32], cache: ChunkCache) -> Result<Self, String> {
        let rays = rays_from_words(ray_words)?;
        let pixels = plan.width as usize * plan.height as usize;
        if rays.len() != pixels {
            return Err(format!(
                "plan is {}×{} but {} rays were given",
                plan.width,
                plan.height,
                rays.len()
            ));
        }
        if plan.levels.len() != plan.layers.len() || plan.level_counts.len() != plan.layers.len() {
            return Err("plan levels do not match its layers".into());
        }
        // The compact browser plan deliberately omits its per-pixel rays; they are regenerated
        // locally immediately before this constructor. Fit the step here as well as on the
        // server so an oblique ray through an anisotropic volume cannot make the otherwise valid
        // scene packet fail admission.
        let longest = rays
            .iter()
            .map(|ray| (ray.far() - ray.near()).max(0.0))
            .fold(0.0_f32, f32::max);
        let bounded = longest / PortableTransferFunction::MAX_DVR_SAMPLES_PER_RAY as f32;
        plan.step = plan.step.max(bounded * (1.0 + 4.0 * f32::EPSILON));
        let mut loops = Vec::new();
        for (layer_index, layer) in plan.layers.iter().enumerate() {
            if layer.scalar_encoding > 1 {
                return Err("unsupported scene scalar encoding".into());
            }
            let grid = PortableChunkGrid::new(layer.dimensions_xyz, layer.chunk_shape_xyz)
                .ok_or_else(|| format!("layer {} has an empty extent or chunk", layer.layer_id))?;
            for (channel_index, channel) in layer.channels.iter().enumerate() {
                if PortableResidencyTag::compose(channel.ordinal, layer.level) != Some(channel.tag)
                {
                    return Err(format!(
                        "channel ordinal {} at level {} does not give tag {}",
                        channel.ordinal, layer.level, channel.tag
                    ));
                }
                let residency = PortableResidencyLoop::new(
                    channel.tag,
                    grid,
                    channel.owner_base,
                    PAGE_TABLE_CAPACITY,
                    PAGE_TABLE_PROBES,
                    MAX_ITERATIONS,
                )
                .ok_or_else(|| "residency loop could not be started".to_owned())?;
                loops.push(ChannelLoop {
                    layer: layer_index,
                    channel: channel_index,
                    residency,
                });
            }
        }
        if loops.is_empty() {
            return Err("plan has no channels".into());
        }
        Ok(Self {
            plan,
            rays,
            surface_events: vec![None; pixels],
            loops,
            cache,
        })
    }

    pub fn plan(&self) -> &ScenePlan {
        &self.plan
    }

    pub fn cache(&self) -> &ChunkCache {
        &self.cache
    }

    pub fn into_cache(self) -> ChunkCache {
        self.cache
    }

    /// Insert screen-projected filled surfaces into the same ordered ray composition as the
    /// image volume. The projection is independent of pyramid level, so callers may reuse it if
    /// residency has to coarsen the image.
    pub fn set_surface_events(
        &mut self,
        surface_events: Vec<Option<PortableSurfaceEvent>>,
    ) -> Result<(), String> {
        if surface_events.len() != self.rays.len() {
            return Err(format!(
                "frame has {} rays but {} surface events were given",
                self.rays.len(),
                surface_events.len()
            ));
        }
        self.surface_events = surface_events;
        Ok(())
    }

    fn request_for(&self, channel_loop: &ChannelLoop, chunk_index: u32) -> ChunkRequest {
        let layer = &self.plan.layers[channel_loop.layer];
        let channel = &layer.channels[channel_loop.channel];
        let chunk_xyz = PortableChunkGrid::new(layer.dimensions_xyz, layer.chunk_shape_xyz)
            .and_then(|grid| grid.coordinate_of(chunk_index))
            .map(Xyz::from)
            .unwrap_or(Xyz::from([u32::MAX; 3]));
        ChunkRequest {
            layer_id: layer.layer_id,
            source: layer.source.clone(),
            level: layer.level,
            source_index: channel.source_index,
            scalar_encoding: layer.scalar_encoding,
            ordinal: channel.ordinal,
            chunk_index,
            chunk_xyz,
        }
    }

    /// The planned chunks the cache does not hold yet, in plan order.
    pub fn missing_chunks(&self) -> Vec<ChunkRequest> {
        let mut missing = Vec::new();
        for channel_loop in &self.loops {
            for chunk in channel_loop.residency.plan().chunks() {
                let request = self.request_for(channel_loop, chunk.chunk_index);
                if !self.cache.contains(&request) {
                    missing.push(request);
                }
            }
        }
        missing
    }

    pub fn insert_chunk(&mut self, request: &ChunkRequest, words: Vec<u32>) {
        self.cache.preload(request, words);
    }

    /// Feed the shader's request buffer (all `request_capacity` words, `u32::MAX` for empty
    /// slots) to the loops: exactly the server's decoding and routing by channel ordinal.
    pub fn absorb_requests(&mut self, request_words: &[u32]) -> Result<StepOutcome, String> {
        let mut per_loop: Vec<Vec<PortableFeedbackKey>> = vec![Vec::new(); self.loops.len()];
        for &packed in request_words {
            if packed == u32::MAX {
                continue;
            }
            let key = PortableFeedbackKey::new(packed & 0x00ff_ffff, packed >> 24)
                .ok_or_else(|| format!("request {packed:#x} is not a feedback key"))?;
            let ordinal = PortableResidencyTag::channel(key.level());
            let slot = self
                .loops
                .iter()
                .position(|channel_loop| {
                    let layer = &self.plan.layers[channel_loop.layer];
                    layer.channels[channel_loop.channel].ordinal == ordinal
                })
                .ok_or_else(|| format!("request {packed:#x} names channel ordinal {ordinal}, which this frame has not"))?;
            per_loop[slot].push(key);
        }
        let mut complete = true;
        for (channel_loop, keys) in self.loops.iter_mut().zip(per_loop) {
            match channel_loop
                .residency
                .absorb(keys)
                .ok_or("scene shader demanded a chunk outside its own channel")?
            {
                PortableResidencyStep::Complete => {}
                PortableResidencyStep::Planned => complete = false,
                PortableResidencyStep::ExceedsPortableBound { required_pages } => {
                    return Ok(StepOutcome::ExceedsPortableBound { required_pages })
                }
                other => return Err(format!("residency loop stopped: {other:?}")),
            }
        }
        Ok(if complete {
            StepOutcome::Complete
        } else {
            StepOutcome::Planned
        })
    }

    /// The pages of one channel from the cache, in the plan's placement: the server's
    /// `demand_scene_layer_pages` + `portable_chunk_plan_pages`, with the cache for the disk.
    fn channel_pages(&self, channel_loop: &ChannelLoop) -> Result<Vec<PortableTensorPage>, String> {
        let plan = channel_loop.residency.plan();
        let layer = &self.plan.layers[channel_loop.layer];
        let channel = &layer.channels[channel_loop.channel];
        if plan.chunks().is_empty() {
            // The bootstrap frame: a one-word placeholder with this channel's own owner, so page
            // owners never alias across channels.
            return PortableTensorPage::new(channel.owner_base, vec![0])
                .map(|page| vec![page])
                .ok_or_else(|| "placeholder page is invalid".to_owned());
        }
        let chunks = plan
            .chunks()
            .iter()
            .map(|chunk| {
                let request = self.request_for(channel_loop, chunk.chunk_index);
                self.cache
                    .get(&request)
                    .map(|words| (chunk.chunk_index, words))
                    .ok_or_else(|| format!("decoded chunk {} is absent", chunk.chunk_index))
            })
            .collect::<Result<HashMap<_, _>, _>>()?;
        let pages = assemble_pages(plan, |chunk_index| {
            chunks.get(&chunk_index).map(|words| words.as_ref())
        })?;
        pages
            .into_iter()
            .zip(plan.page_owners())
            .map(|(words, &owner)| {
                PortableTensorPage::new(owner, words)
                    .ok_or_else(|| "assembled page is invalid".to_owned())
            })
            .collect()
    }

    /// The admitted scene and its residency map for the current plans: the server's
    /// `assemble_demand_scene`.
    pub fn assemble(&self) -> Result<(PortableDvrSceneFrameInput, PortablePageTable), String> {
        let mut table = PortablePageTable::new(PAGE_TABLE_CAPACITY, PAGE_TABLE_PROBES)
            .ok_or("residency map could not be built")?;
        let mut bound_pages = 0_usize;
        let mut scene_layers = Vec::with_capacity(self.plan.layers.len());
        let mut loop_index = 0_usize;
        for (layer_index, layer) in self.plan.layers.iter().enumerate() {
            let mut scene_channels = Vec::with_capacity(layer.channels.len());
            for (channel_index, channel) in layer.channels.iter().enumerate() {
                let channel_loop = &self.loops[loop_index];
                if channel_loop.layer != layer_index || channel_loop.channel != channel_index {
                    return Err("residency loops are out of plan order".into());
                }
                table
                    .insert_plan(channel_loop.residency.plan())
                    .ok_or("two channels collided in the residency map")?;
                let pages = self.channel_pages(channel_loop)?;
                bound_pages += pages.len();
                if bound_pages > PortableDvrPageFrameInput::MAX_PAGES {
                    return Err(format!(
                        "the scene needs {bound_pages} static pages, beyond the portable bound"
                    ));
                }
                let volume = PortableDvrVolumeLevel::new_demand_resident(
                    layer.dimensions_xyz,
                    layer.minimum,
                    layer.maximum,
                    pages,
                )
                .ok_or("scene volume is invalid")?;
                let transfer = PortableTransferFunction::new(
                    channel.transfer_min,
                    channel.transfer_max,
                    channel.transfer_entries.clone(),
                )
                .ok_or("transfer function is invalid")?;
                let mode = if channel.render_mode == 1 {
                    palace_core::gpu::PortableDvrChannelMode::Isosurface
                } else {
                    palace_core::gpu::PortableDvrChannelMode::Volume
                };
                scene_channels.push(
                    PortableDvrSceneChannel::with_residency(
                        volume,
                        transfer,
                        PortableDvrSceneResidency::new(layer.chunk_shape_xyz, channel.tag)
                            .ok_or("residency tag is outside the portable key")?,
                    )
                    .with_scalar_encoding(if layer.scalar_encoding == 1 {
                        palace_core::gpu::PortableScalarEncoding::Float32
                    } else {
                        palace_core::gpu::PortableScalarEncoding::Unsigned
                    })
                    .with_render_mode(mode, channel.isosurface_value)
                    .with_scene_to_source(layer.scene_to_source)
                    .ok_or("scene plan has invalid image placement")?,
                );
                loop_index += 1;
            }
            scene_layers
                .push(PortableDvrSceneLayer::new(scene_channels).ok_or("scene layer is invalid")?);
        }
        let input = PortableDvrSceneFrameInput::new(
            self.plan.width,
            self.plan.height,
            scene_layers,
            self.rays.clone(),
            self.plan.step,
            self.plan.opacity_reference,
        )
        .ok_or("scene frame is not admitted")?
        .with_surface_events(self.surface_events.clone())
        .ok_or("scene surface events are not admitted")?;
        Ok((input, table))
    }

    /// The nine bindings for the scene shader, byte-identical to the recorder's.
    pub fn dispatch(&self) -> Result<SceneDvrDispatch, String> {
        let (input, table) = self.assemble()?;
        scene_dvr_dispatch(&input, Some(&table), PAGE_TABLE_CAPACITY, PAGE_TABLE_PROBES)
    }
}
