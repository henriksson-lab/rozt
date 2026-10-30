//! Shared bounded-resource cache coordination for browser renderers.
//!
//! Payload formats remain separate; this type owns the lifecycle they previously reimplemented:
//! exact keys, LRU ordering, byte budgets, in-flight fetch claims, and presentation pins.

use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::Hash;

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
    bytes: usize,
    budget: usize,
    size_of: fn(&V) -> usize,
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

    pub fn release_fetch(&mut self, key: &K) {
        self.in_flight.remove(key);
    }

    pub fn is_in_flight(&self, key: &K) -> bool {
        self.in_flight.contains(key)
    }

    pub fn insert(&mut self, key: K, value: V) {
        self.in_flight.remove(&key);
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
}
