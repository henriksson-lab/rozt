use std::{collections::HashMap, hash::Hash};

/// Small exact LRU used for caches whose values may retain complete object tables or 3D masks.
/// Values are generally `Arc`s: eviction only removes the cache's ownership, while requests that
/// already cloned a value remain valid. The cache owner selects the capacity explicitly.
pub(super) struct BoundedLru<K, V> {
    entries: HashMap<K, V>,
    policy: newvolim_cache::BoundedCachePolicy<K>,
}

impl<K: Clone + Eq + Hash, V> BoundedLru<K, V> {
    pub(super) fn new(capacity: usize) -> Self {
        assert!(capacity > 0);
        Self {
            entries: HashMap::new(),
            policy: newvolim_cache::BoundedCachePolicy::new(capacity),
        }
    }

    pub(super) fn get_cloned(&mut self, key: &K) -> Option<V>
    where
        V: Clone,
    {
        let value = self.entries.get(key).cloned()?;
        self.policy.touch(key);
        Some(value)
    }

    pub(super) fn insert(&mut self, key: K, value: V) {
        let evicted = self.policy.preload(key.clone(), 1);
        self.entries.insert(key, value);
        for key in evicted {
            self.entries.remove(&key);
        }
    }

    pub(super) fn remove(&mut self, key: &K) {
        self.entries.remove(key);
        self.policy.remove(key);
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.policy.clear();
    }

    pub(super) fn retain(&mut self, mut keep: impl FnMut(&K) -> bool) {
        let removed = self.policy.retain(|key| keep(key));
        for key in removed {
            self.entries.remove(&key);
        }
    }
}
