use crate::cdn::cache::{Cache, CacheData, CacheEntry, CacheStatistics};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub struct LRUCache {
    capacity: usize,
    default_ttl: Duration,
    data: Arc<Mutex<CacheData>>,
    stats: Arc<Mutex<CacheStatistics>>,
    logger: Option<Arc<crate::logger::Logger>>,
}

impl LRUCache {
    pub fn new(capacity: usize, default_ttl_seconds: i32) -> Self {
        Self::new_with_logger(capacity, default_ttl_seconds, None)
    }

    pub fn new_with_logger(
        capacity: usize,
        default_ttl_seconds: i32,
        logger: Option<Arc<crate::logger::Logger>>,
    ) -> Self {
        Self {
            capacity,
            default_ttl: Duration::from_secs(default_ttl_seconds as u64),
            data: Arc::new(Mutex::new(CacheData {
                entries: Vec::with_capacity(capacity),
                key_to_index: HashMap::new(),
                access_counter: 0,
            })),
            stats: Arc::new(Mutex::new(CacheStatistics::default())),
            logger,
        }
    }

    fn find_lru_index(data: &CacheData) -> Option<usize> {
        if data.entries.is_empty() {
            return None;
        }

        let mut lru_index = 0;
        let mut min_access_time = data.entries[0].access_time;

        for (i, entry) in data.entries.iter().enumerate().skip(1) {
            if entry.access_time < min_access_time {
                min_access_time = entry.access_time;
                lru_index = i;
            }
        }

        Some(lru_index)
    }

    fn touch(data: &mut CacheData, index: usize) {
        data.access_counter += 1;
        data.entries[index].access_time = data.access_counter;
    }

    fn evict_lru(
        data: &mut CacheData,
        stats: &Arc<Mutex<CacheStatistics>>,
    ) -> Option<(String, Vec<u8>)> {
        if data.entries.is_empty() {
            return None;
        }

        let lru_index = Self::find_lru_index(data)?;

        let evicted_key = data.entries[lru_index].key.clone();
        let evicted_value = std::mem::take(&mut data.entries[lru_index].value);
        data.key_to_index.remove(&evicted_key);

        let last_idx = data.entries.len() - 1;
        if lru_index != last_idx {
            data.entries.swap(lru_index, last_idx);
            let swapped_key = data.entries[lru_index].key.clone();
            data.key_to_index.insert(swapped_key, lru_index);
        }
        data.entries.pop();

        {
            let mut stats = stats.lock().unwrap();
            stats.evictions += 1;
        }
        Some((evicted_key, evicted_value))
    }

    fn remove_locked(data: &mut CacheData, key: &str) -> Option<(String, Vec<u8>)> {
        let index = data.key_to_index.remove(key)?;
        let removed_key = data.entries[index].key.clone();
        let removed_value = std::mem::take(&mut data.entries[index].value);

        let last_idx = data.entries.len() - 1;
        if index != last_idx {
            data.entries.swap(index, last_idx);
            let swapped_key = data.entries[index].key.clone();
            data.key_to_index.insert(swapped_key, index);
        }
        data.entries.pop();
        Some((removed_key, removed_value))
    }
}

impl LRUCache {
    pub fn get(&self, key: &str) -> Option<Vec<u8>> {
        let mut data = self.data.lock().unwrap();

        {
            let mut stats = self.stats.lock().unwrap();
            stats.total_requests += 1;
        }

        let index = match data.key_to_index.get(key) {
            Some(&idx) => idx,
            None => {
                let mut stats = self.stats.lock().unwrap();
                stats.misses += 1;
                if let Some(ref logger) = self.logger {
                    logger.log(&format!("[CACHE] LRU MISS: key='{}'", key));
                }
                return None;
            }
        };

        let now = Instant::now();

        // Check if expired
        if data.entries[index].expiry < now {
            // Remove expired entry
            {
                let mut stats = self.stats.lock().unwrap();
                stats.expired_entries += 1;
                stats.misses += 1;
            }

            if let Some(ref logger) = self.logger {
                logger.log(&format!("[CACHE] LRU EXPIRED: key='{}'", key));
            }

            // Remove from map first
            data.key_to_index.remove(key);

            // Swap with last entry and remove
            let last_idx = data.entries.len() - 1;
            if index != last_idx {
                data.entries.swap(index, last_idx);
                let swapped_key = data.entries[index].key.clone();
                data.key_to_index.insert(swapped_key, index);
            }
            data.entries.pop();
            return None;
        }

        let value = data.entries[index].value.clone();
        Self::touch(&mut data, index);

        {
            let mut stats = self.stats.lock().unwrap();
            stats.hits += 1;
        }

        if let Some(ref logger) = self.logger {
            logger.log(&format!("[CACHE] LRU HIT: key='{}'", key));
        }

        Some(value)
    }

    pub fn put(&self, key: &str, value: &[u8]) -> Vec<(String, Vec<u8>)> {
        let mut data = self.data.lock().unwrap();
        let now = Instant::now();
        let mut evicted: Vec<(String, Vec<u8>)> = Vec::new();

        if let Some(&index) = data.key_to_index.get(key) {
            // Update existing entry - no eviction.
            data.entries[index].value = value.to_vec();
            data.entries[index].expiry = now + self.default_ttl;
            Self::touch(&mut data, index);
        } else {
            if data.entries.len() >= self.capacity {
                if let Some((evicted_key, evicted_value)) = Self::evict_lru(&mut data, &self.stats)
                {
                    if let Some(ref logger) = self.logger {
                        logger.log(&format!(
                            "[CACHE] LRU EVICTED: key='{}' (capacity: {})",
                            evicted_key, self.capacity
                        ));
                    }
                    evicted.push((evicted_key, evicted_value));
                }
            }

            let entry = CacheEntry {
                key: key.to_string(),
                value: value.to_vec(),
                expiry: now + self.default_ttl,
                access_time: 0,
                access_count: 0,
                cached_at: 0,
                indexed_at: 0,
                report_count_at_insert: 0,
                raw_sum_at_insert: 0,
            };

            let index = data.entries.len();
            data.entries.push(entry);
            data.key_to_index.insert(key.to_string(), index);
            Self::touch(&mut data, index);

            if let Some(ref logger) = self.logger {
                logger.log(&format!(
                    "[CACHE] LRU STORED: key='{}' (size: {} bytes, entries: {}/{})",
                    key,
                    value.len(),
                    data.entries.len(),
                    self.capacity
                ));
            }
        }
        evicted
    }

    pub fn remove(&self, key: &str) -> Option<(String, Vec<u8>)> {
        let mut data = self.data.lock().unwrap();
        let removed = Self::remove_locked(&mut data, key);
        if let (Some(ref logger), Some((removed_key, _))) = (&self.logger, &removed) {
            logger.log(&format!("[CACHE] LRU REMOVED: key='{}'", removed_key));
        }
        removed
    }

    pub fn get_stats(&self) -> CacheStatistics {
        self.stats.lock().unwrap().clone()
    }

    pub fn reset_stats(&self) {
        *self.stats.lock().unwrap() = CacheStatistics::default();
    }

    pub fn snapshot_entries(&self) -> Vec<(String, Vec<u8>)> {
        let now = Instant::now();
        let data = self.data.lock().unwrap();
        data.entries
            .iter()
            .filter(|entry| entry.expiry >= now)
            .map(|entry| (entry.key.clone(), entry.value.clone()))
            .collect()
    }
}

impl Cache for LRUCache {
    fn get(&self, key: &str) -> Option<Vec<u8>> {
        LRUCache::get(self, key)
    }

    fn put(&self, key: &str, value: &[u8]) -> Vec<(String, Vec<u8>)> {
        LRUCache::put(self, key, value)
    }

    fn remove(&self, key: &str) -> Option<(String, Vec<u8>)> {
        LRUCache::remove(self, key)
    }

    fn get_stats(&self) -> CacheStatistics {
        LRUCache::get_stats(self)
    }

    fn reset_stats(&self) {
        LRUCache::reset_stats(self)
    }

    fn snapshot_entries(&self) -> Vec<(String, Vec<u8>)> {
        LRUCache::snapshot_entries(self)
    }
}
