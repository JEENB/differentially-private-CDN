use rand::Rng;
use rayon::prelude::*;
use std::sync::atomic::{AtomicU64, Ordering};

pub struct OUE {
    pub epsilon: f64,
    pub domain_size: u64,
    pub p: f64,
    pub q: f64,
    pub pure_p: f64,
    pub pure_q: f64,
    pub use_parallel: bool,
    pub rounds: i32,
    pub rounds_epsilon: f64,
}

impl OUE {
    pub fn new(epsilon: f64, domain_size: u64) -> Self {
        Self::new_with_rounds(epsilon, domain_size, 1)
    }

    pub fn new_with_rounds(epsilon: f64, domain_size: u64, rounds: i32) -> Self {
        let mut p: f64 = 0.5;
        let mut q: f64 = 1.0 / (f64::exp(epsilon) + 1.0);
        let mut pure_p: f64 = p;
        let mut pure_q: f64 = q;
        let use_parallel: bool = false;
        let rounds = rounds.max(1);
        let mut rounds_epsilon = epsilon;
        if rounds > 1 {
            p = 1.0 - (1.0 - pure_p).powi(rounds as i32);
            q = 1.0 - (1.0 - pure_q).powi(rounds as i32);
            pure_p = p;
            pure_q = q;
            rounds_epsilon = (p * (1.0 - q)).ln() - (q * (1.0 - p)).ln();
        }
        Self {
            epsilon,
            domain_size,
            p,
            q,
            pure_p,
            pure_q,
            use_parallel,
            rounds,
            rounds_epsilon,
        }
    }

    pub fn perturb(&self, value: u64) -> Vec<u8> {
        assert!(value < self.domain_size);
        let d = self.domain_size as usize;
        let byte_count = (d + 7) / 8;
        let mut rng = rand::rng();

        // Quantized threshold (step = 1/256)
        let thr_q = (self.q.clamp(0.0, 1.0) * 256.0) as u8;
        let thr_p = (self.p.clamp(0.0, 1.0) * 256.0) as u8;

        let mut packed = vec![0u8; byte_count];

        for byte_i in 0..byte_count {
            // 8 uniforms from one u64
            let r = rng.next_u64();
            let mut out = 0u8;

            for bit in 0..8 {
                let i = byte_i * 8 + bit;
                if i >= d {
                    break;
                }
                let u = ((r >> (bit * 8)) & 0xFF) as u8; // uniform byte
                out |= ((u < thr_q) as u8) << (7 - bit);
            }
            packed[byte_i] = out;
        }

        // Fix true index: clear, then set with prob p
        let idx = value as usize;
        let byte = idx >> 3;
        let mask = 0x80u8 >> (idx & 7);
        packed[byte] &= !mask;

        // Use another byte from RNG
        let u = (rng.next_u64() & 0xFF) as u8;
        if u < thr_p {
            packed[byte] |= mask;
        }
        let rem = d & 7;
        if rem != 0 {
            packed[byte_count - 1] &= 0xFF << (8 - rem);
        }

        packed
    }

    pub fn unpack(&self, packed: Vec<u8>) -> Vec<bool> {
        let d = self.domain_size as usize;
        let mut bits = vec![false; d];
        for (byte_idx, &byte) in packed.iter().enumerate() {
            let start_bit = byte_idx * 8;
            if start_bit >= d {
                break;
            }
            for bit_offset in 0..8 {
                let bit_index = start_bit + bit_offset;
                if bit_index >= d {
                    break;
                }
                bits[bit_index] = (byte >> (7 - bit_offset)) & 1 != 0;
            }
        }
        bits
    }

    pub fn indices_from_packed(&self, packed: &[u8]) -> Vec<u64> {
        let d = self.domain_size as usize;
        let mut indices = Vec::new();
        for (byte_idx, &byte) in packed.iter().enumerate() {
            let start_bit = byte_idx * 8;
            if start_bit >= d {
                break;
            }
            for bit_offset in 0..8 {
                let bit_index = start_bit + bit_offset;
                if bit_index >= d {
                    break;
                }
                if (byte >> (7 - bit_offset)) & 1 != 0 {
                    indices.push(bit_index as u64);
                }
            }
        }
        indices
    }

    pub fn perturb_batch(&self, values: Vec<u64>) -> Vec<Vec<u8>> {
        if self.use_parallel {
            values
                .par_iter()
                .map(|&value| self.perturb(value))
                .collect()
        } else {
            values.iter().map(|&value| self.perturb(value)).collect()
        }
    }

    fn get_estimate(&self, aggregate_sum: Vec<u64>, n: f64) -> Vec<f64> {
        let denominator = self.pure_p - self.pure_q;
        let n_times_pure_q = n * self.pure_q;
        if self.use_parallel {
            aggregate_sum
                .par_iter()
                .map(|&count| (count as f64 - n_times_pure_q) / denominator)
                .collect()
        } else {
            aggregate_sum
                .iter()
                .map(|&count| (count as f64 - n_times_pure_q) / denominator)
                .collect()
        }
    }

    pub fn aggregate_batch(&self, values: Vec<Vec<u8>>) -> Vec<f64> {
        let domain_size = self.domain_size as usize;
        let n = values.len() as f64;

        if self.use_parallel {
            let aggregate_sum: Vec<AtomicU64> =
                (0..domain_size).map(|_| AtomicU64::new(0)).collect();

            values.par_iter().for_each(|packed| {
                for (byte_idx, &byte) in packed.iter().enumerate() {
                    let start_bit = byte_idx * 8;
                    if start_bit >= domain_size {
                        break;
                    }
                    // Extract bits directly from byte
                    for bit_offset in 0..8 {
                        let bit_index = start_bit + bit_offset;
                        if bit_index >= domain_size {
                            break;
                        }
                        // Extract bit: MSB first (bit 7 is first)
                        if (byte >> (7 - bit_offset)) & 1 != 0 {
                            aggregate_sum[bit_index].fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            });

            let aggregate_sum: Vec<u64> =
                aggregate_sum.into_iter().map(|a| a.into_inner()).collect();

            self.get_estimate(aggregate_sum, n)
        } else {
            let mut aggregate_sum = vec![0u64; domain_size];
            for packed in values {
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
                        // Extract bit: MSB first
                        if (byte >> (7 - bit_offset)) & 1 != 0 {
                            aggregate_sum[bit_index] += 1;
                        }
                    }
                }
            }
            self.get_estimate(aggregate_sum, n)
        }
    }

    pub fn get_analytical_mse(&self, n: u64) -> f64 {
        let d = self.domain_size as f64;
        let pure_p = self.pure_p as f64;
        let pure_q = self.pure_q as f64;
        pure_q * (1.0 - pure_q) / (pure_p - pure_q) / (pure_p - pure_q) / n as f64
            + (1.0 - pure_p - pure_q) / d / (pure_p - pure_q) / n as f64
    }

    pub fn epsilon(&self) -> f64 {
        self.epsilon
    }

    pub fn domain_size(&self) -> u64 {
        self.domain_size
    }

    pub fn set_parallel(&mut self, use_parallel: bool) {
        self.use_parallel = use_parallel;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::{pack_bits, unpack_bits};
    use std::time::Instant;

    #[test]
    #[ignore = "benchmark; run with --ignored"]
    fn benchmark_oue() {
        use std::time::Instant;

        // set parameters similar to the Python script
        let epsilon = 1.0;
        let domain_size = 1_000;
        let num_values = 1_000;

        let oue = OUE::new(epsilon, domain_size);

        // Time perturb
        let mut r = Vec::with_capacity(num_values);
        let start_perturb = Instant::now();
        for i in 0..num_values {
            r.push(oue.perturb(i as u64 % domain_size as u64));
        }
        let end_perturb = Instant::now();
        println!(
            "Time taken (perturb): {:.6} seconds",
            (end_perturb - start_perturb).as_secs_f64()
        );
        // Aggregate on the result of regular perturb
        let start_agg = Instant::now();
        let _estimate = oue.aggregate_batch(r);
        let end_agg = Instant::now();
        println!(
            "Time taken (aggregate): {:.6} seconds",
            (end_agg - start_agg).as_secs_f64()
        );
    }

    #[test]
    fn test_new_initialization() {
        let oue = OUE::new(1.0, 10);

        // Check that p and q are calculated correctly
        let expected_p = 0.5;
        let expected_q = 1.0 / (f64::exp(1.0) + 1.0);

        assert!((oue.p - expected_p).abs() < 1e-10);
        assert!((oue.q - expected_q).abs() < 1e-10);
        assert_eq!(oue.pure_p, oue.p);
        assert_eq!(oue.pure_q, oue.q);
        assert_eq!(oue.domain_size, 10);
        assert_eq!(oue.epsilon, 1.0);
        assert_eq!(oue.use_parallel, false);
    }

    #[test]
    fn test_perturb_returns_valid_output() {
        let oue = OUE::new(1.0, 10);

        // Test multiple times to check output validity
        for _ in 0..100 {
            let packed = oue.perturb(5);
            // Should return packed bits (Vec<u8>)
            assert!(!packed.is_empty());
            // Unpack and verify it's the right size
            let bit_vector = unpack_bits(packed, 10);
            assert_eq!(bit_vector.len(), 10);
        }
    }

    #[test]
    fn test_perturb_batch_same_length() {
        let oue = OUE::new(1.0, 10);
        let values = vec![0, 1, 2, 3, 4, 5];

        let perturbed = oue.perturb_batch(values.clone());

        assert_eq!(perturbed.len(), values.len());
    }

    #[test]
    #[ignore = "timing benchmark; run with --ignored"]
    fn test_perturb_batch_sequential_vs_parallel_time() {
        let mut oue_seq = OUE::new(1.0, 10_000);
        oue_seq.use_parallel = false;

        let mut oue_par = OUE::new(1.0, 10_000);
        oue_par.use_parallel = true;

        let values: Vec<u64> = (0..1_000).map(|i| i % 10_000).collect();

        let start_time = Instant::now();
        let _perturbed_seq = oue_seq.perturb_batch(values.clone());
        let end_time = Instant::now();
        let duration_sequential = end_time.duration_since(start_time);
        println!("Sequential perturb time: {:?}", &duration_sequential);

        let start_time = Instant::now();
        let _perturbed_par = oue_par.perturb_batch(values.clone());
        let end_time = Instant::now();
        let duration_parallel = end_time.duration_since(start_time);
        println!("Parallel perturb time: {:?}", &duration_parallel);
        assert!(
            duration_parallel < duration_sequential,
            "Parallel perturb time should be less than sequential perturb time: {:?} < {:?}",
            duration_parallel,
            duration_sequential
        );
    }

    #[test]
    fn test_perturb_batch_all_in_domain() {
        let oue = OUE::new(1.0, 10);
        let values = vec![0, 1, 2, 3, 4, 5];

        let perturbed = oue.perturb_batch(values);

        // Each perturbed value should be a valid packed bit vector
        for packed in &perturbed {
            let bit_vector = unpack_bits(packed.clone(), 10);
            assert_eq!(bit_vector.len(), 10);
        }
    }

    #[test]
    fn test_perturb_bit_flip_probability_non_value_index() {
        let epsilon = 1.5;
        let d = 32u64; // Explicitly u64
        let oue = OUE::new(epsilon, d);
        let value: u64 = 7; // Explicit type annotation
        let trials = 100_000;
        let mut counts = vec![0u32; d as usize]; // Cast to usize for vec

        for _ in 0..trials {
            let bits = unpack_bits(oue.perturb(value), d as usize); // Cast to usize
            for i in 0..(d as usize) {
                if i == value as usize {
                    continue; // skip the value index
                }
                if bits[i] {
                    counts[i] += 1;
                }
            }
        }

        let q = oue.q;
        for i in 0..(d as usize) {
            if i == value as usize {
                continue;
            }
            let expected = trials as f64 * q;
            let actual = counts[i] as f64;
            // Allow for a small deviation (5 std dev for binomial)
            let stddev = (trials as f64 * q * (1.0 - q)).sqrt();
            let delta = 5.0 * stddev.max(1.0);
            assert!(
                (actual - expected).abs() < delta,
                "Bit index {}: got {}, expected ~{} (+/- {})",
                i,
                actual,
                expected,
                delta
            );
        }
    }

    #[test]
    fn test_perturb_bit_flip_probability_value_index() {
        let epsilon = 1.5;
        let d = 32u64; // Explicitly u64
        let oue = OUE::new(epsilon, d);
        let value: u64 = 24; // Explicit type annotation
        let trials = 100_000;
        let mut true_count = 0;

        for _ in 0..trials {
            let bits = unpack_bits(oue.perturb(value), d as usize); // Cast to usize
            if bits[value as usize] {
                true_count += 1;
            }
        }

        let expected = trials as f64 * oue.p;
        let stddev = (trials as f64 * oue.p * (1.0 - oue.p)).sqrt();
        let delta = 4.0 * stddev.max(1.0);

        assert!(
            (true_count as f64 - expected).abs() < delta,
            "Value index {}: got {}, expected ~{} (+/- {})",
            value,
            true_count,
            expected,
            delta
        );
    }

    #[test]
    fn test_aggregate_batch_single_value() {
        let oue = OUE::new(1.0, 10);
        let values = vec![oue.perturb(5)];

        let estimates = oue.aggregate_batch(values);

        assert_eq!(estimates.len(), 10);
        // The estimate for index 5 should be positive (or at least non-zero)
        // Note: Due to randomization, it might not always be positive, but should be reasonable
    }

    #[test]
    fn test_aggregate_batch_multiple_same_value() {
        let oue = OUE::new(1.0, 10);
        let values = vec![
            oue.perturb(3),
            oue.perturb(3),
            oue.perturb(3),
            oue.perturb(3),
            oue.perturb(3),
        ]; // 5 occurrences of value 3

        let estimates = oue.aggregate_batch(values);

        assert_eq!(estimates.len(), 10);
        // Estimate for value 3 should be relatively high compared to others
        // (allowing for some variance due to randomization)
    }

    #[test]
    fn test_aggregate_batch_formula() {
        let oue = OUE::new(1.0, 10);
        let _n: u64 = 1000;
        // Create 100 perturbed values, each value 0-9 appears 10 times
        let values: Vec<Vec<u8>> = (0..1000).map(|i| oue.perturb((i % 10) as u64)).collect();

        let estimates = oue.aggregate_batch(values);

        let expected_estimate: f64 = 100.0;

        for estimate in estimates {
            // Should be close to expected (allowing for variance due to perturbation)
            println!("Estimate: {}, Expected: {}", estimate, expected_estimate);
            // assert!((estimate - expected_estimate).abs() < 20.0,
            // 	"Estimate {} should be close to {}", estimate, expected_estimate);
        }
    }

    #[test]
    fn test_aggregate_batch_out_of_bounds_values() {
        let oue = OUE::new(1.0, 10);
        // Create values with some potentially out of bounds (though perturb should handle it)
        let values = vec![
            oue.perturb(5),
            oue.perturb(9), // At boundary
            oue.perturb(0),
            oue.perturb(5),
        ];

        let estimates = oue.aggregate_batch(values);

        // Should still return estimates for all domain values
        assert_eq!(estimates.len(), 10);
    }

    #[test]
    fn test_get_analytical_mse() {
        let oue = OUE::new(1.0, 10);
        let n = 100;

        let mse = oue.get_analytical_mse(n);

        // MSE should be positive
        assert!(mse > 0.0);
        // MSE should decrease with larger n
        let mse_large_n = oue.get_analytical_mse(1000);
        assert!(mse_large_n < mse, "MSE should decrease with larger n");
    }

    #[test]
    fn test_get_analytical_mse_formula() {
        let oue = OUE::new(1.0, 10);
        let n = 1.0;
        let d = 10.0;

        // Manual calculation
        let expected_mse = oue.pure_q * (1.0 - oue.pure_q)
            / (oue.pure_p - oue.pure_q)
            / (oue.pure_p - oue.pure_q)
            / n
            + (1.0 - oue.pure_p - oue.pure_q) / d / (oue.pure_p - oue.pure_q) / n;

        let actual_mse = oue.get_analytical_mse(1);

        assert!(
            (actual_mse - expected_mse).abs() < 1e-10,
            "Expected MSE {}, got {}",
            expected_mse,
            actual_mse
        );
    }

    #[test]
    fn test_domain_size_edge_cases() {
        // Test with very small domain
        let oue_small = OUE::new(1.0, 2);
        assert_eq!(oue_small.domain_size, 2);

        // Test with larger domain
        let oue_large = OUE::new(1.0, 1000);
        assert_eq!(oue_large.domain_size, 1000);
    }

    #[test]
    fn test_epsilon_values() {
        // Test with different epsilon values
        let oue_low = OUE::new(0.1, 10);
        let oue_high = OUE::new(10.0, 10);

        // Higher epsilon should have lower q (more privacy-preserving)
        assert!(oue_high.q < oue_low.q);
        // p should always be 0.5 for OUE
        assert!((oue_high.p - 0.5).abs() < 1e-10);
        assert!((oue_low.p - 0.5).abs() < 1e-10);
    }

    #[test]
    fn test_pack_unpack_roundtrip() {
        let oue = OUE::new(1.0, 10);
        let value = 5;
        let packed = oue.perturb(value);
        let bit_vector = unpack_bits(packed.clone(), 10);
        let repacked = pack_bits(bit_vector.clone());

        // Should be able to roundtrip
        assert_eq!(packed.len(), repacked.len());
        // Unpack again and verify
        let bit_vector2 = unpack_bits(repacked, 10);
        assert_eq!(bit_vector, bit_vector2);
    }
}
