//! Shared bounded-resource cache coordination for browser renderers.
//!
//! Payload formats remain separate; this type owns the lifecycle they previously reimplemented:
//! exact keys, LRU ordering, byte budgets, in-flight fetch claims, and presentation pins.

use futures::channel::oneshot;
use newvolim_cache::{BoundedCachePolicy, ClaimGuard, FetchFailure, FetchOutcome, PolicyClaim};
use std::hash::Hash;
use std::{
    cell::RefCell,
    collections::HashMap,
    rc::{Rc, Weak},
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceCacheMetrics {
    pub entries: usize,
    pub bytes: usize,
    pub in_flight: usize,
    pub pinned: usize,
    pub budget: usize,
}

pub struct ResourceCache<K, V> {
    entries: HashMap<K, V>,
    policy: BoundedCachePolicy<K>,
    waiters: HashMap<K, Vec<oneshot::Sender<FetchOutcome>>>,
    terminal_outcomes: HashMap<K, FetchOutcome>,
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

    /// Finish this exact ownership claim without a value and publish the original typed failure to
    /// all waiters.  Consuming the claim makes a later drop unable to overwrite that outcome.
    pub fn fail(self, failure: FetchFailure) {
        let key = self.guard.finish();
        if let Some(cache) = self.cache.upgrade() {
            cache
                .borrow_mut()
                .fail_claimed(self.policy_claim, key, failure);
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
            terminal_outcomes: HashMap::new(),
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
        let claim = self.policy.claim(key.clone())?;
        self.terminal_outcomes.remove(&key);
        Some(claim)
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
                        cache.borrow_mut().release_fetch(
                            &key,
                            FetchFailure::cancelled("shared fetch owner was cancelled"),
                        );
                    }
                }),
            ),
        })
    }

    fn release_fetch(&mut self, key: &K, failure: FetchFailure) {
        self.policy.abandon(key);
        self.notify_waiters(key, FetchOutcome::Failed(failure));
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
        let outcome = if admitted {
            FetchOutcome::Ready
        } else {
            FetchOutcome::Failed(FetchFailure::not_admitted(
                "fetched value exceeds the shared cache admission budget",
            ))
        };
        self.notify_waiters(&key, outcome);
    }

    fn fail_claimed(&mut self, policy_claim: PolicyClaim<K>, key: K, failure: FetchFailure) {
        debug_assert!(policy_claim.key() == &key);
        self.policy.abandon(&key);
        self.notify_waiters(&key, FetchOutcome::Failed(failure));
    }

    /// Deliberate non-fetch insertion, used for already-local/precomputed resources.
    pub fn preload(&mut self, key: K, value: V) {
        self.terminal_outcomes.remove(&key);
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

    pub fn set_budget(&mut self, budget: usize) {
        for evicted in self.policy.set_budget(budget) {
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
            budget: metrics.budget,
        }
    }

    fn notify_waiters(&mut self, key: &K, outcome: FetchOutcome) {
        match &outcome {
            FetchOutcome::Ready => {
                self.terminal_outcomes.remove(key);
            }
            FetchOutcome::Failed(_) => {
                if self.terminal_outcomes.len() >= 4096 {
                    if let Some(candidate) = self.terminal_outcomes.keys().next().cloned() {
                        self.terminal_outcomes.remove(&candidate);
                    }
                }
                self.terminal_outcomes.insert(key.clone(), outcome.clone());
            }
        }
        if let Some(waiters) = self.waiters.remove(key) {
            for waiter in waiters {
                let _ = waiter.send(outcome.clone());
            }
        }
    }

    /// Wait without polling for the owner of an immutable fetch to finish. The typed outcome keeps
    /// the owner's original failure class available to every waiter and to a late subscriber.
    pub async fn wait_shared(cache: &Rc<RefCell<Self>>, key: K) -> FetchOutcome {
        let receiver = {
            let mut cache = cache.borrow_mut();
            if cache.entries.contains_key(&key) {
                return FetchOutcome::Ready;
            }
            if !cache.policy.is_in_flight(&key) {
                return cache
                    .terminal_outcomes
                    .get(&key)
                    .cloned()
                    .unwrap_or_else(|| {
                        FetchOutcome::Failed(FetchFailure::cancelled(
                            "shared fetch has no active owner",
                        ))
                    });
            }
            cache.subscribe_fetch(key.clone())
        };
        let Some(receiver) = receiver else {
            return if cache.borrow().entries.contains_key(&key) {
                FetchOutcome::Ready
            } else {
                cache
                    .borrow()
                    .terminal_outcomes
                    .get(&key)
                    .cloned()
                    .unwrap_or_else(|| {
                        FetchOutcome::Failed(FetchFailure::cancelled(
                            "shared fetch has no active owner",
                        ))
                    })
            };
        };
        receiver.await.unwrap_or_else(|_| {
            FetchOutcome::Failed(FetchFailure::cancelled(
                "shared fetch owner disappeared before publishing an outcome",
            ))
        })
    }

    /// Subscribe while holding an outer cache wrapper's borrow. `None` means there is no owner to
    /// wait for (the value is already present or the fetch was abandoned).
    fn subscribe_fetch(&mut self, key: K) -> Option<oneshot::Receiver<FetchOutcome>> {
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
            assert_eq!(
                waiting.await,
                FetchOutcome::Failed(FetchFailure::cancelled("shared fetch owner was cancelled"))
            );

            let claim = ResourceCache::claim_shared(&cache, "a").unwrap();
            let waiting = ResourceCache::wait_shared(&cache, "a");
            claim.complete(vec![1]);
            assert_eq!(waiting.await, FetchOutcome::Ready);

            let bounded = Rc::new(RefCell::new(ResourceCache::new(1, |value: &Vec<u8>| {
                value.len()
            })));
            let claim = ResourceCache::claim_shared(&bounded, "oversized").unwrap();
            let waiting = ResourceCache::wait_shared(&bounded, "oversized");
            claim.complete(vec![1, 2]);
            assert!(matches!(
                waiting.await,
                FetchOutcome::Failed(FetchFailure {
                    kind: newvolim_cache::FetchFailureKind::NotAdmitted,
                    ..
                })
            ));
            assert!(!bounded.borrow().contains(&"oversized"));
        });
    }

    #[test]
    fn retryable_owner_failure_wakes_all_waiters_and_one_new_owner_wins() {
        futures::executor::block_on(async {
            let cache = Rc::new(RefCell::new(ResourceCache::new(8, |value: &Vec<u8>| {
                value.len()
            })));
            let owner = ResourceCache::claim_shared(&cache, "a").unwrap();
            let first = ResourceCache::wait_shared(&cache, "a");
            let second = ResourceCache::wait_shared(&cache, "a");
            let failure = FetchFailure::retryable("temporary transport failure");
            owner.fail(failure.clone());
            assert_eq!(first.await, FetchOutcome::Failed(failure.clone()));
            assert_eq!(second.await, FetchOutcome::Failed(failure));

            let replacement = ResourceCache::claim_shared(&cache, "a").expect("one new owner");
            assert!(ResourceCache::claim_shared(&cache, "a").is_none());
            replacement.complete(vec![7]);
            assert_eq!(cache.borrow_mut().get_cloned(&"a"), Some(vec![7]));
        });
    }

    #[test]
    fn permanent_owner_failure_preserves_the_original_terminal_error() {
        futures::executor::block_on(async {
            let cache = Rc::new(RefCell::new(ResourceCache::new(8, |value: &Vec<u8>| {
                value.len()
            })));
            let owner = ResourceCache::claim_shared(&cache, "a").unwrap();
            let waiting = ResourceCache::wait_shared(&cache, "a");
            let failure = FetchFailure::permanent("server rejected the source authority");
            owner.fail(failure.clone());

            assert_eq!(waiting.await, FetchOutcome::Failed(failure.clone()));
            assert_eq!(
                ResourceCache::wait_shared(&cache, "a").await,
                FetchOutcome::Failed(failure)
            );
            assert!(!cache.borrow().is_in_flight(&"a"));
        });
    }

    #[test]
    fn ready_notification_cannot_be_misread_as_a_false_cache_hit_after_eviction() {
        futures::executor::block_on(async {
            let cache = Rc::new(RefCell::new(ResourceCache::new(1, |value: &Vec<u8>| {
                value.len()
            })));
            let owner = ResourceCache::claim_shared(&cache, "2079/source/0").unwrap();
            // Subscribe synchronously so completion is queued before this simulated browser task
            // gets another turn.
            let waiter = cache
                .borrow_mut()
                .subscribe_fetch("2079/source/0")
                .expect("active owner");
            owner.complete(vec![7]);
            cache.borrow_mut().preload("other/source/0", vec![9]);

            assert_eq!(waiter.await.unwrap(), FetchOutcome::Ready);
            assert!(!cache.borrow().contains(&"2079/source/0"));
            // `Ready` is only a notification. The absent key remains atomically claimable and is
            // never exposed as a cache hit or a terminal missing-value symptom.
            let replacement = ResourceCache::claim_shared(&cache, "2079/source/0")
                .expect("evicted value has one new owner");
            assert!(ResourceCache::claim_shared(&cache, "2079/source/0").is_none());
            replacement.complete(vec![8]);
            assert_eq!(
                cache.borrow_mut().get_cloned(&"2079/source/0"),
                Some(vec![8])
            );
        });
    }

    #[test]
    fn cancelled_claim_cleans_up_and_never_becomes_a_cache_entry() {
        futures::executor::block_on(async {
            let cache = Rc::new(RefCell::new(ResourceCache::new(4, |value: &Vec<u8>| {
                value.len()
            })));
            let owner = ResourceCache::claim_shared(&cache, "slice-r1").unwrap();
            let first = ResourceCache::wait_shared(&cache, "slice-r1");
            let second = ResourceCache::wait_shared(&cache, "slice-r1");
            drop(owner);
            let cancelled =
                FetchOutcome::Failed(FetchFailure::cancelled("shared fetch owner was cancelled"));
            assert_eq!(first.await, cancelled);
            assert_eq!(second.await, cancelled);
            assert!(!cache.borrow().contains(&"slice-r1"));
            assert!(!cache.borrow().is_in_flight(&"slice-r1"));

            let replacement = ResourceCache::claim_shared(&cache, "slice-r1").unwrap();
            assert!(ResourceCache::claim_shared(&cache, "slice-r1").is_none());
            replacement.complete(vec![1]);
            assert_eq!(cache.borrow().metrics().in_flight, 0);
        });
    }
}
