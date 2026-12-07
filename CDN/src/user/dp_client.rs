//! Client-side DP perturbation. OUE-only.
//!
//! PIR-Full emits one OUE report per request.
//! PIR-Subset emits `rounds` OUE reports per subset query, where each
//! round packs the queried subset's indices into one OUE perturbed
//! bitvector (with the noise parameters re-derived via
//! `OUE::new_with_rounds`).
use frequency_estimation::oue::OUE;

/// Thin wrapper around `frequency_estimation::oue::OUE` that exposes
/// both single-index (Full) and subset (Subset) perturbation.
pub struct DPClient {
    oue: OUE,
}

impl DPClient {
    pub fn new(epsilon: f64, domain_size: u64) -> Self {
        Self {
            oue: OUE::new(epsilon, domain_size),
        }
    }

    pub fn new_with_rounds(epsilon: f64, domain_size: u64, rounds: i32) -> Self {
        Self {
            oue: OUE::new_with_rounds(epsilon, domain_size, rounds),
        }
    }

    pub fn domain_size(&self) -> u64 {
        self.oue.domain_size()
    }

    /// Perturb a single domain index (PIR-Full). Returns the OUE-packed
    /// bitvector that the client POSTs to `/report/<origin>`.
    pub fn perturb(&self, domain_index: u64) -> PerturbedValue {
        PerturbedValue::OUE(self.oue.perturb(domain_index))
    }

    /// Perturb a *subset* of indices as one OUE report with
    /// properly calibrated per-bit Bernoulli draws.
    ///
    /// Unlike `perturb` (which targets a single true index), subset
    /// perturbation treats every `idx in subset` as a "true" bit and
    /// every other index as a "false" bit, then:
    ///   - flips each true bit to 1 with probability `self.oue.p`
    ///   - flips each false bit to 1 with probability `self.oue.q`
    ///
    /// The `(p, q)` values come from the underlying `OUE`, which is
    /// constructed via `OUE::new_with_rounds(epsilon, domain_size, k)`
    /// where `k` is the expected number of true bits per report. With
    /// `rounds = k`, the library compounds the base `p`/`q` so total
    /// ε accounting across the `k` indices matches the configured
    /// budget. Callers who want per-index ε (i.e. standard OUE
    /// composition) should build the client with
    /// `DPClient::new_with_rounds(epsilon, domain_size, k)` and use
    /// this method once per subset query.
    ///
    /// Returns one packed bitvector ready to POST; the server
    /// debiases using `OUEServer::get_single_index_estimate` with
    /// the same `(p, q)` parameterisation.
    pub fn perturb_subset(&self, subset: &[u64]) -> PerturbedValue {
        use rand::RngCore;

        let d = self.oue.domain_size() as usize;
        let byte_count = (d + 7) / 8;
        let mut rng = rand::thread_rng();

        // Build a membership bitmap of the subset so per-bit lookup is O(1).
        // We assume `subset` is small relative to domain_size; the cost is
        // dominated by the d-many Bernoulli draws below anyway.
        let mut is_true = vec![false; d];
        for &idx in subset {
            debug_assert!((idx as usize) < d);
            if (idx as usize) < d {
                is_true[idx as usize] = true;
            }
        }

        // Quantised thresholds (step = 1/256) — matches the quantisation
        // strategy used by `OUE::perturb` in the frequency-estimation
        // crate, so client and library behave identically.
        let thr_p = (self.oue.p.clamp(0.0, 1.0) * 256.0) as u8;
        let thr_q = (self.oue.q.clamp(0.0, 1.0) * 256.0) as u8;

        let mut packed = vec![0u8; byte_count];
        for byte_i in 0..byte_count {
            // Draw 8 uniform bytes from one u64 (same trick as OUE::perturb).
            let r = rng.next_u64();
            let mut out = 0u8;
            for bit in 0..8 {
                let i = byte_i * 8 + bit;
                if i >= d {
                    break;
                }
                let u = ((r >> (bit * 8)) & 0xFF) as u8;
                let thr = if is_true[i] { thr_p } else { thr_q };
                if u < thr {
                    out |= 1u8 << (7 - bit);
                }
            }
            packed[byte_i] = out;
        }

        // Mask off any stray high bits beyond the domain_size boundary
        // so the report never claims a value we can't debias.
        let rem = d & 7;
        if rem != 0 {
            packed[byte_count - 1] &= 0xFFu8.wrapping_shl(8 - rem as u32);
        }
        PerturbedValue::OUE(packed)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PerturbedValue {
    OUE(Vec<u8>),
}

impl PerturbedValue {
    pub fn to_bytes(&self) -> Vec<u8> {
        match self {
            PerturbedValue::OUE(bytes) => bytes.clone(),
        }
    }

    pub fn into_bytes(self) -> Vec<u8> {
        match self {
            PerturbedValue::OUE(bytes) => bytes,
        }
    }

    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        Some(PerturbedValue::OUE(bytes.to_vec()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_oue_client_perturb_length() {
        let client = DPClient::new(1.0, 64);
        let perturbed = client.perturb(7);
        match perturbed {
            PerturbedValue::OUE(bytes) => assert_eq!(bytes.len(), 8),
        }
    }

    #[test]
    fn test_oue_subset_length_matches_domain() {
        let client = DPClient::new(1.0, 16);
        let PerturbedValue::OUE(bytes) = client.perturb_subset(&[0, 3, 15]);
        assert_eq!(bytes.len(), 2);
    }

    #[test]
    fn test_oue_subset_biases_true_indices() {
        // Over many trials, bits in the subset should be set with
        // probability ~p (0.5 for base OUE), bits outside with
        // probability ~q < 0.5. The gap is large with epsilon=5 so
        // a modest trial count suffices.
        let d: u64 = 64;
        let client = DPClient::new(5.0, d);
        let subset = [1u64, 17u64, 42u64];
        let trials = 2_000;
        let mut true_hits = [0u32; 3];
        let mut false_hits = 0u32;
        let mut false_total = 0u32;
        for _ in 0..trials {
            let PerturbedValue::OUE(bytes) = client.perturb_subset(&subset);
            for i in 0..d {
                let byte = (i / 8) as usize;
                let bit = (i % 8) as u8;
                let is_set = (bytes[byte] >> (7 - bit)) & 1 != 0;
                if let Some(pos) = subset.iter().position(|s| *s == i) {
                    if is_set {
                        true_hits[pos] += 1;
                    }
                } else {
                    false_total += 1;
                    if is_set {
                        false_hits += 1;
                    }
                }
            }
        }
        // True bits should be set at rate ~ p = 0.5, false at rate ~ q.
        // With epsilon=5, q ≈ 1/(e^5 + 1) ≈ 0.0066.
        for hits in true_hits.iter() {
            let rate = *hits as f64 / trials as f64;
            assert!(rate > 0.3 && rate < 0.7, "true-bit rate was {}", rate);
        }
        let false_rate = false_hits as f64 / false_total as f64;
        assert!(false_rate < 0.2, "false-bit rate was {}", false_rate);
    }

    #[test]
    fn test_oue_new_with_rounds() {
        let client = DPClient::new_with_rounds(1.0, 32, 4);
        let _ = client.perturb(5);
    }

    // ---- Protocol-flow tests for the client-side perturbation ----
    //
    // These confirm the statistical contract `DPClient` is supposed
    // to provide: single-index `perturb` must set the true bit
    // with prob ≈ p and non-true bits with prob ≈ q; `perturb_subset`
    // must do the same element-wise using compounded (p, q) when
    // constructed via `new_with_rounds`. Any regression in these
    // probabilities makes the server's debiasing wrong even though
    // both sides compile.

    fn bit_set(bytes: &[u8], idx: u64) -> bool {
        (bytes[(idx / 8) as usize] >> (7 - (idx % 8) as u8)) & 1 != 0
    }

    #[test]
    fn perturb_single_index_sets_true_bit_at_rate_p() {
        // epsilon=5 gives q ≈ 0.00669, p = 0.5. With 4000 trials the
        // true-bit rate must land in [0.42, 0.58].
        let d: u64 = 32;
        let client = DPClient::new(5.0, d);
        let trials = 4_000u64;
        let true_idx = 7u64;
        let mut hits = 0u64;
        for _ in 0..trials {
            let PerturbedValue::OUE(b) = client.perturb(true_idx);
            if bit_set(&b, true_idx) {
                hits += 1;
            }
        }
        let rate = hits as f64 / trials as f64;
        assert!(
            rate > 0.42 && rate < 0.58,
            "true-bit rate {} should be ~p=0.5",
            rate
        );
    }

    #[test]
    fn perturb_single_index_sets_false_bits_at_rate_q() {
        // With epsilon=5, q ≈ 1/(e^5+1) ≈ 0.00669. Over 2000 trials
        // and 31 non-true bits, total hits expected ≈ 2000*31*0.007 ≈ 415.
        // Allow a generous envelope so CI doesn't flake.
        let d: u64 = 32;
        let client = DPClient::new(5.0, d);
        let trials = 2_000u64;
        let true_idx = 7u64;
        let mut hits = 0u64;
        let mut slots = 0u64;
        for _ in 0..trials {
            let PerturbedValue::OUE(b) = client.perturb(true_idx);
            for i in 0..d {
                if i == true_idx {
                    continue;
                }
                slots += 1;
                if bit_set(&b, i) {
                    hits += 1;
                }
            }
        }
        let rate = hits as f64 / slots as f64;
        // q=0.00669. Accept anything in [0.0, 0.05].
        assert!(
            rate < 0.05,
            "false-bit rate {} was too high (expected ~q≈0.007)",
            rate
        );
    }

    #[test]
    fn perturb_subset_with_rounds_inflates_false_bit_rate() {
        // Core guarantee of new_with_rounds: compounded (p, q) both
        // go UP with r. Concretely, the expected non-subset-bit
        // rate with r=4 should be noticeably higher than with r=1.
        // We don't assert exact values (randomness), just the
        // monotonic direction — that alone catches "I forgot to
        // pass rounds" bugs.
        let d: u64 = 64;
        let subset = [3u64, 17u64, 42u64];
        let trials = 1_000u64;

        let count_false_hits = |client: &DPClient| -> u64 {
            let mut hits = 0u64;
            for _ in 0..trials {
                let PerturbedValue::OUE(b) = client.perturb_subset(&subset);
                for i in 0..d {
                    if subset.contains(&i) {
                        continue;
                    }
                    if bit_set(&b, i) {
                        hits += 1;
                    }
                }
            }
            hits
        };

        let base = DPClient::new(1.0, d);
        let rounded = DPClient::new_with_rounds(1.0, d, 4);
        let hits_base = count_false_hits(&base);
        let hits_rounded = count_false_hits(&rounded);
        assert!(
            hits_rounded > hits_base,
            "rounds=4 false-bit hits ({}) should exceed rounds=1 ({}); if not, rounds plumbing is broken",
            hits_rounded,
            hits_base
        );
    }

    #[test]
    fn perturbed_value_roundtrip_via_bytes() {
        // Confirms the wire-format functions are inverses so a
        // client can serialise a report and a server can deserialise
        // it back — both sides of /report use this pair.
        let bytes = vec![0x42u8, 0x00, 0xFF];
        let pv = PerturbedValue::from_bytes(&bytes).unwrap();
        assert_eq!(pv.clone().into_bytes(), bytes);
        assert_eq!(pv.to_bytes(), bytes);
    }
}
