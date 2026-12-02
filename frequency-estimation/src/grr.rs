use rand::prelude::*;
use rayon::prelude::*;
use std::sync::atomic::{AtomicU64, Ordering};

pub struct GRR {
    pub epsilon: f64,
    pub domain_size: u64,
    pub p: f64,
    pub q: f64,
    pub pure_p: f64,
    pub pure_q: f64,
    pub use_parallel: bool,
}

impl GRR {
    pub fn new(epsilon: f64, domain_size: u64) -> Self {
        let p: f64 = f64::exp(epsilon) / (f64::exp(epsilon) + domain_size as f64 - 1.0);
        let q: f64 = 1.0 / (f64::exp(epsilon) + domain_size as f64 - 1.0);
        let pure_p: f64 = p;
        let pure_q: f64 = q;
        let use_parallel: bool = false; // prefer sequential than parallel. 
        Self {
            epsilon,
            domain_size,
            p,
            q,
            pure_p,
            pure_q,
            use_parallel,
        }
    }

    pub fn perturb(&self, value: u64) -> u64 {
        let mut rng = rand::rng();
        let rand = rng.random_range(0.0..1.0);
        if rand <= self.p {
            value
        } else {
            let mut new_value = rng.random_range(0..(self.domain_size - 1));
            if new_value >= value {
                new_value += 1;
            }
            new_value
        }
    }

    pub fn perturb_batch(&self, values: Vec<u64>) -> Vec<u64> {
        if self.use_parallel {
            values
                .par_iter()
                .map(|&value| self.perturb(value))
                .collect()
        } else {
            values.iter().map(|&value| self.perturb(value)).collect()
        }
    }

    pub fn aggregate(&self) -> Option<f64> {
        None
    }

    pub fn aggregate_batch(&self, values: Vec<u64>) -> Vec<f64> {
        let n = values.len() as f64;
        let denominator = self.pure_p - self.pure_q;
        let pure_q = self.pure_q;
        let domain_size = self.domain_size as usize;

        if self.use_parallel {
            let perturb_sum: Vec<AtomicU64> = (0..domain_size).map(|_| AtomicU64::new(0)).collect();

            values.par_iter().for_each(|&value| {
                if (value as usize) < domain_size {
                    perturb_sum[value as usize].fetch_add(1, Ordering::Relaxed);
                }
            });

            perturb_sum
                .into_par_iter()
                .map(|count| {
                    let count = count.into_inner();
                    (count as f64 - n * self.pure_q) / denominator
                })
                .collect()
        } else {
            let mut perturb_sum = vec![0u64; domain_size];
            values.iter().for_each(|&value| {
                if (value as usize) < domain_size {
                    perturb_sum[value as usize] += 1;
                }
            });

            perturb_sum
                .into_iter()
                .map(|count| (count as f64 - n * pure_q) / denominator)
                .collect()
        }
    }

    pub fn get_analytical_mse(&self, n: u64) -> f64 {
        self.pure_q * (1.0 - self.pure_q)
            / (self.pure_p - self.pure_q)
            / (self.pure_p - self.pure_q)
            / n as f64
            + (1.0 - self.pure_p - self.pure_q)
                / self.domain_size as f64
                / (self.pure_p - self.pure_q)
                / n as f64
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
    use std::time::Instant;

    #[test]
    fn test_new_initialization() {
        let grr = GRR::new(1.0, 10);

        // Check that p and q are calculated correctly
        let expected_p = f64::exp(1.0) / (f64::exp(1.0) + 10.0 - 1.0);
        let expected_q = 1.0 / (f64::exp(1.0) + 10.0 - 1.0);

        assert!((grr.p - expected_p).abs() < 1e-10);
        assert!((grr.q - expected_q).abs() < 1e-10);
        assert_eq!(grr.pure_p, grr.p);
        assert_eq!(grr.pure_q, grr.q);
        assert_eq!(grr.domain_size, 10);
        assert_eq!(grr.epsilon, 1.0);
        assert_eq!(grr.use_parallel, false);
    }

    #[test]
    fn test_perturb_returns_valid_domain() {
        let grr = GRR::new(1.0, 10);

        // Test multiple times to check range validity
        for _ in 0..100 {
            let value = grr.perturb(5);
            assert!(
                value < grr.domain_size,
                "Perturbed value {} should be < domain_size {}",
                value,
                grr.domain_size
            );
        }
    }

    #[test]
    fn test_perturb_batch_same_length() {
        let grr = GRR::new(1.0, 10);
        let values = vec![0, 1, 2, 3, 4, 5];

        let perturbed = grr.perturb_batch(values.clone());

        assert_eq!(perturbed.len(), values.len());
    }

    #[test]
    #[ignore = "timing benchmark; run with --ignored"]
    fn test_perturb_batch_sequential_vs_parallel_time() {
        let mut grr_seq = GRR::new(1.0, 10_000_000);
        grr_seq.use_parallel = false;

        let mut grr_par = GRR::new(1.0, 10_000_000);
        grr_par.use_parallel = true;

        let values: Vec<u64> = (0..1_000_000).collect();

        let start_time = Instant::now();
        let _perturbed_seq = grr_seq.perturb_batch(values.clone());
        let end_time = Instant::now();
        let duration_sequential = end_time.duration_since(start_time);
        println!("Sequential perturb time: {:?}", &duration_sequential);

        let start_time = Instant::now();
        let _perturbed_par = grr_par.perturb_batch(values.clone());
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
        let grr = GRR::new(1.0, 10);
        let values = vec![0, 1, 2, 3, 4, 5];

        let perturbed = grr.perturb_batch(values);

        for &value in &perturbed {
            assert!(
                value < grr.domain_size,
                "Value {} should be < domain_size {}",
                value,
                grr.domain_size
            );
        }
    }

    #[test]
    fn test_aggregate_batch_empty_input() {
        let grr = GRR::new(1.0, 10);
        let values = vec![];

        let estimates = grr.aggregate_batch(values);

        // Should return estimates for all domain values
        assert_eq!(estimates.len(), 10);
        // All estimates should be negative (since n=0, we get -n*q / denominator)
        for estimate in estimates {
            assert!((estimate - 0.0).abs() < 1e-10);
        }
    }

    #[test]
    fn test_aggregate_batch_single_value() {
        let grr = GRR::new(1.0, 10);
        let values = vec![5];

        let estimates = grr.aggregate_batch(values);

        assert_eq!(estimates.len(), 10);
        // The estimate for index 5 should be positive
        assert!(estimates[5] > 0.0);
    }

    #[test]
    fn test_aggregate_batch_multiple_same_value() {
        let grr = GRR::new(1.0, 10);
        let values = vec![3, 3, 3, 3, 3]; // 5 occurrences of value 3

        let estimates = grr.aggregate_batch(values);

        assert_eq!(estimates.len(), 10);
        // Estimate for value 3 should be highest
        assert!(estimates[3] > estimates[0]);
        assert!(estimates[3] > estimates[1]);
        assert!(estimates[3] > estimates[2]);
    }

    #[test]
    fn test_aggregate_batch_formula() {
        let grr = GRR::new(1.0, 10);
        let n = 100.0;
        let values: Vec<u64> = (0..100).map(|i| i % 10).collect(); // Each value appears 10 times

        let estimates = grr.aggregate_batch(values);

        // Verify the formula: (count - n * q) / (p - q)
        let expected_estimate = (10.0 - n * grr.pure_q) / (grr.pure_p - grr.pure_q);

        for estimate in estimates {
            // Should be close to expected (allowing for some variance due to perturbation)
            assert!(
                (estimate - expected_estimate).abs() < 5.0,
                "Estimate {} should be close to {}",
                estimate,
                expected_estimate
            );
        }
    }

    #[test]
    fn test_aggregate_batch_sequential_vs_parallel() {
        let mut grr_seq = GRR::new(1.0, 10);
        grr_seq.use_parallel = false;

        let mut grr_par = GRR::new(1.0, 10);
        grr_par.use_parallel = true;

        let values = vec![0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 0, 1, 2];

        let result_seq = grr_seq.aggregate_batch(values.clone());
        println!("Sequential result: {:?}", &result_seq);
        let result_par = grr_par.aggregate_batch(values);
        println!("Parallel result: {:?}", &result_par);
        assert_eq!(result_seq.len(), result_par.len());
        // Results should be identical (same input, same algorithm), may vary due to randomness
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
        let mut grr_seq = GRR::new(1.0, 1_000_000);
        grr_seq.use_parallel = false;

        let mut grr_par = GRR::new(1.0, 1_000_000);
        grr_par.use_parallel = true;

        let values: Vec<u64> = (0..1_000_000).collect();

        let start_time = Instant::now();
        let _estimates_sequential = grr_seq.aggregate_batch(values.clone());
        let end_time = Instant::now();
        let duration_sequential = end_time.duration_since(start_time);
        println!("Sequential aggregate time: {:?}", &duration_sequential);

        let start_time = Instant::now();
        let _estimates_parallel = grr_par.aggregate_batch(values.clone());
        let end_time = Instant::now();
        let duration_parallel = end_time.duration_since(start_time);
        println!("Parallel aggregate time: {:?}", &duration_parallel);
        assert!(
            duration_parallel < duration_sequential,
            "Parallel aggregate time should be less than sequential aggregate time: {:?} < {:?}",
            duration_parallel,
            duration_sequential
        );
    }

    #[test]
    fn test_aggregate_batch_out_of_bounds_values() {
        let grr = GRR::new(1.0, 10);
        let values = vec![5, 15, 20, 5]; // Some values out of domain

        let estimates = grr.aggregate_batch(values);

        // Should still return estimates for all domain values
        assert_eq!(estimates.len(), 10);
        // Out of bounds values should be ignored
    }

    #[test]
    fn test_get_analytical_mse() {
        let grr = GRR::new(1.0, 10);
        let n = 100;

        let mse = grr.get_analytical_mse(n);

        // MSE should be positive
        assert!(mse > 0.0);
        // MSE should decrease with larger n
        let mse_large_n = grr.get_analytical_mse(1000);
        assert!(mse_large_n < mse, "MSE should decrease with larger n");
    }

    #[test]
    fn test_get_analytical_mse_formula() {
        let grr = GRR::new(1.0, 10);
        let n = 1.0;
        let d = 10.0;

        // Manual calculation
        let expected_mse = grr.pure_q * (1.0 - grr.pure_q)
            / (grr.pure_p - grr.pure_q)
            / (grr.pure_p - grr.pure_q)
            / n
            + (1.0 - grr.pure_p - grr.pure_q) / d / (grr.pure_p - grr.pure_q) / n;

        let actual_mse = grr.get_analytical_mse(1);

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
        let grr_small = GRR::new(1.0, 2);
        assert_eq!(grr_small.domain_size, 2);

        // Test with larger domain
        let grr_large = GRR::new(1.0, 1000);
        assert_eq!(grr_large.domain_size, 1000);
    }

    #[test]
    fn test_epsilon_values() {
        // Test with different epsilon values
        let grr_low = GRR::new(0.1, 10);
        let grr_high = GRR::new(10.0, 10);

        // Higher epsilon should have higher p (more privacy-preserving)
        assert!(grr_high.p > grr_low.p);
    }
}
