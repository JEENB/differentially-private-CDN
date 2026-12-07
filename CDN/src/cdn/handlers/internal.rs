//! Internal endpoints — CDN<->CDN and origin<->CDN glue not
//! reached by end-user clients:
//!
//! * `GET  /internal/snapshot/<origin>`       — dump cache as preload-db
//! * `GET  /internal/stats/<origin>`          — JSON stats blob
//! * `POST /internal/origin-batch-update/<o>` — origin pushes miss batch
//! * `POST /internal/cdn-batch-update/<o>`    — child promotes items up
//! * `POST /internal/cdn-eviction-update/<o>` — up-cascade spill of evictees
//!
//! Also houses the two async helpers shared with `handlers::pir` and
//! `handlers::report`: `maybe_flush_promotion_window` (fires a
//! promotion once a child's window reaches threshold) and
//! `spill_evictions_upstream` (carries displaced items up the chain
//! in promote-to-edge mode).

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;

use sha2::{Digest, Sha256};

use crate::cdn::http_util::{binary_response, header_value, post_binary, text_response};
use crate::cdn::index_mapper::extract_item_key;
use crate::cdn::origin_cache::{
    metadata_headers, reset_report_state_after_cache_update, sync_pir_state_from_cache, BatchKind,
    OriginCache,
};
use crate::cdn::stats::cache_stats_json;
use crate::cdn::topology::{child_node_config, entry_node_config, ServerRuntime};
use crate::cdn::wire::{
    decode_cdn_eviction_batch, decode_cdn_promotion_batch, encode_cdn_eviction_batch,
    encode_cdn_promotion_batch, encode_preload_db, CdnEvictionBatch, CdnPromotionBatch,
};
use crate::config::PromotionMode;
use crate::encrypted_request::OriginMissBatch;
use crate::http::{HttpRequest, HttpResponse};
use crate::logger::Logger;

fn batch_payload_hash(body: &[u8]) -> [u8; 32] {
    Sha256::digest(body).into()
}

fn bare_item_key(origin_name: &str, key: &str) -> String {
    extract_item_key(key)
        .filter(|item| key == format!("/{}/item/{}", origin_name, item))
        .unwrap_or_else(|| key.to_string())
}

pub fn handle_internal_snapshot(
    req: &HttpRequest,
    origin_lookup: &HashMap<String, Arc<OriginCache>>,
) -> HttpResponse {
    let origin_name = req
        .path
        .trim_start_matches("/internal/snapshot/")
        .to_string();
    let origin_cache = match origin_lookup.get(&origin_name) {
        Some(origin_cache) => origin_cache,
        None => {
            return text_response(
                404,
                "Origin Not Found",
                format!("Origin '{}' not found\n", origin_name),
            )
        }
    };
    let snapshot = origin_cache.cache.snapshot_entries();
    match encode_preload_db(&origin_cache.config.name, &snapshot) {
        Ok(body) => binary_response(body),
        Err(err) => text_response(
            500,
            "Internal Server Error",
            format!("Failed to encode snapshot: {}\n", err),
        ),
    }
}

pub fn handle_internal_stats(
    req: &HttpRequest,
    origin_lookup: &HashMap<String, Arc<OriginCache>>,
    runtime: &ServerRuntime,
) -> HttpResponse {
    use crate::cdn::http_util::json_response;
    let origin_name = req.path.trim_start_matches("/internal/stats/").to_string();
    match origin_lookup.get(&origin_name) {
        Some(origin_cache) => json_response(cache_stats_json(origin_cache, &runtime.node_name)),
        None => text_response(
            404,
            "Origin Not Found",
            format!("Origin '{}' not found\n", origin_name),
        ),
    }
}

pub fn handle_origin_batch_update(
    req: &HttpRequest,
    body: &[u8],
    origin_lookup: &HashMap<String, Arc<OriginCache>>,
    runtime: &ServerRuntime,
    logger: &Logger,
) -> HttpResponse {
    let update_start = Instant::now();
    let origin_name = req
        .path
        .trim_start_matches("/internal/origin-batch-update/")
        .to_string();
    let origin_cache = match origin_lookup.get(&origin_name) {
        Some(origin_cache) => origin_cache,
        None => {
            return text_response(
                404,
                "Origin Not Found",
                format!("Origin '{}' not found\n", origin_name),
            )
        }
    };
    let expected_token = match origin_cache.config.batch_update_token.as_deref() {
        Some(token) => token,
        None => {
            return text_response(
                400,
                "Bad Request",
                "Origin is not configured for batch updates\n",
            )
        }
    };
    let provided_token = match header_value(req, "X-Batch-Token") {
        Some(token) => token,
        None => return text_response(401, "Unauthorized", "Missing X-Batch-Token header\n"),
    };
    if provided_token != expected_token {
        return text_response(403, "Forbidden", "Invalid batch update token\n");
    }
    let batch = match OriginMissBatch::from_bytes(body) {
        Ok(batch) => batch,
        Err(err) => {
            return text_response(
                400,
                "Bad Request",
                format!("Invalid origin batch payload: {}\n", err),
            )
        }
    };
    if batch.origin_name != origin_name {
        return text_response(
            400,
            "Bad Request",
            "Origin batch payload origin_name mismatch\n",
        );
    }
    if batch.items.is_empty() {
        return text_response(400, "Bad Request", "Origin batch payload is empty\n");
    }

    {
        let mut processed = origin_cache.processed_batch_ids.lock().unwrap();
        let dedupe_key = (
            batch.origin_name.clone(),
            batch.batch_id,
            batch_payload_hash(body),
        );
        if !processed.insert(dedupe_key.clone()) {
            return text_response(200, "OK", "Batch already applied\n");
        }
    }

    if origin_cache.pir_state.is_none() {
        return text_response(400, "Bad Request", "Origin is not PIR-enabled\n");
    }
    let cache_items = batch
        .items
        .iter()
        .map(|(item_key, value)| (format!("/{}/item/{}", origin_name, item_key), value.clone()))
        .collect::<Vec<_>>();
    if let Some(dp_cache) = origin_cache.dp_cache.as_ref() {
        if let Err(err) = dp_cache.replace_with_batch(&cache_items, batch.items.len()) {
            origin_cache.processed_batch_ids.lock().unwrap().remove(&(
                batch.origin_name.clone(),
                batch.batch_id,
                batch_payload_hash(body),
            ));
            return text_response(
                500,
                "Internal Server Error",
                format!("Failed to apply origin batch: {}\n", err),
            );
        }
    } else {
        origin_cache.cache.put_batch(&cache_items);
    }
    sync_pir_state_from_cache(origin_cache, logger);
    reset_report_state_after_cache_update(origin_cache, logger, BatchKind::OriginMissBatch);
    let update_ms = update_start.elapsed().as_secs_f64() * 1000.0;
    logger.log(&format!(
        "[MISS-BATCH] Applied batch {} for origin '{}' with {} items in {:.3} ms",
        batch.batch_id,
        origin_name,
        batch.items.len(),
        update_ms
    ));
    let mut response = text_response(200, "OK", "Batch applied\n");
    response
        .headers
        .extend(metadata_headers(origin_cache, runtime));
    response
}

pub async fn handle_cdn_batch_update(
    req: &HttpRequest,
    body: &[u8],
    origin_lookup: &HashMap<String, Arc<OriginCache>>,
    runtime: &ServerRuntime,
    logger: &Arc<Logger>,
) -> HttpResponse {
    let origin_name = req
        .path
        .trim_start_matches("/internal/cdn-batch-update/")
        .to_string();
    let origin_cache = match origin_lookup.get(&origin_name) {
        Some(origin_cache) => origin_cache,
        None => {
            return text_response(
                404,
                "Origin Not Found",
                format!("Origin '{}' not found\n", origin_name),
            )
        }
    };
    let batch = match decode_cdn_promotion_batch(body) {
        Ok(batch) => batch,
        Err(err) => {
            return text_response(
                400,
                "Bad Request",
                format!("Invalid CDN promotion batch: {}\n", err),
            )
        }
    };
    if batch.origin_name != origin_name {
        return text_response(
            400,
            "Bad Request",
            "CDN promotion batch origin_name mismatch\n",
        );
    }
    if batch.target_node != runtime.node_name {
        return text_response(
            400,
            "Bad Request",
            format!(
                "CDN promotion batch target '{}' does not match current node '{}'\n",
                batch.target_node, runtime.node_name
            ),
        );
    }
    {
        let mut processed = origin_cache.processed_promotion_batch_ids.lock().unwrap();
        if !processed.insert((
            batch.source_node.clone(),
            batch.batch_id,
            batch_payload_hash(body),
        )) {
            return text_response(200, "OK", "Promotion batch already applied\n");
        }
    }
    origin_cache
        .promotion_batches_received
        .fetch_add(1, Ordering::Relaxed);
    origin_cache
        .promotion_items_received
        .fetch_add(batch.items.len() as u64, Ordering::Relaxed);
    // Insert all batch items; collect anything the local cache policy
    // had to kick out to make room. In promote-to-edge mode these
    // evictees are forwarded upstream so the hot set percolates UP
    // rather than dropping.
    let batch_cache_items = batch
        .items
        .iter()
        .map(|(item_key, item_bytes)| {
            (
                format!("/{}/item/{}", origin_name, item_key),
                item_bytes.clone(),
            )
        })
        .collect::<Vec<_>>();
    let evictees = origin_cache.cache.put_batch(&batch_cache_items);
    sync_pir_state_from_cache(origin_cache, logger);
    logger.log(&format!(
        "[PROMOTION] node='{}' applied batch {} from '{}' for origin '{}' with {} items ({} evictees)",
        runtime.node_name,
        batch.batch_id,
        batch.source_node,
        origin_name,
        batch.items.len(),
        evictees.len(),
    ));
    reset_report_state_after_cache_update(
        origin_cache,
        logger,
        BatchKind::CdnPromotionBatch {
            child: &batch.source_node,
        },
    );

    // Trigger the spill-up cascade if we're running promote-to-edge
    // mode, have an upstream tier to forward to, and actually
    // evicted something. Spawned detached so the promotion response
    // returns quickly.
    if matches!(
        origin_cache.config.pir_promotion_mode,
        PromotionMode::PromoteToEdge
    ) && !evictees.is_empty()
        && runtime.upstream_cdn.is_some()
    {
        let origin_cache_clone = Arc::clone(origin_cache);
        let runtime_clone = runtime.clone();
        let logger_clone = Arc::clone(logger);
        tokio::spawn(async move {
            if let Err(err) = spill_evictions_upstream(
                &origin_cache_clone,
                &runtime_clone,
                &logger_clone,
                evictees,
                0,
            )
            .await
            {
                logger_clone.log(&format!(
                    "[EVICTION-SPILL] node='{}' origin='{}' spill failed: {}",
                    runtime_clone.node_name, origin_cache_clone.config.name, err
                ));
            }
        });
    }

    let mut response = text_response(200, "OK", "Promotion batch applied\n");
    response
        .headers
        .extend(metadata_headers(origin_cache, runtime));
    response
}

/// Send a `CdnEvictionBatch` from this node to its direct upstream.
/// Fails early if the caller has no upstream or the hop budget is
/// exhausted.
pub async fn spill_evictions_upstream(
    origin_cache: &OriginCache,
    runtime: &ServerRuntime,
    logger: &Logger,
    evictees: Vec<(String, Vec<u8>)>,
    incoming_hop_count: u32,
) -> Result<(), String> {
    if evictees.is_empty() {
        return Ok(());
    }
    let Some(ref upstream) = runtime.upstream_cdn else {
        // Top of the hierarchy: cold items fall off the CDN entirely.
        origin_cache
            .eviction_items_spilled_to_origin
            .fetch_add(evictees.len() as u64, Ordering::Relaxed);
        logger.log(&format!(
            "[EVICTION-DROP] node='{}' origin='{}' items={} hop={} (no upstream)",
            runtime.node_name,
            origin_cache.config.name,
            evictees.len(),
            incoming_hop_count,
        ));
        return Ok(());
    };
    let next_hop = incoming_hop_count.saturating_add(1);
    let hop_limit_u32 = u32::try_from(runtime.hop_limit).unwrap_or(u32::MAX);
    if next_hop > hop_limit_u32 {
        origin_cache
            .eviction_items_spilled_to_origin
            .fetch_add(evictees.len() as u64, Ordering::Relaxed);
        logger.log(&format!(
            "[EVICTION-DROP] node='{}' origin='{}' items={} hop={} (exceeded hop_limit={})",
            runtime.node_name,
            origin_cache.config.name,
            evictees.len(),
            next_hop,
            runtime.hop_limit,
        ));
        return Ok(());
    }

    let batch = CdnEvictionBatch {
        batch_id: origin_cache
            .next_eviction_batch_id
            .fetch_add(1, Ordering::Relaxed),
        origin_name: origin_cache.config.name.clone(),
        source_node: runtime.node_name.clone(),
        target_node: upstream.name.clone(),
        hop_count: next_hop,
        items: evictees
            .into_iter()
            .map(|(key, value)| (bare_item_key(&origin_cache.config.name, &key), value))
            .collect(),
    };
    let item_count = batch.items.len();
    let payload = encode_cdn_eviction_batch(&batch)?;
    let path = format!("/internal/cdn-eviction-update/{}", origin_cache.config.name);
    let response = post_binary(&upstream.host, upstream.port, &path, &[], &payload).await?;
    if response.0 != 200 {
        return Err(format!(
            "eviction batch {} to upstream '{}' failed with HTTP {}",
            batch.batch_id, upstream.name, response.0
        ));
    }
    origin_cache
        .eviction_batches_sent
        .fetch_add(1, Ordering::Relaxed);
    logger.log(&format!(
        "[EVICTION-SPILL] node='{}' origin='{}' target='{}' batch_id={} items={} hop={}",
        runtime.node_name,
        origin_cache.config.name,
        upstream.name,
        batch.batch_id,
        item_count,
        next_hop,
    ));
    Ok(())
}

pub async fn handle_cdn_eviction_update(
    req: &HttpRequest,
    body: &[u8],
    origin_lookup: &HashMap<String, Arc<OriginCache>>,
    runtime: &ServerRuntime,
    logger: &Arc<Logger>,
) -> HttpResponse {
    let origin_name = req
        .path
        .trim_start_matches("/internal/cdn-eviction-update/")
        .to_string();
    let origin_cache = match origin_lookup.get(&origin_name) {
        Some(origin_cache) => origin_cache,
        None => {
            return text_response(
                404,
                "Origin Not Found",
                format!("Origin '{}' not found\n", origin_name),
            )
        }
    };
    let batch = match decode_cdn_eviction_batch(body) {
        Ok(batch) => batch,
        Err(err) => {
            return text_response(
                400,
                "Bad Request",
                format!("Invalid CDN eviction batch: {}\n", err),
            )
        }
    };
    if batch.origin_name != origin_name {
        return text_response(
            400,
            "Bad Request",
            "CDN eviction batch origin_name mismatch\n",
        );
    }
    if batch.target_node != runtime.node_name {
        return text_response(
            400,
            "Bad Request",
            format!(
                "CDN eviction batch target '{}' does not match current node '{}'\n",
                batch.target_node, runtime.node_name
            ),
        );
    }
    let hop_limit_u32 = u32::try_from(runtime.hop_limit).unwrap_or(u32::MAX);
    if batch.hop_count > hop_limit_u32 {
        return text_response(
            400,
            "Bad Request",
            format!(
                "CDN eviction batch hop_count {} exceeds hop_limit {}\n",
                batch.hop_count, runtime.hop_limit
            ),
        );
    }
    {
        let mut processed = origin_cache.processed_eviction_batch_ids.lock().unwrap();
        if !processed.insert((
            batch.source_node.clone(),
            batch.batch_id,
            batch_payload_hash(body),
        )) {
            return text_response(200, "OK", "Eviction batch already applied\n");
        }
    }
    origin_cache
        .eviction_batches_received
        .fetch_add(1, Ordering::Relaxed);

    let incoming_hop = batch.hop_count;
    let source_node = batch.source_node.clone();

    let batch_cache_items = batch
        .items
        .iter()
        .map(|(item_key, item_bytes)| {
            let item_key = bare_item_key(&origin_name, item_key);
            (
                format!("/{}/item/{}", origin_name, item_key),
                item_bytes.clone(),
            )
        })
        .collect::<Vec<_>>();
    let local_evictees = origin_cache.cache.put_batch(&batch_cache_items);
    sync_pir_state_from_cache(origin_cache, logger);
    logger.log(&format!(
        "[EVICTION-RECV] node='{}' from='{}' origin='{}' batch_id={} hop={} items={} local_evictees={}",
        runtime.node_name,
        source_node,
        origin_name,
        batch.batch_id,
        incoming_hop,
        batch.items.len(),
        local_evictees.len(),
    ));
    reset_report_state_after_cache_update(origin_cache, logger, BatchKind::CdnEvictionBatch);

    // Recurse upstream if necessary. Spawn detached so the response
    // is fast.
    if !local_evictees.is_empty() && runtime.upstream_cdn.is_some() {
        let origin_cache_clone = Arc::clone(origin_cache);
        let runtime_clone = runtime.clone();
        let logger_clone = Arc::clone(logger);
        tokio::spawn(async move {
            if let Err(err) = spill_evictions_upstream(
                &origin_cache_clone,
                &runtime_clone,
                &logger_clone,
                local_evictees,
                incoming_hop,
            )
            .await
            {
                logger_clone.log(&format!(
                    "[EVICTION-SPILL] node='{}' origin='{}' recursive spill failed: {}",
                    runtime_clone.node_name, origin_cache_clone.config.name, err
                ));
            }
        });
    } else if !local_evictees.is_empty() {
        // Terminal tier: our local evictees fall off the CDN.
        origin_cache
            .eviction_items_spilled_to_origin
            .fetch_add(local_evictees.len() as u64, Ordering::Relaxed);
        logger.log(&format!(
            "[EVICTION-DROP] node='{}' origin='{}' items={} hop={} (top of hierarchy)",
            runtime.node_name,
            origin_cache.config.name,
            local_evictees.len(),
            incoming_hop,
        ));
    }

    let mut response = text_response(200, "OK", "Eviction batch applied\n");
    response
        .headers
        .extend(metadata_headers(origin_cache, runtime));
    response
}

/// When a child's promotion window reaches its threshold, pick the
/// top-K resident items by OUE-estimated frequency and ship them to
/// the right destination: the direct child (cascade-down) or the
/// topology's entry tier (promote-to-edge).
pub async fn maybe_flush_promotion_window(
    origin_cache: &OriginCache,
    runtime: &ServerRuntime,
    logger: &Logger,
    child_name: &str,
) -> Result<Option<usize>, String> {
    let Some(ref tracker) = origin_cache.promotion_tracker else {
        return Ok(None);
    };
    let Some(ref pir_state) = origin_cache.pir_state else {
        return Ok(None);
    };

    let (destination_label, destination_cfg) = match origin_cache.config.pir_promotion_mode {
        PromotionMode::CascadeDown => {
            let child_cfg = child_node_config(runtime, child_name).ok_or_else(|| {
                format!(
                    "node '{}' has no immediate child '{}' (cascade-down mode)",
                    runtime.node_name, child_name
                )
            })?;
            (child_cfg.name.clone(), child_cfg)
        }
        PromotionMode::PromoteToEdge => {
            let entry_cfg = entry_node_config(runtime).ok_or_else(|| {
                format!(
                    "node '{}' could not resolve a unique entry (edge) node for promote-to-edge mode",
                    runtime.node_name
                )
            })?;
            (entry_cfg.name.clone(), entry_cfg)
        }
    };

    let item_to_index = pir_state
        .meta_for_node(
            &runtime.node_name,
            origin_cache.metadata_version.load(Ordering::Relaxed),
        )
        .item_to_pir_index
        .into_iter()
        .collect::<HashMap<_, _>>();
    tracker.sync_active_indices(item_to_index.values().copied());
    let selected_items = tracker.rank_top_items(child_name, &item_to_index, tracker.batch_size);
    if selected_items.is_empty() {
        tracker.reset_window(child_name);
        return Ok(None);
    }
    let snapshot = origin_cache
        .cache
        .snapshot_entries()
        .into_iter()
        .collect::<HashMap<_, _>>();
    let batch_items = selected_items
        .into_iter()
        .filter_map(|item_key| {
            let cache_key = format!("/{}/item/{}", origin_cache.config.name, item_key);
            snapshot
                .get(&cache_key)
                .cloned()
                .map(|item_bytes| (item_key, item_bytes))
        })
        .collect::<Vec<_>>();
    if batch_items.is_empty() {
        tracker.reset_window(child_name);
        return Ok(None);
    }
    let promoted_cache_keys = batch_items
        .iter()
        .map(|(item_key, _)| format!("/{}/item/{}", origin_cache.config.name, item_key))
        .collect::<Vec<_>>();

    let batch = CdnPromotionBatch {
        batch_id: tracker.next_batch_id(),
        origin_name: origin_cache.config.name.clone(),
        source_node: runtime.node_name.clone(),
        target_node: destination_label.clone(),
        items: batch_items,
    };
    let payload = encode_cdn_promotion_batch(&batch)?;
    let path = format!("/internal/cdn-batch-update/{}", origin_cache.config.name);
    let removed_from_source = if matches!(
        origin_cache.config.pir_promotion_mode,
        PromotionMode::PromoteToEdge
    ) && destination_label != runtime.node_name
    {
        let removed = origin_cache.cache.remove_batch(&promoted_cache_keys);
        if !removed.is_empty() {
            sync_pir_state_from_cache(origin_cache, logger);
        }
        removed
    } else {
        Vec::new()
    };

    let response = match post_binary(
        &destination_cfg.host,
        destination_cfg.port,
        &path,
        &[],
        &payload,
    )
    .await
    {
        Ok(response) => response,
        Err(err) => {
            if !removed_from_source.is_empty() {
                origin_cache.cache.put_batch(&removed_from_source);
                sync_pir_state_from_cache(origin_cache, logger);
            }
            return Err(err);
        }
    };
    if response.0 != 200 {
        if !removed_from_source.is_empty() {
            origin_cache.cache.put_batch(&removed_from_source);
            sync_pir_state_from_cache(origin_cache, logger);
        }
        return Err(format!(
            "promotion batch {} to '{}' failed with HTTP {}",
            batch.batch_id, destination_label, response.0
        ));
    }
    origin_cache
        .promotion_batches_sent
        .fetch_add(1, Ordering::Relaxed);
    origin_cache
        .promotion_items_sent
        .fetch_add(batch.items.len() as u64, Ordering::Relaxed);
    if !removed_from_source.is_empty() {
        reset_report_state_after_cache_update(
            origin_cache,
            logger,
            BatchKind::CdnPromotionSourceRemoval { child: child_name },
        );
    } else {
        tracker.reset_child(child_name);
    }
    logger.log(&format!(
        "[PROMOTION] node='{}' mode='{}' origin='{}' tracker_child='{}' destination='{}' batch_id={} items={} moved_from_source={}",
        runtime.node_name,
        origin_cache.config.pir_promotion_mode.as_str(),
        origin_cache.config.name,
        child_name,
        destination_label,
        batch.batch_id,
        batch.items.len(),
        removed_from_source.len()
    ));
    Ok(Some(batch.items.len()))
}
