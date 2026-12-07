//! CDN-side OUE server. This is the only DP protocol supported by
//! the CDN: PIR-Full produces one OUE report per request, PIR-Subset
//! packs the queried subset into one OUE report per round
//! (`pir_subset_rounds`).
//!
//! OUE rounds are encoded via `OUE::new_with_rounds`, which adjusts
//! `p`, `q`, `pure_p`, and `pure_q` so multi-round accounting is
//! consistent; the server's debiasing math consumes those fields.
use frequency_estimation::oue;
use std::sync::{Arc, Mutex};

struct OueState {
    sum: Vec<u64>,
    n: u64,
}

pub struct OUEServer {
    protocol: oue::OUE,
    state: Arc<Mutex<OueState>>,
    logger: Option<Arc<crate::logger::Logger>>,
}

impl OUEServer {
    pub fn new(epsilon: f64, domain_size: u64) -> Self {
        Self::new_with_logger_and_rounds(epsilon, domain_size, 1, None)
    }

    pub fn new_with_logger(
        epsilon: f64,
        domain_size: u64,
        logger: Option<Arc<crate::logger::Logger>>,
    ) -> Self {
        Self::new_with_logger_and_rounds(epsilon, domain_size, 1, logger)
    }

    pub fn new_with_rounds(epsilon: f64, domain_size: u64, rounds: i32) -> Self {
        Self::new_with_logger_and_rounds(epsilon, domain_size, rounds, None)
    }

    pub fn new_with_logger_and_rounds(
        epsilon: f64,
        domain_size: u64,
        rounds: i32,
        logger: Option<Arc<crate::logger::Logger>>,
    ) -> Self {
        let protocol = oue::OUE::new_with_rounds(epsilon, domain_size, rounds.max(1));
        let state = Arc::new(Mutex::new(OueState {
            sum: vec![0u64; domain_size as usize],
            n: 0,
        }));
        if let Some(ref log) = logger {
            log.log(&format!(
                "[OUEServer] Initialized: epsilon={}, domain_size={}, rounds={}",
                epsilon, domain_size, protocol.rounds
            ));
        }
        Self {
            protocol,
            state,
            logger,
        }
    }

    /// Ingest one perturbed OUE report. `packed` is the MSB-first
    /// bit-packed perturbed vector produced by `OUE::perturb`.
    pub fn add_report(&self, packed: Vec<u8>) {
        let mut s = self.state.lock().unwrap();
        let domain_size = s.sum.len();
        for (byte_idx, &byte) in packed.iter().enumerate() {
            let start_bit = byte_idx * 8;
            if start_bit >= domain_size {
                break;
            }
            for bit_offset in 0..8 {
                let bit_index = start_bit + bit_offset;
                if bit_index >= domain_size {
                    break;
                }
                if (byte >> (7 - bit_offset)) & 1 != 0 {
                    s.sum[bit_index] += 1;
                }
            }
        }
        s.n += 1;
        if let Some(ref logger) = self.logger {
            logger.log(&format!(
                "[OUEServer] Added report: size={} bytes, total_reports={}, sum={:?}",
                packed.len(),
                s.n,
                s.sum
            ));
        }
    }

    pub fn get_single_index_estimate(&self, domain_index: u64, n: u64) -> f64 {
        let s = self.state.lock().unwrap();
        if n == 0 || (domain_index as usize) >= s.sum.len() {
            return 0.0;
        }
        self.estimate_from_observation(s.sum[domain_index as usize], n)
    }

    pub fn estimate_from_observation(&self, raw_sum: u64, n: u64) -> f64 {
        if n == 0 {
            return 0.0;
        }
        let denominator = self.protocol.pure_p - self.protocol.pure_q;
        if denominator.abs() < f64::EPSILON {
            return 0.0;
        }
        let n_times_pure_q = n as f64 * self.protocol.pure_q;
        (raw_sum as f64 - n_times_pure_q) / denominator
    }

    pub fn report_count(&self) -> u64 {
        self.state.lock().unwrap().n
    }

    pub fn raw_sum(&self, domain_index: u64) -> u64 {
        let s = self.state.lock().unwrap();
        s.sum.get(domain_index as usize).copied().unwrap_or(0)
    }

    pub fn set_raw_sum(&self, domain_index: u64, value: u64) {
        let mut s = self.state.lock().unwrap();
        if let Some(sum) = s.sum.get_mut(domain_index as usize) {
            *sum = value;
        }
    }

    pub fn ensure_raw_sum_at_least(&self, domain_index: u64, value: u64) {
        let mut s = self.state.lock().unwrap();
        if let Some(sum) = s.sum.get_mut(domain_index as usize) {
            *sum = (*sum).max(value);
        }
    }

    pub fn reset(&self) {
        let mut s = self.state.lock().unwrap();
        s.sum.fill(0);
        s.n = 0;
        if let Some(ref logger) = self.logger {
            logger.log(&format!("[OUEServer] Reset: sum={:?}, n={}", s.sum, s.n));
        }
    }

    pub fn reset_domain_index(&self, domain_index: u64, report_count: u64) {
        let mut s = self.state.lock().unwrap();
        if (domain_index as usize) < s.sum.len() {
            s.sum[domain_index as usize] = 0;
            if s.n >= report_count {
                s.n -= report_count;
            } else {
                s.n = 0;
            }
        }
    }

    pub fn protocol(&self) -> &oue::OUE {
        &self.protocol
    }
}

#[cfg(test)]
mod tests {
    //! Protocol-flow tests for the server-side OUE aggregator.
    //! These validate the end-to-end DP pipeline:
    //!   client perturb -> server aggregate -> server debias
    //! works correctly for both rounds=1 and rounds>1. If the
    //! compounded (p, q) on either side drift apart, debiasing
    //! produces systematically biased estimates, which corrupts
    //! every DPLFU eviction and every promotion ranking.

    use super::*;
    use frequency_estimation::oue::OUE;

    /// Generates `count` perturbed OUE reports for the same true
    /// index and streams them into `server`. Returns the reports
    /// themselves so tests can also aggregate manually if needed.
    fn perturb_and_ingest(
        client: &OUE,
        server: &OUEServer,
        true_index: u64,
        count: usize,
    ) -> Vec<Vec<u8>> {
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            let r = client.perturb(true_index);
            server.add_report(r.clone());
            out.push(r);
        }
        out
    }

    #[test]
    fn rounds_one_equivalent_to_base_oue_p_and_q() {
        // With rounds=1, new_with_rounds should produce the same
        // (p, q) as the plain OUE::new path.
        let base = OUE::new(1.0, 32);
        let rounded = OUE::new_with_rounds(1.0, 32, 1);
        assert!((base.p - rounded.p).abs() < 1e-12);
        assert!((base.q - rounded.q).abs() < 1e-12);
        assert_eq!(rounded.rounds, 1);
    }

    #[test]
    fn rounds_gt_one_compounds_probabilities_strictly_upwards() {
        // Invariants of the compounding formula:
        //   p_r = 1 - (1 - p_0)^r  > p_0
        //   q_r = 1 - (1 - q_0)^r  > q_0
        // (strictly increasing in r, asymptoting to 1.)
        let base = OUE::new(1.0, 32);
        let r3 = OUE::new_with_rounds(1.0, 32, 3);
        assert!(r3.p > base.p, "compounded p should be larger");
        assert!(r3.q > base.q, "compounded q should be larger");
        assert_eq!(r3.rounds, 3);

        let expected_p = 1.0 - (1.0 - 0.5f64).powi(3);
        let expected_q = 1.0 - (1.0 - 1.0 / ((1.0f64).exp() + 1.0)).powi(3);
        assert!(
            (r3.p - expected_p).abs() < 1e-12,
            "expected p={}, got {}",
            expected_p,
            r3.p
        );
        assert!(
            (r3.q - expected_q).abs() < 1e-12,
            "expected q={}, got {}",
            expected_q,
            r3.q
        );
    }

    #[test]
    fn debias_recovers_frequency_under_base_oue() {
        // Happy path: epsilon=5 (high signal), rounds=1, flood the
        // estimator with 5000 same-index reports, verify the
        // debiased count comes back close to 5000 for that index
        // and close to 0 for other indices.
        let domain = 8u64;
        let eps = 5.0;
        let trials = 5_000u64;
        let true_idx = 3u64;
        let client = OUE::new(eps, domain);
        let server = OUEServer::new(eps, domain);
        perturb_and_ingest(&client, &server, true_idx, trials as usize);
        let est = server.get_single_index_estimate(true_idx, trials);
        // Allow 20% slack for randomness; tight enough to catch
        // systematic bias, loose enough to not be flaky.
        let trials_f = trials as f64;
        assert!(
            (est - trials_f).abs() / trials_f < 0.2,
            "estimate for true index was {}, expected ~{}",
            est,
            trials
        );
        for other in [0u64, 5, 7] {
            let est = server.get_single_index_estimate(other, trials);
            assert!(
                (est / trials_f).abs() < 0.2,
                "estimate for non-reported index {} was {}, expected ~0",
                other,
                est
            );
        }
    }

    #[test]
    fn debias_recovers_frequency_under_rounds_gt_one() {
        // Both sides use new_with_rounds(rounds=4). Client produces
        // one report per call but with compounded (p, q), server
        // debiases with the same compounded (p, q). Estimate for
        // the true index should still recover the report count.
        let domain = 16u64;
        let eps = 5.0;
        let rounds = 4;
        let trials = 4_000u64;
        let true_idx = 11u64;
        let client = OUE::new_with_rounds(eps, domain, rounds);
        let server = OUEServer::new_with_rounds(eps, domain, rounds);
        perturb_and_ingest(&client, &server, true_idx, trials as usize);
        let est = server.get_single_index_estimate(true_idx, trials);
        let trials_f = trials as f64;
        assert!(
            (est - trials_f).abs() / trials_f < 0.3,
            "compounded-OUE estimate for true index was {}, expected ~{}",
            est,
            trials
        );
    }

    #[test]
    fn reset_clears_aggregates_and_report_count() {
        let server = OUEServer::new(1.0, 8);
        server.add_report(vec![0b1000_0000]);
        server.add_report(vec![0b1000_0000]);
        assert_eq!(server.report_count(), 2);
        server.reset();
        assert_eq!(server.report_count(), 0);
        // After reset, the estimate must also be zero.
        assert_eq!(server.get_single_index_estimate(0, 0), 0.0);
    }

    #[test]
    fn reset_domain_index_zeros_only_that_bucket() {
        let server = OUEServer::new(1.0, 4);
        // Inject deterministic reports: two setting bit 0, one
        // setting bit 1. After reset_domain_index(0, 2):
        //   * n drops by 2 (the provided report_count arg)
        //   * bit-0 counter is cleared
        //   * bit-1 counter is untouched
        server.add_report(vec![0b1000_0000]);
        server.add_report(vec![0b1000_0000]);
        server.add_report(vec![0b0100_0000]);
        assert_eq!(server.report_count(), 3);
        server.reset_domain_index(0, 2);
        assert_eq!(server.report_count(), 1);
        // The bit-0 bucket is zeroed: estimate for index 0 with the
        // single remaining report should be LESS than the estimate
        // for index 1 (which still has its count). We don't assert
        // an exact zero because the debiasing subtraction can leave
        // a negative residual for empty buckets, which is expected.
        let e0 = server.get_single_index_estimate(0, 1);
        let e1 = server.get_single_index_estimate(1, 1);
        assert!(
            e1 > e0,
            "bit-1 bucket ({}) should outrank bit-0 ({}) after reset",
            e1,
            e0
        );
    }

    #[test]
    fn add_report_tolerates_undersized_packed_bytes() {
        // OUE perturbation emits ceil(d/8) bytes, but add_report
        // should not crash if given fewer — bits beyond the
        // supplied range simply aren't counted.
        let server = OUEServer::new(1.0, 32);
        server.add_report(vec![0b1000_0000]); // only byte 0
        assert_eq!(server.report_count(), 1);
    }
}
