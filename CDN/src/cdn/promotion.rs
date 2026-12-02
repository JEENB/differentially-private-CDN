//! Promotion tracker. A per-tier OUE estimator that ranks items by
//! estimated frequency so the tier can push its hot set downstream
//! (cascade-down) or all the way to the edge (promote-to-edge).
//!
//! The tracker keeps two OUE estimators per child:
//! * `cumulative_estimator` — never reset mid-run; used for run-wide
//!   metrics exposed via `/internal/stats/<origin>`.
//! * `window_estimator` — reset after each flush; used by
//!   `rank_top_items` to pick the next batch to promote.
//!
//! The `rounds` parameter plumbs through from the origin's
//! `pir_subset_rounds` so the estimator's p/q stay consistent with
//! the client's perturbation.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::cdn::dp_cache::build_oue_server;
use crate::cdn::freq_est_wrapper::OUEServer;

pub struct PromotionWindowState {
    pub cumulative_estimator: Arc<OUEServer>,
    pub window_estimator: Arc<OUEServer>,
    pub cumulative_requests: usize,
    pub window_requests: usize,
    pub index_baselines: HashMap<u64, (u64, u64)>,
}

pub struct PromotionTracker {
    epsilon: f64,
    domain_size: u64,
    rounds: i32,
    threshold: usize,
    pub batch_size: usize,
    reset_frequency_estimator: bool,
    active_indices: Mutex<HashSet<u64>>,
    pub by_child: Mutex<HashMap<String, PromotionWindowState>>,
    next_batch_id: AtomicU64,
}

impl PromotionTracker {
    pub fn new(
        epsilon: f64,
        domain_size: u64,
        rounds: i32,
        threshold: usize,
        batch_size: usize,
    ) -> Self {
        Self::new_with_reset_policy(epsilon, domain_size, rounds, threshold, batch_size, true)
    }

    pub fn new_with_reset_policy(
        epsilon: f64,
        domain_size: u64,
        rounds: i32,
        threshold: usize,
        batch_size: usize,
        reset_frequency_estimator: bool,
    ) -> Self {
        Self {
            epsilon,
            domain_size,
            rounds,
            threshold,
            batch_size,
            reset_frequency_estimator,
            active_indices: Mutex::new(HashSet::new()),
            by_child: Mutex::new(HashMap::new()),
            next_batch_id: AtomicU64::new(1),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.threshold > 0 && self.batch_size > 0
    }

    fn build_estimator(&self) -> Arc<OUEServer> {
        Arc::new(build_oue_server(
            self.epsilon,
            self.domain_size,
            self.rounds,
            None,
        ))
    }

    pub fn sync_active_indices<I>(&self, indices: I)
    where
        I: IntoIterator<Item = u64>,
    {
        if self.reset_frequency_estimator {
            return;
        }
        let new_active = indices.into_iter().collect::<HashSet<_>>();
        let mut active = self.active_indices.lock().unwrap();
        let removed = active.difference(&new_active).copied().collect::<Vec<_>>();
        let added = new_active.difference(&active).copied().collect::<Vec<_>>();
        *active = new_active;
        drop(active);

        let mut states = self.by_child.lock().unwrap();
        for state in states.values_mut() {
            for idx in &removed {
                state.cumulative_estimator.set_raw_sum(*idx, 0);
                state.window_estimator.set_raw_sum(*idx, 0);
                state.index_baselines.remove(idx);
            }
            for idx in &added {
                state.index_baselines.insert(
                    *idx,
                    (
                        state.cumulative_estimator.report_count(),
                        state.cumulative_estimator.raw_sum(*idx),
                    ),
                );
            }
        }
    }

    /// Record one perturbed report from `child_name`. Returns `true`
    /// when the window has reached `threshold` and the caller should
    /// fire a promotion flush.
    pub fn record_report(&self, child_name: &str, report_body: &[u8]) -> bool {
        if !self.is_enabled() {
            return false;
        }
        let active_snapshot = if self.reset_frequency_estimator {
            Vec::new()
        } else {
            self.active_indices
                .lock()
                .unwrap()
                .iter()
                .copied()
                .collect::<Vec<_>>()
        };
        let mut states = self.by_child.lock().unwrap();
        let state = states.entry(child_name.to_string()).or_insert_with(|| {
            let mut state = PromotionWindowState {
                cumulative_estimator: self.build_estimator(),
                window_estimator: self.build_estimator(),
                cumulative_requests: 0,
                window_requests: 0,
                index_baselines: HashMap::new(),
            };
            for idx in &active_snapshot {
                state.index_baselines.insert(*idx, (0, 0));
            }
            state
        });
        state.cumulative_estimator.add_report(report_body.to_vec());
        state.window_estimator.add_report(report_body.to_vec());
        state.cumulative_requests += 1;
        state.window_requests += 1;
        state.window_requests >= self.threshold
    }

    /// Rank the origin's currently-resident items by estimated
    /// frequency in the current window. Ties break by pir_index, then
    /// by item_id, so results are deterministic across runs.
    pub fn rank_top_items(
        &self,
        child_name: &str,
        item_to_index: &HashMap<String, u64>,
        max_items: usize,
    ) -> Vec<String> {
        let states = self.by_child.lock().unwrap();
        let Some(state) = states.get(child_name) else {
            return Vec::new();
        };
        let report_count = state.window_estimator.report_count();
        let mut ranked = item_to_index
            .iter()
            .map(|(item_id, pir_index)| {
                let score = if self.reset_frequency_estimator {
                    state
                        .window_estimator
                        .get_single_index_estimate(*pir_index, report_count)
                } else {
                    let (baseline_n, baseline_sum) = state
                        .index_baselines
                        .get(pir_index)
                        .copied()
                        .unwrap_or_else(|| {
                            (
                                state.cumulative_estimator.report_count(),
                                state.cumulative_estimator.raw_sum(*pir_index),
                            )
                        });
                    let delta_n = state
                        .cumulative_estimator
                        .report_count()
                        .saturating_sub(baseline_n);
                    let delta_sum = state
                        .cumulative_estimator
                        .raw_sum(*pir_index)
                        .saturating_sub(baseline_sum);
                    state
                        .cumulative_estimator
                        .estimate_from_observation(delta_sum, delta_n)
                };
                (item_id.clone(), score, *pir_index)
            })
            .collect::<Vec<_>>();
        ranked.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.2.cmp(&b.2))
                .then_with(|| a.0.cmp(&b.0))
        });
        ranked
            .into_iter()
            .take(max_items)
            .map(|(item_id, _score, _pir_index)| item_id)
            .collect::<Vec<_>>()
    }

    pub fn reset_window(&self, child_name: &str) {
        let mut states = self.by_child.lock().unwrap();
        let Some(state) = states.get_mut(child_name) else {
            return;
        };
        if self.reset_frequency_estimator {
            state.window_estimator.reset();
        }
        state.window_requests = 0;
    }

    /// Full reset for one child (both cumulative + window). Called
    /// when we've just applied a promotion batch and want to start
    /// the child's accounting from scratch.
    pub fn reset_child(&self, child_name: &str) {
        let mut states = self.by_child.lock().unwrap();
        let Some(state) = states.get_mut(child_name) else {
            return;
        };
        if self.reset_frequency_estimator {
            state.window_estimator.reset();
        }
        state.window_requests = 0;
    }

    pub fn reset_all(&self) {
        let mut states = self.by_child.lock().unwrap();
        for state in states.values_mut() {
            if self.reset_frequency_estimator {
                state.window_estimator.reset();
            }
            state.window_requests = 0;
        }
    }

    pub fn next_batch_id(&self) -> u64 {
        self.next_batch_id.fetch_add(1, Ordering::Relaxed)
    }
}

/// Pack the indices that make up a PIR subset query into an
/// MSB-first bit-packed vector so the server can ingest it as one
/// OUE report per round. The domain size is the PIR catalog size;
/// callers must ensure each index is in range.
pub fn pack_subset_indices_as_bitvector(
    subset_indices: &[u64],
    domain_size: u64,
) -> Result<Vec<u8>, String> {
    let byte_len = ((domain_size as usize) + 7) / 8;
    let mut packed = vec![0u8; byte_len];
    for &idx in subset_indices {
        if idx >= domain_size {
            return Err(format!(
                "subset index {} is out of range for OUE domain size {}",
                idx, domain_size
            ));
        }
        let byte_index = (idx / 8) as usize;
        let bit_offset = (idx % 8) as u8;
        packed[byte_index] |= 1u8 << (7 - bit_offset);
    }
    Ok(packed)
}

#[cfg(test)]
mod tests {
    //! Protocol-flow tests for the promotion tracker and the
    //! subset-bitvector packer. Together these two drive multi-tier
    //! DP accounting: a child tier's window fills up with OUE
    //! reports; once threshold is hit, the tracker ranks resident
    //! items by estimated frequency and returns the top-K for
    //! promotion. The tests below exercise the full lifecycle
    //! (record -> rank -> flush -> reset) and the per-child
    //! isolation that makes fan-out topologies safe.

    use super::*;
    use std::collections::HashMap;

    /// Build a packed OUE-style bitvector of `domain_size` bits with
    /// a single bit set at `idx`. Used where we want a deterministic
    /// "clean" report so we can reason about rank ordering without
    /// fighting OUE noise.
    fn single_bit(idx: u64, domain_size: u64) -> Vec<u8> {
        let mut v = vec![0u8; ((domain_size as usize) + 7) / 8];
        v[(idx / 8) as usize] |= 1u8 << (7 - (idx % 8) as u8);
        v
    }

    #[test]
    fn disabled_tracker_never_signals_flush() {
        // threshold=0 disables the tracker (same for batch_size=0).
        let tracker = PromotionTracker::new(1.0, 8, 1, 0, 4);
        let fired = tracker.record_report("edge", &single_bit(0, 8));
        assert!(!fired);
        assert!(!tracker.is_enabled());
    }

    #[test]
    fn window_fires_flush_exactly_at_threshold() {
        let tracker = PromotionTracker::new(1.0, 8, 1, 3, 4);
        // Two reports: below threshold, should not fire.
        assert!(!tracker.record_report("edge", &single_bit(0, 8)));
        assert!(!tracker.record_report("edge", &single_bit(0, 8)));
        // Third report hits threshold.
        assert!(tracker.record_report("edge", &single_bit(0, 8)));
    }

    #[test]
    fn per_child_windows_are_isolated() {
        // Reports from child A must not advance child B's window
        // towards its threshold. Important for fan-out topologies
        // where one regional tier has multiple edges.
        let tracker = PromotionTracker::new(1.0, 8, 1, 2, 4);
        assert!(!tracker.record_report("edge-A", &single_bit(0, 8)));
        // One more report from A would fire A's window. Sending
        // from B should NOT fire anything yet.
        assert!(!tracker.record_report("edge-B", &single_bit(0, 8)));
        // A's next report fires A's window only.
        assert!(tracker.record_report("edge-A", &single_bit(0, 8)));
        // B still needs one more.
        assert!(tracker.record_report("edge-B", &single_bit(0, 8)));
    }

    #[test]
    fn rank_top_items_orders_by_estimated_frequency_descending() {
        let domain = 8u64;
        let tracker = PromotionTracker::new(1.0, domain, 1, 100, 3);
        // Index 3 is "hottest" (5 reports), 1 is middling (2 reports),
        // 6 is coldest (0 reports). Rank should return [3, 1, 6].
        for _ in 0..5 {
            tracker.record_report("edge", &single_bit(3, domain));
        }
        for _ in 0..2 {
            tracker.record_report("edge", &single_bit(1, domain));
        }
        let item_to_index = HashMap::from([
            ("item-hot".to_string(), 3u64),
            ("item-mid".to_string(), 1u64),
            ("item-cold".to_string(), 6u64),
        ]);
        let ranked = tracker.rank_top_items("edge", &item_to_index, 3);
        assert_eq!(ranked[0], "item-hot");
        assert_eq!(ranked[1], "item-mid");
        assert_eq!(ranked[2], "item-cold");
    }

    #[test]
    fn rank_top_items_limits_output_to_max_items() {
        let domain = 4u64;
        let tracker = PromotionTracker::new(1.0, domain, 1, 100, 2);
        tracker.record_report("edge", &single_bit(0, domain));
        tracker.record_report("edge", &single_bit(0, domain));
        tracker.record_report("edge", &single_bit(1, domain));
        let item_to_index = HashMap::from([
            ("a".to_string(), 0u64),
            ("b".to_string(), 1u64),
            ("c".to_string(), 2u64),
        ]);
        let ranked = tracker.rank_top_items("edge", &item_to_index, 2);
        assert_eq!(ranked.len(), 2);
    }

    #[test]
    fn rank_top_items_tie_breaks_by_pir_index_then_item_id() {
        // Items whose pir_indices never appear in a report have
        // equal (possibly slightly negative) estimated frequencies
        // because OUE debiasing subtracts q*n from every bucket.
        // Ordering must be deterministic: pir_index ascending,
        // then item_id ascending. This matters for reproducible
        // experiments across runs.
        let domain = 8u64;
        let tracker = PromotionTracker::new(1.0, domain, 1, 100, 4);
        // One report at pir_index 0 (which no item in the map
        // points at), so every item in item_to_index has the same
        // debiased estimate.
        tracker.record_report("edge", &single_bit(0, domain));
        let item_to_index = HashMap::from([
            ("beta".to_string(), 5u64),
            ("alpha".to_string(), 5u64),
            ("charlie".to_string(), 3u64),
        ]);
        let ranked = tracker.rank_top_items("edge", &item_to_index, 4);
        assert_eq!(ranked.len(), 3, "only 3 items in the map");
        // pir_index 3 beats pir_index 5; among pir_index 5, "alpha"
        // beats "beta" alphabetically.
        assert_eq!(ranked[0], "charlie");
        assert_eq!(ranked[1], "alpha");
        assert_eq!(ranked[2], "beta");
    }

    #[test]
    fn rank_top_items_returns_empty_for_unknown_child() {
        let tracker = PromotionTracker::new(1.0, 4, 1, 1, 1);
        let item_to_index = HashMap::from([("x".to_string(), 0u64)]);
        assert!(tracker
            .rank_top_items("never-seen", &item_to_index, 4)
            .is_empty());
    }

    #[test]
    fn reset_window_keeps_cumulative_aggregate() {
        let tracker = PromotionTracker::new(1.0, 4, 1, 100, 4);
        tracker.record_report("edge", &single_bit(0, 4));
        tracker.record_report("edge", &single_bit(0, 4));
        tracker.reset_window("edge");
        // Window is cleared but cumulative_requests is preserved.
        let states = tracker.by_child.lock().unwrap();
        let state = states.get("edge").expect("child should exist");
        assert_eq!(state.window_requests, 0);
        assert_eq!(state.cumulative_requests, 2);
        assert_eq!(state.window_estimator.report_count(), 0);
        assert_eq!(state.cumulative_estimator.report_count(), 2);
    }

    #[test]
    fn reset_child_clears_window_and_preserves_cumulative() {
        let tracker = PromotionTracker::new(1.0, 4, 1, 100, 4);
        tracker.record_report("edge", &single_bit(0, 4));
        tracker.record_report("edge", &single_bit(0, 4));
        tracker.reset_child("edge");
        let states = tracker.by_child.lock().unwrap();
        let state = states.get("edge").expect("child should exist");
        assert_eq!(state.window_requests, 0);
        assert_eq!(state.cumulative_requests, 2);
        assert_eq!(state.window_estimator.report_count(), 0);
        assert_eq!(state.cumulative_estimator.report_count(), 2);
    }

    #[test]
    fn reset_child_only_touches_requested_child() {
        // Critical: reset of one child must not touch another's
        // cumulative or window state. Without this, a promotion
        // flush from child A would destroy child B's signal.
        let tracker = PromotionTracker::new(1.0, 4, 1, 100, 4);
        tracker.record_report("edge-A", &single_bit(0, 4));
        tracker.record_report("edge-A", &single_bit(0, 4));
        tracker.record_report("edge-B", &single_bit(1, 4));
        tracker.reset_child("edge-A");
        let states = tracker.by_child.lock().unwrap();
        assert_eq!(states.get("edge-A").unwrap().cumulative_requests, 2);
        assert_eq!(states.get("edge-A").unwrap().window_requests, 0);
        assert_eq!(states.get("edge-B").unwrap().cumulative_requests, 1);
    }

    #[test]
    fn reset_all_clears_every_child() {
        let tracker = PromotionTracker::new(1.0, 4, 1, 100, 4);
        tracker.record_report("edge-A", &single_bit(0, 4));
        tracker.record_report("edge-B", &single_bit(1, 4));
        tracker.reset_all();
        let states = tracker.by_child.lock().unwrap();
        for (_, state) in states.iter() {
            assert_eq!(state.cumulative_requests, 1);
            assert_eq!(state.window_requests, 0);
        }
    }

    #[test]
    fn reset_disabled_active_indices_rebase_and_clear_raw_sums() {
        let tracker = PromotionTracker::new_with_reset_policy(1.0, 4, 1, 100, 4, false);
        tracker.sync_active_indices([0, 1]);
        tracker.record_report("edge", &single_bit(0, 4));
        {
            let states = tracker.by_child.lock().unwrap();
            let state = states.get("edge").unwrap();
            assert_eq!(state.cumulative_estimator.raw_sum(0), 1);
            assert_eq!(state.cumulative_estimator.raw_sum(1), 0);
        }

        tracker.sync_active_indices([1, 2]);
        let states = tracker.by_child.lock().unwrap();
        let state = states.get("edge").unwrap();
        assert_eq!(state.cumulative_estimator.raw_sum(0), 0);
        assert_eq!(state.cumulative_estimator.raw_sum(1), 0);
        assert_eq!(state.cumulative_estimator.raw_sum(2), 0);
        assert_eq!(state.window_estimator.raw_sum(0), 0);
        assert_eq!(state.window_estimator.raw_sum(2), 0);
    }

    #[test]
    fn reset_disabled_rank_top_items_uses_cumulative_delta_estimate() {
        let tracker = PromotionTracker::new_with_reset_policy(1.0, 4, 1, 2, 4, false);
        tracker.sync_active_indices([0, 1]);
        tracker.record_report("edge", &single_bit(1, 4));
        assert!(tracker.record_report("edge", &single_bit(1, 4)));
        tracker.reset_window("edge");

        let item_to_index = HashMap::from([("cold".to_string(), 0u64), ("hot".to_string(), 1u64)]);
        let ranked = tracker.rank_top_items("edge", &item_to_index, 2);
        assert_eq!(ranked, vec!["hot".to_string(), "cold".to_string()]);
        let states = tracker.by_child.lock().unwrap();
        let state = states.get("edge").unwrap();
        assert_eq!(state.window_requests, 0);
        assert_eq!(state.cumulative_estimator.raw_sum(1), 2);
        assert_eq!(state.window_estimator.raw_sum(1), 2);
    }

    #[test]
    fn next_batch_id_is_monotonic() {
        let tracker = PromotionTracker::new(1.0, 4, 1, 1, 1);
        let ids: Vec<u64> = (0..5).map(|_| tracker.next_batch_id()).collect();
        for w in ids.windows(2) {
            assert!(w[1] > w[0], "batch ids must strictly increase: {:?}", ids);
        }
    }

    // pack_subset_indices_as_bitvector — protocol format tests.

    #[test]
    fn pack_subset_empty_returns_zeroed_buffer_of_correct_length() {
        let packed = pack_subset_indices_as_bitvector(&[], 16).unwrap();
        assert_eq!(packed, vec![0u8; 2]);
    }

    #[test]
    fn pack_subset_msb_first_layout_matches_oue_convention() {
        // catalog_size=16 -> 2 bytes. Bits numbered 0..15 from MSB
        // of byte 0. Indices [0, 3, 15] should yield:
        //   byte 0 = 1001_0000 (bit 0 MSB, bit 3 = 0x10)
        //   byte 1 = 0000_0001 (bit 15 LSB)
        let packed = pack_subset_indices_as_bitvector(&[0, 3, 15], 16).unwrap();
        assert_eq!(packed.len(), 2);
        assert_eq!(packed[0], 0b1001_0000);
        assert_eq!(packed[1], 0b0000_0001);
    }

    #[test]
    fn pack_subset_rejects_out_of_range_index() {
        let err = pack_subset_indices_as_bitvector(&[8], 8).unwrap_err();
        assert!(
            err.contains("out of range"),
            "expected out-of-range error, got: {}",
            err
        );
    }

    #[test]
    fn pack_subset_non_multiple_of_eight_domain_has_extra_padding_byte() {
        // catalog_size=9 -> 2 bytes. Bit 8 (the only one beyond
        // byte 0) goes into byte 1's MSB position.
        let packed = pack_subset_indices_as_bitvector(&[8], 9).unwrap();
        assert_eq!(packed.len(), 2);
        assert_eq!(packed[0], 0);
        assert_eq!(packed[1], 0b1000_0000);
    }

    #[test]
    fn pack_subset_duplicate_indices_set_same_bit_once() {
        // OR semantics: duplicates are no-ops (still a valid bitmap).
        let packed = pack_subset_indices_as_bitvector(&[2, 2, 2], 8).unwrap();
        assert_eq!(packed, vec![0b0010_0000]);
    }
}
