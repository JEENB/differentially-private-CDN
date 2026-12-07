use frequency_estimation::FrequencyEstimator;

/// Example comparing all four protocols on the same dataset
fn main() {
    println!("=== Protocol Comparison Example ===\n");

    // Parameters
    let epsilon = 1.0;
    let domain_size = 10;

    // Generate test data
    let true_values = vec![0, 1, 2, 2, 3, 3, 3, 4, 5, 6, 7, 7, 8, 9];
    let n = true_values.len() as u64;

    // Count true frequencies
    let mut true_counts = vec![0u64; domain_size as usize];
    for &v in &true_values {
        true_counts[v as usize] += 1;
    }

    println!("Test dataset:");
    println!("  Values: {:?}", true_values);
    println!("  True frequencies: {:?}\n", true_counts);

    // Test each protocol
    let protocols = vec![
        ("GRR", FrequencyEstimator::grr(epsilon, domain_size)),
        ("OUE", FrequencyEstimator::oue(epsilon, domain_size)),
        ("RUE", FrequencyEstimator::rue(epsilon, domain_size)),
        ("OLH", FrequencyEstimator::olh(epsilon, domain_size)),
    ];

    for (name, estimator) in protocols {
        println!("--- {} ---", name);

        // Perturb
        let perturbed = if name == "OLH" {
            estimator.perturb_batch(true_values.clone(), Some(1000))
        } else {
            estimator.perturb_batch(true_values.clone(), None)
        };

        // Aggregate
        let estimates = estimator.aggregate_batch(perturbed);

        // Calculate MSE
        let analytical_mse = estimator.get_analytical_mse(n);

        // Calculate empirical MSE
        let mut empirical_mse = 0.0;
        for (i, &est) in estimates.iter().enumerate() {
            let error = est - true_counts[i] as f64;
            empirical_mse += error * error;
        }
        empirical_mse /= domain_size as f64;

        println!(
            "  Estimates: {:?}",
            estimates
                .iter()
                .map(|&x| format!("{:.2}", x))
                .collect::<Vec<_>>()
        );
        println!("  Analytical MSE: {:.6}", analytical_mse);
        println!("  Empirical MSE:  {:.6}\n", empirical_mse);
    }

    // Example: Using the wrapper to switch protocols dynamically
    println!("--- Dynamic Protocol Switching ---");

    let protocols_vec = vec![
        ("GRR", FrequencyEstimator::grr(epsilon, domain_size)),
        ("OUE", FrequencyEstimator::oue(epsilon, domain_size)),
    ];

    for (name, estimator) in protocols_vec {
        println!(
            "{} - Domain size: {}, Epsilon: {}",
            name,
            estimator.domain_size(),
            estimator.epsilon()
        );
    }
}
