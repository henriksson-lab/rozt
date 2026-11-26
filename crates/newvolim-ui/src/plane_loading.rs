//! GUI-independent plane resource identities, shared caches, and subscriber request lifecycles.

use crate::dataset_workspace::DatasetAuthority;
use crate::lifecycle::{CancellationSource, CancellationToken, RequestToken, ResourceLifecycle};
#[cfg(any(target_arch = "wasm32", test))]
use crate::resource_cache::PinGuard;
use crate::resource_cache::{FetchClaim, ResourceCache};
use newvolim_cache::FetchOutcome;
#[cfg(target_arch = "wasm32")]
use newvolim_protocol::LayerChannelSummary;
#[cfg(any(target_arch = "wasm32", test))]
use newvolim_protocol::OrthogonalPlane;
#[cfg(any(target_arch = "wasm32", test))]
use newvolim_protocol::PinnedDatasetVersion;
use newvolim_protocol::{BinaryLabelTile, SourceChunkValues};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::rc::Weak;
use std::sync::Arc;

/// Transport lifetimes are distinct from immutable source/cache revisions. A
/// remounted pane can request the same image revision after its predecessor was
/// retired; it still needs a generation strictly above that retirement fence.
#[derive(Default)]
pub(crate) struct SourceGenerationClock {
    last: u64,
}

impl SourceGenerationClock {
    fn issue(&mut self, minimum: u64) -> Result<u64, String> {
        let next = self
            .last
            .checked_add(1)
            .ok_or_else(|| "source transport generation exhausted".to_owned())?
            .max(minimum);
        self.last = next;
        Ok(next)
    }
}

thread_local! {
    static SOURCE_GENERATIONS: RefCell<SourceGenerationClock> = RefCell::default();
}

pub(crate) fn issue_source_generation(minimum: u64) -> Result<u64, String> {
    SOURCE_GENERATIONS.with(|clock| clock.borrow_mut().issue(minimum))
}

pub(crate) fn source_generation_high_water_mark() -> u64 {
    SOURCE_GENERATIONS.with(|clock| clock.borrow().last)
}

pub(crate) const LABEL_TILE_CACHE_BYTES: usize = 256 * 1024 * 1024;
pub(crate) const HIGH_ZOOM_SUBTILE_EDGE: u32 = 128;

/// Immutable identity of one complete storage block before any plane is extracted from it.
///
/// The dataset authority is deliberately retained in addition to the source identity carried by
/// the residency key: two configured origins may expose byte-identical source metadata without
/// granting either origin authority over the other's cache entry.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct StoredBlockSourceId {
    pub(crate) source: newvolim_protocol::SourceIdentity,
    pub(crate) level: u32,
    pub(crate) source_index: u32,
    pub(crate) scalar_encoding: u32,
    pub(crate) chunk_index: u32,
}

#[cfg(any(target_arch = "wasm32", test))]
impl From<newvolim_residency::ChunkKey> for StoredBlockSourceId {
    fn from(value: newvolim_residency::ChunkKey) -> Self {
        Self {
            source: value.source,
            level: value.level,
            source_index: value.source_index,
            scalar_encoding: value.scalar_encoding,
            chunk_index: value.chunk_index,
        }
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct StoredBlockId {
    pub(crate) authority: DatasetAuthority,
    pub(crate) source: StoredBlockSourceId,
}

/// Immutable identity of a decoded two-dimensional fragment derived from one storage block.
/// Display recipes are absent so LUT, opacity, and camera changes always reuse the same values.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct PlaneFragmentId {
    pub(crate) authority: DatasetAuthority,
    pub(crate) source: StoredBlockSourceId,
    pub(crate) plane: u8,
    pub(crate) source_cut: u32,
    /// Stable block-relative `[u, v, width, height]`; `None` denotes the complete block plane.
    pub(crate) crop_uv: Option<[u32; 4]>,
    /// Thick-slab projection around the cut; `None` is the single plane.
    pub(crate) slab: Option<newvolim_protocol::SourceSlabRange>,
}

impl PlaneFragmentId {
    pub(crate) fn stored_block(&self) -> StoredBlockId {
        StoredBlockId {
            authority: self.authority.clone(),
            source: self.source.clone(),
        }
    }
}

/// A decoded cache payload together with the exact spatial identity of the bytes it contains.
/// Full blocks use the residency renderer's canonical packed words; plane fragments retain their
/// scalar type so the WebGL upload path does not widen them.
#[derive(Clone, Debug)]
pub(crate) enum DecodedResource {
    StoredBlock {
        id: StoredBlockId,
        words: Arc<[u32]>,
    },
    PlaneFragment {
        id: PlaneFragmentId,
        values: Arc<SourceChunkValues>,
    },
}

impl DecodedResource {
    pub(crate) fn byte_len(&self) -> usize {
        match self {
            Self::StoredBlock { words, .. } => {
                words.len().saturating_mul(std::mem::size_of::<u32>())
            }
            Self::PlaneFragment { values, .. } => values.byte_len(),
        }
    }

    pub(crate) fn stored_block(&self) -> StoredBlockId {
        match self {
            Self::StoredBlock { id, .. } => id.clone(),
            Self::PlaneFragment { id, .. } => id.stored_block(),
        }
    }
}

/// Stable storage-chunk-relative transport regions. Fixed coordinates, rather than exact viewport
/// crops, let nearby pans reuse cache entries while bounding high-zoom overfetch.
pub(crate) fn plane_transport_crops(
    chunk_origin: [u32; 2],
    chunk_extent: [u32; 2],
    visible: [u32; 4],
    use_subtiles: bool,
) -> Vec<Option<[u32; 4]>> {
    if !use_subtiles {
        return vec![None];
    }
    let mut crops = Vec::new();
    let mut v = 0;
    while v < chunk_extent[1] {
        let height = HIGH_ZOOM_SUBTILE_EDGE.min(chunk_extent[1] - v);
        let mut u = 0;
        while u < chunk_extent[0] {
            let width = HIGH_ZOOM_SUBTILE_EDGE.min(chunk_extent[0] - u);
            let global = [
                chunk_origin[0] + u,
                chunk_origin[1] + v,
                chunk_origin[0] + u + width,
                chunk_origin[1] + v + height,
            ];
            if global[0] < visible[2]
                && global[2] > visible[0]
                && global[1] < visible[3]
                && global[3] > visible[1]
            {
                crops.push(Some([u, v, width, height]));
            }
            u += width;
        }
        v += height;
    }
    crops
}

/// One aggregate browser cache budget shared by every dataset authority. Authority is part of
/// each key, so sharing storage cannot alias datasets while it prevents twelve open workspaces
/// from each reserving an independent 512 MiB cache pair.
#[derive(Clone)]
#[cfg(target_arch = "wasm32")]
pub(crate) struct SharedPlaneCaches {
    raw: Rc<RefCell<ResourceCache<RawChunkKey, Arc<SourceChunkValues>>>>,
    labels: Rc<RefCell<ResourceCache<RawLabelTileKey, Arc<BinaryLabelTile>>>>,
    budget: Rc<SharedDecodedBudget>,
}

/// One aggregate decoded-byte authority for typed image and label stores. Rebalancing delegates
/// eviction to `ResourceCache`, retaining its LRU and visible-pin correctness rules.
struct SharedDecodedBudget {
    total: usize,
    raw: Weak<RefCell<ResourceCache<RawChunkKey, Arc<SourceChunkValues>>>>,
    labels: Weak<RefCell<ResourceCache<RawLabelTileKey, Arc<BinaryLabelTile>>>>,
}

impl SharedDecodedBudget {
    fn rebalance(&self) {
        let (Some(raw), Some(labels)) = (self.raw.upgrade(), self.labels.upgrade()) else {
            return;
        };
        let raw_bytes = raw.borrow().metrics().bytes;
        let label_bytes = labels.borrow().metrics().bytes;
        let floor = (self.total / 8).min(64 * 1024 * 1024);
        let distributable = self.total.saturating_sub(floor.saturating_mul(2));
        let raw_need = raw_bytes
            .saturating_add(raw_bytes / 2)
            .saturating_sub(floor);
        let label_need = label_bytes
            .saturating_add(label_bytes / 2)
            .saturating_sub(floor);
        let combined_need = raw_need.saturating_add(label_need);
        let (raw_extra, label_extra) = if combined_need <= distributable {
            let spare = distributable - combined_need;
            (
                raw_need.saturating_add(spare * 3 / 4),
                label_need.saturating_add(spare - spare * 3 / 4),
            )
        } else if combined_need == 0 {
            (distributable * 3 / 4, distributable / 4)
        } else {
            let raw = distributable.saturating_mul(raw_need) / combined_need;
            (raw, distributable - raw)
        };
        raw.borrow_mut().set_budget(floor.saturating_add(raw_extra));
        labels
            .borrow_mut()
            .set_budget(floor.saturating_add(label_extra));
    }
}

#[cfg(target_arch = "wasm32")]
type SharedRawCache = Rc<RefCell<ResourceCache<RawChunkKey, Arc<SourceChunkValues>>>>;
#[cfg(target_arch = "wasm32")]
type SharedLabelCache = Rc<RefCell<ResourceCache<RawLabelTileKey, Arc<BinaryLabelTile>>>>;

#[cfg(target_arch = "wasm32")]
thread_local! {
    static SHARED_CACHE_AUTHORITIES: RefCell<Option<(
        Weak<RefCell<ResourceCache<RawChunkKey, Arc<SourceChunkValues>>>>,
        Weak<RefCell<ResourceCache<RawLabelTileKey, Arc<BinaryLabelTile>>>>,
    )>> = const { RefCell::new(None) };
}

#[cfg(target_arch = "wasm32")]
#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SharedPlaneCacheMetrics {
    pub(crate) raw: crate::resource_cache::ResourceCacheMetrics,
    pub(crate) labels: crate::resource_cache::ResourceCacheMetrics,
    pub(crate) total_bytes: usize,
    pub(crate) decoded_budget: usize,
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn shared_plane_cache_metrics() -> SharedPlaneCacheMetrics {
    SHARED_CACHE_AUTHORITIES.with(|authorities| {
        let Some((raw, labels)) = authorities.borrow().as_ref().cloned() else {
            return SharedPlaneCacheMetrics::default();
        };
        let raw = raw
            .upgrade()
            .map(|cache| cache.borrow().metrics())
            .unwrap_or_default();
        let labels = labels
            .upgrade()
            .map(|cache| cache.borrow().metrics())
            .unwrap_or_default();
        SharedPlaneCacheMetrics {
            raw,
            labels,
            total_bytes: raw.bytes.saturating_add(labels.bytes),
            decoded_budget: raw.budget.saturating_add(labels.budget),
        }
    })
}

#[cfg(target_arch = "wasm32")]
impl SharedPlaneCaches {
    pub(crate) fn new(_raw_bytes: usize, _label_bytes: usize) -> Self {
        let total = crate::client_cache_budget::initial_client_cache_budgets().decoded_bytes;
        let raw: SharedRawCache = Rc::new(RefCell::new(ResourceCache::new(total, |values| {
            values.byte_len()
        })));
        let labels: SharedLabelCache = Rc::new(RefCell::new(ResourceCache::new(total, |tile| {
            tile.ids.len() * 8
        })));
        let budget = Rc::new(SharedDecodedBudget {
            total,
            raw: Rc::downgrade(&raw),
            labels: Rc::downgrade(&labels),
        });
        budget.rebalance();
        SHARED_CACHE_AUTHORITIES.with(|authorities| {
            *authorities.borrow_mut() = Some((Rc::downgrade(&raw), Rc::downgrade(&labels)));
        });
        Self {
            raw,
            labels,
            budget,
        }
    }

    pub(crate) fn for_authority(
        &self,
        authority: DatasetAuthority,
    ) -> (RawChunkCache, RawLabelTileCache) {
        (
            RawChunkCache(self.raw.clone(), authority, None, Some(self.budget.clone())),
            RawLabelTileCache(self.labels.clone(), Some(self.budget.clone())),
        )
    }
}

/// A derived plane is not a fragment of any single storage block. Its geometry, source and
/// authority are explicit; no synthetic chunk coordinate or mutable camera is used as identity.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct ResliceSampleId {
    pub authority: DatasetAuthority,
    pub source: newvolim_protocol::SourceIdentity,
    pub level: u32,
    pub source_index: u32,
    pub grid: crate::plane_reslice::ResliceGridIdentity,
}

/// A 3D sub-box of one storage block, uploaded verbatim for GPU-side B-spline warping. The
/// displacement field is not part of this identity: knot edits reuse the resident texture.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct WarpBoxId {
    pub authority: DatasetAuthority,
    pub source: newvolim_protocol::SourceIdentity,
    pub level: u32,
    pub source_index: u32,
    pub chunk_xyz: [u32; 3],
    /// Level voxel index box `[x0, y0, z0, x1, y1, z1)` inside that chunk.
    pub voxel_box: [u32; 6],
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) enum PlaneSampleId {
    Native(PlaneFragmentId),
    Reslice(ResliceSampleId),
    Warp(WarpBoxId),
}
impl From<PlaneFragmentId> for PlaneSampleId {
    fn from(value: PlaneFragmentId) -> Self {
        Self::Native(value)
    }
}
impl PlaneSampleId {
    pub fn source_identity(&self) -> &newvolim_protocol::SourceIdentity {
        match self {
            Self::Native(v) => &v.source.source,
            Self::Reslice(v) => &v.source,
            Self::Warp(v) => &v.source,
        }
    }
    pub fn level(&self) -> u32 {
        match self {
            Self::Native(v) => v.source.level,
            Self::Reslice(v) => v.level,
            Self::Warp(v) => v.level,
        }
    }
    pub fn source_index(&self) -> u32 {
        match self {
            Self::Native(v) => v.source.source_index,
            Self::Reslice(v) => v.source_index,
            Self::Warp(v) => v.source_index,
        }
    }
}
pub(crate) type RawChunkKey = PlaneSampleId;

#[derive(Clone)]
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) struct RawChunkRequest {
    pub(crate) source: newvolim_residency::ChunkRequest,
    /// Exact logical storage-block geometry. Edge chunks are smaller than the array's nominal
    /// chunk shape, so local projection must use these extents rather than infer padding.
    pub(crate) chunk_origin_xyz: [u32; 3],
    pub(crate) chunk_extent_xyz: [u32; 3],
    pub(crate) plane: OrthogonalPlane,
    pub(crate) source_cut: u32,
    pub(crate) crop_uv: Option<[u32; 4]>,
    /// Thick-slab projection (content route only); `None` is the single plane.
    pub(crate) slab: Option<newvolim_protocol::SourceSlabRange>,
    /// Index on the source array's own T axis, from the source plan. `None` (older servers)
    /// keeps the request on the session-scoped transport.
    pub(crate) array_timepoint: Option<u32>,
    pub(crate) priority: f64,
}

/// What a content-addressed `GET` names apart from its chunk list: requests that agree on it
/// may share one URL whichever layer instance, view or tab asked.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) struct ContentGroupKey {
    pub(crate) dataset_id: String,
    pub(crate) content_revision: String,
    pub(crate) level: u32,
    pub(crate) source_index: u32,
    pub(crate) array_timepoint: u32,
    pub(crate) plane: OrthogonalPlane,
    pub(crate) cut: u32,
    pub(crate) cropped: bool,
    pub(crate) slab: Option<newvolim_protocol::SourceSlabRange>,
}

#[cfg(any(target_arch = "wasm32", test))]
impl ContentGroupKey {
    /// The content address of a request, or `None` when it must use the session route.
    pub(crate) fn of(request: &RawChunkRequest) -> Option<Self> {
        let source = &request.source.source;
        let content_revision = newvolim_protocol::source_content_revision(&source.source_revision);
        if !newvolim_protocol::is_content_revision_token(&content_revision) {
            return None;
        }
        Some(Self {
            dataset_id: source.dataset_id.as_str().to_owned(),
            content_revision,
            level: request.source.level,
            source_index: request.source.source_index,
            array_timepoint: request.array_timepoint?,
            plane: request.plane,
            cut: request.source_cut,
            cropped: request.crop_uv.is_some(),
            slab: request.slab,
        })
    }

    pub(crate) fn path(&self) -> newvolim_api_contracts::endpoints::DatasetSourceContentChunksPath {
        newvolim_api_contracts::endpoints::DatasetSourceContentChunksPath {
            dataset: self.dataset_id.clone(),
            revision: self.content_revision.clone(),
            level: self.level,
            channel: self.source_index,
            timepoint: self.array_timepoint,
            plane: self.plane.route_token().to_owned(),
            cut: self.cut,
        }
    }
}

/// One content-addressed `GET`: its canonical chunk list and, per list entry, the indices of the
/// requests it answers (several layer instances of one dataset share an entry).
#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) struct ContentBatch {
    pub(crate) list: newvolim_protocol::SourceContentChunkList,
    pub(crate) members: Vec<Vec<usize>>,
}

/// Plan the `GET`s for one content group. Entries are deduplicated and sorted canonically before
/// batching, so a chunk set always produces the same URLs; batches are then ordered by their most
/// urgent member, keeping centre-first acquisition.
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) fn plan_content_batches(
    requests: &[RawChunkRequest],
) -> Result<Vec<ContentBatch>, String> {
    let mut entries = BTreeMap::<([u32; 3], Option<[u32; 4]>), (Vec<usize>, [u32; 3], f64)>::new();
    for (index, request) in requests.iter().enumerate() {
        let entry = entries
            .entry((request.source.chunk_xyz.0, request.crop_uv))
            .or_insert_with(|| (Vec::new(), request.chunk_extent_xyz, f64::INFINITY));
        entry.0.push(index);
        entry.2 = entry.2.min(request.priority);
    }
    let cropped = requests
        .first()
        .is_some_and(|request| request.crop_uv.is_some());
    if requests
        .iter()
        .any(|request| request.crop_uv.is_some() != cropped)
    {
        return Err("content chunk group mixes full and cropped transport".into());
    }
    let entries = entries.into_iter().collect::<Vec<_>>();
    let ranges =
        crate::source_batching::content_batch_ranges(entries.iter().map(|(_, entry)| entry.1))?;
    let mut batches = ranges
        .into_iter()
        .map(|range| {
            let slice = &entries[range];
            let urgency = slice
                .iter()
                .map(|(_, entry)| entry.2)
                .fold(f64::INFINITY, f64::min);
            let list = if cropped {
                newvolim_protocol::SourceContentChunkList::Regions(
                    slice
                        .iter()
                        .map(|((chunk, crop), _)| {
                            let [u, v, width, height] = crop.expect("cropped group");
                            newvolim_protocol::SourcePlaneChunkRegion {
                                chunk: newvolim_protocol::Xyz(*chunk),
                                offset_uv: [u, v],
                                extent_uv: [width, height],
                            }
                        })
                        .collect(),
                )
            } else {
                newvolim_protocol::SourceContentChunkList::Chunks(
                    slice
                        .iter()
                        .map(|((chunk, _), _)| newvolim_protocol::Xyz(*chunk))
                        .collect(),
                )
            };
            (
                urgency,
                ContentBatch {
                    list,
                    members: slice.iter().map(|(_, entry)| entry.0.clone()).collect(),
                },
            )
        })
        .collect::<Vec<_>>();
    batches.sort_by(|left, right| left.0.total_cmp(&right.0));
    Ok(batches.into_iter().map(|(_, batch)| batch).collect())
}

#[derive(Clone)]
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) struct RawChunkCache(
    pub(crate) Rc<RefCell<ResourceCache<RawChunkKey, Arc<SourceChunkValues>>>>,
    DatasetAuthority,
    Option<newvolim_residency::ChunkCache>,
    Option<Rc<SharedDecodedBudget>>,
);

#[cfg(any(target_arch = "wasm32", test))]
impl RawChunkCache {
    pub(crate) fn full_block_cache(&self) -> Option<newvolim_residency::ChunkCache> {
        self.2.clone()
    }
    fn rebalance(&self) {
        if let Some(budget) = &self.3 {
            budget.rebalance();
        }
    }

    /// Add the current tab's existing full-block cache as a read-through source. This never
    /// initiates a full-block fetch: 2D retains its thin-fragment transport policy and only reuses
    /// bytes which browser 3D has already admitted under the identical source identity.
    pub(crate) fn with_full_blocks(
        mut self,
        full_blocks: Option<newvolim_residency::ChunkCache>,
    ) -> Self {
        self.2 = full_blocks;
        self
    }

    pub(crate) fn key(&self, request: &RawChunkRequest) -> RawChunkKey {
        PlaneFragmentId {
            authority: self.1.clone(),
            source: newvolim_residency::ChunkCache::key(&request.source).into(),
            plane: request.plane.index() as u8,
            source_cut: request.source_cut,
            crop_uv: request.crop_uv,
            slab: request.slab,
        }
        .into()
    }

    pub(crate) fn get(&self, request: &RawChunkRequest) -> Option<Arc<SourceChunkValues>> {
        self.rebalance();
        let key = self.key(request);
        {
            let mut fragments = self.0.borrow_mut();
            if let Some(values) = fragments.get_cloned(&key) {
                return Some(values);
            }
            // A remote fragment owner already paid the transport cost and will notify its
            // waiters. Do not install a derived value behind that claim or split its lifecycle.
            if fragments.is_in_flight(&key) {
                return None;
            }
        }
        let words = self.2.as_ref()?.get(&request.source)?;
        let values = Arc::new(project_stored_block(request, &words).ok()?);
        let mut fragments = self.0.borrow_mut();
        // Browser WASM is single-threaded here, but retain an atomic final check so the cache
        // contract remains correct if another synchronous caller populated the key meanwhile.
        if let Some(existing) = fragments.get_cloned(&key) {
            return Some(existing);
        }
        if fragments.is_in_flight(&key) {
            return None;
        }
        fragments.preload(key.clone(), values);
        fragments.get_cloned(&key)
    }

    pub(crate) fn get_resource(&self, request: &RawChunkRequest) -> Option<DecodedResource> {
        let PlaneSampleId::Native(id) = self.key(request) else {
            unreachable!("native requests produce native fragment identities");
        };
        self.get(request)
            .map(|values| DecodedResource::PlaneFragment { id, values })
    }

    pub(crate) fn contains(&self, request: &RawChunkRequest) -> bool {
        self.rebalance();
        self.0.borrow().contains(&self.key(request))
    }

    pub(crate) fn claim_fetch(
        &self,
        request: &RawChunkRequest,
    ) -> Option<FetchClaim<RawChunkKey, Arc<SourceChunkValues>>> {
        self.rebalance();
        ResourceCache::claim_shared(&self.0, self.key(request))
    }

    pub(crate) async fn wait_for_fetch(&self, request: &RawChunkRequest) -> FetchOutcome {
        ResourceCache::wait_shared(&self.0, self.key(request)).await
    }

    pub(crate) fn pin(
        &self,
        request: &RawChunkRequest,
    ) -> PinGuard<RawChunkKey, Arc<SourceChunkValues>> {
        self.rebalance();
        ResourceCache::pin_shared(&self.0, self.key(request))
    }

    /// Pin an already-presented texture by its immutable cache identity. Progressive
    /// compositions can contain a mixture of the previous and current viewport, for which the
    /// original request objects no longer form one convenient list.
    pub(crate) fn pin_key(
        &self,
        key: &RawChunkKey,
    ) -> PinGuard<RawChunkKey, Arc<SourceChunkValues>> {
        self.rebalance();
        ResourceCache::pin_shared(&self.0, key.clone())
    }
}

/// Extract one native-width plane fragment from a canonical full storage block. Canonical full
/// blocks contain one `u32` word per logical voxel: unsigned sources store their value and float32
/// sources store IEEE bits. Iteration is always `v` outer / `u` inner, matching the plane route and
/// WebGL texture layout for XY, XZ and YZ.
#[cfg(any(target_arch = "wasm32", test))]
fn project_stored_block(
    request: &RawChunkRequest,
    words: &[u32],
) -> Result<SourceChunkValues, String> {
    let expected = request
        .chunk_extent_xyz
        .iter()
        .try_fold(1_usize, |product, &extent| {
            product.checked_mul(extent as usize)
        })
        .ok_or_else(|| "storage-block extent overflows this browser".to_owned())?;
    if words.len() != expected {
        return Err(format!(
            "stored block {} has {} words, expected {expected}",
            request.source.chunk_index,
            words.len()
        ));
    }
    let (h_axis, v_axis, cut_axis) = request.plane.axes();
    let local_cut = request
        .source_cut
        .checked_sub(request.chunk_origin_xyz[cut_axis])
        .filter(|&cut| cut < request.chunk_extent_xyz[cut_axis])
        .ok_or_else(|| {
            format!(
                "plane cut {} is outside stored block {}",
                request.source_cut, request.source.chunk_index
            )
        })?;
    let [offset_u, offset_v, width, height] = request.crop_uv.unwrap_or([
        0,
        0,
        request.chunk_extent_xyz[h_axis],
        request.chunk_extent_xyz[v_axis],
    ]);
    if width == 0
        || height == 0
        || offset_u.saturating_add(width) > request.chunk_extent_xyz[h_axis]
        || offset_v.saturating_add(height) > request.chunk_extent_xyz[v_axis]
    {
        return Err(format!(
            "plane crop {:?} is outside stored block {}",
            [offset_u, offset_v, width, height],
            request.source.chunk_index
        ));
    }
    let output_len = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| "plane fragment extent overflows this browser".to_owned())?;
    let mut projected = Vec::with_capacity(output_len);
    let [extent_x, extent_y, _] = request.chunk_extent_xyz;
    for v in offset_v..offset_v + height {
        for u in offset_u..offset_u + width {
            let mut xyz = [0_u32; 3];
            xyz[h_axis] = u;
            xyz[v_axis] = v;
            xyz[cut_axis] = local_cut;
            let index = xyz[0] as usize
                + extent_x as usize * (xyz[1] as usize + extent_y as usize * xyz[2] as usize);
            projected.push(words[index]);
        }
    }
    match request.source.scalar_encoding {
        0 => Ok(SourceChunkValues::U32(projected)),
        1 => Ok(SourceChunkValues::F32(
            projected.into_iter().map(f32::from_bits).collect(),
        )),
        encoding => Err(format!(
            "stored block {} has unsupported scalar encoding {encoding}",
            request.source.chunk_index
        )),
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
#[cfg(target_arch = "wasm32")]
pub(crate) struct SourcePlanLayerKey {
    layer_id: u64,
    instance_id: String,
    dataset_id: String,
    publication: PinnedDatasetVersion,
    source_revision: String,
    rotation_xyzw: [u64; 4],
    translation_xyz: [u64; 3],
    channels: Vec<u32>,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
#[cfg(target_arch = "wasm32")]
pub(crate) struct SourcePlanKey {
    origin: String,
    dataset: String,
    source_revision: String,
    timepoint: u32,
    levels: Vec<u32>,
    layers: Vec<SourcePlanLayerKey>,
}

#[cfg(target_arch = "wasm32")]
impl SourcePlanKey {
    pub(crate) fn new(
        origin: &str,
        dataset: &str,
        source_revision: &str,
        timepoint: u32,
        levels: Vec<u32>,
        layers: &[LayerChannelSummary],
    ) -> Self {
        Self {
            origin: origin.to_owned(),
            dataset: dataset.to_owned(),
            source_revision: source_revision.to_owned(),
            timepoint,
            levels,
            layers: layers
                .iter()
                .filter(|layer| layer.visible)
                .map(|layer| {
                    let placement = layer.canonical_placement();
                    SourcePlanLayerKey {
                        layer_id: layer.layer_id,
                        instance_id: layer.instance_id.clone(),
                        dataset_id: layer.dataset_id.clone(),
                        publication: layer.publication,
                        source_revision: layer.source_revision.clone(),
                        rotation_xyzw: placement.rotation_xyzw.map(f64::to_bits),
                        translation_xyz: placement.translation_xyz.map(f64::to_bits),
                        channels: layer
                            .channels
                            .iter()
                            .map(|channel| channel.source_index)
                            .collect(),
                    }
                })
                .collect(),
        }
    }
}

#[derive(Clone)]
#[cfg(target_arch = "wasm32")]
pub(crate) struct RawSourcePlanCache(
    pub(crate) Rc<RefCell<ResourceCache<SourcePlanKey, Arc<newvolim_residency::SourcePlan>>>>,
);

#[cfg(target_arch = "wasm32")]
impl Default for RawSourcePlanCache {
    fn default() -> Self {
        Self(Rc::new(RefCell::new(ResourceCache::new(64, |_| 1))))
    }
}

#[cfg(target_arch = "wasm32")]
impl RawSourcePlanCache {
    pub(crate) fn get(&self, key: &SourcePlanKey) -> Option<Arc<newvolim_residency::SourcePlan>> {
        self.0.borrow_mut().get_cloned(key)
    }

    pub(crate) fn claim(
        &self,
        key: SourcePlanKey,
    ) -> Option<FetchClaim<SourcePlanKey, Arc<newvolim_residency::SourcePlan>>> {
        ResourceCache::claim_shared(&self.0, key)
    }

    pub(crate) async fn wait(&self, key: SourcePlanKey) -> FetchOutcome {
        ResourceCache::wait_shared(&self.0, key).await
    }
}

#[derive(Clone)]
pub(crate) struct RawLabelTileCache(
    pub(crate) Rc<RefCell<ResourceCache<RawLabelTileKey, Arc<BinaryLabelTile>>>>,
    Option<Rc<SharedDecodedBudget>>,
);

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct RawLabelTileKey {
    /// Full immutable catalogue authority. Label tiles share one aggregate cache across every
    /// open source, so a route/display name alone is not a sufficient cache namespace.
    pub(crate) authority: DatasetAuthority,
    pub(crate) label: String,
    pub(crate) plane: u8,
    pub(crate) level: u32,
    pub(crate) cut: u32,
    pub(crate) tile_u: u32,
    pub(crate) tile_v: u32,
    pub(crate) timepoint: u32,
    pub(crate) content_revision: String,
    pub(crate) label_revision: u64,
}

impl Default for RawLabelTileCache {
    fn default() -> Self {
        Self(
            Rc::new(RefCell::new(ResourceCache::new(
                LABEL_TILE_CACHE_BYTES,
                |tile| tile.ids.len() * 8,
            ))),
            None,
        )
    }
}

impl RawLabelTileCache {
    fn rebalance(&self) {
        if let Some(budget) = &self.1 {
            budget.rebalance();
        }
    }

    pub(crate) fn get(&self, key: &RawLabelTileKey) -> Option<Arc<BinaryLabelTile>> {
        self.rebalance();
        self.0.borrow_mut().get_cloned(key)
    }

    pub(crate) fn claim_fetch(
        &self,
        key: &RawLabelTileKey,
    ) -> Option<FetchClaim<RawLabelTileKey, Arc<BinaryLabelTile>>> {
        self.rebalance();
        ResourceCache::claim_shared(&self.0, key.clone())
    }

    pub(crate) async fn wait_for_fetch(&self, key: &RawLabelTileKey) -> FetchOutcome {
        ResourceCache::wait_shared(&self.0, key.clone()).await
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct PlaneSubscriberId(pub(crate) u64);

#[derive(Clone, Debug)]
struct SubscriberState<K> {
    lifecycle: ResourceLifecycle<K>,
    cancellation: Option<CancellationSource>,
    lease_generation: u64,
}

impl<K> Default for SubscriberState<K> {
    fn default() -> Self {
        Self {
            lifecycle: ResourceLifecycle::default(),
            cancellation: None,
            lease_generation: 0,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum PlaneLoadCommand<K> {
    Request {
        subscriber: PlaneSubscriberId,
        key: K,
        backend: &'static str,
    },
    ReplaceLease {
        subscriber: PlaneSubscriberId,
    },
    Presenting {
        subscriber: PlaneSubscriberId,
        token: RequestToken,
        key: K,
    },
    Refining {
        subscriber: PlaneSubscriberId,
        token: RequestToken,
        key: K,
    },
    Failed {
        subscriber: PlaneSubscriberId,
        token: RequestToken,
        key: K,
        error: String,
    },
    Release {
        subscriber: PlaneSubscriberId,
    },
}

#[derive(Clone, Debug)]
pub(crate) enum PlaneLoadEffect {
    Requested(RequestToken),
    Lease(CancellationToken),
    Transitioned(bool),
    Released,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PlaneSubscriberSnapshot<K> {
    pub(crate) subscriber: PlaneSubscriberId,
    pub(crate) key: Option<K>,
    pub(crate) request_token: Option<RequestToken>,
    pub(crate) lease_generation: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PlaneLoadSnapshot<K> {
    pub(crate) subscribers: Vec<PlaneSubscriberSnapshot<K>>,
}

pub(crate) struct PlaneLoadCoordinator<K> {
    subscribers: BTreeMap<PlaneSubscriberId, SubscriberState<K>>,
}

impl<K> Default for PlaneLoadCoordinator<K> {
    fn default() -> Self {
        Self {
            subscribers: BTreeMap::new(),
        }
    }
}

impl<K: Clone + Eq> PlaneLoadCoordinator<K> {
    pub(crate) fn apply(&mut self, command: PlaneLoadCommand<K>) -> PlaneLoadEffect {
        match command {
            PlaneLoadCommand::Request {
                subscriber,
                key,
                backend,
            } => {
                let token = self
                    .subscribers
                    .entry(subscriber)
                    .or_default()
                    .lifecycle
                    .request(key, backend);
                PlaneLoadEffect::Requested(token)
            }
            PlaneLoadCommand::ReplaceLease { subscriber } => {
                let state = self.subscribers.entry(subscriber).or_default();
                if let Some(previous) = state.cancellation.take() {
                    previous.cancel();
                }
                state.lease_generation = state.lease_generation.wrapping_add(1).max(1);
                let source = CancellationSource::new();
                let token = source.token();
                state.cancellation = Some(source);
                PlaneLoadEffect::Lease(token)
            }
            PlaneLoadCommand::Presenting {
                subscriber,
                token,
                key,
            } => PlaneLoadEffect::Transitioned(
                self.subscribers
                    .get_mut(&subscriber)
                    .is_some_and(|state| state.lifecycle.presenting(token, &key)),
            ),
            PlaneLoadCommand::Refining {
                subscriber,
                token,
                key,
            } => PlaneLoadEffect::Transitioned(
                self.subscribers
                    .get_mut(&subscriber)
                    .is_some_and(|state| state.lifecycle.refining(token, &key)),
            ),
            PlaneLoadCommand::Failed {
                subscriber,
                token,
                key,
                error,
            } => PlaneLoadEffect::Transitioned(
                self.subscribers
                    .get_mut(&subscriber)
                    .is_some_and(|state| state.lifecycle.fail(token, &key, error)),
            ),
            PlaneLoadCommand::Release { subscriber } => {
                if let Some(mut state) = self.subscribers.remove(&subscriber) {
                    if let Some(source) = state.cancellation.take() {
                        source.cancel();
                    }
                }
                PlaneLoadEffect::Released
            }
        }
    }

    pub(crate) fn accepts(
        &self,
        subscriber: PlaneSubscriberId,
        token: RequestToken,
        key: &K,
    ) -> bool {
        self.subscribers
            .get(&subscriber)
            .is_some_and(|state| state.lifecycle.accepts(token, key))
    }

    pub(crate) fn snapshot(&self) -> PlaneLoadSnapshot<K> {
        PlaneLoadSnapshot {
            subscribers: self
                .subscribers
                .iter()
                .map(|(subscriber, state)| {
                    let (key, request_token) = match state.lifecycle.phase() {
                        crate::lifecycle::ResourcePhase::Idle => (None, None),
                        crate::lifecycle::ResourcePhase::Requested { token, key, .. }
                        | crate::lifecycle::ResourcePhase::Presenting { token, key }
                        | crate::lifecycle::ResourcePhase::Refining { token, key }
                        | crate::lifecycle::ResourcePhase::Failed { token, key, .. } => {
                            (Some(key.clone()), Some(*token))
                        }
                    };
                    PlaneSubscriberSnapshot {
                        subscriber: *subscriber,
                        key,
                        request_token,
                        lease_generation: state.lease_generation,
                    }
                })
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replacement_transport_outlives_late_retirement_at_same_image_revision() {
        let mut clock = SourceGenerationClock::default();
        let image_revision = 1_700_000_000_000;
        let old_pane = clock.issue(image_revision).unwrap();
        let replacement = clock.issue(image_revision).unwrap();
        // Server retirement is through a generation, so a late old-pane fence
        // cannot supersede replacement work despite identical source revisions.
        assert!(replacement > old_pane);
        let tab_retirement = clock.last.max(image_revision);
        let reactivated_volume = clock.issue(image_revision).unwrap();
        assert!(reactivated_volume > tab_retirement);
        let invalidated_source = clock.issue(image_revision + 100).unwrap();
        assert!(invalidated_source >= image_revision + 100);
        assert!(clock.issue(invalidated_source).unwrap() > invalidated_source);
        clock.last = u64::MAX;
        assert!(clock.issue(1).is_err());
    }

    use std::num::NonZeroU64;

    #[test]
    fn aggregate_decoded_budget_moves_unused_label_capacity_to_images() {
        let raw = Rc::new(RefCell::new(ResourceCache::new(
            100,
            |values: &Arc<SourceChunkValues>| values.byte_len(),
        )));
        let labels = Rc::new(RefCell::new(ResourceCache::new(
            100,
            |tile: &Arc<BinaryLabelTile>| tile.ids.len() * 8,
        )));
        let budget = SharedDecodedBudget {
            total: 100,
            raw: Rc::downgrade(&raw),
            labels: Rc::downgrade(&labels),
        };
        budget.rebalance();
        let initial_raw_budget = raw.borrow().metrics().budget;
        assert_eq!(initial_raw_budget + labels.borrow().metrics().budget, 100);

        raw.borrow_mut().preload(
            plane_fragment_id().into(),
            Arc::new(SourceChunkValues::U32(vec![0; 15])),
        );
        budget.rebalance();
        assert!(raw.borrow().metrics().budget > initial_raw_budget);
        assert_eq!(
            raw.borrow().metrics().budget + labels.borrow().metrics().budget,
            100
        );
    }

    fn label_key(source_id: &str) -> RawLabelTileKey {
        RawLabelTileKey {
            authority: DatasetAuthority {
                origin: "https://one.test".into(),
                source_id: source_id.into(),
                dataset_id: newvolim_protocol::CanonicalDatasetId::new("image".into()).unwrap(),
                publication: PinnedDatasetVersion::new(NonZeroU64::new(1).unwrap()),
                source_revision: "source-r1".into(),
            },
            label: "cells".into(),
            plane: 0,
            level: 0,
            cut: 0,
            tile_u: 0,
            tile_v: 0,
            timepoint: 0,
            content_revision: "labels-r1".into(),
            label_revision: 1,
        }
    }

    fn plane_fragment_id() -> PlaneFragmentId {
        let authority = label_key("source-one").authority;
        PlaneFragmentId {
            authority: authority.clone(),
            source: StoredBlockSourceId {
                source: newvolim_protocol::SourceIdentity {
                    dataset_id: authority.dataset_id.clone(),
                    publication: authority.publication,
                    source_revision: authority.source_revision.clone(),
                    layer_instance: "base".into(),
                    timepoint: 3,
                },
                level: 2,
                source_index: 1,
                scalar_encoding: 16,
                chunk_index: 17,
            },
            plane: 1,
            source_cut: 42,
            crop_uv: Some([128, 0, 128, 128]),
            slab: None,
        }
    }

    fn block_request(
        plane: OrthogonalPlane,
        cut: u32,
        crop_uv: Option<[u32; 4]>,
        scalar_encoding: u32,
    ) -> RawChunkRequest {
        let authority = label_key("source-one").authority;
        RawChunkRequest {
            source: newvolim_residency::ChunkRequest {
                layer_id: 1,
                source: newvolim_protocol::SourceIdentity {
                    dataset_id: authority.dataset_id,
                    publication: authority.publication,
                    source_revision: authority.source_revision,
                    layer_instance: "base".into(),
                    timepoint: 0,
                },
                level: 0,
                source_index: 0,
                scalar_encoding,
                ordinal: 0,
                chunk_index: 9,
                chunk_xyz: newvolim_protocol::Xyz::from([0, 0, 0]),
            },
            chunk_origin_xyz: [10, 20, 30],
            chunk_extent_xyz: [3, 2, 2],
            plane,
            source_cut: cut,
            crop_uv,
            slab: None,
            array_timepoint: Some(0),
            priority: 0.0,
        }
    }

    #[test]
    fn cache_clones_share_values_but_authority_keys_do_not_alias() {
        let main = RawLabelTileCache::default();
        let analysis = main.clone();
        let key = label_key("source-one");
        let claim = main.claim_fetch(&key).expect("one fetch owner");
        claim.complete(Arc::new(BinaryLabelTile {
            texture_width: 1,
            texture_height: 1,
            interior_x: 0,
            interior_y: 0,
            interior_width: 1,
            interior_height: 1,
            ids: vec![7],
        }));
        assert_eq!(analysis.get(&key).unwrap().ids, [7]);
        assert!(analysis.get(&label_key("source-two")).is_none());
    }

    #[test]
    fn replacing_or_closing_one_pane_never_cancels_another_lease() {
        let mut coordinator = PlaneLoadCoordinator::<&'static str>::default();
        let left = PlaneSubscriberId(1);
        let right = PlaneSubscriberId(2);
        let left_first =
            match coordinator.apply(PlaneLoadCommand::ReplaceLease { subscriber: left }) {
                PlaneLoadEffect::Lease(token) => token,
                _ => unreachable!(),
            };
        let right_token =
            match coordinator.apply(PlaneLoadCommand::ReplaceLease { subscriber: right }) {
                PlaneLoadEffect::Lease(token) => token,
                _ => unreachable!(),
            };
        let _left_second = coordinator.apply(PlaneLoadCommand::ReplaceLease { subscriber: left });
        assert!(left_first.cancelled());
        assert!(!right_token.cancelled());
        coordinator.apply(PlaneLoadCommand::Release { subscriber: left });
        assert!(!right_token.cancelled());
        assert_eq!(coordinator.snapshot().subscribers.len(), 1);
    }

    #[test]
    fn stale_retry_cannot_present_after_replacement() {
        let mut coordinator = PlaneLoadCoordinator::default();
        let pane = PlaneSubscriberId(4);
        let first = match coordinator.apply(PlaneLoadCommand::Request {
            subscriber: pane,
            key: "old",
            backend: "webgl",
        }) {
            PlaneLoadEffect::Requested(token) => token,
            _ => unreachable!(),
        };
        let current = match coordinator.apply(PlaneLoadCommand::Request {
            subscriber: pane,
            key: "new",
            backend: "webgl",
        }) {
            PlaneLoadEffect::Requested(token) => token,
            _ => unreachable!(),
        };
        assert!(!coordinator.accepts(pane, first, &"old"));
        assert!(coordinator.accepts(pane, current, &"new"));
    }

    #[test]
    fn high_zoom_uses_stable_fixed_subtiles_instead_of_the_full_storage_chunk() {
        let first = plane_transport_crops([0, 0], [512, 512], [130, 140, 180, 190], true);
        assert_eq!(first, vec![Some([128, 128, 128, 128])]);
        let nearby_pan = plane_transport_crops([0, 0], [512, 512], [150, 160, 200, 210], true);
        assert_eq!(
            nearby_pan, first,
            "nearby pans must reuse the same cache key"
        );
        let transferred_pixels: u32 = first
            .iter()
            .map(|crop| crop.expect("high zoom crop")[2..].iter().product::<u32>())
            .sum();
        assert_eq!(transferred_pixels, 128 * 128);
        assert!(transferred_pixels * 16 <= 512 * 512);
    }

    #[test]
    fn normal_zoom_preserves_the_full_plane_chunk_contract() {
        assert_eq!(
            plane_transport_crops([512, 0], [500, 256], [0, 0, 2000, 1000], false),
            vec![None]
        );
    }

    #[test]
    fn full_blocks_and_plane_fragments_share_one_storage_identity() {
        let fragment = plane_fragment_id();
        let block = fragment.stored_block();
        let plane = DecodedResource::PlaneFragment {
            id: fragment,
            values: Arc::new(SourceChunkValues::U16(vec![2, 4, 8])),
        };
        let full = DecodedResource::StoredBlock {
            id: block.clone(),
            words: Arc::from([11_u32, 12, 13, 14]),
        };
        assert_eq!(plane.stored_block(), block);
        assert_eq!(full.stored_block(), block);
        assert_eq!(plane.byte_len(), 6);
        assert_eq!(full.byte_len(), 16);
    }

    #[test]
    fn full_block_projection_preserves_all_plane_axis_orders_and_crops() {
        // value = x + 10*y + 100*z in a logical 3×2×2 edge block.
        let words = (0..2)
            .flat_map(|z| (0..2).flat_map(move |y| (0..3).map(move |x| x + 10 * y + 100 * z)))
            .collect::<Vec<_>>();
        let cases = [
            (
                OrthogonalPlane::Xy,
                31,
                None,
                vec![100, 101, 102, 110, 111, 112],
            ),
            (
                OrthogonalPlane::Xz,
                21,
                None,
                vec![10, 11, 12, 110, 111, 112],
            ),
            (OrthogonalPlane::Yz, 12, None, vec![2, 12, 102, 112]),
            (
                OrthogonalPlane::Xy,
                30,
                Some([1, 0, 2, 2]),
                vec![1, 2, 11, 12],
            ),
        ];
        for (plane, cut, crop, expected) in cases {
            let values = project_stored_block(&block_request(plane, cut, crop, 0), &words)
                .expect("valid projection");
            let SourceChunkValues::U32(values) = values else {
                panic!("unsigned full blocks project to u32 fragments")
            };
            assert_eq!(values, expected, "{plane:?}");
        }
    }

    #[test]
    fn full_block_projection_preserves_float_bits_and_rejects_bad_geometry() {
        let words = (0..12)
            .map(|value| (value as f32 + 0.25).to_bits())
            .collect::<Vec<_>>();
        let request = block_request(OrthogonalPlane::Yz, 11, Some([0, 0, 2, 2]), 1);
        let SourceChunkValues::F32(values) = project_stored_block(&request, &words).unwrap() else {
            panic!("float full blocks project to float fragments")
        };
        assert_eq!(values, vec![1.25, 4.25, 7.25, 10.25]);

        let mut outside = request.clone();
        outside.crop_uv = Some([1, 1, 2, 2]);
        assert!(project_stored_block(&outside, &words).is_err());
        assert!(project_stored_block(&request, &words[..11]).is_err());
    }

    #[test]
    fn resident_full_blocks_feed_the_bounded_fragment_cache_without_a_fetch_claim() {
        let authority = label_key("source-one").authority;
        let fragments = Rc::new(RefCell::new(ResourceCache::new(
            48,
            |values: &Arc<SourceChunkValues>| values.byte_len(),
        )));
        let full_blocks = newvolim_residency::ChunkCache::new(24);
        let cache = RawChunkCache(
            fragments.clone(),
            authority,
            Some(full_blocks.clone()),
            None,
        );
        let words = (0..12).collect::<Vec<_>>();

        let request = block_request(OrthogonalPlane::Xy, 30, None, 0);
        full_blocks.preload(&request.source, words.clone());
        let Some(DecodedResource::PlaneFragment {
            values: first_values,
            ..
        }) = cache.get_resource(&request)
        else {
            panic!("resident full block must provide a plane fragment resource")
        };
        let SourceChunkValues::U32(values) = first_values.as_ref() else {
            panic!("unsigned full block must project to a u32 fragment")
        };
        assert_eq!(values, &[0, 1, 2, 3, 4, 5]);
        assert_eq!(fragments.borrow().metrics().entries, 1);
        assert_eq!(fragments.borrow().metrics().bytes, 24);
        assert_eq!(fragments.borrow().metrics().in_flight, 0);
        assert_eq!(full_blocks.telemetry().in_flight, 0);

        // A second derived plane is admitted through the same fragment authority and remains
        // subject to its byte budget. No parallel unaccounted derived-value cache is introduced.
        let second = block_request(OrthogonalPlane::Xz, 20, None, 0);
        let second_values = cache.get(&second);
        let SourceChunkValues::U32(values) = second_values.as_deref().unwrap() else {
            panic!("second projection must remain locally derivable")
        };
        assert_eq!(values, &[0, 1, 2, 6, 7, 8]);
        let metrics = fragments.borrow().metrics();
        assert_eq!(metrics.entries, 2);
        assert_eq!(metrics.bytes, 48);
        assert_eq!(metrics.in_flight, 0);
    }

    fn content_request(
        instance: &str,
        publication: u64,
        chunk: [u32; 3],
        crop_uv: Option<[u32; 4]>,
        priority: f64,
    ) -> RawChunkRequest {
        let mut request = block_request(OrthogonalPlane::Xy, 1, crop_uv, 0);
        request.source.source.source_revision =
            format!("dataset-v{publication};zarr-metadata-sha256:abc123");
        request.source.source.publication =
            PinnedDatasetVersion::new(NonZeroU64::new(publication).unwrap());
        request.source.source.layer_instance = instance.into();
        request.source.chunk_xyz = newvolim_protocol::Xyz(chunk);
        request.priority = priority;
        request
    }

    #[test]
    fn content_addresses_ignore_instance_and_view_but_not_publication() {
        let one = ContentGroupKey::of(&content_request("base", 1, [0, 0, 0], None, 0.0)).unwrap();
        let two = ContentGroupKey::of(&content_request("copy", 1, [0, 0, 0], None, 0.0)).unwrap();
        assert_eq!(one, two);
        let republished =
            ContentGroupKey::of(&content_request("copy", 7, [0, 0, 0], None, 0.0)).unwrap();
        assert_ne!(one, republished);
        assert_eq!(one.content_revision, "dataset-v1.zarr-metadata-sha256:abc123");
        let path = one.path();
        assert_eq!(path.dataset, "image");
        assert_eq!(path.revision, "dataset-v1.zarr-metadata-sha256:abc123");
        assert_eq!((path.level, path.channel, path.timepoint), (0, 0, 0));
        assert_eq!((path.plane.as_str(), path.cut), ("xy", 1));
        // Without the plan's array timepoint (an older server) the session route remains.
        let mut legacy = content_request("base", 1, [0, 0, 0], None, 0.0);
        legacy.array_timepoint = None;
        assert!(ContentGroupKey::of(&legacy).is_none());
        // A revision that cannot be a URL segment also stays on the session route.
        let mut odd = content_request("base", 1, [0, 0, 0], None, 0.0);
        odd.source.source.source_revision = "dataset-v1;a/b".into();
        assert!(ContentGroupKey::of(&odd).is_none());
        // Cropped and full transport never share a group.
        assert_ne!(
            ContentGroupKey::of(&content_request(
                "base",
                1,
                [0, 0, 0],
                Some([0, 0, 1, 1]),
                0.0
            )),
            Some(one)
        );
    }

    #[test]
    fn content_batches_are_canonical_shared_and_urgent_first() {
        let limit = newvolim_protocol::MAX_CONTENT_CHUNKS_PER_GET as u32;
        // Two instances of one dataset ask for the same chunks in a different order; one far
        // batch and one batch holding the focus.
        let mut requests = Vec::new();
        for x in (0..limit + 2).rev() {
            requests.push(content_request("base", 1, [x, 0, 0], None, f64::from(x)));
        }
        requests.push(content_request("copy", 2, [limit + 1, 0, 0], None, -1.0));
        requests.push(content_request("copy", 2, [3, 0, 0], None, 50.0));
        let batches = plan_content_batches(&requests).unwrap();
        assert_eq!(batches.len(), 2);
        // The batch with the most urgent member (priority -1 at x = limit + 1) comes first.
        let newvolim_protocol::SourceContentChunkList::Chunks(first) = &batches[0].list else {
            panic!("full chunk group");
        };
        assert_eq!(
            first,
            &vec![
                newvolim_protocol::Xyz([limit, 0, 0]),
                newvolim_protocol::Xyz([limit + 1, 0, 0])
            ]
        );
        assert_eq!(batches[1].list.len(), limit as usize);
        // Every list is the canonical query form the server accepts.
        for batch in &batches {
            let parsed =
                newvolim_protocol::SourceContentChunkList::from_query(&batch.list.to_query())
                    .unwrap();
            assert_eq!(parsed, batch.list);
            assert_eq!(batch.members.len(), batch.list.len());
        }
        // Shared entries answer both instances; every request is answered exactly once.
        let mut answered = batches
            .iter()
            .flat_map(|batch| batch.members.iter().flatten().copied())
            .collect::<Vec<_>>();
        answered.sort_unstable();
        assert_eq!(answered, (0..requests.len()).collect::<Vec<_>>());
        let shared = batches[0].members[1].clone();
        assert_eq!(shared.len(), 2);
        // The same set in another order plans the same URLs.
        let mut reversed = requests.clone();
        reversed.reverse();
        let again = plan_content_batches(&reversed).unwrap();
        assert_eq!(
            again
                .iter()
                .map(|batch| batch.list.clone())
                .collect::<Vec<_>>(),
            batches
                .iter()
                .map(|batch| batch.list.clone())
                .collect::<Vec<_>>()
        );

        let regions = plan_content_batches(&[
            content_request("base", 1, [1, 0, 0], Some([2, 0, 2, 2]), 1.0),
            content_request("base", 1, [1, 0, 0], Some([0, 0, 2, 2]), 0.0),
        ])
        .unwrap();
        assert_eq!(
            regions[0].list.to_query().regions.as_deref(),
            Some("1.0.0.0.0.2.2_1.0.0.2.0.2.2")
        );
        assert!(plan_content_batches(&[
            content_request("base", 1, [1, 0, 0], Some([0, 0, 2, 2]), 0.0),
            content_request("base", 1, [0, 0, 0], None, 0.0),
        ])
        .is_err());
    }
}
