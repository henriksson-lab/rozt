//! GUI-independent plane resource identities, shared caches, and subscriber request lifecycles.

#[cfg(target_arch = "wasm32")]
use crate::api::{LayerChannelSummary, SourceChunkValues};
#[cfg(target_arch = "wasm32")]
use crate::dataset_workspace::DatasetAuthority;
use crate::lifecycle::{CancellationSource, CancellationToken, RequestToken, ResourceLifecycle};
#[cfg(target_arch = "wasm32")]
use crate::resource_cache::PinGuard;
use crate::resource_cache::{FetchClaim, ResourceCache};
#[cfg(target_arch = "wasm32")]
use newvolim_protocol::OrthogonalPlane;
use newvolim_protocol::{BinaryLabelTile, PinnedDatasetVersion};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;

pub(crate) const LABEL_TILE_CACHE_BYTES: usize = 256 * 1024 * 1024;

/// One aggregate browser cache budget shared by every dataset authority. Authority is part of
/// each key, so sharing storage cannot alias datasets while it prevents twelve open workspaces
/// from each reserving an independent 512 MiB cache pair.
#[derive(Clone)]
#[cfg(target_arch = "wasm32")]
pub(crate) struct SharedPlaneCaches {
    raw: Rc<RefCell<ResourceCache<RawChunkKey, Arc<SourceChunkValues>>>>,
    labels: Rc<RefCell<ResourceCache<RawLabelTileKey, Arc<BinaryLabelTile>>>>,
}

#[cfg(target_arch = "wasm32")]
impl SharedPlaneCaches {
    pub(crate) fn new(raw_bytes: usize, label_bytes: usize) -> Self {
        Self {
            raw: Rc::new(RefCell::new(ResourceCache::new(raw_bytes, |values| {
                values.byte_len()
            }))),
            labels: Rc::new(RefCell::new(ResourceCache::new(label_bytes, |tile| {
                tile.ids.len() * 8
            }))),
        }
    }

    pub(crate) fn for_authority(
        &self,
        authority: DatasetAuthority,
    ) -> (RawChunkCache, RawLabelTileCache) {
        (
            RawChunkCache(self.raw.clone(), authority),
            RawLabelTileCache(self.labels.clone()),
        )
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
#[cfg(target_arch = "wasm32")]
pub(crate) struct RawChunkKey {
    pub(crate) authority: DatasetAuthority,
    pub(crate) source: newvolim_residency::ChunkKey,
    pub(crate) plane: u8,
    pub(crate) source_cut: u32,
}

#[derive(Clone)]
#[cfg(target_arch = "wasm32")]
pub(crate) struct RawChunkRequest {
    pub(crate) source: newvolim_residency::ChunkRequest,
    pub(crate) plane: OrthogonalPlane,
    pub(crate) source_cut: u32,
    pub(crate) priority: f64,
}

#[derive(Clone)]
#[cfg(target_arch = "wasm32")]
pub(crate) struct RawChunkCache(
    pub(crate) Rc<RefCell<ResourceCache<RawChunkKey, Arc<SourceChunkValues>>>>,
    DatasetAuthority,
);

#[cfg(target_arch = "wasm32")]
impl RawChunkCache {
    pub(crate) fn new(authority: DatasetAuthority, budget: usize) -> Self {
        Self(
            Rc::new(RefCell::new(ResourceCache::new(budget, |values| {
                values.byte_len()
            }))),
            authority,
        )
    }

    pub(crate) fn key(&self, request: &RawChunkRequest) -> RawChunkKey {
        RawChunkKey {
            authority: self.1.clone(),
            source: newvolim_residency::ChunkCache::key(&request.source),
            plane: request.plane.index() as u8,
            source_cut: request.source_cut,
        }
    }

    pub(crate) fn get(&self, request: &RawChunkRequest) -> Option<Arc<SourceChunkValues>> {
        self.0.borrow_mut().get_cloned(&self.key(request))
    }

    pub(crate) fn contains(&self, request: &RawChunkRequest) -> bool {
        self.0.borrow().contains(&self.key(request))
    }

    pub(crate) fn claim_fetch(
        &self,
        request: &RawChunkRequest,
    ) -> Option<FetchClaim<RawChunkKey, Arc<SourceChunkValues>>> {
        ResourceCache::claim_shared(&self.0, self.key(request))
    }

    pub(crate) async fn wait_for_fetch(&self, request: &RawChunkRequest) -> bool {
        ResourceCache::wait_shared(&self.0, self.key(request)).await
    }

    pub(crate) fn pin(
        &self,
        request: &RawChunkRequest,
    ) -> PinGuard<RawChunkKey, Arc<SourceChunkValues>> {
        ResourceCache::pin_shared(&self.0, self.key(request))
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
    channels: Vec<usize>,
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

    pub(crate) async fn wait(&self, key: SourcePlanKey) -> bool {
        ResourceCache::wait_shared(&self.0, key).await
    }
}

#[derive(Clone)]
pub(crate) struct RawLabelTileCache(
    pub(crate) Rc<RefCell<ResourceCache<RawLabelTileKey, Arc<BinaryLabelTile>>>>,
);

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct RawLabelTileKey {
    pub(crate) origin: String,
    pub(crate) dataset: String,
    pub(crate) label: String,
    pub(crate) plane: u8,
    pub(crate) level: u32,
    pub(crate) cut: u32,
    pub(crate) tile_u: u32,
    pub(crate) tile_v: u32,
    pub(crate) timepoint: u32,
    pub(crate) source_revision: String,
    pub(crate) publication: PinnedDatasetVersion,
    pub(crate) content_revision: String,
    pub(crate) label_revision: u64,
}

impl Default for RawLabelTileCache {
    fn default() -> Self {
        Self(Rc::new(RefCell::new(ResourceCache::new(
            LABEL_TILE_CACHE_BYTES,
            |tile| tile.ids.len() * 8,
        ))))
    }
}

impl RawLabelTileCache {
    pub(crate) fn get(&self, key: &RawLabelTileKey) -> Option<Arc<BinaryLabelTile>> {
        self.0.borrow_mut().get_cloned(key)
    }

    pub(crate) fn claim_fetch(
        &self,
        key: &RawLabelTileKey,
    ) -> Option<FetchClaim<RawLabelTileKey, Arc<BinaryLabelTile>>> {
        ResourceCache::claim_shared(&self.0, key.clone())
    }

    pub(crate) async fn wait_for_fetch(&self, key: &RawLabelTileKey) -> bool {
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

/// Pure retry budget used by HTTP adapters. Delays are returned as data so the native state
/// machine never owns a browser timer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PlaneRetryState {
    attempts: u32,
    maximum_attempts: u32,
    base_delay_ms: u32,
}

impl Default for PlaneRetryState {
    fn default() -> Self {
        Self {
            attempts: 0,
            maximum_attempts: 3,
            base_delay_ms: 25,
        }
    }
}

impl PlaneRetryState {
    pub(crate) fn retry_delay(&mut self, status_code: Option<u16>) -> Option<u32> {
        if status_code != Some(429) || self.attempts >= self.maximum_attempts {
            return None;
        }
        self.attempts += 1;
        Some(self.base_delay_ms.saturating_mul(self.attempts))
    }

    pub(crate) fn attempts(self) -> u32 {
        self.attempts
    }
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
    use std::num::NonZeroU64;

    fn label_key(origin: &str) -> RawLabelTileKey {
        RawLabelTileKey {
            origin: origin.into(),
            dataset: "image".into(),
            label: "cells".into(),
            plane: 0,
            level: 0,
            cut: 0,
            tile_u: 0,
            tile_v: 0,
            timepoint: 0,
            source_revision: "source-r1".into(),
            publication: PinnedDatasetVersion::new(NonZeroU64::new(1).unwrap()),
            content_revision: "labels-r1".into(),
            label_revision: 1,
        }
    }

    #[test]
    fn cache_clones_share_values_but_authority_keys_do_not_alias() {
        let main = RawLabelTileCache::default();
        let analysis = main.clone();
        let key = label_key("https://one.test");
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
        assert!(analysis.get(&label_key("https://two.test")).is_none());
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
    fn retry_policy_is_bounded_and_only_retries_rate_limits() {
        let mut retry = PlaneRetryState::default();
        assert_eq!(retry.retry_delay(Some(429)), Some(25));
        assert_eq!(retry.retry_delay(Some(429)), Some(50));
        assert_eq!(retry.retry_delay(Some(429)), Some(75));
        assert_eq!(retry.retry_delay(Some(429)), None);
        assert_eq!(retry.attempts(), 3);
        assert_eq!(PlaneRetryState::default().retry_delay(Some(500)), None);
    }
}
