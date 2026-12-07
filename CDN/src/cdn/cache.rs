use std::collections::HashMap;
use std::time::Instant;

#[derive(Clone, Debug)]
pub struct CacheEntry {
    pub key: String,
    pub value: Vec<u8>,
    pub expiry: Instant,
    pub access_time: u64,  // For LRU ordering (lower = older, higher = newer)
    pub access_count: u64, // For LFU ordering (frequency counter)
    pub cached_at: u64,
    pub indexed_at: u64,
    pub report_count_at_insert: u64,
    pub raw_sum_at_insert: u64,
}

impl Default for CacheEntry {
    fn default() -> Self {
        Self {
            key: String::new(),
            value: Vec::new(),
            expiry: Instant::now(),
            access_time: 0,
            access_count: 0,
            cached_at: 0,
            indexed_at: 0,
            report_count_at_insert: 0,
            raw_sum_at_insert: 0,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct CacheStatistics {
    pub hits: usize,
    pub misses: usize,
    pub evictions: usize,
    pub expired_entries: usize,
    pub total_requests: usize,
}

impl CacheStatistics {
    pub fn hit_rate(&self) -> f64 {
        if self.total_requests == 0 {
            return 0.0;
        }
        (self.hits as f64 / self.total_requests as f64) * 100.0
    }
}

// Trait for cache implementations
pub trait Cache: Send + Sync {
    fn get(&self, key: &str) -> Option<Vec<u8>>;
    /// Insert `value` at `key`. Returns any items that had to be evicted to
    /// make room, as `(key, bytes)` pairs. Evictions come from the cache's
    /// own replacement policy (LRU / LFU / DPLFU). An empty return means
    /// nothing was displaced (either an update-in-place or the cache still
    /// had free capacity).
    fn put(&self, key: &str, value: &[u8]) -> Vec<(String, Vec<u8>)>;
    /// Insert a batch as one cache-update window. Implementations that keep
    /// report aggregates can defer aggregate cleanup until the caller resets
    /// the window after the full batch has been applied.
    fn put_batch(&self, items: &[(String, Vec<u8>)]) -> Vec<(String, Vec<u8>)> {
        let mut evicted = Vec::new();
        for (key, value) in items {
            evicted.extend(self.put(key, value));
        }
        evicted
    }
    /// Remove `key` from the cache, returning the resident bytes if present.
    fn remove(&self, key: &str) -> Option<(String, Vec<u8>)>;
    /// Remove a batch of keys as one cache-update window.
    fn remove_batch(&self, keys: &[String]) -> Vec<(String, Vec<u8>)> {
        keys.iter().filter_map(|key| self.remove(key)).collect()
    }
    fn get_stats(&self) -> CacheStatistics;
    fn reset_stats(&self);
    fn snapshot_entries(&self) -> Vec<(String, Vec<u8>)>;
}

// Internal cache data that needs to be protected by mutex
pub struct CacheData {
    pub entries: Vec<CacheEntry>,
    pub key_to_index: HashMap<String, usize>,
    pub access_counter: u64,
}
