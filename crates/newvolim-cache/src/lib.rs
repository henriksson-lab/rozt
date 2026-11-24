//! Synchronization-independent cache policy.
//!
//! Adapters retain their own payload storage, wait primitives and `Rc`/`Arc` synchronization.
//! This crate is the single authority for weight accounting, LRU order, pins and fetch ownership.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::Hash;
use std::sync::{Arc, Mutex, Weak};

/// Why a shared immutable fetch ended without installing its value.  Cache adapters propagate
/// this typed class to every waiter so transport policy never has to parse a secondary error
/// string such as "fetch ended without inserting".
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FetchFailureKind {
    Retryable,
    Permanent,
    Cancelled,
    NotAdmitted,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FetchFailure {
    pub kind: FetchFailureKind,
    pub message: String,
}

impl FetchFailure {
    pub fn new(kind: FetchFailureKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn retryable(message: impl Into<String>) -> Self {
        Self::new(FetchFailureKind::Retryable, message)
    }

    pub fn permanent(message: impl Into<String>) -> Self {
        Self::new(FetchFailureKind::Permanent, message)
    }

    pub fn cancelled(message: impl Into<String>) -> Self {
        Self::new(FetchFailureKind::Cancelled, message)
    }

    pub fn not_admitted(message: impl Into<String>) -> Self {
        Self::new(FetchFailureKind::NotAdmitted, message)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FetchOutcome {
    Ready,
    Failed(FetchFailure),
}

/// Unforgeable ownership proof returned by [`BoundedCachePolicy::claim`].
///
/// Payload adapters may clone the key for waiter/drop bookkeeping, but installing a fetched
/// payload requires consuming this token. This makes claimless completion unrepresentable.
pub struct PolicyClaim<K> {
    key: K,
}

impl<K> PolicyClaim<K> {
    pub fn key(&self) -> &K {
        &self.key
    }
}

/// Consuming ownership token for one in-flight operation. The only successful completion path is
/// [`ClaimGuard::finish`]; every other exit (error, cancellation, panic or component disposal)
/// invokes the abandonment callback exactly once. Cache adapters provide their wake-up mechanism
/// in that callback rather than reimplementing this easy-to-get-wrong drop protocol.
pub struct ClaimGuard<K, F: FnOnce(K)> {
    key: Option<K>,
    on_abandon: Option<F>,
}

impl<K, F: FnOnce(K)> ClaimGuard<K, F> {
    pub fn new(key: K, on_abandon: F) -> Self {
        Self {
            key: Some(key),
            on_abandon: Some(on_abandon),
        }
    }

    pub fn finish(mut self) -> K {
        self.on_abandon.take();
        self.key.take().expect("claim guard finishes exactly once")
    }
}

impl<K, F: FnOnce(K)> Drop for ClaimGuard<K, F> {
    fn drop(&mut self) {
        if let (Some(key), Some(on_abandon)) = (self.key.take(), self.on_abandon.take()) {
            on_abandon(key);
        }
    }
}

/// Native blocking single-flight registry. Values are weak so a completed operation disappears
/// when its final caller releases the lock; simultaneous readers of the same immutable key share
/// one mutex and therefore one underlying decode.
#[derive(Debug)]
pub struct MutexFlightRegistry<K> {
    flights: Mutex<HashMap<K, Weak<Mutex<()>>>>,
}

impl<K> Default for MutexFlightRegistry<K> {
    fn default() -> Self {
        Self {
            flights: Mutex::new(HashMap::new()),
        }
    }
}

impl<K: Clone + Eq + Hash> MutexFlightRegistry<K> {
    pub fn acquire_many(
        &self,
        keys: impl IntoIterator<Item = K>,
    ) -> Result<Vec<Arc<Mutex<()>>>, &'static str> {
        let mut flights = self
            .flights
            .lock()
            .map_err(|_| "single-flight registry lock was poisoned")?;
        flights.retain(|_, flight| flight.strong_count() != 0);
        Ok(keys
            .into_iter()
            .map(|key| {
                if let Some(flight) = flights.get(&key).and_then(Weak::upgrade) {
                    flight
                } else {
                    let flight = Arc::new(Mutex::new(()));
                    flights.insert(key, Arc::downgrade(&flight));
                    flight
                }
            })
            .collect())
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PolicyMetrics {
    pub entries: usize,
    pub weight: usize,
    pub pinned: usize,
    pub in_flight: usize,
    pub evictions: u64,
    pub budget: usize,
}

#[derive(Debug)]
pub struct BoundedCachePolicy<K> {
    weights: HashMap<K, usize>,
    /// LRU order of the *evictable* (resident, unpinned) keys: use stamp -> key, oldest first.
    /// O(log n) per touch/eviction; a linear deque scan (and rescanning pinned entries on every
    /// unpin) made frames with hundreds of keys quadratic. Pinned keys leave the order and
    /// return as most recently used when their last pin is released.
    order: BTreeMap<u64, K>,
    stamps: HashMap<K, u64>,
    next_stamp: u64,
    pins: HashMap<K, u32>,
    in_flight: HashSet<K>,
    total_weight: usize,
    budget: usize,
    evictions: u64,
}

impl<K: Clone + Eq + Hash> BoundedCachePolicy<K> {
    pub fn new(budget: usize) -> Self {
        Self {
            weights: HashMap::new(),
            order: BTreeMap::new(),
            stamps: HashMap::new(),
            next_stamp: 0,
            pins: HashMap::new(),
            in_flight: HashSet::new(),
            total_weight: 0,
            budget,
            evictions: 0,
        }
    }

    pub fn contains(&self, key: &K) -> bool {
        self.weights.contains_key(key)
    }

    pub fn touch(&mut self, key: &K) -> bool {
        if !self.contains(key) {
            return false;
        }
        self.mark_used(key.clone());
        true
    }

    /// Move `key` to the most recently used end (pinned keys are not in the order).
    fn mark_used(&mut self, key: K) {
        if let Some(stamp) = self.stamps.remove(&key) {
            self.order.remove(&stamp);
        }
        if self.pins.contains_key(&key) {
            return;
        }
        let stamp = self.next_stamp;
        self.next_stamp = self.next_stamp.wrapping_add(1);
        self.order.insert(stamp, key.clone());
        self.stamps.insert(key, stamp);
    }

    fn forget_order(&mut self, key: &K) {
        if let Some(stamp) = self.stamps.remove(key) {
            self.order.remove(&stamp);
        }
    }

    /// Claims the one fetch owner for an absent key.
    pub fn claim(&mut self, key: K) -> Option<PolicyClaim<K>> {
        if self.contains(&key) || !self.in_flight.insert(key.clone()) {
            return None;
        }
        Some(PolicyClaim { key })
    }

    /// Releases an unfinished claim. Returns whether this caller owned it.
    pub fn abandon(&mut self, key: &K) -> bool {
        self.in_flight.remove(key)
    }

    pub fn is_in_flight(&self, key: &K) -> bool {
        self.in_flight.contains(key)
    }

    /// Completes a claimed fetch and returns payload keys the adapter must evict.
    pub fn complete(&mut self, claim: PolicyClaim<K>, weight: usize) -> Vec<K> {
        let key = claim.key;
        self.in_flight.remove(&key);
        self.install(key, weight)
    }

    /// Installs deliberately preloaded data without pretending it completed a fetch claim.
    pub fn preload(&mut self, key: K, weight: usize) -> Vec<K> {
        self.install(key, weight)
    }

    fn install(&mut self, key: K, weight: usize) -> Vec<K> {
        if let Some(previous) = self.weights.insert(key.clone(), weight) {
            self.total_weight = self.total_weight.saturating_sub(previous);
        }
        self.total_weight = self.total_weight.saturating_add(weight);
        self.mark_used(key);
        self.evict_to_budget()
    }

    pub fn pin(&mut self, key: K) {
        self.forget_order(&key);
        *self.pins.entry(key).or_default() += 1;
    }

    pub fn is_pinned(&self, key: &K) -> bool {
        self.pins.contains_key(key)
    }

    pub fn unpin(&mut self, key: &K) -> Vec<K> {
        if let Some(count) = self.pins.get_mut(key) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.pins.remove(key);
                if self.weights.contains_key(key) {
                    self.mark_used(key.clone());
                }
            }
        }
        self.evict_to_budget()
    }

    /// Change the admission ceiling and return every now-evicted key. Growing is allocation-free;
    /// shrinking uses the same LRU and pin rules as ordinary admission, so a caller cannot create
    /// a second, subtly different memory-pressure path.
    pub fn set_budget(&mut self, budget: usize) -> Vec<K> {
        self.budget = budget;
        self.evict_to_budget()
    }

    pub fn budget(&self) -> usize {
        self.budget
    }

    fn evict_to_budget(&mut self) -> Vec<K> {
        let mut evicted = Vec::new();
        // The budget is a hard admission bound, not a target which may be exceeded by the
        // newest/only entry.  Pins are the sole exception: callers explicitly keep a presented
        // resource alive until its guard is dropped.  In particular, an unpinned value larger
        // than the whole cache evicts itself and never becomes resident in the adapter.
        // Oldest evictable first; pinned entries are not in the order.
        while self.total_weight > self.budget {
            let Some((stamp, oldest)) = self.order.iter().next().map(|(stamp, key)| (*stamp, key.clone())) else {
                break;
            };
            self.order.remove(&stamp);
            self.stamps.remove(&oldest);
            if let Some(weight) = self.weights.remove(&oldest) {
                self.total_weight = self.total_weight.saturating_sub(weight);
                self.evictions = self.evictions.saturating_add(1);
                evicted.push(oldest);
            }
        }
        evicted
    }

    pub fn metrics(&self) -> PolicyMetrics {
        PolicyMetrics {
            entries: self.weights.len(),
            weight: self.total_weight,
            pinned: self.pins.len(),
            in_flight: self.in_flight.len(),
            evictions: self.evictions,
            budget: self.budget,
        }
    }

    pub fn remove(&mut self, key: &K) -> bool {
        let Some(weight) = self.weights.remove(key) else {
            return false;
        };
        self.total_weight = self.total_weight.saturating_sub(weight);
        self.forget_order(key);
        self.pins.remove(key);
        self.in_flight.remove(key);
        true
    }

    pub fn clear(&mut self) {
        self.weights.clear();
        self.order.clear();
        self.stamps.clear();
        self.pins.clear();
        self.in_flight.clear();
        self.total_weight = 0;
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&K) -> bool) -> Vec<K> {
        let removed = self
            .weights
            .keys()
            .filter(|key| !keep(key))
            .cloned()
            .collect::<Vec<_>>();
        for key in &removed {
            self.remove(key);
        }
        removed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claims_pins_and_lru_share_one_policy() {
        let mut policy = BoundedCachePolicy::new(5);
        let claim = policy.claim("a").expect("first caller owns the claim");
        assert!(policy.claim("a").is_none());
        assert!(policy.complete(claim, 3).is_empty());
        policy.pin("a");
        assert_eq!(policy.preload("b", 3), vec!["b"]);
        assert!(policy.unpin(&"a").is_empty());
        assert_eq!(policy.preload("c", 4), vec!["a"]);
    }

    #[test]
    fn an_oversized_unpinned_entry_is_not_admitted() {
        let mut policy = BoundedCachePolicy::new(4);
        assert_eq!(policy.preload("too-large", 5), vec!["too-large"]);
        assert!(!policy.contains(&"too-large"));
        assert_eq!(policy.metrics().weight, 0);
    }

    #[test]
    fn an_explicit_pin_is_the_only_budget_exception() {
        let mut policy = BoundedCachePolicy::new(4);
        policy.pin("visible");
        assert!(policy.preload("visible", 5).is_empty());
        assert_eq!(policy.metrics().weight, 5);
        assert_eq!(policy.unpin(&"visible"), vec!["visible"]);
        assert_eq!(policy.metrics().weight, 0);
    }

    #[test]
    fn resizing_uses_the_same_lru_and_pin_contract() {
        let mut policy = BoundedCachePolicy::new(12);
        policy.preload("old", 4);
        policy.preload("visible", 4);
        policy.pin("visible");
        policy.preload("new", 4);
        assert_eq!(policy.set_budget(6), vec!["old", "new"]);
        assert!(policy.contains(&"visible"));
        assert_eq!(policy.metrics().weight, 4);
        assert_eq!(policy.budget(), 6);
    }

    #[test]
    fn claim_guard_abandons_but_completed_claim_does_not() {
        let abandoned = std::cell::Cell::new(0);
        drop(ClaimGuard::new("a", |_| abandoned.set(1)));
        assert_eq!(abandoned.get(), 1);
        let key = ClaimGuard::new("b", |_| abandoned.set(2)).finish();
        assert_eq!(key, "b");
        assert_eq!(abandoned.get(), 1);
    }

    #[test]
    fn mutex_flights_share_live_keys() {
        let registry = MutexFlightRegistry::default();
        let first = registry.acquire_many(["a"]).unwrap().pop().unwrap();
        let second = registry.acquire_many(["a"]).unwrap().pop().unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        drop(first);
        drop(second);
        let third = registry.acquire_many(["a"]).unwrap().pop().unwrap();
        assert_eq!(Arc::strong_count(&third), 1);
    }
}
