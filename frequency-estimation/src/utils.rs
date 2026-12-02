use rand::distr::weighted::WeightedIndex;
use rand::prelude::*;

/// Weighted sampler similar to np.random.choice(choices, size=size, p=p)
pub fn weighted_sampler<T: Copy>(choices: Vec<T>, size: usize, p: Vec<f64>) -> Vec<T> {
    assert_eq!(
        p.len(),
        choices.len(),
        "Must provide exactly the same number of probabilities as choices"
    );
    let dist = WeightedIndex::new(&p).unwrap();
    let mut rng = rand::rng();
    (0..size)
        .map(|_| {
            let idx = dist.sample(&mut rng);
            choices[idx]
        })
        .collect()
}

pub fn pack_bits(bit_vector: Vec<bool>) -> Vec<u8> {
    // TODO: maybe use something instead of u8.
    let mut packed: Vec<u8> = vec![0; (bit_vector.len() + 7) / 8];
    for (i, &bit) in bit_vector.iter().enumerate() {
        if bit {
            let byte_index = i / 8;
            let bit_index = 7 - (i % 8);
            packed[byte_index] |= 1 << bit_index;
        }
    }
    packed
}

pub fn unpack_bits(packed: Vec<u8>, bit_count: usize) -> Vec<bool> {
    let mut bit_vector = vec![false; bit_count];
    for (i, &byte) in packed.iter().enumerate() {
        for j in 0..8 {
            let bit_index = i * 8 + j;
            if bit_index >= bit_count {
                break;
            }
            let bit = (byte >> (7 - j)) & 1;
            bit_vector[bit_index] = bit == 1;
        }
    }
    bit_vector
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_weighted_sampler() {
        let choices = vec![true, false];
        let p = vec![0.5, 0.5];
        let size = 1000;
        let result = weighted_sampler(choices, size, p);
        assert_eq!(result.len(), size);
        for &choice in &result {
            assert!(choice == true || choice == false);
        }
        let count_true = result.iter().filter(|&c| *c == true).count();
        let count_false = result.iter().filter(|&c| *c == false).count();
        assert!(count_true > 0);
        assert!(count_false > 0);
        assert!((count_true as f64 / size as f64 - 0.5).abs() < 0.05);
        assert!((count_false as f64 / size as f64 - 0.5).abs() < 0.05);
    }

    #[test]
    fn test_weighted_sampler_different_lengths() {
        let choices = vec![true, false];
        let p = vec![0.2, 0.8];
        let size = 1000;
        let result = weighted_sampler(choices, size, p);
        assert_eq!(result.len(), size);
        for &choice in &result {
            assert!(choice == true || choice == false);
        }
        let count_true = result.iter().filter(|&c| *c == true).count();
        let count_false = result.iter().filter(|&c| *c == false).count();
        assert!(count_true > 0);
        assert!(count_false > 0);
        assert!((count_true as f64 / size as f64 - 0.2).abs() < 0.05);
        assert!((count_false as f64 / size as f64 - 0.8).abs() < 0.05);
    }

    #[test]
    fn test_pack_bits() {
        let bit_vector = vec![true, false, true, false, true, false, true, false];
        let packed = pack_bits(bit_vector);
        assert_eq!(packed.len(), 1);
        assert_eq!(packed[0], 0b10101010);
    }

    #[test]
    fn test_pack_bits_different_lengths() {
        let bit_vector = vec![
            true, false, true, false, true, false, true, false, true, false, true, false, true,
            false, true, false,
        ];
        let packed = pack_bits(bit_vector);
        println!("{:?}", packed);
        assert_eq!(packed.len(), 2);
        assert_eq!(packed[0], 0b10101010);
        assert_eq!(packed[1], 0b10101010);
    }

    #[test]
    fn test_unpack_bits() {
        let packed = vec![0b10101010];
        let bit_vector = unpack_bits(packed, 8);
        assert_eq!(bit_vector.len(), 8);
        assert_eq!(
            bit_vector,
            vec![true, false, true, false, true, false, true, false]
        );
    }

    #[test]
    fn test_pack_bits_non_power_of_two_length() {
        let bit_vector = vec![
            true, false, true, false, true, false, true, false, true, false,
        ];
        let packed = pack_bits(bit_vector.clone());
        assert_eq!(packed.len(), 2);
        assert_eq!(packed[0], 0b10101010);
        assert_eq!(packed[1], 0b10000000);
        let unpacked = unpack_bits(packed, 10);
        assert_eq!(unpacked, bit_vector);
    }

    #[test]
    fn test_unpack_bits_non_power_of_two_length() {
        let packed = vec![0b01001100, 0b10000000];
        let bit_vector = unpack_bits(packed.clone(), 10);
        assert_eq!(bit_vector.len(), 10);
        // Check actual values
        let expected = vec![
            false, true, false, false, true, true, false, false, true, false,
        ];
        assert_eq!(bit_vector, expected);
        // Re-pack and get first 10 bits back
        let repacked = pack_bits(expected.clone());
        assert_eq!(repacked, packed);
    }
}
