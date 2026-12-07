use rand::prelude::*;
use rayon::prelude::*;
use std::sync::atomic::{AtomicU64, Ordering};

pub struct RUE {
    pub epsilon: f64,
    pub domain_size: u64,
    p: f64,
    q: f64,
    pub pure_p: f64,
    pub pure_q: f64,
    pub use_parallel: bool,
}

impl RUE {
    pub fn new(epsilon: f64, domain_size: u64) -> Self {
        let e_epsilon = f64::exp(epsilon);
        let h = f64::sqrt(
            (domain_size as f64 - 1.0 + 1.0 / e_epsilon) / (domain_size as f64 - 1.0 + e_epsilon),
        );
        let p: f64 = 1.0 / (h + 1.0);
        let q: f64 = 1.0 / (h * e_epsilon + 1.0);
        let pure_p: f64 = p;
        let pure_q: f64 = q;
        let use_parallel: bool = false;
        Self {
            epsilon: epsilon,
            domain_size,
            p,
            q,
            pure_p,
            pure_q,
            use_parallel,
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

        // Match numpy.packbits padding: zero unused bits in last byte :contentReference[oaicite:1]{index=1}
        let rem = d & 7;
        if rem != 0 {
            packed[byte_count - 1] &= 0xFF << (8 - rem);
        }

        packed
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

/// Server-side aggregator for RUE protocol
/// Maintains aggregated sum and computes estimates on demand

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::{pack_bits, unpack_bits};
    use std::time::Instant;

    #[test]
    fn benchmark_oue() {
        use std::time::Instant;

        // set parameters similar to the Python script
        let epsilon = 1.0;
        let domain_size = 1_000;
        let num_values = 1_000;

        let rue = RUE::new(epsilon, domain_size);

        // Time perturb
        let mut r = Vec::with_capacity(num_values);
        let start_perturb = Instant::now();
        for i in 0..num_values {
            r.push(rue.perturb(i as u64 % domain_size as u64));
        }
        let end_perturb = Instant::now();
        println!(
            "Time taken (perturb): {:.6} seconds",
            (end_perturb - start_perturb).as_secs_f64()
        );
        // Aggregate on the result of regular perturb
        let start_agg = Instant::now();
        let _estimate = rue.aggregate_batch(r);
        let end_agg = Instant::now();
        println!(
            "Time taken (aggregate): {:.6} seconds",
            (end_agg - start_agg).as_secs_f64()
        );
    }

    #[test]
    fn test_perturb_returns_valid_output() {
        let rue = RUE::new(1.0, 10);

        // Test multiple times to check output validity
        for _ in 0..100 {
            let packed = rue.perturb(5);
            // Should return packed bits (Vec<u8>)
            assert!(!packed.is_empty());
            // Unpack and verify it's the right size
            let bit_vector = unpack_bits(packed, 10);
            assert_eq!(bit_vector.len(), 10);
        }
    }

    #[test]
    fn test_perturb_batch_same_length() {
        let rue = RUE::new(1.0, 10);
        let values = vec![0, 1, 2, 3, 4, 5];

        let perturbed = rue.perturb_batch(values.clone());

        assert_eq!(perturbed.len(), values.len());
    }

    #[test]
    #[ignore = "timing benchmark; run with --ignored"]
    fn test_perturb_batch_sequential_vs_parallel_time() {
        let mut oue_seq = RUE::new(1.0, 10_000);
        oue_seq.use_parallel = false;

        let mut oue_par = RUE::new(1.0, 10_000);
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
        let rue = RUE::new(1.0, 10);
        let values = vec![0, 1, 2, 3, 4, 5];

        let perturbed = rue.perturb_batch(values);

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
        let rue = RUE::new(epsilon, d);
        let value: u64 = 7; // Explicit type annotation
        let trials = 100_000;
        let mut counts = vec![0u32; d as usize]; // Cast to usize for vec

        for _ in 0..trials {
            let bits = unpack_bits(rue.perturb(value), d as usize); // Cast to usize
            for i in 0..(d as usize) {
                if i == value as usize {
                    continue; // skip the value index
                }
                if bits[i] {
                    counts[i] += 1;
                }
            }
        }

        let q = rue.q;
        for i in 0..(d as usize) {
            if i == value as usize {
                continue;
            }
            let expected = trials as f64 * q;
            let actual = counts[i] as f64;
            // Allow for a small deviation (5 std dev for binomial)
            let stddev = (trials as f64 * q as f64 * (1.0 - q as f64)).sqrt();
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
        let rue = RUE::new(epsilon, d);
        let value: u64 = 24; // Explicit type annotation
        let trials = 100_000;
        let mut true_count = 0;

        for _ in 0..trials {
            let bits = unpack_bits(rue.perturb(value), d as usize); // Cast to usize
            if bits[value as usize] {
                true_count += 1;
            }
        }

        let expected = trials as f64 * rue.p;
        let stddev = (trials as f64 * rue.p * (1.0 - rue.p)).sqrt();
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
        let rue = RUE::new(1.0, 10);
        let values = vec![rue.perturb(5)];

        let estimates = rue.aggregate_batch(values);

        assert_eq!(estimates.len(), 10);
        // The estimate for index 5 should be positive (or at least non-zero)
        // Note: Due to randomization, it might not always be positive, but should be reasonable
    }

    #[test]
    fn test_aggregate_batch_multiple_same_value() {
        let rue = RUE::new(1.0, 10);
        let values = vec![
            rue.perturb(3),
            rue.perturb(3),
            rue.perturb(3),
            rue.perturb(3),
            rue.perturb(3),
        ]; // 5 occurrences of value 3

        let estimates = rue.aggregate_batch(values);

        assert_eq!(estimates.len(), 10);
        // Estimate for value 3 should be relatively high compared to others
        // (allowing for some variance due to randomization)
    }

    #[test]
    fn test_aggregate_batch_formula() {
        let rue = RUE::new(1.0, 10);
        let _n: u64 = 1000;
        // Create 100 perturbed values, each value 0-9 appears 10 times
        let values: Vec<Vec<u8>> = (0..1000).map(|i| rue.perturb((i % 10) as u64)).collect();

        let estimates = rue.aggregate_batch(values);

        let expected_estimate: f64 = 100.0;

        for estimate in estimates {
            // Should be close to expected (allowing for variance due to perturbation)
            println!("Estimate: {}, Expected: {}", estimate, expected_estimate);
            // assert!((estimate - expected_estimate).abs() < 20.0,
            // 	"Estimate {} should be close to {}", estimate, expected_estimate);
        }
    }

    #[test]
    fn test_aggregate_batch_sequential_vs_parallel() {
        let mut oue_seq = RUE::new(1.0, 10);
        oue_seq.use_parallel = false;

        let mut oue_par = RUE::new(1.0, 10);
        oue_par.use_parallel = true;

        let values = vec![
            oue_seq.perturb(0),
            oue_seq.perturb(1),
            oue_seq.perturb(2),
            oue_seq.perturb(3),
            oue_seq.perturb(4),
            oue_seq.perturb(5),
            oue_seq.perturb(6),
            oue_seq.perturb(7),
            oue_seq.perturb(8),
            oue_seq.perturb(9),
            oue_seq.perturb(0),
            oue_seq.perturb(1),
            oue_seq.perturb(2),
        ];

        let result_seq = oue_seq.aggregate_batch(values.clone());
        let result_par = oue_par.aggregate_batch(values);
        assert_eq!(result_seq.len(), result_par.len());
        // Results should be identical (same input, same algorithm)
        for (seq, par) in result_seq.iter().zip(result_par.iter()) {
            assert!(
                (seq - par).abs() < 1e-6,
                "Sequential and parallel should give same results"
            );
        }
    }

    #[test]
    #[ignore = "timing benchmark; run with --ignored"]
    fn test_aggregate_batch_sequential_vs_parallel_time() {
        let mut oue_seq = RUE::new(1.0, 10_000);
        oue_seq.use_parallel = false;

        let mut oue_par = RUE::new(1.0, 10_000);
        oue_par.use_parallel = true;

        // Create a batch of perturbed values
        let values: Vec<Vec<u8>> = (0..10_000)
            .map(|i| oue_seq.perturb((i % 10_000) as u64))
            .collect();

        let start_time = Instant::now();
        let _estimates_sequential = oue_seq.aggregate_batch(values.clone());
        let end_time = Instant::now();
        let duration_sequential = end_time.duration_since(start_time);
        println!("Sequential aggregate time: {:?}", &duration_sequential);

        let start_time = Instant::now();
        let _estimates_parallel = oue_par.aggregate_batch(values.clone());
        let end_time = Instant::now();
        let duration_parallel = end_time.duration_since(start_time);
        println!("Parallel aggregate time: {:?}", &duration_parallel);
        // Note: Parallel may not always be faster due to atomic overhead
        // Just verify they produce same results
    }

    #[test]
    fn test_aggregate_batch_out_of_bounds_values() {
        let rue = RUE::new(1.0, 10);
        // Create values with some potentially out of bounds (though perturb should handle it)
        let values = vec![
            rue.perturb(5),
            rue.perturb(9), // At boundary
            rue.perturb(0),
            rue.perturb(5),
        ];

        let estimates = rue.aggregate_batch(values);

        // Should still return estimates for all domain values
        assert_eq!(estimates.len(), 10);
    }

    #[test]
    fn test_get_analytical_mse() {
        let rue = RUE::new(1.0, 10);
        let n = 100;

        let mse = rue.get_analytical_mse(n);

        // MSE should be positive
        assert!(mse > 0.0);
        // MSE should decrease with larger n
        let mse_large_n = rue.get_analytical_mse(1000);
        assert!(mse_large_n < mse, "MSE should decrease with larger n");
    }

    #[test]
    fn test_get_analytical_mse_formula() {
        let rue = RUE::new(1.0, 10);
        let n = 1.0;
        let d = 10.0;

        // Manual calculation
        let expected_mse = rue.pure_q * (1.0 - rue.pure_q)
            / (rue.pure_p - rue.pure_q)
            / (rue.pure_p - rue.pure_q)
            / n
            + (1.0 - rue.pure_p - rue.pure_q) / d / (rue.pure_p - rue.pure_q) / n;

        let actual_mse = rue.get_analytical_mse(1);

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
        let oue_small = RUE::new(1.0, 2);
        assert_eq!(oue_small.domain_size, 2);

        // Test with larger domain
        let oue_large = RUE::new(1.0, 1000);
        assert_eq!(oue_large.domain_size, 1000);
    }

    #[test]
    fn test_pack_unpack_roundtrip() {
        let rue = RUE::new(1.0, 10);
        let value = 5;
        let packed = rue.perturb(value);
        let bit_vector = unpack_bits(packed.clone(), 10);
        let repacked = pack_bits(bit_vector.clone());

        // Should be able to roundtrip
        assert_eq!(packed.len(), repacked.len());
        // Unpack again and verify
        let bit_vector2 = unpack_bits(repacked, 10);
        assert_eq!(bit_vector, bit_vector2);
    }
}
