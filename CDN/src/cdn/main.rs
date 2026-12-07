//! `cdn_server` binary entry point. Responsible for:
//!   1. Parsing CLI args and the INI config.
//!   2. Building each origin's `OriginCache` (cache backend, PIR
//!      sidecar, promotion tracker, dedup sets).
//!   3. Accepting TCP connections and dispatching each request to
//!      the correct handler in `cdn::cdn::handlers`.
//!
//! All per-endpoint logic lives in handler modules; mode gating
//! lives in `cdn::cdn::origin_cache`. This file is deliberately
//! thin so the lifecycle (startup -> accept-loop -> dispatch) is
//! easy to read at a glance.

use std::cmp::min;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};

use cdn::cdn::cache::Cache;
use cdn::cdn::dp_cache::DPLFUCache;
use cdn::cdn::handlers::internal::{
    handle_cdn_batch_update, handle_cdn_eviction_update, handle_internal_snapshot,
    handle_internal_stats, handle_origin_batch_update,
};
use cdn::cdn::handlers::miss::handle_encrypted_miss;
use cdn::cdn::handlers::pir::{handle_pir_meta, handle_pir_query, handle_pir_setup};
use cdn::cdn::handlers::plain::handle_plain_get;
use cdn::cdn::handlers::report::handle_report_post;
use cdn::cdn::http_util::{read_http_request, text_response};
use cdn::cdn::lfu::LFUCache;
use cdn::cdn::lru::LRUCache;
use cdn::cdn::origin_cache::{sync_pir_state_from_cache, OriginCache};
use cdn::cdn::promotion::PromotionTracker;
use cdn::cdn::stats::StatsCsvWriter;
use cdn::cdn::topology::ServerRuntime;
use cdn::cdn::wire::decode_preload_db;
use cdn::encrypted_request::compute_batch_size;
use cdn::pir::PirOriginState;
use cdn::pir_sidecar::ManagedPirSidecar;
use cdn::{config::*, http::*, logger::Logger};
use clap::Parser;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};

#[derive(Parser, Debug)]
#[command(name = "cdn_server")]
#[command(about = "CDN server with configurable origin caches")]
struct CdnArgs {
    #[arg(default_value = "cdn.conf")]
    config: String,
    #[arg(long, short, default_value = "cache_stats.csv")]
    csv_file: String,
    #[arg(long)]
    cdn_node: Option<String>,
    #[arg(long)]
    preload_db: Option<String>,
    #[arg(long, short)]
    quiet: bool,
}

/// Routes one request/response pair. Handlers own their own error
/// shapes; this function's only job is URL-prefix matching so the
/// dispatch rules stay visible in one block.
async fn handle_client(
    mut stream: TcpStream,
    origin_lookup: Arc<HashMap<String, Arc<OriginCache>>>,
    runtime: Arc<ServerRuntime>,
    logger: Arc<Logger>,
    stats_writer: Arc<StatsCsvWriter>,
) {
    let (req, body) = match read_http_request(&mut stream).await {
        Some(request) => request,
        None => {
            logger.log("Invalid HTTP request received");
            return;
        }
    };

    logger.log(&format!("Request: {} {}", req.method, req.path));

    let resp = match (req.method.as_str(), req.path.as_str()) {
        ("GET", path) if path.starts_with("/pir/meta/") => {
            handle_pir_meta(&req, &origin_lookup, &runtime, &logger).await
        }
        ("POST", path) if path.starts_with("/pir/setup/") => {
            handle_pir_setup(&req, &body, &origin_lookup, &runtime, &logger).await
        }
        ("POST", path) if path.starts_with("/pir/query/") => {
            handle_pir_query(&req, &body, &origin_lookup, &runtime, &logger).await
        }
        ("POST", path) if path.starts_with("/miss/encrypted/") => {
            handle_encrypted_miss(&req, &body, &origin_lookup, &runtime).await
        }
        ("POST", path) if path.starts_with("/internal/origin-batch-update/") => {
            handle_origin_batch_update(&req, &body, &origin_lookup, &runtime, &logger)
        }
        ("POST", path) if path.starts_with("/internal/cdn-batch-update/") => {
            handle_cdn_batch_update(&req, &body, &origin_lookup, &runtime, &logger).await
        }
        ("POST", path) if path.starts_with("/internal/cdn-eviction-update/") => {
            handle_cdn_eviction_update(&req, &body, &origin_lookup, &runtime, &logger).await
        }
        ("GET", path) if path.starts_with("/internal/snapshot/") => {
            handle_internal_snapshot(&req, &origin_lookup)
        }
        ("GET", path) if path.starts_with("/internal/stats/") => {
            handle_internal_stats(&req, &origin_lookup, &runtime)
        }
        ("POST", _) => handle_report_post(&req, &body, &origin_lookup, &runtime, &logger).await,
        ("GET", _) => {
            handle_plain_get(&req, &origin_lookup, &runtime, &logger, &stats_writer).await
        }
        _ => text_response(
            405,
            "Method Not Allowed",
            "Only GET and POST are supported\n",
        ),
    };

    let out = serialize_http_response(&resp);
    let _ = stream.write_all(&out).await;
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = CdnArgs::parse();
    let config_path = args.config;
    let quiet = args.quiet;
    let cfg = ConfigParser::load_cdn_config_for_node(&config_path, args.cdn_node.as_deref())?;
    let node_name = cfg.effective_node_name().to_string();
    let active_node_cfg = cfg
        .topology_nodes
        .iter()
        .find(|node| node.name == node_name)
        .cloned();
    let stats_writer = Arc::new(StatsCsvWriter::new(&args.csv_file, &node_name)?);
    let preload_db =
        match args.preload_db {
            Some(path) => {
                let bytes = std::fs::read(&path)?;
                Some(decode_preload_db(&bytes).map_err(|err| {
                    format!("failed to decode preload database '{}': {}", path, err)
                })?)
            }
            None => None,
        };

    let mut origin_lookup: HashMap<String, Arc<OriginCache>> = HashMap::new();
    let mut origin_cache_storage: Vec<Arc<OriginCache>> = Vec::new();
    let mut _managed_sidecars: Vec<ManagedPirSidecar> = Vec::new();
    let mut managed_sidecar_specs: HashMap<(String, u16), (u64, usize)> = HashMap::new();

    // First pass: ensure a PIR sidecar exists for each PIR-enabled
    // origin's configured (host, port). Multiple origins can share a
    // sidecar as long as their catalog_size/item_size agree.
    for origin in &cfg.origins {
        if !origin.pir_enabled {
            continue;
        }
        let cache_capacity = min(cfg.max_cache_entries, origin.cache_capacity);
        let sidecar_host = origin
            .pir_sidecar_host
            .clone()
            .unwrap_or_else(|| "127.0.0.1".to_string());
        let sidecar_port = origin.pir_sidecar_port.unwrap_or(9091);
        let catalog_size = cache_capacity as u64;
        let item_size = origin.pir_item_size.unwrap_or(0);
        match managed_sidecar_specs.get(&(sidecar_host.clone(), sidecar_port)) {
            Some((existing_catalog_size, existing_item_size)) => {
                if *existing_catalog_size != catalog_size || *existing_item_size != item_size {
                    return Err(format!(
                        "PIR sidecar {}:{} was requested with conflicting shapes: existing catalog_size={} item_size={}, new catalog_size={} item_size={} for origin '{}'",
                        sidecar_host,
                        sidecar_port,
                        existing_catalog_size,
                        existing_item_size,
                        catalog_size,
                        item_size,
                        origin.name
                    )
                    .into());
                }
            }
            None => {
                let managed = ManagedPirSidecar::ensure(
                    &node_name,
                    &sidecar_host,
                    sidecar_port,
                    catalog_size,
                    item_size,
                    quiet,
                )?;
                managed_sidecar_specs.insert(
                    (sidecar_host, sidecar_port),
                    (managed.catalog_size(), managed.item_size()),
                );
                _managed_sidecars.push(managed);
            }
        }
    }

    // Second pass: build one OriginCache per origin.
    for origin in &cfg.origins {
        let cache_logger = Arc::new(Logger::new_with_verbose(
            &format!("cache_{}_{}.log", node_name, origin.name),
            !quiet,
        )?);
        let cache_capacity = min(cfg.max_cache_entries, origin.cache_capacity);
        let effective_pir_catalog_size = if origin.pir_enabled {
            let sidecar_host = origin
                .pir_sidecar_host
                .clone()
                .unwrap_or_else(|| "127.0.0.1".to_string());
            let sidecar_port = origin.pir_sidecar_port.unwrap_or(9091);
            managed_sidecar_specs
                .get(&(sidecar_host, sidecar_port))
                .map(|(catalog_size, _item_size)| *catalog_size)
        } else {
            origin.pir_catalog_size
        };
        let mut effective_origin = origin.clone();
        effective_origin.cache_capacity = cache_capacity;
        if origin.pir_enabled {
            effective_origin.pir_catalog_size = effective_pir_catalog_size;
            effective_origin.dp_domain_size = effective_pir_catalog_size;
        }

        // Config validation already ran during parsing; here we only
        // re-check the invariants that can drift via multi-tier
        // overrides (cache_capacity, pir_catalog_size, etc.).
        if effective_origin.cache_type == CacheType::DPLFU && effective_origin.dp_epsilon.is_none()
        {
            return Err(format!(
                "origin '{}' uses DPLFU on node '{}' but does not define dp_epsilon",
                effective_origin.name, node_name
            )
            .into());
        }
        if effective_origin.pir_enabled && effective_origin.cache_type != CacheType::DPLFU {
            return Err(format!(
                "origin '{}' is PIR-enabled on node '{}' but cache_type is {:?}; PIR tiers must use DPLFU",
                effective_origin.name, node_name, effective_origin.cache_type
            )
            .into());
        }

        let (cache, dp_cache_opt): (Arc<dyn Cache>, Option<Arc<DPLFUCache>>) =
            match effective_origin.cache_type {
                CacheType::LRU => (
                    Arc::new(LRUCache::new_with_logger(
                        cache_capacity,
                        cfg.default_ttl_seconds,
                        Some(cache_logger.clone()),
                    )),
                    None,
                ),
                CacheType::LFU => (
                    Arc::new(LFUCache::new_with_logger(
                        cache_capacity,
                        cfg.default_ttl_seconds,
                        Some(cache_logger.clone()),
                    )),
                    None,
                ),
                CacheType::DPLFU => {
                    let epsilon = effective_origin.dp_epsilon.unwrap();
                    let domain_size = if effective_origin.pir_enabled {
                        effective_pir_catalog_size
                            .or(effective_origin.dp_domain_size)
                            .unwrap_or(cache_capacity as u64)
                    } else {
                        effective_origin
                            .dp_domain_size
                            .unwrap_or(effective_origin.cache_capacity as u64)
                    };
                    // `rounds` only matters in PirSubset; for PirFull
                    // and the (currently unreachable) non-PIR DPLFU
                    // case, it is 1, which makes OUE::new_with_rounds
                    // equivalent to OUE::new.
                    let rounds = if matches!(effective_origin.mode, OriginMode::PirSubset) {
                        effective_origin.pir_subset_rounds.max(1)
                    } else {
                        1
                    };
                    let mapper_type = if effective_origin.pir_enabled {
                        "PirSlot"
                    } else {
                        "HashMap"
                    };
                    let dp_cache = Arc::new(DPLFUCache::new_with_logger_and_reset_policy(
                        cache_capacity,
                        cfg.default_ttl_seconds,
                        epsilon,
                        domain_size,
                        mapper_type,
                        rounds,
                        effective_origin.reset_frequency_estimator,
                        Some(cache_logger.clone()),
                    ));
                    (dp_cache.clone() as Arc<dyn Cache>, Some(dp_cache))
                }
            };

        if effective_origin.pir_enabled {
            if let Some(catalog_size) = effective_pir_catalog_size {
                if cache_capacity as u64 > catalog_size {
                    return Err(format!(
                        "origin '{}' effective cache capacity {} exceeds configured PIR catalog size {}",
                        origin.name, cache_capacity, catalog_size
                    ).into());
                }
            }
            if origin.request_on_miss.is_some() {
                let batch_size = compute_batch_size(
                    effective_origin.miss_batch_fraction.ok_or_else(|| {
                        format!(
                            "origin '{}' missing miss_batch_fraction",
                            effective_origin.name
                        )
                    })?,
                    effective_pir_catalog_size.ok_or_else(|| {
                        format!(
                            "origin '{}' missing effective PIR catalog size",
                            effective_origin.name
                        )
                    })?,
                )?;
                if batch_size > cache_capacity {
                    return Err(format!(
                        "origin '{}' miss batch size {} exceeds effective cache capacity {}",
                        origin.name, batch_size, cache_capacity
                    )
                    .into());
                }
            }
        }

        let pir_state = if effective_origin.pir_enabled {
            Some(Arc::new(PirOriginState::new(
                &effective_origin,
                cache_capacity,
            )?))
        } else {
            None
        };

        let origin_cache = Arc::new(OriginCache {
            config: effective_origin.clone(),
            cache,
            dp_cache: dp_cache_opt,
            pir_state,
            processed_batch_ids: Mutex::new(HashSet::new()),
            processed_promotion_batch_ids: Mutex::new(HashSet::new()),
            processed_eviction_batch_ids: Mutex::new(HashSet::new()),
            next_eviction_batch_id: AtomicU64::new(1),
            metadata_version: AtomicU64::new(1),
            last_pir_snapshot: Mutex::new(Vec::new()),
            promotion_batches_sent: AtomicU64::new(0),
            promotion_batches_received: AtomicU64::new(0),
            promotion_items_sent: AtomicU64::new(0),
            promotion_items_received: AtomicU64::new(0),
            eviction_batches_sent: AtomicU64::new(0),
            eviction_batches_received: AtomicU64::new(0),
            eviction_items_spilled_to_origin: AtomicU64::new(0),
            pir_query_successes: AtomicU64::new(0),
            encrypted_miss_terminal: AtomicU64::new(0),
            promotion_tracker: match (
                effective_origin.pir_enabled,
                effective_origin.dp_epsilon,
                effective_pir_catalog_size,
                active_node_cfg.as_ref(),
            ) {
                (true, Some(epsilon), Some(domain_size), Some(node_cfg))
                    if node_cfg.pir_promotion_threshold > 0
                        && node_cfg.pir_promotion_batch_size > 0 =>
                {
                    // Rounds plumbing for promotion mirrors the
                    // DP-LFU cache: PirSubset uses the configured
                    // rounds so the estimator's p/q match what the
                    // client produced; other modes stay at 1.
                    let rounds = if matches!(effective_origin.mode, OriginMode::PirSubset) {
                        effective_origin.pir_subset_rounds.max(1)
                    } else {
                        1
                    };
                    Some(Arc::new(PromotionTracker::new_with_reset_policy(
                        epsilon,
                        domain_size,
                        rounds,
                        node_cfg.pir_promotion_threshold,
                        node_cfg.pir_promotion_batch_size,
                        effective_origin.reset_frequency_estimator,
                    )))
                }
                _ => None,
            },
        });
        let mut preloaded_snapshot = false;
        if let Some((preload_origin_name, preload_entries)) = preload_db.as_ref() {
            if preload_origin_name == &effective_origin.name {
                for (key, value) in preload_entries {
                    origin_cache.cache.put(key, value);
                }
                if let Some(ref pir_state) = origin_cache.pir_state {
                    if let Err(err) = pir_state.force_load_snapshot(preload_entries) {
                        return Err(format!(
                            "failed to bulk-load PIR snapshot for origin '{}': {}",
                            effective_origin.name, err
                        )
                        .into());
                    }
                    if let Some(ref dp_cache) = origin_cache.dp_cache {
                        dp_cache.sync_report_indices(&pir_state.cache_key_assignments());
                    }
                    if let Some(ref tracker) = origin_cache.promotion_tracker {
                        tracker.sync_active_indices(
                            pir_state.cache_key_assignments().values().copied(),
                        );
                    }
                }
                *origin_cache.last_pir_snapshot.lock().unwrap() = preload_entries.clone();
                preloaded_snapshot = true;
                if !quiet {
                    println!(
                        "Preloaded {} cache entries for origin '{}' from local database",
                        preload_entries.len(),
                        effective_origin.name
                    );
                }
            }
        }
        if !preloaded_snapshot {
            sync_pir_state_from_cache(&origin_cache, &cache_logger);
        }

        origin_lookup.insert(effective_origin.name.clone(), origin_cache.clone());
        origin_lookup.insert(effective_origin.host.clone(), origin_cache.clone());
        origin_cache_storage.push(origin_cache);
    }

    if !quiet {
        println!(
            "Caching enabled with {} origin cache(s)",
            origin_cache_storage.len()
        );
    }

    let addr = format!("{}:{}", cfg.listen_host, cfg.listen_port);
    let listener = TcpListener::bind(&addr).await?;
    let logger = Arc::new(Logger::new_with_verbose(
        &format!("cdn_server_{}.log", node_name),
        !quiet,
    )?);
    logger.log(&format!("CDN server '{}' started", node_name));
    let runtime = Arc::new(ServerRuntime {
        node_name: node_name.clone(),
        upstream_cdn: cfg.upstream_cdn.clone(),
        hop_limit: cfg.topology_hop_limit(),
        topology_nodes: cfg.topology_nodes.clone(),
    });

    if !quiet {
        println!(
            "CDN server '{}' listening on {} with {} origins",
            node_name,
            addr,
            cfg.origins.len()
        );
        if let Some(upstream_cdn) = runtime.upstream_cdn.as_ref() {
            println!(
                "Upstream CDN: '{}' at {}:{}",
                upstream_cdn.name, upstream_cdn.host, upstream_cdn.port
            );
        } else {
            println!("Upstream CDN: none (terminal node; fetches from origins)");
        }
        println!("URL format: <origin_identifier>/item/<id>");
        println!("PIR endpoints: /pir/meta/<tier>/<origin>, /pir/setup/<tier>/<origin>, /pir/query/<tier>/<origin>/<mode>");
        println!("Report endpoint: POST /report/<tier>/<origin>");
        println!("Encrypted miss endpoint: POST /miss/encrypted/<origin>");
    }

    let origin_lookup = Arc::new(origin_lookup);
    loop {
        match listener.accept().await {
            Ok((stream, addr)) => {
                let origin_lookup = origin_lookup.clone();
                let runtime = runtime.clone();
                let logger = logger.clone();
                let stats_writer = stats_writer.clone();
                tokio::spawn(async move {
                    logger.log(&format!(
                        "[CONNECTION] New client connected from {:?}",
                        addr
                    ));
                    handle_client(stream, origin_lookup, runtime, logger, stats_writer).await;
                });
            }
            Err(err) => eprintln!("Failed to accept connection: {}", err),
        }
    }
}
