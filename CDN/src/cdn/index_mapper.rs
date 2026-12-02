use std::cmp::min;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

pub trait IndexMapperTrait: Send + Sync {
    fn add_item(&mut self, item: &str) -> Option<u64>;
    fn get_index(&self, item: &str) -> Option<u64>;
    fn remove_item(&mut self, item: &str);
    fn get_all_items(&self) -> Vec<String>;
    fn get_all_indices(&self) -> Vec<u64>;
}

pub fn extract_item_key(item: &str) -> Option<String> {
    if item.is_empty() {
        return None;
    }
    let item_pos = item.rfind("/item/")?;
    Some(item[item_pos + 6..].to_string())
}

pub fn stable_key_domain_index(item: &str, domain_size: u64) -> Option<u64> {
    if domain_size == 0 {
        return None;
    }
    let item_key = extract_item_key(item)?;
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in item_key.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    Some(hash % domain_size)
}

pub struct HashMapIndexMapper {
    pub index_map: HashMap<String, u64>,
    available_indices: HashSet<u64>,
    occupied_indices: HashSet<u64>,
    logger: Option<Arc<crate::logger::Logger>>,
}

pub struct StableKeyMapper {
    domain_size: u64,
    active_items: HashSet<String>,
    logger: Option<Arc<crate::logger::Logger>>,
}

pub type StableItemIdMapper = StableKeyMapper;

impl StableKeyMapper {
    pub fn new_with_logger(domain_size: u64, logger: Option<Arc<crate::logger::Logger>>) -> Self {
        Self {
            domain_size,
            active_items: HashSet::new(),
            logger,
        }
    }
}

impl HashMapIndexMapper {
    pub fn new(domain_size: u64, capacity: u64) -> Self {
        Self::new_with_logger(domain_size, capacity, None)
    }

    pub fn new_with_logger(
        domain_size: u64,
        capacity: u64,
        logger: Option<Arc<crate::logger::Logger>>,
    ) -> Self {
        // Validate domain_size
        if domain_size == 0 {
            if let Some(ref log) = logger {
                log.log("[IndexMapper] WARNING: domain_size is 0, no indices will be available");
            }
        }

        let hash_set_size = min(capacity as usize, domain_size as usize);
        if let Some(ref log) = logger {
            log.log(&format!(
                "[IndexMapper] Initializing mapper of size ={}",
                hash_set_size
            ));
        }
        let mut available_indices = HashSet::with_capacity(hash_set_size);
        for i in 0..hash_set_size {
            available_indices.insert(i as u64);
        }

        let mapper = Self {
            index_map: HashMap::with_capacity(hash_set_size),
            available_indices,
            occupied_indices: HashSet::with_capacity(hash_set_size),
            logger,
        };

        if let Some(ref log) = mapper.logger {
            log.log(&format!(
                "[IndexMapper] Initialized: mapper of size ={}",
                hash_set_size
            ));
        }

        mapper
    }
}

impl IndexMapperTrait for HashMapIndexMapper {
    fn add_item(&mut self, item: &str) -> Option<u64> {
        // Validation checks
        if item.is_empty() {
            if let Some(ref log) = self.logger {
                log.log("[IndexMapper] ERROR: Attempted to add empty item string");
            }
            return None;
        }

        // Check if item already exists
        if self.index_map.contains_key(item) {
            if let Some(ref log) = self.logger {
                log.log(&format!(
                    "[IndexMapper] WARNING: Item '{}' already exists with index {}, skipping add",
                    item,
                    self.index_map.get(item).unwrap()
                ));
            }
            return None;
        }

        // Check if indices are available
        if self.available_indices.is_empty() {
            if let Some(ref log) = self.logger {
                log.log(&format!(
					"[IndexMapper] ERROR: Cannot add item '{}' - no available indices (mapper of size ={})",
					item, self.index_map.len()
				));
            }
            return None;
        }

        // Add the item
        if let Some(&index) = self.available_indices.iter().next() {
            self.index_map.insert(item.to_string(), index);
            self.occupied_indices.insert(index);
            self.available_indices.remove(&index);

            if let Some(ref log) = self.logger {
                log.log_debug(&format!(
                    "[IndexMapper] Added item '{}' with index {} (available={}, occupied={})",
                    item,
                    index,
                    self.available_indices.len(),
                    self.occupied_indices.len()
                ));
            }
            return Some(index);
        } else {
            if let Some(ref log) = self.logger {
                log.log(&format!(
					"[IndexMapper] ERROR: Failed to get index for item '{}' despite available_indices not being empty",
					item
				));
            }
            return None;
        }
    }

    fn get_index(&self, item: &str) -> Option<u64> {
        // Validation check
        if item.is_empty() {
            if let Some(ref log) = self.logger {
                log.log("[IndexMapper] WARNING: Attempted to get index for empty item string");
            }
            return None;
        }

        let result = self.index_map.get(item).copied();
        if let Some(ref log) = self.logger {
            match result {
                Some(idx) => log.log_debug(&format!(
                    "[IndexMapper] Retrieved index {} for item '{}'",
                    idx, item
                )),
                None => log.log_debug(&format!(
                    "[IndexMapper] Item '{}' not found in index map",
                    item
                )),
            }
        }
        result
    }

    fn remove_item(&mut self, item: &str) {
        // Validation check
        if item.is_empty() {
            if let Some(ref log) = self.logger {
                log.log("[IndexMapper] WARNING: Attempted to remove empty item string");
            }
            return;
        }

        // Check if item exists
        if let Some(&index) = self.index_map.get(item) {
            self.index_map.remove(item);
            self.occupied_indices.remove(&index);
            self.available_indices.insert(index);
            if let Some(ref log) = self.logger {
                log.log_debug(&format!(
                    "[IndexMapper] Removed item '{}' with index {} (available={}, occupied={})",
                    item,
                    index,
                    self.available_indices.len(),
                    self.occupied_indices.len()
                ));
            }
        } else {
            if let Some(ref log) = self.logger {
                log.log(&format!(
                    "[IndexMapper] WARNING: Attempted to remove non-existent item '{}'",
                    item
                ));
            }
        }
    }

    fn get_all_items(&self) -> Vec<String> {
        let items: Vec<String> = self.index_map.keys().cloned().collect();

        if let Some(ref log) = self.logger {
            log.log(&format!(
                "[IndexMapper] Retrieved all {} items",
                items.len()
            ));
        }

        items
    }

    fn get_all_indices(&self) -> Vec<u64> {
        let indices: Vec<u64> = self.index_map.values().copied().collect();

        if let Some(ref log) = self.logger {
            log.log(&format!(
                "[IndexMapper] Retrieved all {} indices",
                indices.len()
            ));
        }

        indices
    }
}

impl IndexMapperTrait for StableKeyMapper {
    fn add_item(&mut self, item: &str) -> Option<u64> {
        let index = stable_key_domain_index(item, self.domain_size)?;
        self.active_items.insert(item.to_string());
        if let Some(ref log) = self.logger {
            log.log_debug(&format!(
                "[StableKeyMapper] Added item '{}' -> {}",
                item, index
            ));
        }
        Some(index)
    }

    fn get_index(&self, item: &str) -> Option<u64> {
        if !self.active_items.contains(item) {
            return None;
        }
        stable_key_domain_index(item, self.domain_size)
    }

    fn remove_item(&mut self, item: &str) {
        self.active_items.remove(item);
    }

    fn get_all_items(&self) -> Vec<String> {
        self.active_items.iter().cloned().collect()
    }

    fn get_all_indices(&self) -> Vec<u64> {
        self.active_items
            .iter()
            .filter_map(|item| stable_key_domain_index(item, self.domain_size))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_new_constructor() {
        let mapper = HashMapIndexMapper::new(10, 10);
        assert_eq!(mapper.available_indices.len(), 10);
        assert_eq!(mapper.occupied_indices.len(), 0);
        assert_eq!(mapper.index_map.len(), 0);
    }

    #[test]
    fn test_new_zero_domain_size() {
        let mapper = HashMapIndexMapper::new(0, 10);
        assert_eq!(mapper.index_map.len(), 0);
        assert_eq!(mapper.available_indices.len(), 0);
        assert_eq!(mapper.occupied_indices.len(), 0);
    }

    #[test]
    fn test_add_item_basic() {
        let mut mapper = HashMapIndexMapper::new(10, 10);
        mapper.add_item("item1");

        assert_eq!(mapper.index_map.len(), 1);
        assert_eq!(mapper.available_indices.len(), 9);
        assert_eq!(mapper.occupied_indices.len(), 1);
        assert!(mapper.index_map.contains_key("item1"));
    }

    #[test]
    fn test_add_item_multiple() {
        let mut mapper = HashMapIndexMapper::new(10, 10);
        mapper.add_item("item1");
        mapper.add_item("item2");
        mapper.add_item("item3");

        assert_eq!(mapper.index_map.len(), 3);
        assert_eq!(mapper.available_indices.len(), 7);
        assert_eq!(mapper.occupied_indices.len(), 3);
    }

    #[test]
    fn test_add_item_empty_string() {
        let mut mapper = HashMapIndexMapper::new(10, 10);
        let initial_len = mapper.index_map.len();
        mapper.add_item("");

        // Should not add empty string
        assert_eq!(mapper.index_map.len(), initial_len);
    }

    #[test]
    fn test_add_item_duplicate() {
        let mut mapper = HashMapIndexMapper::new(10, 10);
        mapper.add_item("item1");
        let first_index = mapper.get_index("item1").unwrap();
        let initial_len = mapper.index_map.len();

        // Try to add duplicate
        mapper.add_item("item1");

        // Should not add duplicate
        assert_eq!(mapper.index_map.len(), initial_len);
        assert_eq!(mapper.get_index("item1").unwrap(), first_index);
    }

    #[test]
    fn test_add_item_no_available_indices() {
        let mut mapper = HashMapIndexMapper::new(2, 2);
        mapper.add_item("item1");
        mapper.add_item("item2");

        // All indices should be occupied
        assert_eq!(mapper.available_indices.len(), 0);
        assert_eq!(mapper.occupied_indices.len(), 2);

        // Try to add another item - should fail silently
        let initial_len = mapper.index_map.len();
        mapper.add_item("item3");
        assert_eq!(mapper.index_map.len(), initial_len);
    }

    #[test]
    fn test_get_index_basic() {
        let mut mapper = HashMapIndexMapper::new(10, 10);
        mapper.add_item("item1");

        let index = mapper.get_index("item1");
        assert!(index.is_some());
        assert!(index.unwrap() < 10);
    }

    #[test]
    fn test_get_index_not_found() {
        let mapper = HashMapIndexMapper::new(10, 10);
        let index = mapper.get_index("nonexistent");
        assert!(index.is_none());
    }

    #[test]
    fn test_extract_item_key() {
        assert_eq!(
            extract_item_key("/origin1/item/3600"),
            Some("3600".to_string())
        );
        assert_eq!(
            extract_item_key("/origin1/item/object-key"),
            Some("object-key".to_string())
        );
        assert_eq!(extract_item_key("/origin1/other/3600"), None);
    }

    #[test]
    fn test_stable_key_domain_index_is_deterministic() {
        let a = stable_key_domain_index("/origin1/item/3600", 3504).unwrap();
        let b = stable_key_domain_index("/origin1/item/3600", 3504).unwrap();
        let c = stable_key_domain_index("/origin1/item/another", 3504).unwrap();
        assert_eq!(a, b);
        assert!(a < 3504);
        assert!(c < 3504);
    }

    #[test]
    fn test_get_index_empty_string() {
        let mapper = HashMapIndexMapper::new(10, 10);
        let index = mapper.get_index("");
        assert!(index.is_none());
    }

    #[test]
    fn test_remove_item_basic() {
        let mut mapper = HashMapIndexMapper::new(10, 10);
        mapper.add_item("item1");
        let initial_available = mapper.available_indices.len();

        mapper.remove_item("item1");

        assert!(!mapper.index_map.contains_key("item1"));
        assert_eq!(mapper.available_indices.len(), initial_available + 1);
        assert_eq!(mapper.occupied_indices.len(), 0);
    }

    #[test]
    fn test_remove_item_not_found() {
        let mut mapper = HashMapIndexMapper::new(10, 10);
        let initial_available = mapper.available_indices.len();

        // Try to remove non-existent item
        mapper.remove_item("nonexistent");

        // Should not change state
        assert_eq!(mapper.available_indices.len(), initial_available);
        assert_eq!(mapper.occupied_indices.len(), 0);
    }

    #[test]
    fn test_remove_item_empty_string() {
        let mut mapper = HashMapIndexMapper::new(10, 10);
        let initial_available = mapper.available_indices.len();

        mapper.remove_item("");

        // Should not change state
        assert_eq!(mapper.available_indices.len(), initial_available);
    }

    #[test]
    fn test_remove_and_reuse_index() {
        let mut mapper = HashMapIndexMapper::new(10, 10);
        mapper.add_item("item1");
        let index1 = mapper.get_index("item1").unwrap();

        mapper.remove_item("item1");
        mapper.add_item("item2");

        // The index should be reused
        let index2 = mapper.get_index("item2").unwrap();
        assert_eq!(index1, index2);
    }

    #[test]
    fn test_get_all_items() {
        let mut mapper = HashMapIndexMapper::new(10, 10);
        mapper.add_item("item1");
        mapper.add_item("item2");
        mapper.add_item("item3");

        let items = mapper.get_all_items();
        assert_eq!(items.len(), 3);
        assert!(items.contains(&"item1".to_string()));
        assert!(items.contains(&"item2".to_string()));
        assert!(items.contains(&"item3".to_string()));
    }

    #[test]
    fn test_get_all_items_empty() {
        let mapper = HashMapIndexMapper::new(10, 10);
        let items = mapper.get_all_items();
        assert_eq!(items.len(), 0);
    }

    #[test]
    fn test_get_all_indices() {
        let mut mapper = HashMapIndexMapper::new(10, 10);
        mapper.add_item("item1");
        mapper.add_item("item2");
        mapper.add_item("item3");

        let indices = mapper.get_all_indices();
        assert_eq!(indices.len(), 3);

        // All indices should be unique
        let unique_indices: std::collections::HashSet<u64> = indices.iter().cloned().collect();
        assert_eq!(unique_indices.len(), 3);

        // All indices should be within domain_size
        for idx in &indices {
            assert!(*idx < 10);
        }
    }

    #[test]
    fn test_get_all_indices_empty() {
        let mapper = HashMapIndexMapper::new(10, 10);
        let indices = mapper.get_all_indices();
        assert_eq!(indices.len(), 0);
    }

    #[test]
    fn test_add_remove_cycle() {
        let mut mapper = HashMapIndexMapper::new(5, 5);

        // Add items until full
        for i in 0..5 {
            mapper.add_item(&format!("item{}", i));
        }
        assert_eq!(mapper.index_map.len(), 5);
        assert_eq!(mapper.available_indices.len(), 0);

        // Remove one
        mapper.remove_item("item2");
        assert_eq!(mapper.index_map.len(), 4);
        assert_eq!(mapper.available_indices.len(), 1);

        // Add another
        mapper.add_item("item5");
        assert_eq!(mapper.index_map.len(), 5);
        assert_eq!(mapper.available_indices.len(), 0);
    }

    #[test]
    fn test_indices_are_unique() {
        let mut mapper = HashMapIndexMapper::new(10, 10);
        let mut indices = Vec::new();

        for i in 0..10 {
            mapper.add_item(&format!("item{}", i));
            indices.push(mapper.get_index(&format!("item{}", i)).unwrap());
        }

        // All indices should be unique
        let unique_indices: std::collections::HashSet<u64> = indices.iter().cloned().collect();
        assert_eq!(unique_indices.len(), 10);
    }

    #[test]
    fn test_capacity_greater_than_domain_size() {
        let mapper = HashMapIndexMapper::new(5, 20);
        assert_eq!(mapper.available_indices.len(), 5);
    }

    #[test]
    fn test_capacity_less_than_domain_size() {
        let mapper = HashMapIndexMapper::new(10, 5);
        // Mapper availability is bounded by cache capacity.
        assert_eq!(mapper.available_indices.len(), 5);
    }

    #[test]
    fn test_large_domain_size() {
        let mut mapper = HashMapIndexMapper::new(1000, 1000);
        mapper.add_item("item1");
        mapper.add_item("item2");

        assert_eq!(mapper.index_map.len(), 2);
        assert_eq!(mapper.available_indices.len(), 998);
        assert_eq!(mapper.occupied_indices.len(), 2);
    }

    #[test]
    fn test_trait_implementation() {
        let mut mapper = HashMapIndexMapper::new(10, 10);

        // Test that it implements the trait
        let _trait_ref: &dyn IndexMapperTrait = &mapper;

        // Test trait methods work
        mapper.add_item("test");
        assert!(mapper.get_index("test").is_some());
        mapper.remove_item("test");
        assert!(mapper.get_index("test").is_none());
    }

    #[test]
    fn test_concurrent_access_safety() {
        use std::sync::Arc;
        use std::thread;

        let mapper = Arc::new(std::sync::Mutex::new(HashMapIndexMapper::new(100, 100)));

        let handles: Vec<_> = (0..10)
            .map(|i| {
                let mapper_clone = mapper.clone();
                thread::spawn(move || {
                    let mut mapper = mapper_clone.lock().unwrap();
                    for j in 0..10 {
                        mapper.add_item(&format!("item_{}_{}", i, j));
                    }
                })
            })
            .collect();

        for handle in handles {
            handle.join().unwrap();
        }

        let mapper = mapper.lock().unwrap();
        // Should have added 100 items total
        assert_eq!(mapper.index_map.len(), 100);
    }

    #[test]
    fn test_get_all_after_removals() {
        let mut mapper = HashMapIndexMapper::new(10, 10);
        mapper.add_item("item1");
        mapper.add_item("item2");
        mapper.add_item("item3");

        mapper.remove_item("item2");

        let items = mapper.get_all_items();
        assert_eq!(items.len(), 2);
        assert!(items.contains(&"item1".to_string()));
        assert!(!items.contains(&"item2".to_string()));
        assert!(items.contains(&"item3".to_string()));

        let indices = mapper.get_all_indices();
        assert_eq!(indices.len(), 2);
    }
}
