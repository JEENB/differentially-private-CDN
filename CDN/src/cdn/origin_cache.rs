//! `OriginCache` owns the per-origin runtime state: the cache
//! backend (LRU/LFU/DPLFU), the optional PIR sidecar handle, the
//! optional promotion tracker, dedup sets for idempotent batch
//! replays, and counters for the /internal/stats endpoint.
//!
//! The per-origin mode gate (`EndpointKind` + `reject_if_mode_mismatch`)
//! lives here because mode enforcement is tightly coupled to the
//! cache's configured `OriginConfig::mode`.
//!
//! Reset granularity after cache-mutating batches is expressed by
//! `BatchKind`: each batch type only resets the aggregate that
//! corresponds to it (the previous monolithic code reset everything
//! on every batch, losing half the DP signal).

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::cdn::cache::Cache;
use crate::cdn::dp_cache::DPLFUCache;
use crate::cdn::http_util::text_response;
use crate::cdn::promotion::PromotionTracker;
use crate::cdn::topology::ServerRuntime;
use crate::config::{OriginConfig, OriginMode};
use crate::http::HttpResponse;
use crate::logger::Logger;
use crate::pir::PirOriginState;

/// Per-origin state bundle attached to each entry in the CDN's
/// `origin_lookup: HashMap<String, Arc<OriginCache>>`. Handlers
/// borrow `Arc<OriginCache>` through the lookup, so there is no
/// per-request allocation cost for attaching this state.
pub struct OriginCache {
    pub config: OriginConfig,
    pub cache: Arc<dyn Cache>,
    pub dp_cache: Option<Arc<DPLFUCache>>,
    pub pir_state: Option<Arc<PirOriginState>>,
    pub processed_batch_ids: Mutex<HashSet<(String, u64, [u8; 32])>>,
    pub processed_promotion_batch_ids: Mutex<HashSet<(String, u64, [u8; 32])>>,
    pub processed_eviction_batch_ids: Mutex<HashSet<(String, u64, [u8; 32])>>,
    pub next_eviction_batch_id: AtomicU64,
    pub metadata_version: AtomicU64,
    pub last_pir_snapshot: Mutex<Vec<(String, Vec<u8>)>>,
    pub promotion_tracker: Option<Arc<PromotionTracker>>,
    // Runtime counters for CDN promotion traffic. Exposed via
    // /internal/stats/<origin> for bench observability.
    pub promotion_batches_sent: AtomicU64,
    pub promotion_batches_received: AtomicU64,
    pub promotion_items_sent: AtomicU64,
    pub promotion_items_received: AtomicU64,
    // Runtime counters for promote-to-edge spill accounting. Exposed
    // via /internal/stats/<origin> for bench observability.
    pub eviction_batches_sent: AtomicU64,
    pub eviction_batches_received: AtomicU64,
    pub eviction_items_spilled_to_origin: AtomicU64,
    /// Successful `POST /pir/query/...` handled on **this** node (after
    /// any entry-tier proxy hop). Merged into JSON `hits`/`requests`
    /// for PirFull / PirSubset in [`crate::cdn::stats::cache_stats_json`].
    pub pir_query_successes: AtomicU64,
    /// Encrypted miss handled on the **terminal** CDN (the node that
    /// POSTs to the origin). Forwarding tiers do not increment this.
    /// Merged into JSON `misses`/`requests` for PIR modes.
    pub encrypted_miss_terminal: AtomicU64,
}

/// Distinguishes the three kinds of cache-mutating batches so the
/// right DP aggregate gets reset afterwards.
///
/// Semantics:
/// * `OriginMissBatch` replaces a prefix of the cache with new
///   origin-fetched items. The DPLFU frequency state must be reset
///   (old slot assignments are stale); promotion windows stay so
///   the parent tier still knows what remains hot for each child.
/// * `CdnPromotionSourceRemoval { child }` removes items this tier
///   just moved down to the edge in promote-to-edge mode. The local
///   DPLFU estimator and the child promotion window are reset because
///   PIR slots moved and the flushed child window has been consumed.
/// * `CdnPromotionBatch { child }` inserts items promoted from a
///   child tier. Only the promotion window for that specific child
///   is reset; DPLFU freq state is left alone because our local
///   item slots didn't move.
/// * `CdnEvictionBatch` inserts up-cascade evictees; the DPLFU
///   frequency state is reset because local cache/PIR slots may move.
#[derive(Clone, Debug)]
pub enum BatchKind<'a> {
    OriginMissBatch,
    CdnPromotionSourceRemoval { child: &'a str },
    CdnPromotionBatch { child: &'a str },
    CdnEvictionBatch,
}

pub fn bump_metadata_version(origin_cache: &OriginCache) -> u64 {
    origin_cache
        .metadata_version
        .fetch_add(1, Ordering::Relaxed)
        + 1
}

/// Push the CDN cache's snapshot into the PIR sidecar (if any) and
/// re-sync the DPLFU mapper so its report-indices line up with the
/// sidecar's PIR slot assignments. Returns `true` when the snapshot
/// actually changed, which the caller can use to bump metadata
/// versions.
pub fn sync_pir_state_from_cache(origin_cache: &OriginCache, logger: &Logger) -> bool {
    if let Some(ref pir_state) = origin_cache.pir_state {
        let snapshot = origin_cache.cache.snapshot_entries();
        if let Err(err) = pir_state.sync_snapshot(&snapshot) {
            logger.log(&format!(
                "[PIR] Failed to sync sidecar state for origin '{}': {}",
                origin_cache.config.name, err
            ));
            return false;
        }
        if let Some(ref dp_cache) = origin_cache.dp_cache {
            dp_cache.sync_report_indices(&pir_state.cache_key_assignments());
        }
        if let Some(ref tracker) = origin_cache.promotion_tracker {
            tracker.sync_active_indices(pir_state.cache_key_assignments().values().copied());
        }
        let mut last_snapshot = origin_cache.last_pir_snapshot.lock().unwrap();
        if *last_snapshot != snapshot {
            *last_snapshot = snapshot;
            bump_metadata_version(origin_cache);
            return true;
        }
    }
    false
}

pub fn reset_report_state_after_cache_update(
    origin_cache: &OriginCache,
    logger: &Logger,
    kind: BatchKind<'_>,
) {
    let mut reset_states = Vec::new();
    let reason = match &kind {
        BatchKind::OriginMissBatch => "origin miss batch update",
        BatchKind::CdnPromotionSourceRemoval { .. } => "CDN promotion source removal",
        BatchKind::CdnPromotionBatch { .. } => "CDN promotion batch update",
        BatchKind::CdnEvictionBatch => "CDN eviction batch update",
    };
    match kind {
        BatchKind::OriginMissBatch => {
            if origin_cache.config.reset_frequency_estimator {
                if let Some(ref dp_cache) = origin_cache.dp_cache {
                    dp_cache.reset_frequency_state();
                    reset_states.push("dplfu");
                }
            }
        }
        BatchKind::CdnPromotionSourceRemoval { child } => {
            if origin_cache.config.reset_frequency_estimator {
                if let Some(ref dp_cache) = origin_cache.dp_cache {
                    dp_cache.reset_frequency_state();
                    reset_states.push("dplfu");
                }
            }
            if let Some(ref tracker) = origin_cache.promotion_tracker {
                tracker.reset_child(child);
                reset_states.push("promotion:child");
            }
        }
        BatchKind::CdnPromotionBatch { child } => {
            if let Some(ref tracker) = origin_cache.promotion_tracker {
                tracker.reset_child(child);
                reset_states.push("promotion:child");
            }
        }
        BatchKind::CdnEvictionBatch => {
            if origin_cache.config.reset_frequency_estimator {
                if let Some(ref dp_cache) = origin_cache.dp_cache {
                    dp_cache.reset_frequency_state();
                    reset_states.push("dplfu");
                }
            }
        }
    }
    if !reset_states.is_empty() {
        logger.log_debug(&format!(
            "[REPORT-WINDOW] Reset {} aggregate(s) after {} for origin '{}'",
            reset_states.join("+"),
            reason,
            origin_cache.config.name
        ));
    }
}

/// Called at the start of every PIR handler. If the sidecar has
/// restarted (boot_id changed), reload its snapshot from the CDN's
/// own cache so the two views stay consistent.
pub fn ensure_pir_sidecar_ready(origin_cache: &OriginCache, logger: &Logger) {
    let Some(ref pir_state) = origin_cache.pir_state else {
        return;
    };
    match pir_state.boot_id_changed() {
        Ok(true) => {
            let snapshot = origin_cache.cache.snapshot_entries();
            if let Err(err) = pir_state.force_load_snapshot(&snapshot) {
                logger.log(&format!(
                    "[PIR] Failed to restore sidecar state for origin '{}': {}",
                    origin_cache.config.name, err
                ));
                return;
            }
            if let Some(ref dp_cache) = origin_cache.dp_cache {
                dp_cache.sync_report_indices(&pir_state.cache_key_assignments());
            }
            if let Some(ref tracker) = origin_cache.promotion_tracker {
                tracker.sync_active_indices(pir_state.cache_key_assignments().values().copied());
            }
            let mut last_snapshot = origin_cache.last_pir_snapshot.lock().unwrap();
            if *last_snapshot != snapshot {
                *last_snapshot = snapshot;
                bump_metadata_version(origin_cache);
            }
            logger.log_debug(&format!(
                "[PIR] Recovered sidecar state for origin '{}' after boot-id change",
                origin_cache.config.name
            ));
        }
        Ok(false) => {}
        Err(err) => {
            logger.log(&format!(
                "[PIR] Failed to verify sidecar boot state for origin '{}': {}",
                origin_cache.config.name, err
            ));
        }
    }
}

pub fn metadata_headers(
    origin_cache: &OriginCache,
    runtime: &ServerRuntime,
) -> Vec<(String, String)> {
    vec![
        ("X-Cdn-Node-Name".to_string(), runtime.node_name.clone()),
        (
            "X-Cdn-Metadata-Version".to_string(),
            origin_cache
                .metadata_version
                .load(Ordering::Relaxed)
                .to_string(),
        ),
    ]
}

/// Successful local PIR query (this tier executed the sidecar query).
pub fn record_pir_query_success_for_stats(origin_cache: &OriginCache) {
    if origin_cache.config.mode.is_pir() {
        origin_cache
            .pir_query_successes
            .fetch_add(1, Ordering::Relaxed);
    }
}

/// One client encrypted-miss resolved at the CDN that contacts the origin.
pub fn record_encrypted_miss_terminal_for_stats(origin_cache: &OriginCache) {
    if origin_cache.config.mode.is_pir() {
        origin_cache
            .encrypted_miss_terminal
            .fetch_add(1, Ordering::Relaxed);
    }
}

pub fn cache_get(origin_cache: &OriginCache, key: &str) -> Option<Vec<u8>> {
    origin_cache.cache.get(key)
}

pub fn cache_put(origin_cache: &OriginCache, key: &str, value: &[u8], logger: &Logger) {
    origin_cache.cache.put(key, value);
    sync_pir_state_from_cache(origin_cache, logger);
}

/// Categorises each request-handler surface so
/// `reject_if_mode_mismatch` can return a single well-formed 400
/// for cross-mode hits. The variants intentionally don't match URLs
/// 1:1 — they capture the *semantics* of the endpoint, not its path.
#[derive(Clone, Copy, Debug)]
pub enum EndpointKind {
    /// Plaintext GET /<origin>/item/<id>. Only allowed for
    /// `OriginMode::Plain`.
    PlainGet,
    /// `/pir/meta/*` and `/pir/setup/*`. Allowed for any PIR mode,
    /// rejected for Plain.
    PirCommon,
    /// `POST /pir/query/.../full`. Only allowed for
    /// `OriginMode::PirFull`.
    PirQueryFull,
    /// `POST /pir/query/.../subset`. Only allowed for
    /// `OriginMode::PirSubset`.
    PirQuerySubset,
    /// `POST /report/*` (explicit OUE reports). Only allowed for
    /// `OriginMode::PirFull`; PirSubset ingests reports implicitly
    /// via subset queries, and Plain has no DP state.
    Report,
    /// `POST /miss/encrypted/*`. Allowed for PIR modes only.
    EncryptedMiss,
}

impl EndpointKind {
    fn human_name(&self) -> &'static str {
        match self {
            EndpointKind::PlainGet => "plain GET",
            EndpointKind::PirCommon => "PIR meta/setup",
            EndpointKind::PirQueryFull => "PIR full query",
            EndpointKind::PirQuerySubset => "PIR subset query",
            EndpointKind::Report => "DP report",
            EndpointKind::EncryptedMiss => "encrypted miss",
        }
    }
}

/// Returns `None` if `endpoint` is compatible with `origin_mode`;
/// otherwise returns a 400 response explaining the mismatch. Every
/// origin declares exactly one mode; this function is the single
/// point of enforcement so the rules stay co-located.
pub fn reject_if_mode_mismatch(
    origin_name: &str,
    origin_mode: OriginMode,
    endpoint: EndpointKind,
) -> Option<HttpResponse> {
    let allowed = match (origin_mode, endpoint) {
        (OriginMode::Plain, EndpointKind::PlainGet) => true,
        (OriginMode::Plain, _) => false,
        (OriginMode::PirFull | OriginMode::PirSubset, EndpointKind::PlainGet) => false,
        (OriginMode::PirFull | OriginMode::PirSubset, EndpointKind::PirCommon) => true,
        (OriginMode::PirFull | OriginMode::PirSubset, EndpointKind::EncryptedMiss) => true,
        (OriginMode::PirFull, EndpointKind::PirQueryFull) => true,
        (OriginMode::PirFull, EndpointKind::PirQuerySubset) => false,
        (OriginMode::PirSubset, EndpointKind::PirQueryFull) => false,
        (OriginMode::PirSubset, EndpointKind::PirQuerySubset) => true,
        (OriginMode::PirFull, EndpointKind::Report) => true,
        (OriginMode::PirSubset, EndpointKind::Report) => false,
    };
    if allowed {
        None
    } else {
        Some(text_response(
            400,
            "Bad Request",
            format!(
                "Origin '{}' has mode={}; endpoint '{}' is not permitted in this mode\n",
                origin_name,
                origin_mode.as_str(),
                endpoint.human_name()
            ),
        ))
    }
}

#[cfg(test)]
mod tests {
    //! Protocol-flow tests for the per-origin mode gate. These are
    //! the rules that make the three run modes actually separable:
    //! every request handler calls `reject_if_mode_mismatch` as soon
    //! as it resolves the target origin, so a Plain GET to a
    //! PirSubset origin, or a /report POST to a PirSubset origin,
    //! must short-circuit with 400 before any PIR / DP state is
    //! touched. Regressions here break experiments silently.
    use super::*;

    /// Full truth table: for every (mode, endpoint) pair, assert
    /// accept/reject matches the policy we document in the
    /// README + STRUCTURE.md dispatch table.
    #[test]
    fn mode_gate_truth_table() {
        use EndpointKind::*;
        use OriginMode::*;
        let cases: &[(OriginMode, EndpointKind, bool)] = &[
            (Plain, PlainGet, true),
            (Plain, PirCommon, false),
            (Plain, PirQueryFull, false),
            (Plain, PirQuerySubset, false),
            (Plain, Report, false),
            (Plain, EncryptedMiss, false),
            (PirFull, PlainGet, false),
            (PirFull, PirCommon, true),
            (PirFull, PirQueryFull, true),
            (PirFull, PirQuerySubset, false),
            (PirFull, Report, true),
            (PirFull, EncryptedMiss, true),
            (PirSubset, PlainGet, false),
            (PirSubset, PirCommon, true),
            (PirSubset, PirQueryFull, false),
            (PirSubset, PirQuerySubset, true),
            (PirSubset, Report, false),
            (PirSubset, EncryptedMiss, true),
        ];
        for (mode, endpoint, expect_accept) in cases {
            let res = reject_if_mode_mismatch("origin1", *mode, *endpoint);
            if *expect_accept {
                assert!(
                    res.is_none(),
                    "expected accept for ({:?}, {:?}) but got a 400",
                    mode,
                    endpoint
                );
            } else {
                let resp = res
                    .unwrap_or_else(|| panic!("expected reject for ({:?}, {:?})", mode, endpoint));
                assert_eq!(resp.status_code, 400);
                let body = String::from_utf8_lossy(&resp.body);
                assert!(
                    body.contains(mode.as_str()),
                    "reject body should mention the origin's mode; got {}",
                    body
                );
                assert!(
                    body.contains(endpoint.human_name()),
                    "reject body should mention the endpoint name; got {}",
                    body
                );
            }
        }
    }

    #[test]
    fn mode_gate_embeds_origin_name_for_debuggability() {
        let resp =
            reject_if_mode_mismatch("origin-xyz", OriginMode::Plain, EndpointKind::Report).unwrap();
        let body = String::from_utf8_lossy(&resp.body);
        assert!(body.contains("origin-xyz"), "body was: {}", body);
    }

    #[test]
    fn mode_gate_pirfull_subset_query_rejection_mentions_expected_mode() {
        // Ensures a PirFull origin that receives /pir/query/.../subset
        // gets a message the operator can grep: "pir-full" + "PIR subset query".
        let resp = reject_if_mode_mismatch("o", OriginMode::PirFull, EndpointKind::PirQuerySubset)
            .unwrap();
        let body = String::from_utf8_lossy(&resp.body);
        assert!(body.contains("pir-full"), "body was: {}", body);
        assert!(body.contains("PIR subset query"), "body was: {}", body);
    }
}
