//! The demand-driven residency loop, as a client.
//!
//! The server's demand route (`newvolim-portable`) runs one `PortableResidencyLoop` per
//! (layer, channel), dispatches the scene shader, reads the chunks it missed, plans them into
//! the four static pages, reads them from disk and dispatches again until nothing is missing.
//! This crate is that loop with the two host-bound steps taken out: it does not read chunks
//! (it says which it needs, by layer, level, channel and chunk index) and it does not dispatch
//! (it hands out the byte-identical [`SceneDvrDispatch`] the recorder would build). A browser
//! page drives it with HTTP fetches and WebGPU; a native test drives it with the session's own
//! reads and the local adapter and pins the frame against the server's.
//!
//! What persists across frames is the [`ChunkCache`]: chunk words keyed by channel ordinal,
//! level and chunk index, bounded in words, so a camera move at the same level fetches only
//! what came into view.

pub mod points;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use futures::channel::oneshot;
use newvolim_cache::{BoundedCachePolicy, ClaimGuard, PolicyClaim};
pub use newvolim_protocol::{
    PlanChannel, PlanLayer, RayCamera, ScenePlan, SourcePlan, SourcePlanChannel, SourcePlanLayer,
};
use newvolim_protocol::{SourceIdentity, Xyz};
use palace_core::gpu::{
    scene_dvr_dispatch, PortableChunkGrid, PortableDvrPageFrameInput, PortableDvrSceneChannel,
    PortableDvrSceneFrameInput, PortableDvrSceneLayer, PortableDvrSceneResidency,
    PortableDvrVolumeLevel, PortableFeedbackKey, PortablePageTable, PortableRayInterval,
    PortableResidencyLoop, PortableResidencyStep, PortableResidencyTag, PortableSurfaceEvent,
    PortableTensorPage, PortableTransferFunction, SceneDvrDispatch,
};
use palace_core::{data::Vector, dim::D3};
use serde::{Deserialize, Serialize};

/// The residency map the demand route builds: 4096 slots, 16 probes.
pub const PAGE_TABLE_CAPACITY: usize = 4_096;
pub const PAGE_TABLE_PROBES: usize = 16;
/// The demand route's bound on feedback iterations per frame.
pub const MAX_ITERATIONS: usize = 24;
/// A ray on the wire: origin, direction, near, far as `f32` bits.
pub const RAY_WORDS: usize = 8;

#[cfg(test)]
fn identity_scene_to_source() -> [[f32; 4]; 3] {
    [[1., 0., 0., 0.], [0., 1., 0., 0.], [0., 0., 1., 0.]]
}

/// One chunk the client must fetch: enough for the server to read it.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChunkRequest {
    pub layer_id: u64,
    pub source: SourceIdentity,
    pub level: u32,
    pub source_index: u32,
    /// Source scalar contract: 0 = unsigned word, 1 = IEEE float32. It is part of cache identity
    /// so a source revision can never be reinterpreted through a different decoder.
    #[serde(default)]
    pub scalar_encoding: u32,
    pub ordinal: u32,
    pub chunk_index: u32,
    /// The chunk's grid coordinate, which is what the server's chunk planner takes.
    pub chunk_xyz: Xyz<u32>,
}

/// What one absorption of the shader's request buffer decided.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StepOutcome {
    /// No channel missed anything: the last frame is final.
    Complete,
    /// At least one channel planned more chunks; fetch what [`ClientResidency::missing_chunks`]
    /// lists and dispatch again.
    Planned,
    /// A channel's working set does not fit the four pages at this level; replan coarser.
    ExceedsPortableBound { required_pages: usize },
}

/// Complete immutable identity of one decoded source chunk. Display recipes are intentionally
/// absent: LUT edits must reuse the same source values.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ChunkKey {
    pub source: SourceIdentity,
    pub level: u32,
    pub source_index: u32,
    pub scalar_encoding: u32,
    pub chunk_index: u32,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ChunkCacheTelemetry {
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub entries: usize,
    pub bytes: usize,
    pub pinned_bytes: usize,
    pub in_flight: usize,
}

#[derive(Debug)]
struct ChunkCacheInner {
    words: HashMap<ChunkKey, Arc<[u32]>>,
    policy: BoundedCachePolicy<ChunkKey>,
    waiters: HashMap<ChunkKey, Vec<oneshot::Sender<bool>>>,
    hits: u64,
    misses: u64,
}

impl Default for ChunkCacheInner {
    fn default() -> Self {
        Self {
            words: HashMap::new(),
            policy: BoundedCachePolicy::new(0),
            waiters: HashMap::new(),
            hits: 0,
            misses: 0,
        }
    }
}

/// Decoded words shared by every pane and browser 3D frame. Cloning the handle does not clone
/// chunk memory. Access refreshes true LRU order; visible callers may pin keys across redraws.
#[derive(Clone, Debug, Default)]
pub struct ChunkCache {
    inner: Arc<Mutex<ChunkCacheInner>>,
}

pub struct ChunkFetchClaim {
    cache: ChunkCache,
    policy_claim: PolicyClaim<ChunkKey>,
    guard: ClaimGuard<ChunkKey, Box<dyn FnOnce(ChunkKey) + Send>>,
}

impl ChunkFetchClaim {
    pub fn complete(self, words: Vec<u32>) {
        let key = self.guard.finish();
        self.cache.complete_claimed(self.policy_claim, key, words);
    }
}

impl ChunkCache {
    pub fn new(budget_words: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(ChunkCacheInner {
                policy: BoundedCachePolicy::new(budget_words),
                ..ChunkCacheInner::default()
            })),
        }
    }

    pub fn key(request: &ChunkRequest) -> ChunkKey {
        ChunkKey {
            source: request.source.clone(),
            level: request.level,
            source_index: request.source_index,
            scalar_encoding: request.scalar_encoding,
            chunk_index: request.chunk_index,
        }
    }

    pub fn contains(&self, request: &ChunkRequest) -> bool {
        let key = Self::key(request);
        let mut inner = self.inner.lock().expect("chunk cache lock poisoned");
        if inner.words.contains_key(&key) {
            inner.policy.touch(&key);
            inner.hits = inner.hits.saturating_add(1);
            true
        } else {
            inner.misses = inner.misses.saturating_add(1);
            false
        }
    }

    pub fn get(&self, request: &ChunkRequest) -> Option<Arc<[u32]>> {
        let key = Self::key(request);
        let mut inner = self.inner.lock().expect("chunk cache lock poisoned");
        let result = inner.words.get(&key).cloned();
        if result.is_some() {
            inner.policy.touch(&key);
            inner.hits = inner.hits.saturating_add(1);
        } else {
            inner.misses = inner.misses.saturating_add(1);
        }
        result
    }

    /// Insert one chunk, evicting the oldest until the hard budget holds. A chunk larger than the
    /// complete cache budget is not retained; a caller that needs transient use must keep its own
    /// shared copy rather than turning the cache into unbounded shared state.
    pub fn preload(&self, request: &ChunkRequest, words: Vec<u32>) {
        let key = Self::key(request);
        let mut inner = self.inner.lock().expect("chunk cache lock poisoned");
        let words: Arc<[u32]> = words.into();
        let evicted = inner.policy.preload(key.clone(), words.len());
        inner.words.insert(key, words);
        for evicted in evicted {
            inner.words.remove(&evicted);
        }
    }

    fn complete_claimed(
        &self,
        policy_claim: PolicyClaim<ChunkKey>,
        key: ChunkKey,
        words: Vec<u32>,
    ) {
        let mut inner = self.inner.lock().expect("chunk cache lock poisoned");
        let words: Arc<[u32]> = words.into();
        debug_assert_eq!(policy_claim.key(), &key);
        let evicted = inner.policy.complete(policy_claim, words.len());
        let admitted = inner.policy.contains(&key);
        if admitted {
            inner.words.insert(key.clone(), words);
        }
        for evicted in evicted {
            inner.words.remove(&evicted);
        }
        notify_chunk_waiters(&mut inner, &key, admitted);
    }

    /// Atomically claim responsibility for fetching a missing key. Exactly one concurrent pane
    /// receives the claim; other panes wait for that owner to insert, abandon, or complete a
    /// value which the hard cache budget declines to admit.
    pub fn claim_fetch(&self, request: &ChunkRequest) -> Option<ChunkFetchClaim> {
        let key = Self::key(request);
        let mut inner = self.inner.lock().expect("chunk cache lock poisoned");
        let policy_claim = inner.policy.claim(key.clone())?;
        drop(inner);
        let abandoned_cache = self.clone();
        Some(ChunkFetchClaim {
            cache: self.clone(),
            policy_claim,
            guard: ClaimGuard::new(
                key,
                Box::new(move |key| {
                    let mut inner = abandoned_cache
                        .inner
                        .lock()
                        .expect("chunk cache lock poisoned");
                    inner.policy.abandon(&key);
                    notify_chunk_waiters(&mut inner, &key, false);
                }),
            ),
        })
    }

    pub fn is_in_flight(&self, request: &ChunkRequest) -> bool {
        self.inner
            .lock()
            .expect("chunk cache lock poisoned")
            .policy
            .is_in_flight(&Self::key(request))
    }

    /// Wait for the owner of this exact immutable chunk fetch. This is notification-driven so
    /// hidden panes do not wake the browser every 10 ms while another pane owns the request.
    /// `true` means the value is resident; `false` means the fetch was abandoned or completed
    /// without cache admission, and the caller may retry, use its own transient value, or stop.
    pub async fn wait_fetch(&self, request: &ChunkRequest) -> bool {
        let key = Self::key(request);
        let receiver = {
            let mut inner = self.inner.lock().expect("chunk cache lock poisoned");
            if inner.words.contains_key(&key) {
                return true;
            }
            if !inner.policy.is_in_flight(&key) {
                return false;
            }
            let (sender, receiver) = oneshot::channel();
            inner.waiters.entry(key).or_default().push(sender);
            receiver
        };
        receiver.await.unwrap_or(false)
    }

    pub fn pin(&self, request: &ChunkRequest) {
        let mut inner = self.inner.lock().expect("chunk cache lock poisoned");
        inner.policy.pin(Self::key(request));
    }

    pub fn unpin(&self, request: &ChunkRequest) {
        let mut inner = self.inner.lock().expect("chunk cache lock poisoned");
        let key = Self::key(request);
        let evicted = inner.policy.unpin(&key);
        for evicted in evicted {
            inner.words.remove(&evicted);
        }
    }

    pub fn telemetry(&self) -> ChunkCacheTelemetry {
        let inner = self.inner.lock().expect("chunk cache lock poisoned");
        ChunkCacheTelemetry {
            hits: inner.hits,
            misses: inner.misses,
            evictions: inner.policy.metrics().evictions,
            entries: inner.words.len(),
            bytes: inner.policy.metrics().weight * 4,
            pinned_bytes: inner
                .words
                .iter()
                .filter(|(key, _)| inner.policy.is_pinned(key))
                .map(|(_, words)| words)
                .map(|words| words.len() * 4)
                .sum(),
            in_flight: inner.policy.metrics().in_flight,
        }
    }

    pub fn total_words(&self) -> usize {
        self.inner
            .lock()
            .expect("chunk cache lock poisoned")
            .policy
            .metrics()
            .weight
    }

    pub fn len(&self) -> usize {
        self.inner
            .lock()
            .expect("chunk cache lock poisoned")
            .words
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

fn notify_chunk_waiters(inner: &mut ChunkCacheInner, key: &ChunkKey, inserted: bool) {
    if let Some(waiters) = inner.waiters.remove(key) {
        for waiter in waiters {
            let _ = waiter.send(inserted);
        }
    }
}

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

/// The pages of one channel from its plan and a source of chunk words: chunks in plan order,
/// each placed at the plan's `first_word` of its page (the placement is checked, not
/// trusted), page lengths as planned. Shared by the server's demand route (words from the
/// session cache) and the browser (words from its own cache), so the two cannot pack
/// differently.
pub fn assemble_pages<'a>(
    plan: &palace_core::gpu::PortableChunkPlan,
    words_for: impl Fn(u32) -> Option<&'a [u32]>,
) -> Result<Vec<Vec<u32>>, String> {
    let mut pages: Vec<Vec<u32>> = plan
        .page_words()
        .iter()
        .map(|words| Vec::with_capacity(*words as usize))
        .collect();
    for chunk in plan.chunks() {
        let words = words_for(chunk.chunk_index)
            .ok_or_else(|| format!("chunk {} is planned but not available", chunk.chunk_index))?;
        let expected = chunk
            .logical_xyz
            .iter()
            .map(|&extent| extent as usize)
            .product::<usize>();
        if words.len() != expected {
            return Err(format!(
                "chunk {} has {} words, its logical extent needs {expected}",
                chunk.chunk_index,
                words.len()
            ));
        }
        let page = pages.get_mut(chunk.page as usize).ok_or_else(|| {
            format!(
                "chunk {} is planned into page {}, beyond the plan",
                chunk.chunk_index, chunk.page
            )
        })?;
        if page.len() != chunk.first_word as usize {
            return Err(format!(
                "chunk {} is placed at word {} but the page holds {}",
                chunk.chunk_index,
                chunk.first_word,
                page.len()
            ));
        }
        page.extend_from_slice(words);
    }
    for (page, &planned) in pages.iter().zip(plan.page_words()) {
        if page.len() != planned as usize {
            return Err(format!(
                "page holds {} words, the plan says {planned}",
                page.len()
            ));
        }
    }
    Ok(pages)
}

/// Rays as the server sends them: 8 `f32` bit patterns per pixel.
pub fn rays_from_words(words: &[u32]) -> Result<Vec<PortableRayInterval>, String> {
    if words.len() % RAY_WORDS != 0 {
        return Err(format!("{} ray words are not whole rays", words.len()));
    }
    words
        .chunks_exact(RAY_WORDS)
        .enumerate()
        .map(|(index, ray)| {
            let f = |at: usize| f32::from_bits(ray[at]);
            PortableRayInterval::new([f(0), f(1), f(2)], [f(3), f(4), f(5)], f(6), f(7))
                .ok_or_else(|| format!("ray {index} is not a unit interval"))
        })
        .collect()
}

pub fn ray_words(rays: &[PortableRayInterval]) -> Vec<u32> {
    rays.iter().flat_map(|ray| ray.words()).collect()
}

/// Expand the plan's fitted camera into the same clipped world rays as the server's demand route.
pub fn ray_words_for_plan(plan: &ScenePlan) -> Result<Vec<u32>, String> {
    let camera = &plan.camera;
    if plan.width == 0
        || plan.height == 0
        || !camera.focal_scale.is_finite()
        || camera
            .origin_zyx
            .iter()
            .chain(&camera.forward_zyx)
            .chain(&camera.right_zyx)
            .chain(&camera.up_zyx)
            .chain(&camera.minimum)
            .chain(&camera.maximum)
            .any(|value| !value.is_finite())
        || camera
            .translation_xyz
            .iter()
            .any(|value| !value.is_finite())
        || camera
            .minimum
            .iter()
            .zip(camera.maximum)
            .any(|(min, max)| *min >= max)
    {
        return Err("plan has an invalid ray camera".into());
    }
    let count = (plan.width as usize)
        .checked_mul(plan.height as usize)
        .and_then(|pixels| pixels.checked_mul(RAY_WORDS))
        .ok_or("plan ray count overflows usize")?;
    let forward: Vector<D3, f32> = camera.forward_zyx.into();
    let right: Vector<D3, f32> = camera.right_zyx.into();
    let up: Vector<D3, f32> = camera.up_zyx.into();
    let origin: [f32; 3] = std::array::from_fn(|axis| {
        (f64::from(camera.origin_zyx[2 - axis]) + camera.translation_xyz[axis]) as f32
    });
    let aspect = plan.width as f32 / plan.height as f32;
    let mut words = Vec::with_capacity(count);
    for y in 0..plan.height {
        let vertical = 1.0 - (2.0 * (y as f32 + 0.5) / plan.height as f32);
        for x in 0..plan.width {
            let horizontal = (2.0 * (x as f32 + 0.5) / plan.width as f32) - 1.0;
            let direction = (forward
                + right.scale(horizontal * aspect * camera.focal_scale)
                + up.scale(vertical * camera.focal_scale))
            .normalized();
            let direction_xyz = [direction[2], direction[1], direction[0]];
            let ray = PortableRayInterval::new(origin, direction_xyz, 0.0, f32::MAX)
                .ok_or("plan generated an invalid ray")?;
            let ray = ray
                .clipped_to_aabb(camera.minimum, camera.maximum)
                .or_else(|| PortableRayInterval::new(origin, direction_xyz, 0.0, 0.0))
                .ok_or("plan generated an invalid transparent ray")?;
            words.extend_from_slice(&ray.words());
        }
    }
    Ok(words)
}

/// Every layer one level coarser where it can be; `None` when none can.
pub fn coarser_levels(levels: &[u32], level_counts: &[usize]) -> Option<Vec<u32>> {
    let mut changed = false;
    let coarser = levels
        .iter()
        .zip(level_counts)
        .map(|(&level, &count)| {
            if (level as usize + 1) < count {
                changed = true;
                level + 1
            } else {
                level
            }
        })
        .collect();
    changed.then_some(coarser)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(dataset: &str, revision: &str, timepoint: u32) -> SourceIdentity {
        SourceIdentity {
            dataset_id: newvolim_protocol::CanonicalDatasetId::new(dataset.into()).unwrap(),
            publication: newvolim_protocol::PinnedDatasetVersion::try_from(
                newvolim_protocol::DatasetVersion(1),
            )
            .unwrap(),
            source_revision: revision.into(),
            layer_instance: "primary".into(),
            timepoint,
        }
    }

    fn plan(width: u32, height: u32) -> ScenePlan {
        ScenePlan {
            width,
            height,
            camera: RayCamera {
                origin_zyx: [3.0, 2.0, -1.0],
                forward_zyx: [0.0, 0.0, 1.0],
                right_zyx: [1.0, 0.0, 0.0],
                up_zyx: [0.0, 1.0, 0.0],
                focal_scale: 0.2679492,
                translation_xyz: [0.0; 3],
                minimum: [0.0; 3],
                maximum: [6.0, 4.0, 2.0],
            },
            levels: vec![0],
            level_counts: vec![2],
            step: 0.5,
            opacity_reference: 1.0,
            layers: vec![PlanLayer {
                layer_id: 7,
                source: source("fixture", "rev1", 0),
                scalar_encoding: 0,
                level: 0,
                dimensions_xyz: [6, 4, 2],
                chunk_shape_xyz: [4, 4, 1],
                minimum: [0.0; 3],
                maximum: [6.0, 4.0, 2.0],
                scene_to_source: identity_scene_to_source(),
                channels: vec![PlanChannel {
                    source_index: 1,
                    ordinal: 0,
                    tag: PortableResidencyTag::compose(0, 0).unwrap(),
                    owner_base: 1,
                    transfer_min: 0.0,
                    transfer_max: 100.0,
                    transfer_entries: vec![[0, 0, 0, 0], [255, 255, 255, 255]],
                    render_mode: 0,
                    isosurface_value: 50.0,
                }],
            }],
        }
    }

    fn rays(count: usize) -> Vec<u32> {
        (0..count)
            .flat_map(|_| {
                PortableRayInterval::new([3.0, 2.0, -1.0], [0.0, 0.0, 1.0], 0.0, 4.0)
                    .unwrap()
                    .words()
            })
            .collect()
    }

    #[test]
    fn client_fits_the_plan_step_to_locally_generated_long_rays() {
        let long = PortableRayInterval::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0], 0.0, 4_096.0)
            .unwrap()
            .words();
        let mut scene = plan(1, 1);
        scene.step = 0.5;
        let client = ClientResidency::new(scene, &long, ChunkCache::default()).unwrap();
        assert!(client.plan().step > 0.5);
        assert!(
            (4_096.0 / client.plan().step).ceil()
                <= PortableTransferFunction::MAX_DVR_SAMPLES_PER_RAY as f32
        );
    }

    #[test]
    fn a_frame_starts_empty_plans_more_on_misses_and_completes_when_nothing_is_missed() {
        let mut client =
            ClientResidency::new(plan(2, 1), &rays(2), ChunkCache::new(1 << 20)).unwrap();
        assert!(
            client.missing_chunks().is_empty(),
            "nothing is planned before the first dispatch"
        );
        // The bootstrap dispatch carries a placeholder page and an empty residency map.
        let dispatch = client.dispatch().unwrap();
        assert_eq!(dispatch.pages[0], vec![0]);
        assert_eq!(dispatch.request_capacity, PAGE_TABLE_CAPACITY);
        // The shader missed chunks 0 and 3 (the grid is 2×1×2 chunks).
        let key = |chunk: u32| {
            PortableFeedbackKey::new(chunk, PortableResidencyTag::compose(0, 0).unwrap())
                .unwrap()
                .packed()
        };
        let mut requests = vec![u32::MAX; PAGE_TABLE_CAPACITY];
        requests[5] = key(3);
        requests[9] = key(0);
        requests[11] = key(3);
        assert_eq!(
            client.absorb_requests(&requests).unwrap(),
            StepOutcome::Planned
        );
        let missing = client.missing_chunks();
        assert_eq!(
            missing
                .iter()
                .map(|m| (
                    m.layer_id,
                    m.level,
                    m.source_index,
                    m.ordinal,
                    m.chunk_index,
                    m.chunk_xyz
                ))
                .collect::<Vec<_>>(),
            vec![
                (7, 0, 1, 0, 0, Xyz::new(0, 0, 0)),
                (7, 0, 1, 0, 3, Xyz::new(1, 0, 1)),
            ],
            "planned in ascending chunk order, once each"
        );
        assert!(
            client.dispatch().is_err(),
            "planned chunks must be fetched before dispatching"
        );
        // Chunk 0 is a full 4×4×1 chunk; chunk 3 is the x-edge chunk, 2×4×1.
        client.insert_chunk(&missing[0], (0..16).collect());
        client.insert_chunk(&missing[1], (100..108).collect());
        let dispatch = client.dispatch().unwrap();
        assert_eq!(
            dispatch.pages[0].len(),
            24,
            "both chunks in page 0, back to back"
        );
        assert_eq!(&dispatch.pages[0][..16], &(0..16).collect::<Vec<u32>>()[..]);
        assert_eq!(
            &dispatch.pages[0][16..],
            &(100..108).collect::<Vec<u32>>()[..]
        );
        assert!(dispatch.pages[1].is_empty());
        // Nothing missed: complete. Absorbing the same keys again would be a desynchronization.
        assert_eq!(
            client
                .absorb_requests(&vec![u32::MAX; PAGE_TABLE_CAPACITY])
                .unwrap(),
            StepOutcome::Complete
        );
        let cache = client.into_cache();
        assert_eq!((cache.len(), cache.total_words()), (2, 24));
    }

    #[test]
    fn a_request_for_a_channel_the_frame_lacks_is_an_error_and_a_bound_is_reported() {
        let mut client = ClientResidency::new(plan(1, 1), &rays(1), ChunkCache::default()).unwrap();
        let foreign = PortableFeedbackKey::new(0, PortableResidencyTag::compose(3, 0).unwrap())
            .unwrap()
            .packed();
        assert!(client.absorb_requests(&[foreign]).is_err());
        // A chunk larger than a page cannot be planned: the loop reports the bound.
        let mut huge = plan(1, 1);
        huge.layers[0].dimensions_xyz = [2048, 2048, 1];
        huge.layers[0].chunk_shape_xyz = [2048, 2048, 1];
        let mut client = ClientResidency::new(huge, &rays(1), ChunkCache::default()).unwrap();
        let key = PortableFeedbackKey::new(0, PortableResidencyTag::compose(0, 0).unwrap())
            .unwrap()
            .packed();
        assert!(matches!(
            client.absorb_requests(&[key]).unwrap(),
            StepOutcome::ExceedsPortableBound { required_pages: 4 }
        ));
    }

    #[test]
    fn source_cache_survives_instance_reorder_but_not_source_revision_or_timepoint_change() {
        let cache = ChunkCache::new(64);
        let request = ChunkRequest {
            layer_id: 1,
            source: source("source-A", "rev1", 0),
            level: 0,
            source_index: 2,
            scalar_encoding: 0,
            ordinal: 0,
            chunk_index: 3,
            chunk_xyz: Xyz::new(3, 0, 0),
        };
        cache.preload(&request, vec![17, 29]);
        let mut copy = request.clone();
        copy.layer_id = 12;
        copy.ordinal = 3;
        assert_eq!(cache.get(&copy).as_deref(), Some([17, 29].as_slice()));
        for different in [
            source("source-B", "rev1", 0),
            source("source-A", "rev2", 0),
            source("source-A", "rev1", 1),
        ] {
            copy.source = different;
            assert!(!cache.contains(&copy));
        }
        copy = request.clone();
        copy.source.publication =
            newvolim_protocol::PinnedDatasetVersion::try_from(newvolim_protocol::DatasetVersion(2))
                .unwrap();
        assert!(!cache.contains(&copy));
        copy = request.clone();
        copy.source.layer_instance = "comparison".into();
        assert!(!cache.contains(&copy));
        copy = request.clone();
        copy.source_index += 1;
        assert!(!cache.contains(&copy));
    }

    #[test]
    fn the_cache_evicts_oldest_first_and_rejects_an_oversized_entry() {
        let cache = ChunkCache::new(10);
        let request = |chunk_index: u32| ChunkRequest {
            layer_id: 1,
            source: source("fixture", "rev1", 0),
            level: 0,
            source_index: 0,
            scalar_encoding: 0,
            ordinal: 0,
            chunk_index,
            chunk_xyz: Xyz::from([0; 3]),
        };
        cache.preload(&request(1), vec![0; 4]);
        cache.preload(&request(2), vec![0; 4]);
        cache.preload(&request(3), vec![0; 4]);
        assert!(
            !cache.contains(&request(1))
                && cache.contains(&request(2))
                && cache.contains(&request(3))
        );
        assert_eq!(cache.total_words(), 8);
        cache.preload(&request(4), vec![0; 40]);
        assert!(!cache.contains(&request(4)));
        assert_eq!((cache.len(), cache.total_words()), (0, 0));
        // Re-inserting refreshes, not duplicates.
        let cache = ChunkCache::new(100);
        cache.preload(&request(1), vec![0; 4]);
        cache.preload(&request(1), vec![0; 6]);
        assert_eq!((cache.len(), cache.total_words()), (1, 6));
    }

    #[test]
    fn chunk_fetch_waiters_observe_insert_abandon_and_admission_rejection() {
        futures::executor::block_on(async {
            let cache = ChunkCache::new(16);
            let request = ChunkRequest {
                layer_id: 1,
                source: source("fixture", "rev1", 0),
                level: 0,
                source_index: 0,
                scalar_encoding: 0,
                ordinal: 0,
                chunk_index: 0,
                chunk_xyz: Xyz::from([0; 3]),
            };
            let claim = cache.claim_fetch(&request).expect("first owner");
            let waiting = cache.wait_fetch(&request);
            claim.complete(vec![1]);
            assert!(waiting.await);

            let mut oversized = request.clone();
            oversized.chunk_index = 1;
            let bounded = ChunkCache::new(1);
            let claim = bounded.claim_fetch(&oversized).expect("first owner");
            let waiting = bounded.wait_fetch(&oversized);
            claim.complete(vec![1, 2]);
            assert!(!waiting.await, "self-evicted completion is not resident");
            assert!(!bounded.contains(&oversized));

            let mut abandoned = request.clone();
            abandoned.chunk_index = 2;
            let claim = cache.claim_fetch(&abandoned).expect("first owner");
            let waiting = cache.wait_fetch(&abandoned);
            drop(claim);
            assert!(!waiting.await);
        });
    }

    #[test]
    fn rays_round_trip_through_their_words_and_the_plan_is_camel_case_json() {
        let ray = PortableRayInterval::new([1.0, 2.0, 3.0], [0.0, 1.0, 0.0], 0.5, 9.0).unwrap();
        let words = ray_words(&[ray]);
        assert_eq!(words.len(), RAY_WORDS);
        assert_eq!(rays_from_words(&words).unwrap(), vec![ray]);
        assert!(rays_from_words(&words[..7]).is_err());
        let json = serde_json::to_value(plan(2, 1)).unwrap();
        assert!(json["layers"][0]["channels"][0].get("ownerBase").is_some());
        assert!(json["levelCounts"].is_array());
        assert_eq!(coarser_levels(&[0, 1], &[2, 2]), Some(vec![1, 1]));
        assert_eq!(coarser_levels(&[1], &[2]), None);
    }
}
