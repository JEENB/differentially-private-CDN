use rand::prelude::*;
use rayon::prelude::*;
use xxhash_rust::xxh64::xxh64;

pub struct OLH {
    pub epsilon: f64,
    pub domain_size: u64,
    pub g: u64,
    pub p: f64,
    pub q: f64,
    pub pure_p: f64,
    pub pure_q: f64,
    pub use_parallel: bool,
}

impl OLH {
    pub fn new(epsilon: f64, domain_size: u64) -> Self {
        let g = (f64::exp(epsilon) as u64) + 1;
        let p = f64::exp(epsilon) / (f64::exp(epsilon) + g as f64 - 1.0);
        let q = 1.0 / (f64::exp(epsilon) + g as f64 - 1.0);
        let pure_p = p;
        let pure_q = q;
        let use_parallel: bool = false;

        Self {
            epsilon: epsilon,
            domain_size,
            g,
            p,
            q,
            pure_p,
            pure_q,
            use_parallel,
        }
    }

    pub fn perturb(&self, value: u64, seed: u64) -> [u64; 2] {
        let hash = xxh64(&value.to_le_bytes(), seed) % self.g;
        let mut y = hash;
        let mut rng = rand::rng();
        let p_sample = rng.random_range(0.0..1.0);
        if p_sample > self.p - self.q {
            y = rng.random_range(0..self.g) as u64;
        }
        [y, seed]
    }

    pub fn perturb_batch(&self, values: Vec<u64>, start_seed: u64) -> Vec<[u64; 2]> {
        assert!(
            values.len() < u64::MAX as usize,
            "The number of values is too large, should be less than u64::MAX = {}",
            u64::MAX
        );

        if self.use_parallel {
            values
                .par_iter()
                .enumerate()
                .map(|(i, &value)| self.perturb(value, start_seed + i as u64))
                .collect()
        } else {
            values
                .iter()
                .enumerate()
                .map(|(i, &value)| self.perturb(value, start_seed + i as u64))
                .collect()
        }
    }

    pub fn aggregate_batch(&self, values: Vec<[u64; 2]>) -> Vec<f64> {
        let n = values.len() as f64;
        let domain_size = self.domain_size as usize;
        let g = self.g;

        let a = g as f64 / (self.p * g as f64 - 1.0);
        let b = n / (self.p * g as f64 - 1.0);

        let domain_bytes: Vec<[u8; 8]> = (0..domain_size).map(|v| v.to_le_bytes()).collect();

        if self.use_parallel {
            let num_threads = rayon::current_num_threads();
            let chunk_size = (values.len() + num_threads - 1) / num_threads;
            let local_sums: Vec<Vec<u64>> = values
                .par_chunks(chunk_size)
                .map(|chunk| {
                    let mut local_sum = vec![0u64; domain_size];

                    for &[y, seed] in chunk {
                        for v in 0..domain_size {
                            let hash = xxh64(&domain_bytes[v], seed) % g;
                            if y == hash {
                                local_sum[v] += 1;
                            }
                        }
                    }
                    local_sum
                })
                .collect();

            let mut aggregate_sum = vec![0u64; domain_size];
            for local_sum in local_sums {
                for (i, &count) in local_sum.iter().enumerate() {
                    aggregate_sum[i] += count;
                }
            }

            aggregate_sum
                .into_par_iter()
                .map(|sum| a * sum as f64 - b)
                .collect()
        } else {
            let mut aggregate_sum = vec![0u64; domain_size];

            for &[y, seed] in &values {
                for v in 0..domain_size {
                    let hash = xxh64(&domain_bytes[v], seed) % g;
                    if y == hash {
                        aggregate_sum[v] += 1;
                    }
                }
            }

            aggregate_sum
                .into_iter()
                .map(|sum| a * sum as f64 - b)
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

/// Server-side aggregator for OLH protocol
/// Maintains aggregated sum and computes estimates on demand

#[cfg(test)]
mod tests {
    use super::*;
    use xxhash_rust::xxh64::xxh64;

    #[test]
    fn test_new_initialization_sane() {
        let olh = OLH::new(1.0, 10);
        assert_eq!(olh.domain_size, 10);
        assert!(olh.g >= 2);
        assert!(olh.p > 0.0 && olh.p < 1.0);
        assert!(olh.q > 0.0 && olh.q < 1.0);
    }

    #[test]
    fn test_perturb_output_bounds_and_seed_echo() {
        let olh = OLH::new(1.0, 10);
        let seed = 123;
        let value = 7;
        let out = olh.perturb(value, seed);
        let y = out[0];
        let s = out[1];
        assert_eq!(s, seed);
        assert!(y < olh.g, "y must be in [0, g)");
    }

    #[test]
    fn test_perturb_batch_length_and_seeds() {
        let olh = OLH::new(1.0, 10);
        let values = vec![0u64, 1, 2, 3, 4];
        let start_seed = 1000;
        let out = olh.perturb_batch(values.clone(), start_seed);
        assert_eq!(out.len(), values.len());
        for (i, report) in out.iter().enumerate() {
            assert_eq!(report[1], start_seed + i as u64);
            assert!(report[0] < olh.g);
        }
    }

    #[test]
    fn test_aggregate_batch_output_len() {
        let olh = OLH::new(1.0, 7);
        let reports: Vec<[u64; 2]> = vec![[0, 0], [1, 1], [2, 2]];
        let est = olh.aggregate_batch(reports);
        assert_eq!(est.len(), 7);
    }

    #[test]
    fn test_aggregate_batch_sequential_vs_parallel_same_result() {
        // Requires: OLH has use_parallel: bool
        let mut olh_seq = OLH::new(1.0, 20);
        let mut olh_par = OLH::new(1.0, 20);
        olh_seq.use_parallel = false;
        olh_par.use_parallel = true;

        // Deterministic synthetic reports
        let reports: Vec<[u64; 2]> = (0u64..200)
            .map(|i| {
                let seed = 5000 + i;
                // choose some y in-range deterministically
                let y = (i * 7) % olh_seq.g;
                [y, seed]
            })
            .collect();

        let a = olh_seq.aggregate_batch(reports.clone());
        let b = olh_par.aggregate_batch(reports);

        assert_eq!(a.len(), b.len());
        for (x, y) in a.iter().zip(b.iter()) {
            assert!((x - y).abs() < 1e-12);
        }
    }

    #[test]
    fn test_aggregate_batch_matches_reference_sum_and_formula_small() {
        // This checks your OLH.py-style estimator:
        // a = g / (p*g - 1), b = n / (p*g - 1), estimate[v] = a*sum[v] - b
        let olh = OLH::new(1.0, 8);
        let d = olh.domain_size as usize;

        // Build reports where y is exactly hash(v0, seed) for a chosen v0 each time.
        // Aggregation should then increment all v whose hash matches y for that seed (collisions allowed),
        // so we compute the expected sums using the same condition as the implementation.
        let chosen_vs = [0u64, 3u64, 3u64, 7u64, 1u64];
        let reports: Vec<[u64; 2]> = chosen_vs
            .iter()
            .enumerate()
            .map(|(i, &v0)| {
                let seed = 10_000 + i as u64;
                let hv0 = xxh64(&v0.to_le_bytes(), seed) % olh.g;
                [hv0, seed]
            })
            .collect();

        // Expected raw sums (the double loop condition)
        let mut expected_sum = vec![0u64; d];
        for &[y, seed] in &reports {
            for v in 0..d {
                let hv = xxh64(&v.to_le_bytes(), seed) % olh.g;
                if hv == y {
                    expected_sum[v] += 1;
                }
            }
        }

        let n = reports.len() as f64;
        let denom = olh.p * olh.g as f64 - 1.0;
        let a = olh.g as f64 / denom;
        let b = n / denom;

        let expected_est: Vec<f64> = expected_sum.iter().map(|&s| a * s as f64 - b).collect();
        let got = olh.aggregate_batch(reports);

        assert_eq!(got.len(), expected_est.len());
        for (i, (g, e)) in got.iter().zip(expected_est.iter()).enumerate() {
            assert!((g - e).abs() < 1e-12, "idx {i}: got {g}, expected {e}");
        }
    }

    #[test]
    fn test_get_analytical_mse_positive_and_decreases_with_n() {
        let olh = OLH::new(1.0, 50);
        let mse_10 = olh.get_analytical_mse(10);
        let mse_1000 = olh.get_analytical_mse(1000);
        assert!(mse_10 > 0.0);
        assert!(mse_1000 > 0.0);
        assert!(mse_1000 < mse_10);
    }
}
