use frequency_estimation::FrequencyEstimator;
use frequency_estimation::PerturbedData;

/// Example demonstrating RAPPOR Unary Encoding (RUE) protocol
fn main() {
    println!("=== RUE (RAPPOR Unary Encoding) Example ===\n");

    // Parameters
    let epsilon = 1.0;
    let domain_size = 10;

    // Create a RUE estimator using the wrapper API
    let estimator = FrequencyEstimator::rue(epsilon, domain_size);

    println!("Created RUE estimator:");
    println!("  Epsilon: {}", estimator.epsilon());
    println!("  Domain size: {}\n", estimator.domain_size());

    // Generate some test data
    let true_values = vec![0, 1, 2, 2, 3, 3, 3, 4, 5, 6];
    println!("True values: {:?}", true_values);

    // Count true frequencies
    let mut true_counts = vec![0u64; domain_size as usize];
    for &v in &true_values {
        true_counts[v as usize] += 1;
    }
    println!("True frequencies: {:?}\n", true_counts);

    // Perturb the values
    let perturbed = estimator.perturb_batch(true_values.clone(), None);

    // Extract perturbed data from PerturbedData enum
    let perturbed_packed = match perturbed {
        PerturbedData::BitPacked(vals) => vals,
        _ => panic!("Expected BitPacked perturbed data"),
    };

    println!(
        "Perturbed data: {} packed byte vectors",
        perturbed_packed.len()
    );
    println!(
        "  First perturbed value: {:?} ({} bytes)",
        perturbed_packed[0],
        perturbed_packed[0].len()
    );

    // Aggregate to get frequency estimates
    let estimates = estimator.aggregate_batch(PerturbedData::BitPacked(perturbed_packed.clone()));

    println!("\nFrequency estimates:");
    for (i, &est) in estimates.iter().enumerate() {
        println!("  Value {}: {:.2} (true: {})", i, est, true_counts[i]);
    }

    // Calculate analytical MSE
    let n = true_values.len() as u64;
    let mse = estimator.get_analytical_mse(n);
    println!("\nAnalytical MSE (n={}): {:.6}", n, mse);

    // Example: Using RUE directly (without wrapper)
    println!("\n--- Direct RUE API Example ---");
    use frequency_estimation::rue::RUE;

    let rue = RUE::new(epsilon, domain_size);

    let direct_perturbed = rue.perturb_batch(true_values.clone());
    let direct_estimates = rue.aggregate_batch(direct_perturbed);

    println!("Direct API estimates:");
    for (i, &est) in direct_estimates.iter().enumerate() {
        println!("  Value {}: {:.2}", i, est);
    }
}
