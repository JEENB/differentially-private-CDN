use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cdn::cdn::cache::{Cache, CacheStatistics};
use cdn::cdn::dp_cache::DPLFUCache;
use cdn::cdn::lfu::LFUCache;
use cdn::cdn::lru::LRUCache;
use cdn::cdn::promotion::PromotionTracker;
use cdn::config::{
    CDNConfig, CacheType, ConfigParser, OriginConfig, OriginMode, PromotionMode, RequestOnMissMode,
};
use cdn::encrypted_request::compute_batch_size;
use cdn::pir::PirMode;
use clap::{Parser, ValueEnum};
use frequency_estimation::oue::OUE;
use rand::rngs::StdRng;
use rand::{RngCore, SeedableRng};

const MODELED_HTTP_GET_BYTES: usize = 96;
const MODELED_HTTP_POST_OVERHEAD_BYTES: usize = 160;
const MODELED_HTTP_RESPONSE_OVERHEAD_BYTES: usize = 96;
const MODELED_META_BASE_BYTES: usize = 512;
const MODELED_META_ENTRY_BYTES: usize = 48;
const MODELED_ENCRYPTED_MISS_REQUEST_BODY_BYTES: usize = 128;
const MODELED_ENCRYPTED_MISS_RESPONSE_OVERHEAD_BYTES: usize = 128;

#[derive(Parser, Debug)]
#[command(about = "Replay a trace through the CDN cache logic without PIR/network work")]
struct Args {
    #[arg(long)]
    config: PathBuf,

    #[arg(long)]
    trace: PathBuf,

    #[arg(long, default_value = "origin1")]
    origin: String,

    #[arg(long, default_value = "item_id")]
    item_column: String,

    #[arg(long)]
    item_column_index: Option<usize>,

    #[arg(long)]
    max_requests: Option<usize>,

    #[arg(long)]
    entry_node: Option<String>,

    #[arg(long, value_enum, default_value_t = SimMode::Auto)]
    mode: SimMode,

    #[arg(long, value_enum)]
    cache_type: Option<SimCacheType>,

    #[arg(long, value_enum, default_value_t = PreloadMode::None)]
    preload: PreloadMode,

    #[arg(long, value_enum, default_value_t = ReportMode::Clean)]
    report_mode: ReportMode,

    /// Record aggregate hit-rate checkpoints every N replayed requests.
    #[arg(long)]
    checkpoint_interval: Option<usize>,

    /// CSV path for checkpoint rows.
    #[arg(long)]
    checkpoint_output: Option<PathBuf>,

    /// Seed used for deterministic OUE perturbation inside the simulator.
    #[arg(long, default_value_t = 1)]
    seed: u64,

    /// Label copied into CSV output so repeated seeded runs can be grouped.
    #[arg(long, default_value = "")]
    run_id: String,

    /// Experiment label copied into CSV output.
    #[arg(long, default_value = "")]
    experiment_id: String,

    /// Topology label copied into CSV output.
    #[arg(long, default_value = "")]
    topology: String,

    /// Total logical cache size copied into CSV output.
    #[arg(long)]
    total_cache_size: Option<usize>,

    /// Human-readable cache split copied into CSV output.
    #[arg(long, default_value = "")]
    cache_split: String,

    /// Promotion threshold label copied into CSV output.
    #[arg(long)]
    promotion_threshold: Option<usize>,

    /// Promotion batch-size label copied into CSV output.
    #[arg(long)]
    promotion_batch_size: Option<usize>,

    /// Item size used for modeled simulator communication columns.
    #[arg(long, default_value_t = 23040)]
    modeled_item_size: usize,

    #[arg(long)]
    output: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq, Eq)]
enum SimMode {
    Auto,
    Plain,
    PirFull,
    PirSubset,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum SimCacheType {
    Lru,
    Lfu,
    Dplfu,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum PreloadMode {
    None,
    TraceHead,
    Sequential,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum ReportMode {
    Clean,
    Oue,
}

#[derive(Default)]
struct ManualStats {
    requests: usize,
    hits: usize,
    misses: usize,
    origin_miss_batches: usize,
    origin_miss_items: usize,
    promotions_sent: usize,
    promotion_items: usize,
    eviction_spill_items: usize,
}

#[derive(Default)]
struct ModeledCommunication {
    client_request_bytes: usize,
    client_response_bytes: usize,
    metadata_download_bytes: usize,
    dp_report_upload_bytes: usize,
    encrypted_miss_request_bytes: usize,
    encrypted_miss_response_bytes: usize,
    internal_miss_batch_bytes: usize,
    promotion_bytes: usize,
    eviction_spill_bytes: usize,
}

impl ModeledCommunication {
    fn total_bytes(&self) -> usize {
        self.client_request_bytes
            + self.client_response_bytes
            + self.metadata_download_bytes
            + self.dp_report_upload_bytes
            + self.encrypted_miss_request_bytes
            + self.encrypted_miss_response_bytes
            + self.internal_miss_batch_bytes
            + self.promotion_bytes
            + self.eviction_spill_bytes
    }

    fn add(&mut self, other: &ModeledCommunication) {
        self.client_request_bytes += other.client_request_bytes;
        self.client_response_bytes += other.client_response_bytes;
        self.metadata_download_bytes += other.metadata_download_bytes;
        self.dp_report_upload_bytes += other.dp_report_upload_bytes;
        self.encrypted_miss_request_bytes += other.encrypted_miss_request_bytes;
        self.encrypted_miss_response_bytes += other.encrypted_miss_response_bytes;
        self.internal_miss_batch_bytes += other.internal_miss_batch_bytes;
        self.promotion_bytes += other.promotion_bytes;
        self.eviction_spill_bytes += other.eviction_spill_bytes;
    }
}

struct Checkpoint {
    requests: usize,
    hits: usize,
    misses: usize,
    hit_rate_percent: f64,
}

struct SimNode {
    name: String,
    origin: OriginConfig,
    capacity: usize,
    cache: Arc<dyn Cache>,
    dp_cache: Option<Arc<DPLFUCache>>,
    promotion_tracker: Option<Arc<PromotionTracker>>,
    assignments: HashMap<String, u64>,
    manual: ManualStats,
    next_batch_id: u64,
}

impl SimNode {
    fn contains(&self, key: &str) -> bool {
        self.assignments.contains_key(item_id_from_cache_key(key))
    }

    fn value_for(&self, key: &str) -> Option<Vec<u8>> {
        self.cache
            .snapshot_entries()
            .into_iter()
            .find(|(candidate, _)| candidate == key)
            .map(|(_, value)| value)
    }

    fn sync_assignments(&mut self) {
        self.assignments.clear();
        for (idx, (key, _)) in self.cache.snapshot_entries().into_iter().enumerate() {
            self.assignments
                .insert(item_id_from_cache_key(&key).to_string(), idx as u64);
        }
        if let Some(dp_cache) = self.dp_cache.as_ref() {
            let keyed = self
                .assignments
                .iter()
                .map(|(item, idx)| (cache_key(&self.origin.name, item), *idx))
                .collect::<HashMap<_, _>>();
            dp_cache.sync_report_indices(&keyed);
        }
        if let Some(tracker) = self.promotion_tracker.as_ref() {
            tracker.sync_active_indices(self.assignments.values().copied());
        }
    }

    fn put_items(&mut self, items: &[(String, Vec<u8>)]) -> Vec<(String, Vec<u8>)> {
        let evicted = self.cache.put_batch(items);
        self.sync_assignments();
        evicted
    }

    fn remove_items(&mut self, keys: &[String]) -> Vec<(String, Vec<u8>)> {
        let removed = self.cache.remove_batch(keys);
        self.sync_assignments();
        removed
    }

    fn apply_origin_miss_batch(&mut self, items: &[(String, Vec<u8>)]) {
        if let Some(dp_cache) = self.dp_cache.as_ref() {
            let _ = dp_cache.replace_with_batch(items, items.len());
            if self.origin.reset_frequency_estimator {
                dp_cache.reset_frequency_state();
            }
        } else {
            self.cache.put_batch(items);
        }
        self.sync_assignments();
    }
}

struct Simulator {
    seed: u64,
    run_id: String,
    experiment_id: String,
    topology: String,
    total_cache_size: Option<usize>,
    cache_split: String,
    promotion_threshold: Option<usize>,
    promotion_batch_size: Option<usize>,
    modeled_item_size: usize,
    origin_name: String,
    mode: OriginMode,
    report_mode: ReportMode,
    rng: StdRng,
    nodes: Vec<SimNode>,
    pending_misses: Vec<String>,
    pending_seen: HashSet<String>,
    miss_batch_size: usize,
    replay_start_offset: usize,
    preloaded_entries: usize,
    checkpoint_interval: Option<usize>,
    checkpoints: Vec<Checkpoint>,
    user_requests: usize,
    aggregate_hits: usize,
    aggregate_misses: usize,
}

impl Simulator {
    fn replay(&mut self, items: &[String]) {
        for item in items {
            self.user_requests += 1;
            match self.mode {
                OriginMode::Plain => self.replay_plain(item),
                OriginMode::PirFull | OriginMode::PirSubset => self.replay_pir(item),
            }
            self.maybe_record_checkpoint();
        }
    }

    fn maybe_record_checkpoint(&mut self) {
        let Some(interval) = self.checkpoint_interval else {
            return;
        };
        if interval == 0 || self.user_requests % interval != 0 {
            return;
        }
        self.checkpoints.push(Checkpoint {
            requests: self.user_requests,
            hits: self.aggregate_hits,
            misses: self.aggregate_misses,
            hit_rate_percent: percent(self.aggregate_hits, self.user_requests),
        });
    }

    fn replay_plain(&mut self, item: &str) {
        let key = cache_key(&self.origin_name, item);
        let mut hit_at = None;
        let mut value = None;

        for (idx, node) in self.nodes.iter().enumerate() {
            if let Some(bytes) = node.cache.get(&key) {
                hit_at = Some(idx);
                value = Some(bytes);
                break;
            }
        }

        match hit_at {
            Some(idx) => {
                self.aggregate_hits += 1;
                let bytes = value.unwrap_or_else(|| payload_for(item));
                for downstream_idx in 0..idx {
                    self.nodes[downstream_idx].cache.put(&key, &bytes);
                    self.nodes[downstream_idx].sync_assignments();
                }
            }
            None => {
                self.aggregate_misses += 1;
                let bytes = payload_for(item);
                for idx in (0..self.nodes.len()).rev() {
                    self.nodes[idx].cache.put(&key, &bytes);
                    self.nodes[idx].sync_assignments();
                }
            }
        }
    }

    fn replay_pir(&mut self, item: &str) {
        let key = cache_key(&self.origin_name, item);
        let hit_at = self.nodes.iter().position(|node| node.contains(&key));

        match hit_at {
            Some(idx) => {
                self.aggregate_hits += 1;
                self.nodes[idx].manual.requests += 1;
                self.nodes[idx].manual.hits += 1;
                self.ingest_report(idx, item);
            }
            None => {
                self.aggregate_misses += 1;
                let terminal = self.nodes.len() - 1;
                self.nodes[terminal].manual.requests += 1;
                self.nodes[terminal].manual.misses += 1;
                self.record_encrypted_miss(item);
            }
        }
    }

    fn ingest_report(&mut self, node_idx: usize, item: &str) {
        let Some(report) = self.build_report(node_idx, item) else {
            return;
        };

        if let Some(dp_cache) = self.nodes[node_idx].dp_cache.as_ref() {
            dp_cache.add_report(report.clone());
        }

        if node_idx == 0 {
            return;
        }

        let child_name = self.nodes[node_idx - 1].name.clone();
        let ready = self.nodes[node_idx]
            .promotion_tracker
            .as_ref()
            .map(|tracker| tracker.record_report(&child_name, &report))
            .unwrap_or(false);
        if ready {
            self.flush_promotion(node_idx, node_idx - 1, &child_name);
        }
    }

    fn build_report(&mut self, node_idx: usize, item: &str) -> Option<Vec<u8>> {
        let node = &self.nodes[node_idx];
        let domain_size = report_domain_size(&node.origin, node.capacity);
        let target_idx = *node.assignments.get(item)?;

        match self.mode {
            OriginMode::PirFull => Some(match self.report_mode {
                ReportMode::Clean => single_bit_report(target_idx, domain_size),
                ReportMode::Oue => {
                    let epsilon = node.origin.dp_epsilon.unwrap_or(1.0);
                    perturb_oue_single(target_idx, domain_size, epsilon, 1, &mut self.rng)
                }
            }),
            OriginMode::PirSubset => {
                let epsilon = node.origin.dp_epsilon.unwrap_or(1.0);
                let rounds = node.origin.pir_subset_rounds.max(1);
                Some(perturb_oue_single(
                    target_idx,
                    domain_size,
                    epsilon,
                    rounds,
                    &mut self.rng,
                ))
            }
            OriginMode::Plain => None,
        }
    }

    fn flush_promotion(&mut self, source_idx: usize, child_idx: usize, child_name: &str) {
        let Some(tracker) = self.nodes[source_idx].promotion_tracker.clone() else {
            return;
        };
        tracker.sync_active_indices(self.nodes[source_idx].assignments.values().copied());
        let selected = tracker.rank_top_items(
            child_name,
            &self.nodes[source_idx].assignments,
            tracker.batch_size,
        );
        if selected.is_empty() {
            tracker.reset_child(child_name);
            return;
        }

        let target_idx = match self.nodes[source_idx].origin.pir_promotion_mode {
            PromotionMode::CascadeDown => child_idx,
            PromotionMode::PromoteToEdge => 0,
        };

        let mut batch = Vec::new();
        for item in selected {
            let key = cache_key(&self.origin_name, &item);
            if let Some(value) = self.nodes[source_idx].value_for(&key) {
                batch.push((key, value));
            }
        }
        if batch.is_empty() {
            tracker.reset_child(child_name);
            return;
        }

        let moved_from_source = if matches!(
            self.nodes[source_idx].origin.pir_promotion_mode,
            PromotionMode::PromoteToEdge
        ) && target_idx != source_idx
        {
            let keys = batch.iter().map(|(key, _)| key.clone()).collect::<Vec<_>>();
            let removed = self.nodes[source_idx].remove_items(&keys);
            if let Some(dp_cache) = self.nodes[source_idx].dp_cache.as_ref() {
                if self.nodes[source_idx].origin.reset_frequency_estimator {
                    dp_cache.reset_frequency_state();
                }
            }
            removed.len()
        } else {
            0
        };
        let evicted = self.nodes[target_idx].put_items(&batch);
        self.nodes[source_idx].manual.promotions_sent += 1;
        self.nodes[source_idx].manual.promotion_items += batch.len();
        tracker.reset_child(child_name);
        let _ = moved_from_source;

        if matches!(
            self.nodes[source_idx].origin.pir_promotion_mode,
            PromotionMode::PromoteToEdge
        ) {
            self.spill_evictions_upstream(target_idx, evicted);
        }
    }

    fn spill_evictions_upstream(&mut self, node_idx: usize, evictees: Vec<(String, Vec<u8>)>) {
        if evictees.is_empty() {
            return;
        }
        let upstream_idx = node_idx + 1;
        if upstream_idx >= self.nodes.len() {
            self.nodes[node_idx].manual.eviction_spill_items += evictees.len();
            return;
        }
        self.nodes[node_idx].manual.eviction_spill_items += evictees.len();
        let next_evictees = self.nodes[upstream_idx].put_items(&evictees);
        if let Some(dp_cache) = self.nodes[upstream_idx].dp_cache.as_ref() {
            if self.nodes[upstream_idx].origin.reset_frequency_estimator {
                dp_cache.reset_frequency_state();
            }
        }
        self.spill_evictions_upstream(upstream_idx, next_evictees);
    }

    fn record_encrypted_miss(&mut self, item: &str) {
        if !self.pending_seen.insert(item.to_string()) {
            return;
        }
        self.pending_misses.push(item.to_string());
        if self.pending_misses.len() < self.miss_batch_size {
            return;
        }

        let batch = self
            .pending_misses
            .drain(..)
            .map(|item| (cache_key(&self.origin_name, &item), payload_for(&item)))
            .collect::<Vec<_>>();
        self.pending_seen.clear();

        let terminal = self.nodes.len() - 1;
        self.nodes[terminal].next_batch_id += 1;
        self.nodes[terminal].manual.origin_miss_batches += 1;
        self.nodes[terminal].manual.origin_miss_items += batch.len();
        self.nodes[terminal].apply_origin_miss_batch(&batch);
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    let items = load_trace_items(&args)?;
    if items.is_empty() {
        return Err("trace produced no item ids".into());
    }

    let mut simulator = build_simulator(&args, &items)?;
    let replay_start = simulator.replay_start_offset.min(items.len());
    let replay_end = match args.max_requests {
        Some(limit) => replay_start.saturating_add(limit).min(items.len()),
        None => items.len(),
    };
    if replay_start >= replay_end {
        return Err(format!(
            "no replay items remain after preload skipped {} trace rows; use a longer trace or reduce preload",
            replay_start
        )
        .into());
    }

    let replay_start_time = Instant::now();
    simulator.replay(&items[replay_start..replay_end]);
    let replay_elapsed = replay_start_time.elapsed();
    write_summary(&simulator, args.output.as_ref(), replay_elapsed)?;
    if let Some(path) = args.checkpoint_output.as_ref() {
        write_checkpoints(&simulator, path)?;
    }
    Ok(())
}

fn build_simulator(
    args: &Args,
    trace_items: &[String],
) -> Result<Simulator, Box<dyn std::error::Error>> {
    let config_path = args.config.to_string_lossy().to_string();
    let discovered_nodes = discover_node_names(&args.config)?;

    let (chain_names, node_configs): (Vec<String>, Vec<CDNConfig>) = if discovered_nodes.is_empty()
    {
        let cfg = ConfigParser::load_cdn_config(&config_path)?;
        (vec!["cdn".to_string()], vec![cfg])
    } else {
        let seed_name = args.entry_node.clone().unwrap_or_else(|| {
            infer_entry_name_from_file(&args.config).unwrap_or_else(|| "edge".to_string())
        });
        let seed = ConfigParser::load_cdn_config_for_node(&config_path, Some(&seed_name))?;
        let chain_names = topology_chain(&seed, args.entry_node.as_deref())?;
        let mut cfgs = Vec::new();
        for node_name in &chain_names {
            cfgs.push(ConfigParser::load_cdn_config_for_node(
                &config_path,
                Some(node_name),
            )?);
        }
        (chain_names, cfgs)
    };

    let mut nodes = Vec::new();
    let mut effective_mode = None;
    for (idx, cfg) in node_configs.iter().enumerate() {
        let origin = cfg
            .origins
            .iter()
            .find(|origin| origin.name == args.origin)
            .cloned()
            .ok_or_else(|| format!("origin '{}' not found in config", args.origin))?;
        let origin = apply_mode_overrides(origin, args);
        let capacity = cfg.max_cache_entries.min(origin.cache_capacity).max(1);
        effective_mode.get_or_insert(origin.mode);
        let node_cfg = cfg
            .topology_nodes
            .iter()
            .find(|node| node.name == chain_names[idx]);
        let mut sim_node = build_node(&chain_names[idx], origin, capacity, cfg, node_cfg)?;
        if matches!(
            args.preload,
            PreloadMode::TraceHead | PreloadMode::Sequential
        ) {
            preload_node(&mut sim_node, idx, &nodes, trace_items, args.preload);
        }
        nodes.push(sim_node);
    }

    let mode = effective_mode.unwrap_or(OriginMode::Plain);
    let report_mode = if matches!(mode, OriginMode::PirSubset) {
        ReportMode::Oue
    } else {
        args.report_mode
    };
    let replay_start_offset = match args.preload {
        PreloadMode::TraceHead => trace_head_replay_offset(
            trace_items,
            nodes.iter().map(|node| node.capacity).sum::<usize>(),
        ),
        PreloadMode::None | PreloadMode::Sequential => 0,
    };
    let preloaded_entries = nodes
        .iter()
        .map(|node| node.cache.snapshot_entries().len())
        .sum();
    let terminal = nodes
        .last()
        .ok_or("simulator needs at least one CDN node")?;
    let miss_batch_size = if mode.is_pir() {
        compute_batch_size(
            terminal.origin.miss_batch_fraction.unwrap_or(0.25),
            terminal.capacity as u64,
        )?
        .max(1)
    } else {
        1
    };

    Ok(Simulator {
        seed: args.seed,
        run_id: args.run_id.clone(),
        experiment_id: args.experiment_id.clone(),
        topology: args.topology.clone(),
        total_cache_size: args.total_cache_size,
        cache_split: args.cache_split.clone(),
        promotion_threshold: args.promotion_threshold,
        promotion_batch_size: args.promotion_batch_size,
        modeled_item_size: args.modeled_item_size,
        origin_name: args.origin.clone(),
        mode,
        report_mode,
        rng: StdRng::seed_from_u64(args.seed),
        nodes,
        pending_misses: Vec::new(),
        pending_seen: HashSet::new(),
        miss_batch_size,
        replay_start_offset,
        preloaded_entries,
        checkpoint_interval: args.checkpoint_interval,
        checkpoints: Vec::new(),
        user_requests: 0,
        aggregate_hits: 0,
        aggregate_misses: 0,
    })
}

fn build_node(
    name: &str,
    mut origin: OriginConfig,
    capacity: usize,
    cfg: &CDNConfig,
    node_cfg: Option<&cdn::config::CDNNodeConfig>,
) -> Result<SimNode, Box<dyn std::error::Error>> {
    origin.cache_capacity = capacity;
    if origin.mode.is_pir() {
        origin.pir_enabled = true;
        let catalog_size = origin.pir_catalog_size.unwrap_or(capacity as u64);
        origin.pir_catalog_size = Some(catalog_size);
        origin.dp_domain_size.get_or_insert(catalog_size);
        origin.cache_type = CacheType::DPLFU;
    }

    let (cache, dp_cache): (Arc<dyn Cache>, Option<Arc<DPLFUCache>>) = match origin.cache_type {
        CacheType::LRU => (
            Arc::new(LRUCache::new(capacity, cfg.default_ttl_seconds)),
            None,
        ),
        CacheType::LFU => (
            Arc::new(LFUCache::new(capacity, cfg.default_ttl_seconds)),
            None,
        ),
        CacheType::DPLFU => {
            let epsilon = origin.dp_epsilon.unwrap_or(1.0);
            let domain_size = report_domain_size(&origin, capacity);
            let rounds = if matches!(origin.mode, OriginMode::PirSubset) {
                origin.pir_subset_rounds.max(1)
            } else {
                1
            };
            let mapper = if origin.mode.is_pir() {
                "PirSlot"
            } else {
                "HashMap"
            };
            let dp = Arc::new(DPLFUCache::new_with_logger_and_reset_policy(
                capacity,
                cfg.default_ttl_seconds,
                epsilon,
                domain_size,
                mapper,
                rounds,
                origin.reset_frequency_estimator,
                None,
            ));
            (dp.clone() as Arc<dyn Cache>, Some(dp))
        }
    };

    let promotion_tracker = match (origin.mode.is_pir(), origin.dp_epsilon, node_cfg) {
        (true, Some(epsilon), Some(node))
            if node.pir_promotion_threshold > 0 && node.pir_promotion_batch_size > 0 =>
        {
            let domain_size = report_domain_size(&origin, capacity);
            let rounds = if matches!(origin.mode, OriginMode::PirSubset) {
                origin.pir_subset_rounds.max(1)
            } else {
                1
            };
            Some(Arc::new(PromotionTracker::new_with_reset_policy(
                epsilon,
                domain_size,
                rounds,
                node.pir_promotion_threshold,
                node.pir_promotion_batch_size,
                origin.reset_frequency_estimator,
            )))
        }
        _ => None,
    };

    Ok(SimNode {
        name: name.to_string(),
        origin,
        capacity,
        cache,
        dp_cache,
        promotion_tracker,
        assignments: HashMap::new(),
        manual: ManualStats::default(),
        next_batch_id: 1,
    })
}

fn report_domain_size(origin: &OriginConfig, capacity: usize) -> u64 {
    origin
        .pir_catalog_size
        .or(origin.dp_domain_size)
        .unwrap_or(capacity as u64)
}

fn apply_mode_overrides(mut origin: OriginConfig, args: &Args) -> OriginConfig {
    match args.mode {
        SimMode::Auto => {}
        SimMode::Plain => {
            origin.mode = OriginMode::Plain;
            origin.pir_enabled = false;
            origin.pir_modes = None;
            origin.request_on_miss = None;
            if matches!(origin.cache_type, CacheType::DPLFU) {
                origin.cache_type = CacheType::LFU;
            }
        }
        SimMode::PirFull => {
            origin.mode = OriginMode::PirFull;
            origin.pir_enabled = true;
            origin.pir_modes = Some(vec![PirMode::Full]);
            origin.request_on_miss = Some(RequestOnMissMode::EncryptedRequest);
            origin.cache_type = CacheType::DPLFU;
            origin.dp_epsilon.get_or_insert(1.0);
            origin.miss_batch_fraction.get_or_insert(0.25);
        }
        SimMode::PirSubset => {
            origin.mode = OriginMode::PirSubset;
            origin.pir_enabled = true;
            origin.pir_modes = Some(vec![PirMode::Subset]);
            origin.request_on_miss = Some(RequestOnMissMode::EncryptedRequest);
            origin.cache_type = CacheType::DPLFU;
            origin.dp_epsilon.get_or_insert(1.0);
            origin.miss_batch_fraction.get_or_insert(0.25);
            origin.pir_subset_rounds = origin.pir_subset_rounds.max(1);
        }
    }

    if let Some(cache_type) = args.cache_type {
        origin.cache_type = match cache_type {
            SimCacheType::Lru => CacheType::LRU,
            SimCacheType::Lfu => CacheType::LFU,
            SimCacheType::Dplfu => CacheType::DPLFU,
        };
    }
    origin
}

fn preload_node(
    node: &mut SimNode,
    node_idx: usize,
    previous_nodes: &[SimNode],
    trace_items: &[String],
    mode: PreloadMode,
) {
    let already_used = previous_nodes
        .iter()
        .flat_map(|node| node.assignments.keys().cloned())
        .collect::<HashSet<_>>();
    let mut selected = Vec::new();
    let mut seen = already_used;

    match mode {
        PreloadMode::None => {}
        PreloadMode::TraceHead => {
            for item in trace_items {
                if seen.insert(item.clone()) {
                    selected.push(item.clone());
                    if selected.len() >= node.capacity {
                        break;
                    }
                }
            }
        }
        PreloadMode::Sequential => {
            let start = previous_nodes
                .iter()
                .map(|node| node.capacity)
                .sum::<usize>()
                + 1;
            for id in start..start + node.capacity {
                selected.push(id.to_string());
            }
        }
    }

    for item in selected {
        let key = cache_key(&node.origin.name, &item);
        node.cache.put(&key, &payload_for(&item));
    }
    node.cache.reset_stats();
    node.sync_assignments();
    let _ = node_idx;
}

fn trace_head_replay_offset(trace_items: &[String], desired_unique_items: usize) -> usize {
    if desired_unique_items == 0 {
        return 0;
    }
    let mut seen = HashSet::new();
    for (idx, item) in trace_items.iter().enumerate() {
        if seen.insert(item) && seen.len() >= desired_unique_items {
            return idx + 1;
        }
    }
    trace_items.len()
}

fn load_trace_items(args: &Args) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let file = File::open(&args.trace)?;
    let reader = BufReader::new(file);
    let mut items = Vec::new();
    let mut item_idx = args.item_column_index;

    for line in reader.lines() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let fields = split_csv_line(trimmed);
        if fields.is_empty() {
            continue;
        }
        if item_idx.is_none() {
            let normalized = fields
                .iter()
                .map(|field| field.trim().trim_start_matches('#').trim().to_string())
                .collect::<Vec<_>>();
            if let Some(pos) = normalized
                .iter()
                .position(|field| field == &args.item_column)
            {
                item_idx = Some(pos);
                continue;
            }
            if trimmed.starts_with('#') || normalized.iter().any(|field| field == "item_id") {
                continue;
            }
        }
        let idx = item_idx.unwrap_or(0);
        if let Some(value) = fields.get(idx) {
            let value = value.trim();
            if !value.is_empty() {
                items.push(value.to_string());
            }
        }
    }

    Ok(items)
}

fn split_csv_line(line: &str) -> Vec<String> {
    line.split(',')
        .map(|part| part.trim().to_string())
        .collect()
}

fn discover_node_names(path: &PathBuf) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let file = File::open(path)?;
    let reader = BufReader::new(file);
    let mut nodes = Vec::new();
    for line in reader.lines() {
        let line = line?;
        let trimmed = line.trim();
        if let Some(section) = trimmed.strip_prefix("[cdn_node.") {
            if let Some(name) = section.strip_suffix(']') {
                nodes.push(name.trim().to_string());
            }
        }
    }
    Ok(nodes)
}

fn infer_entry_name_from_file(path: &PathBuf) -> Option<String> {
    let config_path = path.to_string_lossy().to_string();
    let nodes = discover_node_names(path).ok()?;
    for node in &nodes {
        if let Ok(cfg) = ConfigParser::load_cdn_config_for_node(&config_path, Some(node)) {
            return topology_chain(&cfg, None)
                .ok()
                .and_then(|chain| chain.first().cloned());
        }
    }
    None
}

fn topology_chain(
    cfg: &CDNConfig,
    requested_entry: Option<&str>,
) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    if cfg.topology_nodes.is_empty() {
        return Ok(vec!["cdn".to_string()]);
    }

    let referenced = cfg
        .topology_nodes
        .iter()
        .filter_map(|node| node.upstream_cdn.as_deref())
        .collect::<HashSet<_>>();
    let entry = match requested_entry {
        Some(name) => name.to_string(),
        None => {
            let entries = cfg
                .topology_nodes
                .iter()
                .filter(|node| !referenced.contains(node.name.as_str()))
                .collect::<Vec<_>>();
            if entries.len() != 1 {
                return Err("could not infer a unique entry node; pass --entry-node".into());
            }
            entries[0].name.clone()
        }
    };

    let mut chain = Vec::new();
    let mut current = Some(entry);
    while let Some(name) = current {
        let node = cfg
            .topology_nodes
            .iter()
            .find(|candidate| candidate.name == name)
            .ok_or_else(|| format!("unknown CDN node '{}'", name))?;
        chain.push(node.name.clone());
        current = node.upstream_cdn.clone();
    }
    Ok(chain)
}

fn write_summary(
    simulator: &Simulator,
    output: Option<&PathBuf>,
    replay_elapsed: Duration,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut rows = Vec::new();
    rows.push("experiment_id,run_id,seed,topology,total_cache_size,cache_split,mode,origin,node,requests,hits,misses,evictions,expired_entries,resident_entries,hit_rate_percent,promotions_sent,promotion_items,eviction_spill_items,miss_batches,miss_batch_items,epsilon,miss_batch_fraction,subset_rounds,promotion_threshold,promotion_batch_size,report_mode,miss_batch_size,client_request_bytes,client_response_bytes,metadata_download_bytes,dp_report_upload_bytes,encrypted_miss_request_bytes,encrypted_miss_response_bytes,internal_miss_batch_bytes,promotion_bytes,eviction_spill_bytes,total_modeled_bytes,bytes_per_request,sim_elapsed_ms".to_string());

    println!(
        "mode={} origin={} requests={} aggregate_hits={} aggregate_misses={} aggregate_hit_rate={:.2}% preloaded_entries={} replay_start_offset={} report_mode={:?} miss_batch_size={}",
        simulator.mode.as_str(),
        simulator.origin_name,
        simulator.user_requests,
        simulator.aggregate_hits,
        simulator.aggregate_misses,
        percent(simulator.aggregate_hits, simulator.user_requests),
        simulator.preloaded_entries,
        simulator.replay_start_offset,
        simulator.report_mode,
        simulator.miss_batch_size
    );

    let mut aggregate_comm = ModeledCommunication::default();
    for node in &simulator.nodes {
        let cache_stats = node.cache.get_stats();
        let (requests, hits, misses, hit_rate) =
            displayed_stats(simulator.mode, &node.manual, &cache_stats);
        let resident = node.cache.snapshot_entries().len();
        let communication = modeled_node_communication(simulator, node, requests, hits, misses);
        aggregate_comm.add(&communication);
        let total_modeled_bytes = communication.total_bytes();
        let bytes_per_request = if requests == 0 {
            0.0
        } else {
            total_modeled_bytes as f64 / requests as f64
        };
        println!(
            "node={} requests={} hits={} misses={} hit_rate={:.2}% evictions={} resident={} miss_batches={} miss_batch_items={} promotions={} promotion_items={} modeled_bytes={} cache_type={:?} capacity={} epsilon={:?} subset_rounds={} miss_batch_fraction={:?} reset_frequency_estimator={}",
            node.name,
            requests,
            hits,
            misses,
            hit_rate,
            cache_stats.evictions,
            resident,
            node.manual.origin_miss_batches,
            node.manual.origin_miss_items,
            node.manual.promotions_sent,
            node.manual.promotion_items,
            total_modeled_bytes,
            node.origin.cache_type,
            node.capacity,
            node.origin.dp_epsilon,
            node.origin.pir_subset_rounds,
            node.origin.miss_batch_fraction,
            node.origin.reset_frequency_estimator
        );
        rows.push(
            vec![
                simulator.experiment_id.clone(),
                simulator.run_id.clone(),
                simulator.seed.to_string(),
                simulator.topology.clone(),
                simulator
                    .total_cache_size
                    .map(|value| value.to_string())
                    .unwrap_or_default(),
                simulator.cache_split.clone(),
                simulator.mode.as_str().to_string(),
                simulator.origin_name.clone(),
                node.name.clone(),
                requests.to_string(),
                hits.to_string(),
                misses.to_string(),
                cache_stats.evictions.to_string(),
                cache_stats.expired_entries.to_string(),
                resident.to_string(),
                format!("{:.2}", hit_rate),
                node.manual.promotions_sent.to_string(),
                node.manual.promotion_items.to_string(),
                node.manual.eviction_spill_items.to_string(),
                node.manual.origin_miss_batches.to_string(),
                node.manual.origin_miss_items.to_string(),
                node.origin
                    .dp_epsilon
                    .map(|value| value.to_string())
                    .unwrap_or_default(),
                node.origin
                    .miss_batch_fraction
                    .map(|value| value.to_string())
                    .unwrap_or_default(),
                node.origin.pir_subset_rounds.to_string(),
                simulator
                    .promotion_threshold
                    .map(|value| value.to_string())
                    .unwrap_or_default(),
                simulator
                    .promotion_batch_size
                    .map(|value| value.to_string())
                    .unwrap_or_default(),
                format!("{:?}", simulator.report_mode),
                simulator.miss_batch_size.to_string(),
                communication.client_request_bytes.to_string(),
                communication.client_response_bytes.to_string(),
                communication.metadata_download_bytes.to_string(),
                communication.dp_report_upload_bytes.to_string(),
                communication.encrypted_miss_request_bytes.to_string(),
                communication.encrypted_miss_response_bytes.to_string(),
                communication.internal_miss_batch_bytes.to_string(),
                communication.promotion_bytes.to_string(),
                communication.eviction_spill_bytes.to_string(),
                total_modeled_bytes.to_string(),
                format!("{:.3}", bytes_per_request),
                format!("{:.3}", replay_elapsed.as_secs_f64() * 1000.0),
            ]
            .join(","),
        );
    }

    let aggregate_modeled_bytes = aggregate_comm.total_bytes();
    let aggregate_bytes_per_request = if simulator.user_requests == 0 {
        0.0
    } else {
        aggregate_modeled_bytes as f64 / simulator.user_requests as f64
    };
    rows.push(
        vec![
            simulator.experiment_id.clone(),
            simulator.run_id.clone(),
            simulator.seed.to_string(),
            simulator.topology.clone(),
            simulator
                .total_cache_size
                .map(|value| value.to_string())
                .unwrap_or_default(),
            simulator.cache_split.clone(),
            simulator.mode.as_str().to_string(),
            simulator.origin_name.clone(),
            "aggregate".to_string(),
            simulator.user_requests.to_string(),
            simulator.aggregate_hits.to_string(),
            simulator.aggregate_misses.to_string(),
            "0".to_string(),
            "0".to_string(),
            simulator
                .nodes
                .iter()
                .map(|node| node.cache.snapshot_entries().len())
                .sum::<usize>()
                .to_string(),
            format!(
                "{:.2}",
                percent(simulator.aggregate_hits, simulator.user_requests)
            ),
            "0".to_string(),
            "0".to_string(),
            "0".to_string(),
            simulator
                .nodes
                .iter()
                .map(|node| node.manual.origin_miss_batches)
                .sum::<usize>()
                .to_string(),
            simulator
                .nodes
                .iter()
                .map(|node| node.manual.origin_miss_items)
                .sum::<usize>()
                .to_string(),
            simulator
                .nodes
                .iter()
                .find_map(|node| node.origin.dp_epsilon)
                .map(|value| value.to_string())
                .unwrap_or_default(),
            simulator
                .nodes
                .iter()
                .find_map(|node| node.origin.miss_batch_fraction)
                .map(|value| value.to_string())
                .unwrap_or_default(),
            simulator
                .nodes
                .first()
                .map(|node| node.origin.pir_subset_rounds)
                .unwrap_or(1)
                .to_string(),
            simulator
                .promotion_threshold
                .map(|value| value.to_string())
                .unwrap_or_default(),
            simulator
                .promotion_batch_size
                .map(|value| value.to_string())
                .unwrap_or_default(),
            format!("{:?}", simulator.report_mode),
            simulator.miss_batch_size.to_string(),
            aggregate_comm.client_request_bytes.to_string(),
            aggregate_comm.client_response_bytes.to_string(),
            aggregate_comm.metadata_download_bytes.to_string(),
            aggregate_comm.dp_report_upload_bytes.to_string(),
            aggregate_comm.encrypted_miss_request_bytes.to_string(),
            aggregate_comm.encrypted_miss_response_bytes.to_string(),
            aggregate_comm.internal_miss_batch_bytes.to_string(),
            aggregate_comm.promotion_bytes.to_string(),
            aggregate_comm.eviction_spill_bytes.to_string(),
            aggregate_modeled_bytes.to_string(),
            format!("{:.3}", aggregate_bytes_per_request),
            format!("{:.3}", replay_elapsed.as_secs_f64() * 1000.0),
        ]
        .join(","),
    );

    if let Some(path) = output {
        let file = File::create(path)?;
        let mut writer = BufWriter::new(file);
        for row in rows {
            writeln!(writer, "{}", row)?;
        }
    }

    Ok(())
}

fn write_checkpoints(
    simulator: &Simulator,
    output: &PathBuf,
) -> Result<(), Box<dyn std::error::Error>> {
    let file = File::create(output)?;
    let mut writer = BufWriter::new(file);
    writeln!(
        writer,
        "experiment_id,run_id,seed,topology,total_cache_size,cache_split,mode,origin,epsilon,miss_batch_fraction,subset_rounds,requests,aggregate_hits,aggregate_misses,aggregate_hit_rate_percent"
    )?;
    let epsilon = simulator
        .nodes
        .iter()
        .find_map(|n| n.origin.dp_epsilon)
        .map(|v| v.to_string())
        .unwrap_or_default();
    let miss_batch_fraction = simulator
        .nodes
        .iter()
        .find_map(|n| n.origin.miss_batch_fraction)
        .map(|v| v.to_string())
        .unwrap_or_default();
    let subset_rounds = simulator
        .nodes
        .first()
        .map(|n| n.origin.pir_subset_rounds)
        .unwrap_or(1)
        .to_string();
    for checkpoint in &simulator.checkpoints {
        writeln!(
            writer,
            "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{:.2}",
            simulator.experiment_id,
            simulator.run_id,
            simulator.seed,
            simulator.topology,
            simulator
                .total_cache_size
                .map(|value| value.to_string())
                .unwrap_or_default(),
            simulator.cache_split,
            simulator.mode.as_str(),
            simulator.origin_name,
            epsilon,
            miss_batch_fraction,
            subset_rounds,
            checkpoint.requests,
            checkpoint.hits,
            checkpoint.misses,
            checkpoint.hit_rate_percent
        )?;
    }
    Ok(())
}

fn modeled_node_communication(
    simulator: &Simulator,
    node: &SimNode,
    requests: usize,
    hits: usize,
    misses: usize,
) -> ModeledCommunication {
    let item_size = simulator
        .modeled_item_size
        .max(node.origin.pir_item_size.unwrap_or(0));
    let report_bytes = report_domain_size(&node.origin, node.capacity).div_ceil(8) as usize;
    let metadata_bytes = MODELED_META_BASE_BYTES
        + node
            .cache
            .snapshot_entries()
            .len()
            .saturating_mul(MODELED_META_ENTRY_BYTES);

    match simulator.mode {
        OriginMode::Plain => ModeledCommunication {
            client_request_bytes: requests.saturating_mul(MODELED_HTTP_GET_BYTES),
            client_response_bytes: hits
                .saturating_add(misses)
                .saturating_mul(MODELED_HTTP_RESPONSE_OVERHEAD_BYTES + item_size),
            ..ModeledCommunication::default()
        },
        OriginMode::PirFull | OriginMode::PirSubset => ModeledCommunication {
            client_request_bytes: hits.saturating_mul(MODELED_HTTP_POST_OVERHEAD_BYTES),
            client_response_bytes: hits
                .saturating_mul(MODELED_HTTP_RESPONSE_OVERHEAD_BYTES + item_size),
            metadata_download_bytes: hits.saturating_mul(metadata_bytes),
            dp_report_upload_bytes: hits.saturating_mul(report_bytes),
            encrypted_miss_request_bytes: misses.saturating_mul(
                MODELED_HTTP_POST_OVERHEAD_BYTES + MODELED_ENCRYPTED_MISS_REQUEST_BODY_BYTES,
            ),
            encrypted_miss_response_bytes: misses.saturating_mul(
                MODELED_HTTP_RESPONSE_OVERHEAD_BYTES
                    + MODELED_ENCRYPTED_MISS_RESPONSE_OVERHEAD_BYTES
                    + item_size,
            ),
            internal_miss_batch_bytes: node.manual.origin_miss_items.saturating_mul(item_size)
                + node
                    .manual
                    .origin_miss_batches
                    .saturating_mul(MODELED_HTTP_POST_OVERHEAD_BYTES),
            promotion_bytes: node.manual.promotion_items.saturating_mul(item_size)
                + node
                    .manual
                    .promotions_sent
                    .saturating_mul(MODELED_HTTP_POST_OVERHEAD_BYTES),
            eviction_spill_bytes: node.manual.eviction_spill_items.saturating_mul(item_size),
        },
    }
}

fn displayed_stats(
    mode: OriginMode,
    manual: &ManualStats,
    cache_stats: &CacheStatistics,
) -> (usize, usize, usize, f64) {
    if mode.is_pir() {
        (
            manual.requests,
            manual.hits,
            manual.misses,
            percent(manual.hits, manual.requests),
        )
    } else {
        (
            cache_stats.total_requests,
            cache_stats.hits,
            cache_stats.misses,
            cache_stats.hit_rate(),
        )
    }
}

fn cache_key(origin: &str, item: &str) -> String {
    format!("/{}/item/{}", origin, item)
}

fn item_id_from_cache_key(key: &str) -> &str {
    key.rsplit('/').next().unwrap_or(key)
}

fn payload_for(item: &str) -> Vec<u8> {
    format!("sim-value:{}", item).into_bytes()
}

fn single_bit_report(domain_index: u64, domain_size: u64) -> Vec<u8> {
    let mut out = vec![0u8; ((domain_size as usize) + 7) / 8];
    if domain_index < domain_size {
        out[(domain_index / 8) as usize] |= 1u8 << (7 - (domain_index % 8) as u8);
    }
    out
}

fn perturb_oue_single(
    domain_index: u64,
    domain_size: u64,
    epsilon: f64,
    rounds: i32,
    rng: &mut StdRng,
) -> Vec<u8> {
    let oue = OUE::new_with_rounds(epsilon, domain_size, rounds);
    let d = domain_size as usize;
    let byte_count = d.div_ceil(8);
    let thr_q = (oue.q.clamp(0.0, 1.0) * 256.0) as u8;
    let thr_p = (oue.p.clamp(0.0, 1.0) * 256.0) as u8;
    let mut packed = vec![0u8; byte_count];

    for (byte_i, byte) in packed.iter_mut().enumerate() {
        let r = rng.next_u64();
        let mut out = 0u8;
        for bit in 0..8 {
            let i = byte_i * 8 + bit;
            if i >= d {
                break;
            }
            let u = ((r >> (bit * 8)) & 0xFF) as u8;
            if u < thr_q {
                out |= 1u8 << (7 - bit);
            }
        }
        *byte = out;
    }

    if domain_index < domain_size {
        let idx = domain_index as usize;
        let byte = idx >> 3;
        let mask = 0x80u8 >> (idx & 7);
        packed[byte] &= !mask;
        let u = (rng.next_u64() & 0xFF) as u8;
        if u < thr_p {
            packed[byte] |= mask;
        }
    }

    let rem = d & 7;
    if rem != 0 {
        packed[byte_count - 1] &= 0xFFu8.wrapping_shl(8 - rem as u32);
    }

    packed
}

fn percent(numer: usize, denom: usize) -> f64 {
    if denom == 0 {
        0.0
    } else {
        (numer as f64 / denom as f64) * 100.0
    }
}
