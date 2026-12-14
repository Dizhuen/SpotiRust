//! Hard-bounded LRU cache enforcing both `max_entries` and `max_bytes`
//! so cover-art and metadata RAM never exceeds budget on LG webOS 3.5.

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;

pub struct LruCache<K, V> {
    max_entries: usize,
    max_bytes: usize,
    current_bytes: usize,
    entries: HashMap<K, (V, usize)>,
    order: VecDeque<K>,
}

impl<K: Eq + Hash + Clone, V> LruCache<K, V> {
    pub fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            max_entries: max_entries.max(1),
            max_bytes: max_bytes.max(1),
            current_bytes: 0,
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    pub fn max_entries(&self) -> usize {
        self.max_entries
    }

    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    pub fn current_bytes(&self) -> usize {
        self.current_bytes
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn contains_key(&self, key: &K) -> bool {
        self.entries.contains_key(key)
    }

    pub fn peek(&self, key: &K) -> Option<&V> {
        self.entries.get(key).map(|(v, _)| v)
    }

    pub fn get(&mut self, key: &K) -> Option<&V> {
        if self.entries.contains_key(key) {
            self.order.retain(|k| k != key);
            self.order.push_back(key.clone());
            self.entries.get(key).map(|(v, _)| v)
        } else {
            None
        }
    }

    pub fn get_mut(&mut self, key: &K) -> Option<&mut V> {
        if self.entries.contains_key(key) {
            self.order.retain(|k| k != key);
            self.order.push_back(key.clone());
            self.entries.get_mut(key).map(|(v, _)| v)
        } else {
            None
        }
    }

    pub fn remove(&mut self, key: &K) -> Option<V> {
        if let Some((val, sz)) = self.entries.remove(key) {
            self.current_bytes = self.current_bytes.saturating_sub(sz);
            self.order.retain(|k| k != key);
            Some(val)
        } else {
            None
        }
    }

    /// Updates `max_bytes` at runtime (e.g., on webOS low-memory pressure),
    /// immediately evicting LRU entries until `current_bytes <= max_bytes`.
    pub fn set_max_bytes(&mut self, max_bytes: usize) -> Vec<V> {
        self.max_bytes = max_bytes.max(1);
        let mut evicted = Vec::new();
        while self.current_bytes > self.max_bytes {
            if let Some(oldest) = self.order.pop_front() {
                if let Some((val, sz)) = self.entries.remove(&oldest) {
                    self.current_bytes = self.current_bytes.saturating_sub(sz);
                    evicted.push(val);
                }
            } else {
                break;
            }
        }
        evicted
    }

    /// Inserts `(key, value)` with accounted `size_bytes`, returning any evicted values.
    /// If `size_bytes > max_bytes`, the item is not stored (and returned in the evicted list)
    /// so `current_bytes <= max_bytes` and `len() <= max_entries` always hold.
    pub fn insert(&mut self, key: K, value: V, size_bytes: usize) -> Vec<V> {
        let mut evicted = Vec::new();
        if let Some((old_val, old_sz)) = self.entries.remove(&key) {
            self.current_bytes = self.current_bytes.saturating_sub(old_sz);
            self.order.retain(|k| k != &key);
            evicted.push(old_val);
        }
        if size_bytes > self.max_bytes {
            evicted.push(value);
            return evicted;
        }
        while self.entries.len() >= self.max_entries
            || self.current_bytes.saturating_add(size_bytes) > self.max_bytes
        {
            if let Some(oldest) = self.order.pop_front() {
                if let Some((val, sz)) = self.entries.remove(&oldest) {
                    self.current_bytes = self.current_bytes.saturating_sub(sz);
                    evicted.push(val);
                }
            } else {
                break;
            }
        }
        self.current_bytes = self.current_bytes.saturating_add(size_bytes);
        self.order.push_back(key.clone());
        self.entries.insert(key, (value, size_bytes));
        evicted
    }

    pub fn clear(&mut self) {
        self.current_bytes = 0;
        self.order.clear();
        self.order.shrink_to_fit();
        self.entries.clear();
        self.entries.shrink_to_fit();
    }

    pub fn drain_all(&mut self) -> Vec<V> {
        self.current_bytes = 0;
        self.order.clear();
        self.entries.drain().map(|(_, (v, _))| v).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_lru_byte_budget_eviction() {
        let mut cache = LruCache::new(10, 2048);
        cache.insert("a", vec![1u8; 1024], 1024);
        cache.insert("b", vec![2u8; 1024], 1024);
        assert_eq!(cache.current_bytes(), 2048);
        // Touch "a" so "b" is LRU
        assert!(cache.get(&"a").is_some());
        let evicted = cache.insert("c", vec![3u8; 1024], 1024);
        assert_eq!(evicted.len(), 1);
        assert!(cache.peek(&"b").is_none());
        assert!(cache.peek(&"a").is_some());
        assert!(cache.peek(&"c").is_some());
        assert!(cache.current_bytes() <= 2048);
    }

    #[test]
    fn test_lru_set_max_bytes_evicts_immediately() {
        let mut cache = LruCache::new(10, 4096);
        cache.insert("a", 1u32, 1024);
        cache.insert("b", 2u32, 1024);
        cache.insert("c", 3u32, 1024);
        assert_eq!(cache.current_bytes(), 3072);

        let evicted = cache.set_max_bytes(1500);
        assert_eq!(evicted, vec![1, 2]);
        assert_eq!(cache.current_bytes(), 1024);
        assert_eq!(cache.len(), 1);
        assert!(cache.peek(&"c").is_some());

        cache.clear();
        assert!(cache.is_empty());
        assert_eq!(cache.current_bytes(), 0);
    }

    #[test]
    fn test_lru_entry_cap_and_oversized_item() {
        let mut cache = LruCache::new(2, 10_000);
        cache.insert("k1", 1u32, 100);
        cache.insert("k2", 2u32, 100);
        let evicted = cache.insert("k3", 3u32, 100);
        assert_eq!(evicted, vec![1]);
        assert_eq!(cache.len(), 2);
        assert!(cache.peek(&"k1").is_none());

        // Oversized item is rejected cleanly without breaking budget
        let rejected = cache.insert("huge", 99u32, 20_000);
        assert_eq!(rejected, vec![99]);
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.current_bytes(), 200);
    }
}
