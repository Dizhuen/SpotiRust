//! O(1) hard-bounded LRU cache enforcing both `max_entries` and `max_bytes`
//! so cover-art and metadata RAM never exceeds budget on LG webOS 3.5.
//!
//! Backed by an intrusive index-based doubly-linked list (`Vec` slab + free list)
//! paired with a `HashMap<K, usize>` index:
//! - `get`, `get_mut`, `insert`, `remove`, and eviction are all strictly O(1)
//! - Zero heap allocations and zero key clones on `get` / `get_mut` / `remove`
//! - Zero slab growth in steady state (evicted/removed slots are recycled via `free`)

use std::collections::HashMap;
use std::hash::Hash;

const NONE: usize = usize::MAX;

struct Node<K, V> {
    key: K,
    value: V,
    size_bytes: usize,
    prev: usize,
    next: usize,
}

pub struct LruCache<K, V> {
    max_entries: usize,
    max_bytes: usize,
    current_bytes: usize,
    index: HashMap<K, usize>,
    nodes: Vec<Option<Node<K, V>>>,
    free: Vec<usize>,
    /// Least recently used (oldest) node index, or `NONE` if empty.
    head: usize,
    /// Most recently used (newest) node index, or `NONE` if empty.
    tail: usize,
}

impl<K: Eq + Hash + Clone, V> LruCache<K, V> {
    pub fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            max_entries: max_entries.max(1),
            max_bytes,
            current_bytes: 0,
            index: HashMap::new(),
            nodes: Vec::new(),
            free: Vec::new(),
            head: NONE,
            tail: NONE,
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
        self.index.len()
    }

    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    pub fn contains_key(&self, key: &K) -> bool {
        self.index.contains_key(key)
    }

    pub fn peek(&self, key: &K) -> Option<&V> {
        let &idx = self.index.get(key)?;
        self.nodes[idx].as_ref().map(|n| &n.value)
    }

    #[inline]
    fn unlink(&mut self, idx: usize) {
        let (prev, next) = {
            let n = self.nodes[idx].as_mut().expect("valid slab index");
            let p = n.prev;
            let nx = n.next;
            n.prev = NONE;
            n.next = NONE;
            (p, nx)
        };
        if prev != NONE {
            self.nodes[prev].as_mut().expect("valid prev").next = next;
        } else {
            self.head = next;
        }
        if next != NONE {
            self.nodes[next].as_mut().expect("valid next").prev = prev;
        } else {
            self.tail = prev;
        }
    }

    #[inline]
    fn push_back(&mut self, idx: usize) {
        let old_tail = self.tail;
        {
            let n = self.nodes[idx].as_mut().expect("valid slab index");
            n.prev = old_tail;
            n.next = NONE;
        }
        if old_tail != NONE {
            self.nodes[old_tail].as_mut().expect("valid tail").next = idx;
        } else {
            self.head = idx;
        }
        self.tail = idx;
    }

    #[inline]
    fn move_to_back(&mut self, idx: usize) {
        if self.tail == idx {
            return;
        }
        self.unlink(idx);
        self.push_back(idx);
    }

    #[inline]
    fn pop_lru(&mut self) -> Option<V> {
        let idx = self.head;
        if idx == NONE {
            return None;
        }
        self.unlink(idx);
        let node = self.nodes[idx].take().expect("valid head node");
        self.index.remove(&node.key);
        self.current_bytes = self.current_bytes.saturating_sub(node.size_bytes);
        self.free.push(idx);
        Some(node.value)
    }

    pub fn get(&mut self, key: &K) -> Option<&V> {
        let idx = *self.index.get(key)?;
        self.move_to_back(idx);
        self.nodes[idx].as_ref().map(|n| &n.value)
    }

    pub fn get_mut(&mut self, key: &K) -> Option<&mut V> {
        let idx = *self.index.get(key)?;
        self.move_to_back(idx);
        self.nodes[idx].as_mut().map(|n| &mut n.value)
    }

    pub fn remove(&mut self, key: &K) -> Option<V> {
        let idx = self.index.remove(key)?;
        self.unlink(idx);
        let node = self.nodes[idx].take().expect("valid slab node");
        self.current_bytes = self.current_bytes.saturating_sub(node.size_bytes);
        self.free.push(idx);
        Some(node.value)
    }

    /// Updates `max_bytes` at runtime (e.g., on webOS low-memory pressure),
    /// immediately evicting LRU entries until `current_bytes <= max_bytes`.
    pub fn set_max_bytes(&mut self, max_bytes: usize) -> Vec<V> {
        self.max_bytes = max_bytes;
        let mut evicted = Vec::new();
        while self.current_bytes > self.max_bytes || (self.max_bytes == 0 && self.head != NONE) {
            match self.pop_lru() {
                Some(val) => evicted.push(val),
                None => break,
            }
        }
        evicted
    }

    /// Inserts `(key, value)` with accounted `size_bytes`, returning any evicted values.
    /// If `size_bytes > max_bytes`, the item is not stored (and returned in the evicted list)
    /// so `current_bytes <= max_bytes` and `len() <= max_entries` always hold.
    pub fn insert(&mut self, key: K, value: V, size_bytes: usize) -> Vec<V> {
        let mut evicted = Vec::new();
        if self.max_bytes == 0 || size_bytes > self.max_bytes {
            if let Some(old_val) = self.remove(&key) {
                evicted.push(old_val);
            }
            evicted.push(value);
            return evicted;
        }
        // Fast path: update existing key in place (0 HashMap mutations, 0 key.clone(), 0 free-list churn).
        if let Some(&idx) = self.index.get(&key) {
            if let Some(node) = self.nodes[idx].as_mut() {
                let old_size = node.size_bytes;
                let old_val = std::mem::replace(&mut node.value, value);
                node.size_bytes = size_bytes;
                self.current_bytes = self
                    .current_bytes
                    .saturating_sub(old_size)
                    .saturating_add(size_bytes);
                evicted.push(old_val);
            }
            self.move_to_back(idx);
            while self.index.len() > self.max_entries || self.current_bytes > self.max_bytes {
                match self.pop_lru() {
                    Some(val) => evicted.push(val),
                    None => break,
                }
            }
            return evicted;
        }
        while self.index.len() >= self.max_entries
            || self.current_bytes.saturating_add(size_bytes) > self.max_bytes
        {
            match self.pop_lru() {
                Some(val) => evicted.push(val),
                None => break,
            }
        }
        self.current_bytes = self.current_bytes.saturating_add(size_bytes);
        let node = Node {
            key: key.clone(),
            value,
            size_bytes,
            prev: NONE,
            next: NONE,
        };
        let idx = if let Some(slot) = self.free.pop() {
            self.nodes[slot] = Some(node);
            slot
        } else {
            let slot = self.nodes.len();
            self.nodes.push(Some(node));
            slot
        };
        self.push_back(idx);
        self.index.insert(key, idx);
        evicted
    }

    pub fn clear(&mut self) {
        self.current_bytes = 0;
        self.head = NONE;
        self.tail = NONE;
        self.index.clear();
        self.index.shrink_to_fit();
        self.nodes.clear();
        self.nodes.shrink_to_fit();
        self.free.clear();
        self.free.shrink_to_fit();
    }

    pub fn drain_all(&mut self) -> Vec<V> {
        self.current_bytes = 0;
        self.head = NONE;
        self.tail = NONE;
        self.index.clear();
        self.free.clear();
        self.nodes
            .drain(..)
            .filter_map(|opt| opt.map(|n| n.value))
            .collect()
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

    #[test]
    fn test_lru_slab_reuse_remove_and_drain() {
        let mut cache = LruCache::new(4, 400);
        for i in 0..100u32 {
            cache.insert(i, i * 10, 100);
        }
        assert_eq!(cache.len(), 4);
        assert_eq!(cache.current_bytes(), 400);
        // Slab should never grow past max_entries (+1 transient slot)
        assert!(cache.nodes.len() <= 5);

        // Touch 96 via get_mut so 97 becomes LRU
        *cache.get_mut(&96).unwrap() = 9600;
        let evicted = cache.insert(100, 1000, 100);
        assert_eq!(evicted, vec![970]);
        assert_eq!(cache.remove(&96), Some(9600));
        assert_eq!(cache.len(), 3);
        assert_eq!(cache.current_bytes(), 300);

        let drained = cache.drain_all();
        assert_eq!(drained.len(), 3);
        assert!(cache.is_empty());
        assert_eq!(cache.current_bytes(), 0);
    }

    #[test]
    fn test_lru_set_max_bytes_zero_flushes_all() {
        let mut cache = LruCache::new(10, 1024);
        cache.insert("tiny", 1u32, 1);
        cache.insert("zero", 2u32, 0);
        cache.insert("big", 3u32, 512);
        assert_eq!(cache.len(), 3);

        let evicted = cache.set_max_bytes(0);
        assert_eq!(evicted, vec![1, 2, 3]);
        assert!(cache.is_empty());
        assert_eq!(cache.current_bytes(), 0);
        assert_eq!(cache.max_bytes(), 0);

        // Subsequent inserts while budget is 0 are rejected cleanly
        let rejected = cache.insert("new", 4u32, 1);
        assert_eq!(rejected, vec![4]);
        assert!(cache.is_empty());
    }
}
