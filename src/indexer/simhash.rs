use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

/// Compute a 64-bit SimHash from text content using word 3-shingles.
///
/// SimHash works by:
/// 1. Breaking text into overlapping word n-grams (shingles)
/// 2. Hashing each shingle to a 64-bit value
/// 3. For each bit position, summing +1 (if bit=1) or -1 (if bit=0)
/// 4. Final hash: bit=1 where sum>0, bit=0 where sum<=0
///
/// Two documents with Hamming distance ≤10 share roughly 80%+ content.
///
/// Note: Uses `DefaultHasher` which is not guaranteed stable across Rust versions.
/// If the hash algorithm changes after a toolchain upgrade, a reindex will recalculate
/// all SimHash values. Existing near-duplicate detection may silently degrade until then.
pub fn compute_simhash(text: &str) -> u64 {
    let words: Vec<&str> = text.split_whitespace().collect();

    if words.len() < 3 {
        // Too short for shingles — hash the whole thing
        if words.is_empty() {
            return 0;
        }
        let mut hasher = DefaultHasher::new();
        text.hash(&mut hasher);
        return hasher.finish();
    }

    let mut v = [0i32; 64];

    for window in words.windows(3) {
        let shingle = format!("{} {} {}", window[0], window[1], window[2]);
        let mut hasher = DefaultHasher::new();
        shingle.hash(&mut hasher);
        let hash = hasher.finish();

        for (i, count) in v.iter_mut().enumerate() {
            if (hash >> i) & 1 == 1 {
                *count += 1;
            } else {
                *count -= 1;
            }
        }
    }

    let mut simhash: u64 = 0;
    for (i, count) in v.iter().enumerate() {
        if *count > 0 {
            simhash |= 1u64 << i;
        }
    }

    simhash
}

/// Compute the Hamming distance (number of differing bits) between two SimHashes.
pub fn hamming_distance(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_identical_content_same_hash() {
        let text = "The quick brown fox jumps over the lazy dog";
        assert_eq!(compute_simhash(text), compute_simhash(text));
    }

    #[test]
    fn test_different_content_different_hash() {
        let h1 = compute_simhash("Article about climate change and renewable energy policy");
        let h2 = compute_simhash("Recipe for chocolate chip cookies with brown sugar");
        assert_ne!(h1, h2);
    }

    #[test]
    fn test_similar_content_low_distance() {
        let base = "Topic A with details. Topic B with details. Topic C with details. Topic D with details.";
        let variant = "Topic B with details. Topic A with details. Topic D with details. Topic C with details.";
        let dist = hamming_distance(compute_simhash(base), compute_simhash(variant));
        assert!(dist <= 15, "Similar content should have low Hamming distance, got {}", dist);
    }

    #[test]
    fn test_dissimilar_content_high_distance() {
        let h1 = compute_simhash("Artificial intelligence machine learning neural networks deep learning transformers");
        let h2 = compute_simhash("Gardening tips for spring planting tomatoes basil herbs raised bed composting soil");
        let dist = hamming_distance(h1, h2);
        assert!(dist > 15, "Dissimilar content should have high Hamming distance, got {}", dist);
    }

    #[test]
    fn test_hamming_distance_identical() {
        assert_eq!(hamming_distance(0, 0), 0);
        assert_eq!(hamming_distance(u64::MAX, u64::MAX), 0);
    }

    #[test]
    fn test_hamming_distance_one_bit() {
        assert_eq!(hamming_distance(0b0000, 0b0001), 1);
    }

    #[test]
    fn test_empty_content() {
        let h = compute_simhash("");
        assert_eq!(h, 0);
    }
}
