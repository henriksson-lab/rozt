//! Shared bounded-resource cache coordination for browser renderers.
//!
//! Payload formats remain separate; this type owns the lifecycle they previously reimplemented:
//! exact keys, LRU ordering, byte budgets, in-flight fetch claims, and presentation pins.

use futures::channel::oneshot;
use std::hash::Hash;
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet, VecDeque},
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
    order: VecDeque<K>,
    pins: HashMap<K, u32>,
    in_flight: HashSet<K>,
    waiters: HashMap<K, Vec<oneshot::Sender<bool>>>,
    bytes: usize,
    budget: usize,
    size_of: fn(&V) -> usize,
}

/// Ownership of one shared fetch. Dropping an unfinished request releases the claim, including
/// when a component is disposed while its async task is awaiting the network.
pub struct FetchClaim<K, V>
where
    K: Clone + Eq + Hash,
{
    cache: Weak<RefCell<ResourceCache<K, V>>>,
    key: Option<K>,
}

impl<K, V> Drop for FetchClaim<K, V>
where
    K: Clone + Eq + Hash,
{
    fn drop(&mut self) {
        let (Some(cache), Some(key)) = (self.cache.upgrade(), self.key.take()) else {
            return;
        };
        cache.borrow_mut().release_fetch(&key);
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
            order: VecDeque::new(),
            pins: HashMap::new(),
            in_flight: HashSet::new(),
            waiters: HashMap::new(),
            bytes: 0,
            budget,
            size_of,
        }
    }

    fn touch(&mut self, key: &K) {
        self.order.retain(|candidate| candidate != key);
        self.order.push_back(key.clone());
    }

    pub fn get_cloned(&mut self, key: &K) -> Option<V>
    where
        V: Clone,
    {
        let value = self.entries.get(key).cloned()?;
        self.touch(key);
        Some(value)
    }

    pub fn contains(&self, key: &K) -> bool {
        self.entries.contains_key(key)
    }

    /// Atomically claim responsibility for fetching an absent key.
    pub fn claim_fetch(&mut self, key: K) -> bool {
        !self.entries.contains_key(&key) && self.in_flight.insert(key)
    }

    pub fn claim_shared(cache: &Rc<RefCell<Self>>, key: K) -> Option<FetchClaim<K, V>> {
        cache
            .borrow_mut()
            .claim_fetch(key.clone())
            .then(|| FetchClaim {
                cache: Rc::downgrade(cache),
                key: Some(key),
            })
    }

    pub fn release_fetch(&mut self, key: &K) {
        self.in_flight.remove(key);
        self.notify_waiters(key, false);
    }

    pub fn is_in_flight(&self, key: &K) -> bool {
        self.in_flight.contains(key)
    }

    pub fn insert(&mut self, key: K, value: V) {
        self.in_flight.remove(&key);
        self.notify_waiters(&key, true);
        if let Some(previous) = self.entries.remove(&key) {
            self.bytes = self.bytes.saturating_sub((self.size_of)(&previous));
        }
        self.order.retain(|candidate| candidate != &key);
        self.bytes = self.bytes.saturating_add((self.size_of)(&value));
        self.entries.insert(key.clone(), value);
        self.order.push_back(key);
        self.evict_to_budget();
    }

    pub fn pin(&mut self, key: K) {
        *self.pins.entry(key).or_default() += 1;
    }

    pub fn pin_shared(cache: &Rc<RefCell<Self>>, key: K) -> PinGuard<K, V> {
        cache.borrow_mut().pin(key.clone());
        PinGuard {
            cache: Rc::downgrade(cache),
            key: Some(key),
        }
    }

    pub fn unpin(&mut self, key: &K) {
        let Some(count) = self.pins.get_mut(key) else {
            return;
        };
        *count = count.saturating_sub(1);
        if *count == 0 {
            self.pins.remove(key);
        }
        self.evict_to_budget();
    }

    fn evict_to_budget(&mut self) {
        let mut skipped = 0;
        while self.bytes > self.budget && !self.order.is_empty() {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if self.pins.contains_key(&oldest) {
                self.order.push_back(oldest);
                skipped += 1;
                if skipped >= self.order.len() {
                    break;
                }
                continue;
            }
            skipped = 0;
            if let Some(value) = self.entries.remove(&oldest) {
                self.bytes = self.bytes.saturating_sub((self.size_of)(&value));
            }
        }
    }

    pub fn metrics(&self) -> ResourceCacheMetrics {
        ResourceCacheMetrics {
            entries: self.entries.len(),
            bytes: self.bytes,
            in_flight: self.in_flight.len(),
            pinned: self.pins.len(),
        }
    }

    fn notify_waiters(&mut self, key: &K, inserted: bool) {
        if let Some(waiters) = self.waiters.remove(key) {
            for waiter in waiters {
                let _ = waiter.send(inserted);
            }
        }
    }

    /// Wait without polling for the owner of an immutable fetch to either insert or abandon it.
    /// `true` means the value was inserted; `false` means the owner was dropped or the cache was
    /// disposed and the caller may retry or stop.
    pub async fn wait_shared(cache: &Rc<RefCell<Self>>, key: K) -> bool {
        let receiver = { cache.borrow_mut().subscribe_fetch(key.clone()) };
        let Some(receiver) = receiver else {
            return cache.borrow().entries.contains_key(&key);
        };
        receiver.await.unwrap_or(false)
    }

    /// Subscribe while holding an outer cache wrapper's borrow. `None` means there is no owner to
    /// wait for (the value is already present or the fetch was abandoned).
    pub fn subscribe_fetch(&mut self, key: K) -> Option<oneshot::Receiver<bool>> {
        if self.entries.contains_key(&key) || !self.in_flight.contains(&key) {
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
        assert!(cache.claim_fetch("a"));
        assert!(!cache.claim_fetch("a"));
        cache.insert("a", vec![1, 2, 3]);
        cache.pin("a");
        cache.insert("b", vec![4, 5, 6]);
        assert!(cache.contains(&"a"));
        assert!(!cache.contains(&"b"));
        cache.unpin(&"a");
        cache.insert("c", vec![7, 8, 9, 10]);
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

        cache.borrow_mut().insert("a", vec![1]);
        let pin = ResourceCache::pin_shared(&cache, "a");
        cache.borrow_mut().insert("b", vec![2]);
        assert!(cache.borrow().contains(&"a"));
        drop(pin);
        cache.borrow_mut().insert("b", vec![2]);
        assert!(cache.borrow().contains(&"b"));
    }

    #[test]
    fn dropping_a_fetch_notifies_waiters_without_polling() {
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
            cache.borrow_mut().insert("a", vec![1]);
            assert!(waiting.await);
            drop(claim);
        });
    }
}
