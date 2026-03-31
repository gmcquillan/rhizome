/// Mean Reciprocal Rank: 1/rank of the first relevant result.
/// Returns 0.0 if no relevant result found.
pub fn mrr(ranked_urls: &[String], relevant: &std::collections::HashMap<String, u32>) -> f64 {
    for (i, url) in ranked_urls.iter().enumerate() {
        if relevant.get(url).copied().unwrap_or(0) > 0 {
            return 1.0 / (i as f64 + 1.0);
        }
    }
    0.0
}

/// Precision@K: fraction of top-K results that are relevant.
pub fn precision_at_k(
    ranked_urls: &[String],
    relevant: &std::collections::HashMap<String, u32>,
    k: usize,
) -> f64 {
    let top_k = &ranked_urls[..ranked_urls.len().min(k)];
    if top_k.is_empty() {
        return 0.0;
    }
    let hits = top_k
        .iter()
        .filter(|url| relevant.get(*url).copied().unwrap_or(0) > 0)
        .count();
    hits as f64 / k as f64
}

/// Success@K: 1.0 if any relevant result in top-K, 0.0 otherwise.
pub fn success_at_k(
    ranked_urls: &[String],
    relevant: &std::collections::HashMap<String, u32>,
    k: usize,
) -> f64 {
    let top_k = &ranked_urls[..ranked_urls.len().min(k)];
    if top_k
        .iter()
        .any(|url| relevant.get(url).copied().unwrap_or(0) > 0)
    {
        1.0
    } else {
        0.0
    }
}

/// nDCG@K: Normalized Discounted Cumulative Gain.
/// Uses graded relevance values from the qrels.
pub fn ndcg_at_k(
    ranked_urls: &[String],
    relevant: &std::collections::HashMap<String, u32>,
    k: usize,
) -> f64 {
    let top_k = &ranked_urls[..ranked_urls.len().min(k)];

    // DCG of the actual ranking
    let dcg: f64 = top_k
        .iter()
        .enumerate()
        .map(|(i, url)| {
            let rel = relevant.get(url).copied().unwrap_or(0) as f64;
            rel / (i as f64 + 2.0).log2()
        })
        .sum();

    // Ideal DCG: sort relevance grades descending
    let mut ideal_rels: Vec<f64> = relevant.values().map(|&r| r as f64).collect();
    ideal_rels.sort_by(|a, b| b.partial_cmp(a).unwrap());
    ideal_rels.truncate(k);

    let idcg: f64 = ideal_rels
        .iter()
        .enumerate()
        .map(|(i, &rel)| rel / (i as f64 + 2.0).log2())
        .sum();

    if idcg == 0.0 {
        0.0
    } else {
        dcg / idcg
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn make_relevant(pairs: &[(&str, u32)]) -> HashMap<String, u32> {
        pairs
            .iter()
            .map(|(url, rel)| (url.to_string(), *rel))
            .collect()
    }

    #[test]
    fn test_mrr_first_position() {
        let ranked = vec!["a".into(), "b".into(), "c".into()];
        let relevant = make_relevant(&[("a", 2)]);
        assert!((mrr(&ranked, &relevant) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn test_mrr_third_position() {
        let ranked = vec!["x".into(), "y".into(), "a".into()];
        let relevant = make_relevant(&[("a", 1)]);
        assert!((mrr(&ranked, &relevant) - 1.0 / 3.0).abs() < 1e-9);
    }

    #[test]
    fn test_mrr_no_match() {
        let ranked = vec!["x".into(), "y".into()];
        let relevant = make_relevant(&[("a", 1)]);
        assert!((mrr(&ranked, &relevant)).abs() < 1e-9);
    }

    #[test]
    fn test_precision_at_k() {
        let ranked = vec!["a".into(), "b".into(), "c".into(), "d".into(), "e".into()];
        let relevant = make_relevant(&[("a", 2), ("c", 1), ("z", 2)]);
        // 2 of top 5 are relevant
        assert!((precision_at_k(&ranked, &relevant, 5) - 2.0 / 5.0).abs() < 1e-9);
        // 1 of top 2 is relevant
        assert!((precision_at_k(&ranked, &relevant, 2) - 1.0 / 2.0).abs() < 1e-9);
    }

    #[test]
    fn test_success_at_k_hit() {
        let ranked = vec!["x".into(), "y".into(), "a".into()];
        let relevant = make_relevant(&[("a", 1)]);
        assert!((success_at_k(&ranked, &relevant, 3) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn test_success_at_k_miss() {
        let ranked = vec!["x".into(), "y".into()];
        let relevant = make_relevant(&[("a", 1)]);
        assert!((success_at_k(&ranked, &relevant, 2)).abs() < 1e-9);
    }

    #[test]
    fn test_ndcg_perfect_ranking() {
        // Relevant docs in perfect order
        let ranked = vec!["a".into(), "b".into(), "c".into()];
        let relevant = make_relevant(&[("a", 3), ("b", 2), ("c", 1)]);
        assert!((ndcg_at_k(&ranked, &relevant, 3) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn test_ndcg_reversed_ranking() {
        // Relevant docs in worst order
        let ranked = vec!["c".into(), "b".into(), "a".into()];
        let relevant = make_relevant(&[("a", 3), ("b", 2), ("c", 1)]);
        let score = ndcg_at_k(&ranked, &relevant, 3);
        // Should be less than 1.0 since ordering is suboptimal
        assert!(score < 1.0);
        assert!(score > 0.0);
    }

    #[test]
    fn test_ndcg_no_relevant() {
        let ranked = vec!["x".into(), "y".into()];
        let relevant = make_relevant(&[]);
        assert!((ndcg_at_k(&ranked, &relevant, 2)).abs() < 1e-9);
    }
}
