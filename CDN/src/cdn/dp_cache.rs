use crate::cdn::cache::{Cache, CacheData, CacheEntry, CacheStatistics};
use crate::cdn::freq_est_wrapper::OUEServer;
use crate::cdn::index_mapper::{HashMapIndexMapper, IndexMapperTrait, StableItemIdMapper};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReportIndexMode {
    Mapper,
    CacheEntry,
}

/// Build the single OUE server the CDN uses for frequency
/// estimation. `rounds` plumbs into `OUE::new_with_rounds` so
/// PirSubset with multiple rounds per query is accounted for
/// correctly. Callers that don't care about rounds should pass 1.
pub fn build_oue_server(
    epsilon: f64,
    domain_size: u64,
    rounds: i32,
    logger: Option<Arc<crate::logger::Logger>>,
) -> OUEServer {
    OUEServer::new_with_logger_and_rounds(epsilon, domain_size, rounds, logger)
}

/// Differentially Private Least Frequently Used (DP-LFU) Cache.
/// Uses OUE frequency estimation (single protocol) to make eviction
/// decisions. For PirSubset with `rounds > 1`, the underlying
/// OUE's (p, q) are re-parameterised; the report-ingestion and
/// debiasing code paths do not need to change because the math
/// lives inside `OUEServer`.
pub struct DPLFUCache {
    capacity: usize,
    default_ttl: Duration,
    data: Arc<Mutex<CacheData>>,
    stats: Arc<Mutex<CacheStatistics>>,
    logger: Option<Arc<crate::logger::Logger>>,
    reset_frequency_estimator: bool,
    // DP-specific components (pub(crate) for tests)
    pub(crate) freq_est_server: Arc<OUEServer>,
    pub(crate) index_mapper: Arc<Mutex<Box<dyn IndexMapperTrait>>>,
    report_index_mode: ReportIndexMode,
}

impl DPLFUCache {
    pub fn new(
        capacity: usize,
        default_ttl_seconds: i32,
        epsilon: f64,
        domain_size: u64,
        mapper_type: &str,
    ) -> Self {
        Self::new_with_logger(
            capacity,
            default_ttl_seconds,
            epsilon,
            domain_size,
            mapper_type,
            1,
            None,
        )
    }

    pub fn new_with_logger(
        capacity: usize,
        default_ttl_seconds: i32,
        epsilon: f64,
        domain_size: u64,
        mapper_type: &str,
        rounds: i32,
        logger: Option<Arc<crate::logger::Logger>>,
    ) -> Self {
        Self::new_with_logger_and_reset_policy(
            capacity,
            default_ttl_seconds,
            epsilon,
            domain_size,
            mapper_type,
            rounds,
            true,
            logger,
        )
    }

    pub fn new_with_logger_and_reset_policy(
        capacity: usize,
        default_ttl_seconds: i32,
        epsilon: f64,
        domain_size: u64,
        mapper_type: &str,
        rounds: i32,
        reset_frequency_estimator: bool,
        logger: Option<Arc<crate::logger::Logger>>,
    ) -> Self {
        let freq_est_server: OUEServer =
            build_oue_server(epsilon, domain_size, rounds, logger.clone());

        // Create index mapper
        let (index_mapper, report_index_mode): (Box<dyn IndexMapperTrait>, ReportIndexMode) =
            match mapper_type {
                "HashMap" => (
                    Box::new(HashMapIndexMapper::new_with_logger(
                        domain_size,
                        capacity as u64,
                        logger.clone(),
                    )),
                    ReportIndexMode::Mapper,
                ),
                "StableItemId" | "Catalog" => (
                    Box::new(StableItemIdMapper::new_with_logger(
                        domain_size,
                        logger.clone(),
                    )),
                    ReportIndexMode::Mapper,
                ),
                "PirSlot" => (
                    Box::new(StableItemIdMapper::new_with_logger(
                        domain_size,
                        logger.clone(),
                    )),
                    ReportIndexMode::CacheEntry,
                ),
                _ => {
                    eprintln!(
                        "Warning: Unknown mapper type '{}', defaulting to HashMap",
                        mapper_type
                    );
                    (
                        Box::new(HashMapIndexMapper::new_with_logger(
                            domain_size,
                            capacity as u64,
                            logger.clone(),
                        )),
                        ReportIndexMode::Mapper,
                    )
                }
            };

        if let Some(ref log) = logger {
            log.log(&format!(
                "[DPLFU] Initialized: capacity={}, ttl={}s, epsilon={}, domain_size={}, rounds={}, reset_frequency_estimator={}",
                capacity, default_ttl_seconds, epsilon, domain_size, rounds, reset_frequency_estimator
            ));
        }

        Self {
            capacity,
            default_ttl: Duration::from_secs(default_ttl_seconds as u64),
            data: Arc::new(Mutex::new(CacheData {
                entries: vec![CacheEntry::default(); capacity],
                key_to_index: HashMap::new(), // Not used for DPLFU, but kept for CacheData structure compatibility
                access_counter: 0,
            })),
            stats: Arc::new(Mutex::new(CacheStatistics::default())),
            logger,
            reset_frequency_estimator,
            freq_est_server: Arc::new(freq_est_server),
            index_mapper: Arc::new(Mutex::new(index_mapper)),
            report_index_mode,
        }
    }

    /// Add a perturbed report from a client
    /// This should be called when a user sends a report after accessing an item
    pub fn add_report(&self, report_data: Vec<u8>) {
        let report_len = report_data.len();
        self.freq_est_server.add_report(report_data);

        if let Some(ref logger) = self.logger {
            logger.log_debug(&format!("[DPLFU] Received report ({} bytes)", report_len));
        }
    }

    pub fn matching_keys_for_domain_index(&self, domain_index: u64) -> Vec<String> {
        if self.report_index_mode == ReportIndexMode::CacheEntry {
            let now = Instant::now();
            let data = self.data.lock().unwrap();
            return data
                .entries
                .iter()
                .filter(|entry| {
                    !entry.key.is_empty() && entry.expiry >= now && entry.indexed_at == domain_index
                })
                .map(|entry| entry.key.clone())
                .collect();
        }
        let mapper = self.index_mapper.lock().unwrap();
        mapper
            .get_all_items()
            .into_iter()
            .filter(|key| mapper.get_index(key) == Some(domain_index))
            .collect()
    }

    pub fn sync_report_indices(&self, report_indices: &HashMap<String, u64>) {
        if self.report_index_mode != ReportIndexMode::CacheEntry {
            return;
        }
        let mut data = self.data.lock().unwrap();
        let old_active = if self.reset_frequency_estimator {
            HashSet::new()
        } else {
            data.entries
                .iter()
                .filter(|entry| !entry.key.is_empty())
                .map(|entry| entry.indexed_at)
                .collect::<HashSet<_>>()
        };
        for entry in &mut data.entries {
            if entry.key.is_empty() {
                continue;
            }
            if let Some(report_index) = report_indices.get(&entry.key) {
                if entry.indexed_at != *report_index {
                    entry.indexed_at = *report_index;
                    entry.report_count_at_insert = self.freq_est_server.report_count();
                    entry.raw_sum_at_insert = self.freq_est_server.raw_sum(*report_index);
                }
            }
        }
        if !self.reset_frequency_estimator {
            let new_active = data
                .entries
                .iter()
                .filter(|entry| !entry.key.is_empty())
                .map(|entry| entry.indexed_at)
                .collect::<HashSet<_>>();
            for idx in old_active.difference(&new_active) {
                self.freq_est_server.set_raw_sum(*idx, 0);
            }
        }
    }

    pub fn reset_frequency_state(&self) {
        self.freq_est_server.reset();
        let mut data = self.data.lock().unwrap();
        for entry in &mut data.entries {
            if entry.key.is_empty() {
                continue;
            }
            entry.report_count_at_insert = 0;
            entry.raw_sum_at_insert = 0;
            entry.cached_at = 0;
        }
        if let Some(ref logger) = self.logger {
            logger.log("[DPLFU] Reset all frequency-estimation state");
        }
    }

    pub fn replace_with_batch(
        &self,
        items: &[(String, Vec<u8>)],
        evict_count: usize,
    ) -> Result<(), String> {
        let mut data = self.data.lock().unwrap();
        let incoming_keys = items
            .iter()
            .map(|(key, _)| key.clone())
            .collect::<HashSet<_>>();
        let resident_count = data
            .entries
            .iter()
            .filter(|entry| !entry.key.is_empty())
            .count();
        for _ in 0..evict_count.min(resident_count) {
            if self
                .evict_lfu_excluding(&mut data, &self.stats, false, &incoming_keys)
                .is_none()
            {
                break;
            }
        }

        for (key, value) in items {
            self.put_locked(&mut data, key, value);
        }
        Ok(())
    }

    fn find_lfu_index_excluding(
        &self,
        data: &CacheData,
        excluded_keys: &HashSet<String>,
    ) -> Option<usize> {
        if data.entries.is_empty() {
            return None;
        }
        struct Candidate {
            slot: usize,
            domain_index: u64,
            report_count_at_insert: u64,
            raw_sum_at_insert: u64,
        }

        // Collect candidate metadata under mapper lock, then drop.
        let candidates: Vec<Candidate> = {
            if self.report_index_mode == ReportIndexMode::CacheEntry {
                data.entries
                    .iter()
                    .enumerate()
                    .filter(|(_, e)| !e.key.is_empty() && !excluded_keys.contains(&e.key))
                    .map(|(i, e)| Candidate {
                        slot: i,
                        domain_index: e.indexed_at,
                        report_count_at_insert: e.report_count_at_insert,
                        raw_sum_at_insert: e.raw_sum_at_insert,
                    })
                    .collect()
            } else {
                let mapper = self.index_mapper.lock().unwrap();
                data.entries
                    .iter()
                    .enumerate()
                    .filter(|(_, e)| !e.key.is_empty() && !excluded_keys.contains(&e.key))
                    .filter_map(|(i, e)| {
                        mapper.get_index(&e.key).map(|di| Candidate {
                            slot: i,
                            domain_index: di,
                            report_count_at_insert: e.report_count_at_insert,
                            raw_sum_at_insert: e.raw_sum_at_insert,
                        })
                    })
                    .collect()
            }
        };
        if candidates.is_empty() {
            return None;
        }
        let n = self.freq_est_server.report_count();
        let mut min_estimated_freq = f64::MAX;
        let mut lfu_slots: Vec<usize> = Vec::new();
        for candidate in candidates {
            let current_raw_sum = self.freq_est_server.raw_sum(candidate.domain_index);
            let delta_sum = current_raw_sum.saturating_sub(candidate.raw_sum_at_insert);
            let delta_n = n.saturating_sub(candidate.report_count_at_insert);
            let estimated_freq = self
                .freq_est_server
                .estimate_from_observation(delta_sum, delta_n);
            if estimated_freq < min_estimated_freq {
                min_estimated_freq = estimated_freq;
                lfu_slots.clear();
                lfu_slots.push(candidate.slot);
            } else if (estimated_freq - min_estimated_freq).abs() < 1e-12 {
                lfu_slots.push(candidate.slot);
            }
        }
        if lfu_slots.is_empty() {
            None
        } else {
            lfu_slots.into_iter().min()
        }
    }

    fn touch(data: &mut CacheData, index: usize) {
        data.access_counter += 1;
        data.entries[index].access_time = data.access_counter;
        data.entries[index].access_count += 1;
    }

    fn evict_lfu(
        &self,
        data: &mut CacheData,
        stats: &Arc<Mutex<CacheStatistics>>,
        reset_frequency_index: bool,
    ) -> Option<(String, Vec<u8>)> {
        self.evict_lfu_excluding(data, stats, reset_frequency_index, &HashSet::new())
    }

    fn evict_lfu_excluding(
        &self,
        data: &mut CacheData,
        stats: &Arc<Mutex<CacheStatistics>>,
        reset_frequency_index: bool,
        excluded_keys: &HashSet<String>,
    ) -> Option<(String, Vec<u8>)> {
        if data.entries.is_empty() {
            return None;
        }

        let lfu_index = self.find_lfu_index_excluding(data, excluded_keys)?;

        let evicted_key = data.entries[lfu_index].key.clone();
        let evicted_value = std::mem::take(&mut data.entries[lfu_index].value);
        let domain_index_opt = if self.report_index_mode == ReportIndexMode::CacheEntry {
            let domain_index = data.entries[lfu_index].indexed_at;
            let mut mapper = self.index_mapper.lock().unwrap();
            mapper.remove_item(&evicted_key);
            Some(domain_index)
        } else {
            let mut mapper = self.index_mapper.lock().unwrap();
            let domain_index_opt = mapper.get_index(&evicted_key);
            mapper.remove_item(&evicted_key);
            domain_index_opt
        };

        if !self.reset_frequency_estimator {
            if let Some(domain_index) = domain_index_opt {
                self.freq_est_server.set_raw_sum(domain_index, 0);
            }
        } else if reset_frequency_index {
            if let Some(domain_index) = domain_index_opt {
                self.freq_est_server.reset_domain_index(domain_index, 0);
            }
        }
        data.key_to_index.remove(&evicted_key);
        data.entries[lfu_index] = CacheEntry::default();

        {
            let mut stats = stats.lock().unwrap();
            stats.evictions += 1;
        }

        if let Some(ref logger) = self.logger {
            logger.log_debug(&format!(
                "[DPLFU] EVICTED: key='{}' (capacity: {})",
                evicted_key, self.capacity
            ));
        }
        Some((evicted_key, evicted_value))
    }

    fn remove_locked(&self, data: &mut CacheData, key: &str) -> Option<(String, Vec<u8>)> {
        let slot_index = data.key_to_index.remove(key)?;
        let removed_key = data.entries[slot_index].key.clone();
        let removed_value = std::mem::take(&mut data.entries[slot_index].value);
        let domain_index_opt = if self.report_index_mode == ReportIndexMode::CacheEntry {
            let domain_index = data.entries[slot_index].indexed_at;
            let mut mapper = self.index_mapper.lock().unwrap();
            mapper.remove_item(&removed_key);
            Some(domain_index)
        } else {
            let mut mapper = self.index_mapper.lock().unwrap();
            let domain_index_opt = mapper.get_index(&removed_key);
            mapper.remove_item(&removed_key);
            domain_index_opt
        };
        if !self.reset_frequency_estimator {
            if let Some(domain_index) = domain_index_opt {
                self.freq_est_server.set_raw_sum(domain_index, 0);
            }
        }
        data.entries[slot_index] = CacheEntry::default();
        if let Some(ref logger) = self.logger {
            logger.log_debug(&format!(
                "[DPLFU] REMOVED: key='{}' (slot_index: {})",
                removed_key, slot_index
            ));
        }
        Some((removed_key, removed_value))
    }

    fn put_locked(&self, data: &mut CacheData, key: &str, value: &[u8]) -> bool {
        let now = Instant::now();

        if let Some(&slot_index) = data.key_to_index.get(key) {
            data.entries[slot_index].value = value.to_vec();
            data.entries[slot_index].expiry = now + self.default_ttl;
            Self::touch(data, slot_index);
            if let Some(ref logger) = self.logger {
                logger.log_debug(&format!(
                    "[DPLFU] UPDATED: key='{}' (slot_index: {})",
                    key, slot_index
                ));
            }
            return true;
        }

        let domain_index = {
            let mut mapper = self.index_mapper.lock().unwrap();
            match mapper.add_item(key) {
                Some(idx) if self.report_index_mode == ReportIndexMode::Mapper => idx,
                Some(_) => 0,
                None => {
                    if let Some(ref logger) = self.logger {
                        logger.log_debug(&format!("[DPLFU] FAILED TO ADD key='{}'", key));
                    }
                    return false;
                }
            }
        };

        let Some(slot_index) = data.entries.iter().position(|entry| entry.key.is_empty()) else {
            let mut mapper = self.index_mapper.lock().unwrap();
            mapper.remove_item(key);
            if let Some(ref logger) = self.logger {
                logger.log_debug(&format!(
                    "[DPLFU] FAILED TO STORE key='{}' - no empty cache slot",
                    key
                ));
            }
            return false;
        };

        let report_count_at_insert = self.freq_est_server.report_count();
        let raw_sum_at_insert = self.freq_est_server.raw_sum(domain_index);
        data.key_to_index.insert(key.to_string(), slot_index);
        data.entries[slot_index] = CacheEntry {
            key: key.to_string(),
            value: value.to_vec(),
            expiry: now + self.default_ttl,
            access_time: 0,
            access_count: 0,
            cached_at: report_count_at_insert,
            indexed_at: domain_index,
            report_count_at_insert,
            raw_sum_at_insert,
        };

        if let Some(ref logger) = self.logger {
            logger.log_debug(&format!(
                "[DPLFU] STORED: key='{}' (size: {} bytes, slot: {}, domain_index: {})",
                key,
                value.len(),
                slot_index,
                domain_index
            ));
        }
        true
    }

    fn put_batch_atomic(&self, items: &[(String, Vec<u8>)]) -> Vec<(String, Vec<u8>)> {
        let mut data = self.data.lock().unwrap();
        let incoming_keys = items
            .iter()
            .map(|(key, _)| key.clone())
            .collect::<HashSet<_>>();
        let new_keys = incoming_keys
            .iter()
            .filter(|key| !data.key_to_index.contains_key(*key))
            .count();
        let resident_count = data
            .entries
            .iter()
            .filter(|entry| !entry.key.is_empty())
            .count();
        let needed_evictions = resident_count
            .saturating_add(new_keys)
            .saturating_sub(self.capacity);

        let mut evicted = Vec::new();
        for _ in 0..needed_evictions {
            match self.evict_lfu_excluding(&mut data, &self.stats, false, &incoming_keys) {
                Some(pair) => evicted.push(pair),
                None => break,
            }
        }

        for (key, value) in items {
            self.put_locked(&mut data, key, value);
        }
        evicted
    }
}

impl DPLFUCache {
    /// Find the index of an entry in the entries vector by key

    pub fn get(&self, key: &str) -> Option<Vec<u8>> {
        let mut data = self.data.lock().unwrap();
        let index = match data.key_to_index.get(key).copied() {
            Some(idx) => idx,
            None => {
                let mut stats = self.stats.lock().unwrap();
                stats.total_requests += 1;
                stats.misses += 1;
                if let Some(ref logger) = self.logger {
                    logger.log_debug(&format!("[DPLFU] MISS: key='{}'", key));
                }
                return None;
            }
        };
        let index_usize = index;
        let mut stats = self.stats.lock().unwrap();
        stats.total_requests += 1;

        let now = Instant::now();
        if data.entries[index_usize].expiry < now {
            stats.expired_entries += 1;
            stats.misses += 1;
            let domain_index_opt = if self.report_index_mode == ReportIndexMode::CacheEntry {
                let domain_index = data.entries[index_usize].indexed_at;
                let mut mapper = self.index_mapper.lock().unwrap();
                mapper.remove_item(key);
                Some(domain_index)
            } else {
                let mut mapper = self.index_mapper.lock().unwrap();
                let di = mapper.get_index(key);
                mapper.remove_item(key);
                di
            };
            data.key_to_index.remove(key);
            data.entries[index_usize] = CacheEntry::default();
            drop(stats);
            if let Some(di) = domain_index_opt {
                if self.reset_frequency_estimator {
                    self.freq_est_server.reset_domain_index(di, 0);
                } else {
                    self.freq_est_server.set_raw_sum(di, 0);
                }
            }
            if let Some(ref logger) = self.logger {
                logger.log_debug(&format!("[DPLFU] EXPIRED: key='{}'", key));
            }
            return None;
        }

        let value = data.entries[index_usize].value.clone();
        Self::touch(&mut data, index_usize);
        stats.hits += 1;
        if let Some(ref logger) = self.logger {
            logger.log_debug(&format!("[DPLFU] HIT: key='{}'", key));
        }
        Some(value)
    }

    fn put_with_eviction_frequency_reset(
        &self,
        key: &str,
        value: &[u8],
        reset_frequency_index: bool,
    ) -> Vec<(String, Vec<u8>)> {
        let mut data = self.data.lock().unwrap();
        let mut evicted: Vec<(String, Vec<u8>)> = Vec::new();

        // Count valid entries (non-empty keys)
        let valid_entries = data.entries.iter().filter(|e| !e.key.is_empty()).count();

        if !data.key_to_index.contains_key(key) && valid_entries >= self.capacity {
            if let Some(pair) = self.evict_lfu(&mut data, &self.stats, reset_frequency_index) {
                evicted.push(pair);
            }
        }

        self.put_locked(&mut data, key, value);
        evicted
    }

    pub fn put(&self, key: &str, value: &[u8]) -> Vec<(String, Vec<u8>)> {
        self.put_with_eviction_frequency_reset(key, value, true)
    }

    pub fn remove(&self, key: &str) -> Option<(String, Vec<u8>)> {
        let mut data = self.data.lock().unwrap();
        self.remove_locked(&mut data, key)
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
            .filter(|entry| !entry.key.is_empty() && entry.expiry >= now)
            .map(|entry| (entry.key.clone(), entry.value.clone()))
            .collect()
    }
}

impl Cache for DPLFUCache {
    fn get(&self, key: &str) -> Option<Vec<u8>> {
        DPLFUCache::get(self, key)
    }

    fn put(&self, key: &str, value: &[u8]) -> Vec<(String, Vec<u8>)> {
        DPLFUCache::put(self, key, value)
    }

    fn put_batch(&self, items: &[(String, Vec<u8>)]) -> Vec<(String, Vec<u8>)> {
        self.put_batch_atomic(items)
    }

    fn remove(&self, key: &str) -> Option<(String, Vec<u8>)> {
        DPLFUCache::remove(self, key)
    }

    fn get_stats(&self) -> CacheStatistics {
        DPLFUCache::get_stats(self)
    }

    fn reset_stats(&self) {
        DPLFUCache::reset_stats(self)
    }

    fn snapshot_entries(&self) -> Vec<(String, Vec<u8>)> {
        DPLFUCache::snapshot_entries(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logger::Logger;

    /// Build an OUE-style packed report (MSB-first bit packing) with a
    /// single bit set at `domain_index`. Useful in tests where we want
    /// a deterministic "clean" report that credits exactly one index.
    fn oue_single_bit_report(domain_index: u64, domain_size: u64) -> Vec<u8> {
        let byte_len = ((domain_size as usize) + 7) / 8;
        let mut out = vec![0u8; byte_len];
        let byte = (domain_index / 8) as usize;
        let bit_offset = (domain_index % 8) as u8;
        out[byte] |= 1u8 << (7 - bit_offset);
        out
    }

    fn make_cache(
        capacity: usize,
        domain_size: u64,
        mapper_type: &str,
        log_path: &str,
    ) -> DPLFUCache {
        let logger = Arc::new(Logger::new(log_path).unwrap());
        DPLFUCache::new_with_logger(capacity, 60, 1.0, domain_size, mapper_type, 1, Some(logger))
    }

    fn make_cache_with_reset_policy(
        capacity: usize,
        domain_size: u64,
        mapper_type: &str,
        reset_frequency_estimator: bool,
        log_path: &str,
    ) -> DPLFUCache {
        let logger = Arc::new(Logger::new(log_path).unwrap());
        DPLFUCache::new_with_logger_and_reset_policy(
            capacity,
            60,
            1.0,
            domain_size,
            mapper_type,
            1,
            reset_frequency_estimator,
            Some(logger),
        )
    }

    #[test]
    fn test_basic_put_and_get() {
        let cache = make_cache(10, 10, "HashMap", "test_dp_cache.log");
        cache.put("key1", b"value1");
        assert_eq!(cache.get("key1"), Some(b"value1".to_vec()));
        let stats = cache.get_stats();
        assert_eq!(stats.hits, 1);
        assert_eq!(stats.total_requests, 1);
    }

    #[test]
    fn test_cache_miss() {
        let cache = make_cache(10, 10, "HashMap", "test_dp_cache.log");
        assert_eq!(cache.get("nonexistent"), None);
        let stats = cache.get_stats();
        assert_eq!(stats.misses, 1);
        assert_eq!(stats.total_requests, 1);
    }

    #[test]
    fn test_eviction_when_capacity_reached() {
        let cache = make_cache(2, 2, "HashMap", "test_dp_cache.log");
        cache.put("key1", b"value1");
        cache.put("key2", b"value2");
        assert_eq!(cache.get("key1"), Some(b"value1".to_vec()));
        assert_eq!(cache.get("key2"), Some(b"value2".to_vec()));

        cache.put("key3", b"value3");
        let stats = cache.get_stats();
        assert_eq!(stats.evictions, 1);
        assert_eq!(cache.get("key3"), Some(b"value3".to_vec()));

        let key1_exists = cache.get("key1").is_some();
        let key2_exists = cache.get("key2").is_some();
        assert!(
            key1_exists != key2_exists,
            "Exactly one key should be evicted"
        );
    }

    #[test]
    fn test_eviction_with_reports() {
        let cache = make_cache(2, 2, "HashMap", "test_dp_cache_eviction.log");
        cache.put("key1", b"value1");
        cache.put("key2", b"value2");
        let (domain_idx1, domain_idx2) = {
            let mapper = cache.index_mapper.lock().unwrap();
            (
                mapper.get_index("key1").unwrap(),
                mapper.get_index("key2").unwrap(),
            )
        };

        for _ in 0..5 {
            cache.add_report(oue_single_bit_report(domain_idx1, 2));
        }
        for _ in 0..2 {
            cache.add_report(oue_single_bit_report(domain_idx2, 2));
        }

        cache.put("key3", b"value3");
        let stats = cache.get_stats();
        assert_eq!(stats.evictions, 1);
        assert_eq!(cache.get("key1"), Some(b"value1".to_vec()));
        assert_eq!(cache.get("key3"), Some(b"value3".to_vec()));
        assert_eq!(cache.get("key2"), None);
    }

    #[test]
    fn test_report_handling() {
        let cache = make_cache(10, 10, "HashMap", "test_dp_cache.log");
        cache.put("key1", b"value1");
        let domain_index = {
            let mapper = cache.index_mapper.lock().unwrap();
            mapper.get_index("key1").unwrap()
        };
        cache.add_report(oue_single_bit_report(domain_index, 10));
        assert_eq!(cache.freq_est_server.report_count(), 1);
    }

    #[test]
    fn test_mapper_integration() {
        let cache = make_cache(5, 5, "HashMap", "test_dp_cache.log");
        cache.put("key1", b"value1");
        cache.put("key2", b"value2");

        let mapper = cache.index_mapper.lock().unwrap();
        let idx1 = mapper.get_index("key1").unwrap();
        let idx2 = mapper.get_index("key2").unwrap();
        assert_ne!(idx1, idx2);
    }

    #[test]
    fn test_update_existing_key() {
        let cache = make_cache(10, 10, "HashMap", "test_dp_cache.log");
        cache.put("key1", b"value1");
        cache.put("key1", b"value2");
        assert_eq!(cache.get("key1"), Some(b"value2".to_vec()));

        let mapper = cache.index_mapper.lock().unwrap();
        assert!(mapper.get_index("key1").unwrap() < 10);
    }

    #[test]
    fn test_statistics_tracking() {
        let cache = make_cache(10, 10, "HashMap", "test_dp_cache.log");
        cache.put("key1", b"value1");
        cache.get("key1");
        cache.get("key1");
        cache.get("nonexistent");
        let stats = cache.get_stats();
        assert_eq!(stats.hits, 2);
        assert_eq!(stats.misses, 1);
        assert_eq!(stats.total_requests, 3);
        assert!(stats.hit_rate() > 0.0);
    }

    #[test]
    fn test_catalog_mapper_uses_key_domain() {
        let cache = make_cache(2, 8, "Catalog", "test_dp_cache_catalog.log");
        cache.put("/origin1/item/3600", b"value3");
        cache.put("/origin1/item/object-key", b"value5");
        let mapper = cache.index_mapper.lock().unwrap();
        assert!(mapper.get_index("/origin1/item/3600").unwrap() < 8);
        assert!(mapper.get_index("/origin1/item/object-key").unwrap() < 8);
    }

    #[test]
    fn test_pir_slot_report_indices_drive_eviction() {
        let cache = make_cache(2, 4, "PirSlot", "test_dp_cache_pir_slot.log");
        cache.put("/origin1/item/3600", b"value1");
        cache.put("/origin1/item/4500", b"value2");
        cache.sync_report_indices(&HashMap::from([
            ("/origin1/item/3600".to_string(), 0),
            ("/origin1/item/4500".to_string(), 1),
        ]));

        for _ in 0..5 {
            cache.add_report(oue_single_bit_report(0, 4));
        }

        cache.put("/origin1/item/4700", b"value3");
        cache.sync_report_indices(&HashMap::from([
            ("/origin1/item/3600".to_string(), 0),
            ("/origin1/item/4700".to_string(), 1),
        ]));

        assert_eq!(cache.get("/origin1/item/3600"), Some(b"value1".to_vec()));
        assert_eq!(cache.get("/origin1/item/4500"), None);
        assert_eq!(cache.get("/origin1/item/4700"), Some(b"value3".to_vec()));
    }

    #[test]
    fn test_reset_frequency_state_clears_reports() {
        let cache = make_cache(2, 4, "PirSlot", "test_dp_cache_reset.log");
        cache.add_report(oue_single_bit_report(0, 4));
        assert_eq!(cache.freq_est_server.report_count(), 1);
        cache.reset_frequency_state();
        assert_eq!(cache.freq_est_server.report_count(), 0);
    }

    #[test]
    fn test_replace_with_batch_defers_frequency_reset() {
        let cache = make_cache(2, 4, "PirSlot", "test_dp_cache_batch_reset.log");
        cache.put("/origin1/item/3600", b"value1");
        cache.put("/origin1/item/4500", b"value2");
        cache.sync_report_indices(&HashMap::from([
            ("/origin1/item/3600".to_string(), 0),
            ("/origin1/item/4500".to_string(), 1),
        ]));
        cache.add_report(oue_single_bit_report(0, 4));
        assert_eq!(cache.freq_est_server.report_count(), 1);

        cache
            .replace_with_batch(&[("/origin1/item/4700".to_string(), b"value3".to_vec())], 1)
            .expect("batch replacement should succeed");

        assert_eq!(cache.freq_est_server.report_count(), 1);
        cache.reset_frequency_state();
        assert_eq!(cache.freq_est_server.report_count(), 0);
    }

    #[test]
    fn test_cache_batch_put_defers_frequency_reset() {
        let cache = make_cache(1, 4, "PirSlot", "test_dp_cache_put_batch_reset.log");
        cache.put("/origin1/item/3600", b"value1");
        cache.sync_report_indices(&HashMap::from([("/origin1/item/3600".to_string(), 0)]));
        cache.add_report(oue_single_bit_report(0, 4));
        assert_eq!(cache.freq_est_server.report_count(), 1);

        Cache::put_batch(
            &cache,
            &[("/origin1/item/4700".to_string(), b"value3".to_vec())],
        );

        assert_eq!(cache.freq_est_server.report_count(), 1);
        cache.reset_frequency_state();
        assert_eq!(cache.freq_est_server.report_count(), 0);
    }

    #[test]
    fn test_cache_batch_put_evicts_old_residents_before_inserting_batch() {
        let cache = make_cache(2, 4, "PirSlot", "test_dp_cache_put_batch_atomic.log");
        cache.put("/origin1/item/1", b"value1");
        cache.put("/origin1/item/2", b"value2");

        let evicted = Cache::put_batch(
            &cache,
            &[
                ("/origin1/item/3".to_string(), b"value3".to_vec()),
                ("/origin1/item/4".to_string(), b"value4".to_vec()),
            ],
        );

        let evicted_keys = evicted
            .iter()
            .map(|(key, _)| key.as_str())
            .collect::<HashSet<_>>();
        assert_eq!(evicted.len(), 2);
        assert!(evicted_keys.contains("/origin1/item/1"));
        assert!(evicted_keys.contains("/origin1/item/2"));
        assert_eq!(cache.get("/origin1/item/1"), None);
        assert_eq!(cache.get("/origin1/item/2"), None);
        assert_eq!(cache.get("/origin1/item/3"), Some(b"value3".to_vec()));
        assert_eq!(cache.get("/origin1/item/4"), Some(b"value4".to_vec()));
    }

    #[test]
    fn test_cache_batch_put_does_not_evict_incoming_existing_key() {
        let cache = make_cache(2, 4, "PirSlot", "test_dp_cache_put_batch_overlap.log");
        cache.put("/origin1/item/1", b"value1");
        cache.put("/origin1/item/2", b"value2");

        let evicted = Cache::put_batch(
            &cache,
            &[
                ("/origin1/item/2".to_string(), b"value2-updated".to_vec()),
                ("/origin1/item/3".to_string(), b"value3".to_vec()),
            ],
        );

        assert_eq!(evicted.len(), 1);
        assert_eq!(evicted[0].0, "/origin1/item/1");
        assert_eq!(cache.get("/origin1/item/1"), None);
        assert_eq!(
            cache.get("/origin1/item/2"),
            Some(b"value2-updated".to_vec())
        );
        assert_eq!(cache.get("/origin1/item/3"), Some(b"value3".to_vec()));
    }

    #[test]
    fn test_reset_disabled_new_mapper_item_rebases_at_current_report_window() {
        let cache = make_cache_with_reset_policy(
            2,
            4,
            "HashMap",
            false,
            "test_dp_cache_reset_disabled_baseline.log",
        );
        cache.put("key1", b"value1");
        let domain_index = {
            let mapper = cache.index_mapper.lock().unwrap();
            mapper.get_index("key1").unwrap()
        };
        assert_eq!(cache.freq_est_server.raw_sum(domain_index), 0);
        cache.add_report(oue_single_bit_report(domain_index, 4));
        assert_eq!(cache.freq_est_server.raw_sum(domain_index), 1);
    }

    #[test]
    fn test_reset_disabled_eviction_uses_delta_estimate_and_rebases_freed_index() {
        let cache = make_cache_with_reset_policy(
            2,
            4,
            "HashMap",
            false,
            "test_dp_cache_reset_disabled_eviction.log",
        );
        cache.put("hot", b"value1");
        cache.put("cold", b"value2");
        let (hot_idx, cold_idx) = {
            let mapper = cache.index_mapper.lock().unwrap();
            (
                mapper.get_index("hot").unwrap(),
                mapper.get_index("cold").unwrap(),
            )
        };
        cache.add_report(oue_single_bit_report(hot_idx, 4));
        assert_eq!(cache.freq_est_server.raw_sum(hot_idx), 1);
        assert_eq!(cache.freq_est_server.raw_sum(cold_idx), 0);

        cache.put("new", b"value3");
        assert_eq!(cache.get("hot"), Some(b"value1".to_vec()));
        assert_eq!(cache.get("cold"), None);
        assert_eq!(cache.get("new"), Some(b"value3".to_vec()));
        let new_idx = {
            let mapper = cache.index_mapper.lock().unwrap();
            mapper.get_index("new").unwrap()
        };
        assert_eq!(cache.freq_est_server.raw_sum(new_idx), 0);
    }

    #[test]
    fn test_reset_disabled_remove_and_expiry_clear_index() {
        let cache = make_cache_with_reset_policy(
            1,
            4,
            "HashMap",
            false,
            "test_dp_cache_reset_disabled_remove.log",
        );
        cache.put("key1", b"value1");
        let domain_index = {
            let mapper = cache.index_mapper.lock().unwrap();
            mapper.get_index("key1").unwrap()
        };
        cache.add_report(oue_single_bit_report(domain_index, 4));
        assert_eq!(cache.freq_est_server.raw_sum(domain_index), 1);
        cache.remove("key1");
        assert_eq!(cache.freq_est_server.raw_sum(domain_index), 0);

        let expiring =
            DPLFUCache::new_with_logger_and_reset_policy(1, 0, 1.0, 4, "HashMap", 1, false, None);
        expiring.put("key2", b"value2");
        let expiring_idx = {
            let mapper = expiring.index_mapper.lock().unwrap();
            mapper.get_index("key2").unwrap()
        };
        expiring.add_report(oue_single_bit_report(expiring_idx, 4));
        assert_eq!(expiring.freq_est_server.raw_sum(expiring_idx), 1);
        assert_eq!(expiring.get("key2"), None);
        assert_eq!(expiring.freq_est_server.raw_sum(expiring_idx), 0);
    }

    #[test]
    fn test_reset_disabled_batch_update_does_not_global_reset() {
        let cache = make_cache_with_reset_policy(
            2,
            4,
            "PirSlot",
            false,
            "test_dp_cache_reset_disabled_batch.log",
        );
        cache.put("/origin1/item/3600", b"value1");
        cache.put("/origin1/item/4500", b"value2");
        cache.sync_report_indices(&HashMap::from([
            ("/origin1/item/3600".to_string(), 0),
            ("/origin1/item/4500".to_string(), 1),
        ]));
        cache.add_report(oue_single_bit_report(0, 4));
        assert_eq!(cache.freq_est_server.report_count(), 1);
        assert_eq!(cache.freq_est_server.raw_sum(0), 1);

        cache
            .replace_with_batch(&[("/origin1/item/4700".to_string(), b"value3".to_vec())], 1)
            .expect("batch replacement should succeed");

        assert_eq!(cache.freq_est_server.report_count(), 1);
        cache.sync_report_indices(&HashMap::from([
            ("/origin1/item/3600".to_string(), 0),
            ("/origin1/item/4700".to_string(), 1),
        ]));
        assert_eq!(cache.freq_est_server.raw_sum(0), 1);
        assert_eq!(cache.freq_est_server.raw_sum(1), 0);
    }
}
