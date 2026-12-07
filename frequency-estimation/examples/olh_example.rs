use frequency_estimation::FrequencyEstimator;
use frequency_estimation::PerturbedData;

/// Example demonstrating Optimized Local Hashing (OLH) protocol
fn main() {
    println!("=== OLH (Optimized Local Hashing) Example ===\n");

    // Parameters
    let epsilon = 1.0;
    let domain_size = 10;

    // Create an OLH estimator using the wrapper API
    let estimator = FrequencyEstimator::olh(epsilon, domain_size);

    println!("Created OLH estimator:");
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

    // Perturb the values (OLH requires a start_seed)
    let start_seed = 1000;
    let perturbed = estimator.perturb_batch(true_values.clone(), Some(start_seed));

    // Extract perturbed data from PerturbedData enum
    let perturbed_pairs = match perturbed {
        PerturbedData::OLH(vals) => vals,
        _ => panic!("Expected OLH perturbed data"),
    };

    println!(
        "Perturbed data: {} [hash, seed] pairs",
        perturbed_pairs.len()
    );
    println!(
        "  First few pairs: {:?}",
        &perturbed_pairs[..3.min(perturbed_pairs.len())]
    );

    // Aggregate to get frequency estimates
    let estimates = estimator.aggregate_batch(PerturbedData::OLH(perturbed_pairs.clone()));

    println!("\nFrequency estimates:");
    for (i, &est) in estimates.iter().enumerate() {
        println!("  Value {}: {:.2} (true: {})", i, est, true_counts[i]);
    }

    // Calculate analytical MSE
    let n = true_values.len() as u64;
    let mse = estimator.get_analytical_mse(n);
    println!("\nAnalytical MSE (n={}): {:.6}", n, mse);

    // Example: Using OLH directly (without wrapper)
    println!("\n--- Direct OLH API Example ---");
    use frequency_estimation::olh::OLH;

    let olh = OLH::new(epsilon, domain_size);

    let direct_perturbed = olh.perturb_batch(true_values.clone(), start_seed);
    let direct_estimates = olh.aggregate_batch(direct_perturbed);

    println!("Direct API estimates:");
    for (i, &est) in direct_estimates.iter().enumerate() {
        println!("  Value {}: {:.2}", i, est);
    }
}
