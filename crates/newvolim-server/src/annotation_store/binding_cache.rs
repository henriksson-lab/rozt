use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
};

use super::model::AnnotationDisplayItem;

#[derive(Default)]
pub(super) struct AnnotationBindingCache {
    pub(super) entries: HashMap<Vec<u8>, Arc<Vec<AnnotationDisplayItem>>>,
    pub(super) order: VecDeque<Vec<u8>>,
    pub(super) total_items: usize,
}

impl AnnotationBindingCache {
    pub(super) const MAX_ENTRIES: usize = 16;
    pub(super) const MAX_ITEMS: usize = 200_000;

    pub(super) fn get(&mut self, key: &[u8]) -> Option<Arc<Vec<AnnotationDisplayItem>>> {
        let value = self.entries.get(key).cloned()?;
        self.order.retain(|held| held.as_slice() != key);
        self.order.push_back(key.to_vec());
        Some(value)
    }

    pub(super) fn insert(&mut self, key: Vec<u8>, value: Arc<Vec<AnnotationDisplayItem>>) {
        if value.len() > Self::MAX_ITEMS {
            return;
        }
        if let Some(previous) = self.entries.remove(&key) {
            self.total_items = self.total_items.saturating_sub(previous.len());
            self.order.retain(|held| held != &key);
        }
        while self.entries.len() >= Self::MAX_ENTRIES
            || self.total_items.saturating_add(value.len()) > Self::MAX_ITEMS
        {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest) {
                self.total_items = self.total_items.saturating_sub(removed.len());
            }
        }
        self.total_items = self.total_items.saturating_add(value.len());
        self.order.push_back(key.clone());
        self.entries.insert(key, value);
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.total_items = 0;
    }
}
