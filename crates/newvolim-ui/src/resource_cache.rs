//! Shared bounded-resource cache coordination for browser renderers.
//!
//! Payload formats remain separate; this type owns the lifecycle they previously reimplemented:
//! exact keys, LRU ordering, byte budgets, in-flight fetch claims, and presentation pins.

use futures::channel::oneshot;
use newvolim_cache::{BoundedCachePolicy, ClaimGuard, PolicyClaim};
use std::hash::Hash;
use std::{
    cell::RefCell,
    collections::HashMap,
    rc::{Rc, Weak},
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ResourceCacheMetrics {
    pub entries: usize,
    pub bytes: usize,
    pub in_flight: usize,
    pub pinned: usize,
}

pub struct ResourceCache<K, V> {
    entries: HashMap<K, V>,
    policy: BoundedCachePolicy<K>,
    waiters: HashMap<K, Vec<oneshot::Sender<bool>>>,
    size_of: fn(&V) -> usize,
}

/// Ownership of one shared fetch. Dropping an unfinished request releases the claim, including
/// when a component is disposed while its async task is awaiting the network.
pub struct FetchClaim<K, V>
where
    K: Clone + Eq + Hash,
{
    cache: Weak<RefCell<ResourceCache<K, V>>>,
    policy_claim: PolicyClaim<K>,
    guard: ClaimGuard<K, Box<dyn FnOnce(K)>>,
}

impl<K, V> FetchClaim<K, V>
where
    K: Clone + Eq + Hash + 'static,
    V: 'static,
{
    /// Completes exactly this fetch claim. Consuming ownership prevents a later drop from
    /// abandoning a fetch which already installed its value.
    pub fn complete(self, value: V) {
        let key = self.guard.finish();
        if let Some(cache) = self.cache.upgrade() {
            cache
                .borrow_mut()
                .complete_claimed(self.policy_claim, key, value);
        }
    }
}

/// A visible resource remains unevictable for exactly this guard's lifetime.
pub struct PinGuard<K, V>
where
    K: Clone + Eq + Hash,
{
    cache: Weak<RefCell<ResourceCache<K, V>>>,
    key: Option<K>,
}

impl<K, V> Drop for PinGuard<K, V>
where
    K: Clone + Eq + Hash,
{
    fn drop(&mut self) {
        let (Some(cache), Some(key)) = (self.cache.upgrade(), self.key.take()) else {
            return;
        };
        cache.borrow_mut().unpin(&key);
    }
}

impl<K, V> ResourceCache<K, V>
where
    K: Clone + Eq + Hash,
{
    pub fn new(budget: usize, size_of: fn(&V) -> usize) -> Self {
        Self {
            entries: HashMap::new(),
            policy: BoundedCachePolicy::new(budget),
            waiters: HashMap::new(),
            size_of,
        }
    }

    pub fn get_cloned(&mut self, key: &K) -> Option<V>
    where
        V: Clone,
    {
        let value = self.entries.get(key).cloned()?;
        self.policy.touch(key);
        Some(value)
    }

    pub fn contains(&self, key: &K) -> bool {
        self.entries.contains_key(key)
    }

    /// Atomically claim responsibility for fetching an absent key.
    fn claim_fetch(&mut self, key: K) -> Option<PolicyClaim<K>> {
        self.policy.claim(key)
    }

    pub fn claim_shared(cache: &Rc<RefCell<Self>>, key: K) -> Option<FetchClaim<K, V>>
    where
        K: 'static,
        V: 'static,
    {
        let policy_claim = cache.borrow_mut().claim_fetch(key.clone())?;
        let weak = Rc::downgrade(cache);
        Some(FetchClaim {
            cache: weak.clone(),
            policy_claim,
            guard: ClaimGuard::new(
                key,
                Box::new(move |key| {
                    if let Some(cache) = weak.upgrade() {
                        cache.borrow_mut().release_fetch(&key);
                    }
                }),
            ),
        })
    }

    fn release_fetch(&mut self, key: &K) {
        self.policy.abandon(key);
        self.notify_waiters(key, false);
    }

    pub fn is_in_flight(&self, key: &K) -> bool {
        self.policy.is_in_flight(key)
    }

    fn complete_claimed(&mut self, policy_claim: PolicyClaim<K>, key: K, value: V) {
        debug_assert!(policy_claim.key() == &key);
        let evicted = self.policy.complete(policy_claim, (self.size_of)(&value));
        let admitted = self.policy.contains(&key);
        if admitted {
            self.entries.insert(key.clone(), value);
        }
        for evicted in evicted {
            self.entries.remove(&evicted);
        }
        self.notify_waiters(&key, admitted);
    }

    /// Deliberate non-fetch insertion, used for already-local/precomputed resources.
    pub fn preload(&mut self, key: K, value: V) {
        let evicted = self.policy.preload(key.clone(), (self.size_of)(&value));
        self.entries.insert(key, value);
        for key in evicted {
            self.entries.remove(&key);
        }
    }

    pub fn pin(&mut self, key: K) {
        self.policy.pin(key);
    }

    pub fn pin_shared(cache: &Rc<RefCell<Self>>, key: K) -> PinGuard<K, V> {
        cache.borrow_mut().pin(key.clone());
        PinGuard {
            cache: Rc::downgrade(cache),
            key: Some(key),
        }
    }

    pub fn unpin(&mut self, key: &K) {
        for evicted in self.policy.unpin(key) {
            self.entries.remove(&evicted);
        }
    }

    pub fn metrics(&self) -> ResourceCacheMetrics {
        let metrics = self.policy.metrics();
        ResourceCacheMetrics {
            entries: metrics.entries,
            bytes: metrics.weight,
            in_flight: metrics.in_flight,
            pinned: metrics.pinned,
        }
    }

    fn notify_waiters(&mut self, key: &K, inserted: bool) {
        if let Some(waiters) = self.waiters.remove(key) {
            for waiter in waiters {
                let _ = waiter.send(inserted);
            }
        }
    }

    /// Wait without polling for the owner of an immutable fetch to finish. `true` means the value
    /// is resident; `false` means the owner was dropped, the cache was disposed, or the hard
    /// budget declined admission, and the caller may retry, use its own transient value, or stop.
    pub async fn wait_shared(cache: &Rc<RefCell<Self>>, key: K) -> bool {
        let receiver = { cache.borrow_mut().subscribe_fetch(key.clone()) };
        let Some(receiver) = receiver else {
            return cache.borrow().entries.contains_key(&key);
        };
        receiver.await.unwrap_or(false)
    }

    /// Subscribe while holding an outer cache wrapper's borrow. `None` means there is no owner to
    /// wait for (the value is already present or the fetch was abandoned).
    fn subscribe_fetch(&mut self, key: K) -> Option<oneshot::Receiver<bool>> {
        if self.entries.contains_key(&key) || !self.policy.is_in_flight(&key) {
            return None;
        }
        let (sender, receiver) = oneshot::channel();
        self.waiters.entry(key).or_default().push(sender);
        Some(receiver)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lru_budget_respects_pins_and_fetch_claims() {
        let mut cache = ResourceCache::new(5, |value: &Vec<u8>| value.len());
        let shared = Rc::new(RefCell::new(cache));
        let claim = ResourceCache::claim_shared(&shared, "a").expect("first owner");
        assert!(ResourceCache::claim_shared(&shared, "a").is_none());
        claim.complete(vec![1, 2, 3]);
        let mut cache = Rc::try_unwrap(shared).ok().unwrap().into_inner();
        cache.pin("a");
        cache.preload("b", vec![4, 5, 6]);
        assert!(cache.contains(&"a"));
        assert!(!cache.contains(&"b"));
        cache.unpin(&"a");
        cache.preload("c", vec![7, 8, 9, 10]);
        assert!(!cache.contains(&"a"));
        assert!(cache.contains(&"c"));
        assert_eq!(cache.metrics().bytes, 4);
    }

    #[test]
    fn shared_guards_release_fetches_and_pins_on_drop() {
        let cache = Rc::new(RefCell::new(ResourceCache::new(1, |value: &Vec<u8>| {
            value.len()
        })));
        let claim = ResourceCache::claim_shared(&cache, "a").expect("first owner");
        assert!(cache.borrow().is_in_flight(&"a"));
        drop(claim);
        assert!(!cache.borrow().is_in_flight(&"a"));

        cache.borrow_mut().preload("a", vec![1]);
        let pin = ResourceCache::pin_shared(&cache, "a");
        cache.borrow_mut().preload("b", vec![2]);
        assert!(cache.borrow().contains(&"a"));
        drop(pin);
        cache.borrow_mut().preload("b", vec![2]);
        assert!(cache.borrow().contains(&"b"));
    }

    #[test]
    fn fetch_waiters_observe_insert_abandon_and_admission_rejection() {
        futures::executor::block_on(async {
            let cache = Rc::new(RefCell::new(ResourceCache::new(8, |value: &Vec<u8>| {
                value.len()
            })));
            let claim = ResourceCache::claim_shared(&cache, "a").unwrap();
            let waiting = ResourceCache::wait_shared(&cache, "a");
            drop(claim);
            assert!(!waiting.await);

            let claim = ResourceCache::claim_shared(&cache, "a").unwrap();
            let waiting = ResourceCache::wait_shared(&cache, "a");
            claim.complete(vec![1]);
            assert!(waiting.await);

            let bounded = Rc::new(RefCell::new(ResourceCache::new(1, |value: &Vec<u8>| {
                value.len()
            })));
            let claim = ResourceCache::claim_shared(&bounded, "oversized").unwrap();
            let waiting = ResourceCache::wait_shared(&bounded, "oversized");
            claim.complete(vec![1, 2]);
            assert!(!waiting.await, "self-evicted completion is not resident");
            assert!(!bounded.borrow().contains(&"oversized"));
        });
    }
}
