pub mod grr;
pub mod olh;
pub mod oue;
pub mod rue;
pub mod utils;

use std::fmt::Debug;
use std::sync::{Arc, Mutex};

/// Enum to represent perturbed data from different protocols
#[derive(Debug, Clone)]
pub enum PerturbedData {
    /// GRR: single u64 value
    GRR(Vec<u64>),
    /// OUE/RUE: packed bits as Vec<u8>
    BitPacked(Vec<Vec<u8>>),
    /// OLH: [hash, seed] pairs
    OLH(Vec<[u64; 2]>),
}

/// Trait that all frequency estimation protocols must implement
pub trait FrequencyEstimatorTrait: Send + Sync {
    /// Get the domain size
    fn domain_size(&self) -> u64;

    /// Get the epsilon value
    fn epsilon(&self) -> f64;

    /// Perturb a single value (protocol-specific, may need seed for OLH)
    fn perturb_single(&self, value: u64, seed: Option<u64>) -> PerturbedData;

    /// Perturb a batch of values
    fn perturb_batch(&self, values: Vec<u64>, start_seed: Option<u64>) -> PerturbedData;

    /// Aggregate perturbed data to get frequency estimates
    fn aggregate_batch(&self, perturbed: PerturbedData) -> Vec<f64>;

    /// Get analytical MSE for given n
    fn get_analytical_mse(&self, n: u64) -> f64;

    /// Enable/disable parallel processing
    fn set_parallel(&mut self, use_parallel: bool);
}

// Implement trait for GRR
impl FrequencyEstimatorTrait for grr::GRR {
    fn domain_size(&self) -> u64 {
        self.domain_size()
    }

    fn epsilon(&self) -> f64 {
        self.epsilon()
    }

    fn perturb_single(&self, value: u64, _seed: Option<u64>) -> PerturbedData {
        PerturbedData::GRR(vec![self.perturb(value)])
    }

    fn perturb_batch(&self, values: Vec<u64>, _start_seed: Option<u64>) -> PerturbedData {
        PerturbedData::GRR(self.perturb_batch(values))
    }

    fn aggregate_batch(&self, perturbed: PerturbedData) -> Vec<f64> {
        match perturbed {
            PerturbedData::GRR(values) => self.aggregate_batch(values),
            _ => panic!("GRR aggregate_batch expects GRR perturbed data"),
        }
    }

    fn get_analytical_mse(&self, n: u64) -> f64 {
        self.get_analytical_mse(n)
    }

    fn set_parallel(&mut self, use_parallel: bool) {
        self.set_parallel(use_parallel);
    }
}

// Implement trait for OUE
impl FrequencyEstimatorTrait for oue::OUE {
    fn domain_size(&self) -> u64 {
        self.domain_size()
    }

    fn epsilon(&self) -> f64 {
        self.epsilon()
    }

    fn perturb_single(&self, value: u64, _seed: Option<u64>) -> PerturbedData {
        PerturbedData::BitPacked(vec![self.perturb(value)])
    }

    fn perturb_batch(&self, values: Vec<u64>, _start_seed: Option<u64>) -> PerturbedData {
        PerturbedData::BitPacked(self.perturb_batch(values))
    }

    fn aggregate_batch(&self, perturbed: PerturbedData) -> Vec<f64> {
        match perturbed {
            PerturbedData::BitPacked(values) => self.aggregate_batch(values),
            _ => panic!("OUE aggregate_batch expects BitPacked perturbed data"),
        }
    }

    fn get_analytical_mse(&self, n: u64) -> f64 {
        self.get_analytical_mse(n)
    }

    fn set_parallel(&mut self, use_parallel: bool) {
        self.set_parallel(use_parallel);
    }
}

// Implement trait for RUE
impl FrequencyEstimatorTrait for rue::RUE {
    fn domain_size(&self) -> u64 {
        self.domain_size()
    }

    fn epsilon(&self) -> f64 {
        self.epsilon()
    }

    fn perturb_single(&self, value: u64, _seed: Option<u64>) -> PerturbedData {
        PerturbedData::BitPacked(vec![self.perturb(value)])
    }

    fn perturb_batch(&self, values: Vec<u64>, _start_seed: Option<u64>) -> PerturbedData {
        PerturbedData::BitPacked(self.perturb_batch(values))
    }

    fn aggregate_batch(&self, perturbed: PerturbedData) -> Vec<f64> {
        match perturbed {
            PerturbedData::BitPacked(values) => self.aggregate_batch(values),
            _ => panic!("RUE aggregate_batch expects BitPacked perturbed data"),
        }
    }

    fn get_analytical_mse(&self, n: u64) -> f64 {
        self.get_analytical_mse(n)
    }

    fn set_parallel(&mut self, use_parallel: bool) {
        self.set_parallel(use_parallel);
    }
}

// Implement trait for OLH
impl FrequencyEstimatorTrait for olh::OLH {
    fn domain_size(&self) -> u64 {
        self.domain_size()
    }

    fn epsilon(&self) -> f64 {
        self.epsilon()
    }

    fn perturb_single(&self, value: u64, seed: Option<u64>) -> PerturbedData {
        let seed = seed.unwrap_or(0);
        PerturbedData::OLH(vec![self.perturb(value, seed)])
    }

    fn perturb_batch(&self, values: Vec<u64>, start_seed: Option<u64>) -> PerturbedData {
        let start_seed = start_seed.unwrap_or(0);
        PerturbedData::OLH(self.perturb_batch(values, start_seed))
    }

    fn aggregate_batch(&self, perturbed: PerturbedData) -> Vec<f64> {
        match perturbed {
            PerturbedData::OLH(values) => self.aggregate_batch(values),
            _ => panic!("OLH aggregate_batch expects OLH perturbed data"),
        }
    }

    fn get_analytical_mse(&self, n: u64) -> f64 {
        self.get_analytical_mse(n)
    }

    fn set_parallel(&mut self, use_parallel: bool) {
        self.set_parallel(use_parallel);
    }
}

/// Wrapper struct that can hold any frequency estimation protocol
pub struct FrequencyEstimator {
    estimator: Arc<Mutex<dyn FrequencyEstimatorTrait>>,
}

impl FrequencyEstimator {
    /// Create a new FrequencyEstimator from a protocol instance
    pub fn new<T: FrequencyEstimatorTrait + 'static>(estimator: T) -> Self {
        Self {
            estimator: Arc::new(Mutex::new(estimator)),
        }
    }

    /// Create a GRR estimator
    pub fn grr(epsilon: f64, domain_size: u64) -> Self {
        Self::new(grr::GRR::new(epsilon, domain_size))
    }

    /// Create an OUE estimator
    pub fn oue(epsilon: f64, domain_size: u64) -> Self {
        Self::new(oue::OUE::new(epsilon, domain_size))
    }

    /// Create a RUE estimator
    pub fn rue(epsilon: f64, domain_size: u64) -> Self {
        Self::new(rue::RUE::new(epsilon, domain_size))
    }

    /// Create an OLH estimator
    pub fn olh(epsilon: f64, domain_size: u64) -> Self {
        Self::new(olh::OLH::new(epsilon, domain_size))
    }

    /// Get domain size
    pub fn domain_size(&self) -> u64 {
        self.estimator.lock().unwrap().domain_size()
    }

    /// Get epsilon
    pub fn epsilon(&self) -> f64 {
        self.estimator.lock().unwrap().epsilon()
    }

    /// Perturb a single value
    pub fn perturb(&self, value: u64, seed: Option<u64>) -> PerturbedData {
        self.estimator.lock().unwrap().perturb_single(value, seed)
    }

    /// Perturb a batch of values
    pub fn perturb_batch(&self, values: Vec<u64>, start_seed: Option<u64>) -> PerturbedData {
        self.estimator
            .lock()
            .unwrap()
            .perturb_batch(values, start_seed)
    }

    /// Aggregate perturbed data
    pub fn aggregate_batch(&self, perturbed: PerturbedData) -> Vec<f64> {
        self.estimator.lock().unwrap().aggregate_batch(perturbed)
    }

    /// Get analytical MSE
    pub fn get_analytical_mse(&self, n: u64) -> f64 {
        self.estimator.lock().unwrap().get_analytical_mse(n)
    }

    /// Enable/disable parallel processing
    pub fn set_parallel(&self, use_parallel: bool) {
        self.estimator.lock().unwrap().set_parallel(use_parallel);
    }
}
