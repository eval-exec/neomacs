//! Fixed-capacity O(1) LRU cache with single-entry oldest eviction.

use rustc_hash::FxHashMap as HashMap;

#[derive(Debug)]
struct LruSlot<K, V> {
    key: K,
    value: V,
    prev: Option<usize>,
    next: Option<usize>,
}

/// Fixed-capacity O(1) LRU cache with single-entry oldest eviction.
///
/// Avoids clear-all thrashing when a working set hovers near the capacity
/// bound while keeping worst-case memory strictly capped.
#[derive(Debug)]
pub(crate) struct BoundedLruCache<K, V> {
    capacity: usize,
    index: HashMap<K, usize>,
    slots: Vec<LruSlot<K, V>>,
    head: Option<usize>,
    tail: Option<usize>,
}

impl<K: Eq + std::hash::Hash + Clone, V> BoundedLruCache<K, V> {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            capacity,
            index: HashMap::default(),
            slots: Vec::new(),
            head: None,
            tail: None,
        }
    }

    pub(crate) fn clear(&mut self) {
        self.index.clear();
        self.slots.clear();
        self.head = None;
        self.tail = None;
    }

    pub(crate) fn get(&mut self, key: &K) -> Option<&V> {
        let &slot_idx = self.index.get(key)?;
        self.move_to_front(slot_idx);
        Some(&self.slots[slot_idx].value)
    }

    pub(crate) fn insert(&mut self, key: K, value: V) {
        if self.capacity == 0 {
            return;
        }
        if let Some(&slot_idx) = self.index.get(&key) {
            self.slots[slot_idx].value = value;
            self.move_to_front(slot_idx);
            return;
        }
        if self.slots.len() < self.capacity {
            let slot_idx = self.slots.len();
            self.slots.push(LruSlot {
                key: key.clone(),
                value,
                prev: None,
                next: None,
            });
            self.index.insert(key, slot_idx);
            self.link_front(slot_idx);
            return;
        }
        // Evict the single least-recently-used slot (`tail`) and reuse it in place.
        let evict_idx = self.tail.expect("non-empty LRU has a tail");
        self.unlink(evict_idx);
        let old_key = std::mem::replace(&mut self.slots[evict_idx].key, key.clone());
        self.index.remove(&old_key);
        self.slots[evict_idx].value = value;
        self.index.insert(key, evict_idx);
        self.link_front(evict_idx);
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.index.len()
    }

    fn move_to_front(&mut self, slot_idx: usize) {
        if self.head == Some(slot_idx) {
            return;
        }
        self.unlink(slot_idx);
        self.link_front(slot_idx);
    }

    fn unlink(&mut self, slot_idx: usize) {
        let prev = self.slots[slot_idx].prev.take();
        let next = self.slots[slot_idx].next.take();
        match prev {
            Some(p) => self.slots[p].next = next,
            None => self.head = next,
        }
        match next {
            Some(n) => self.slots[n].prev = prev,
            None => self.tail = prev,
        }
    }

    fn link_front(&mut self, slot_idx: usize) {
        let old_head = self.head;
        self.slots[slot_idx].prev = None;
        self.slots[slot_idx].next = old_head;
        match old_head {
            Some(h) => self.slots[h].prev = Some(slot_idx),
            None => self.tail = Some(slot_idx),
        }
        self.head = Some(slot_idx);
    }
}

#[cfg(test)]
#[path = "lru_cache/tests/lru_cache_test.rs"]
mod tests;
