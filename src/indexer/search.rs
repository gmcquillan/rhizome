use crate::indexer::fts::{FtsIndex, FtsSearchResult};
use crate::indexer::ollama::OllamaClient;
use crate::indexer::qdrant::{QdrantClient, SearchResult as VectorSearchResult};
use anyhow::Result;
use std::collections::HashMap;
use tracing::debug;

const RRF_K: f64 = 60.0; // Standard RRF constant

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchMode {
    Hybrid,
    Semantic,
    Keyword,
}

impl std::str::FromStr for SearchMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "hybrid" => Ok(SearchMode::Hybrid),
            "semantic" | "vector" => Ok(SearchMode::Semantic),
            "keyword" | "bm25" | "fts" => Ok(SearchMode::Keyword),
            _ => Err(format!("Unknown search mode: {}", s)),
        }
    }
}

#[derive(Debug, Clone)]
pub struct HybridSearchResult {
    pub url: String,
    pub title: String,
    pub snippet: String,
    pub score: f64,
    pub vector_rank: Option<usize>,
    pub keyword_rank: Option<usize>,
    pub quality_score: f32,
    pub content_simhash: u64,
}

pub struct HybridSearcher<'a> {
    ollama: &'a OllamaClient,
    qdrant: &'a QdrantClient,
    fts: &'a FtsIndex,
}

impl<'a> HybridSearcher<'a> {
    pub fn new(ollama: &'a OllamaClient, qdrant: &'a QdrantClient, fts: &'a FtsIndex) -> Self {
        Self {
            ollama,
            qdrant,
            fts,
        }
    }

    pub async fn search(
        &self,
        query: &str,
        limit: usize,
        mode: SearchMode,
    ) -> Result<Vec<HybridSearchResult>> {
        match mode {
            SearchMode::Hybrid => self.hybrid_search(query, limit).await,
            SearchMode::Semantic => self.semantic_search(query, limit).await,
            SearchMode::Keyword => self.keyword_search(query, limit),
        }
    }

    async fn hybrid_search(&self, query: &str, limit: usize) -> Result<Vec<HybridSearchResult>> {
        // Fetch more results from each source for better fusion
        let fetch_limit = (limit * 5).max(50);

        // Run both searches in parallel
        let (vector_results, keyword_results) =
            tokio::join!(self.semantic_search_raw(query, fetch_limit), async {
                self.keyword_search_raw(query, fetch_limit)
            });

        let vector_results = vector_results?;
        let keyword_results = keyword_results?;

        debug!(
            "Hybrid search: {} vector results, {} keyword results",
            vector_results.len(),
            keyword_results.len()
        );

        // Apply Reciprocal Rank Fusion
        let fused = self.reciprocal_rank_fusion(&vector_results, &keyword_results);

        // Take top results
        let results: Vec<HybridSearchResult> = fused.into_iter().take(limit).collect();

        Ok(results)
    }

    async fn semantic_search(&self, query: &str, limit: usize) -> Result<Vec<HybridSearchResult>> {
        let results = self.semantic_search_raw(query, limit).await?;

        Ok(results
            .into_iter()
            .enumerate()
            .map(|(i, r)| HybridSearchResult {
                url: r.url,
                title: r.title,
                snippet: truncate_snippet(&r.chunk_text, 200),
                score: r.score as f64,
                vector_rank: Some(i + 1),
                keyword_rank: None,
                quality_score: r.quality_score,
                content_simhash: r.content_simhash,
            })
            .collect())
    }

    fn keyword_search(&self, query: &str, limit: usize) -> Result<Vec<HybridSearchResult>> {
        let results = self.keyword_search_raw(query, limit)?;

        Ok(results
            .into_iter()
            .enumerate()
            .map(|(i, r)| HybridSearchResult {
                url: r.url,
                title: r.title,
                snippet: r.snippet,
                score: -r.rank, // BM25 returns negative scores (lower is better)
                vector_rank: None,
                keyword_rank: Some(i + 1),
                quality_score: r.quality_score,
                content_simhash: r.content_simhash,
            })
            .collect())
    }

    async fn semantic_search_raw(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<VectorSearchResult>> {
        let embedding = self.ollama.embed_query(query).await?;
        self.qdrant.search(&embedding, limit).await
    }

    fn keyword_search_raw(&self, query: &str, limit: usize) -> Result<Vec<FtsSearchResult>> {
        self.fts.search(query, limit)
    }

    fn reciprocal_rank_fusion(
        &self,
        vector_results: &[VectorSearchResult],
        keyword_results: &[FtsSearchResult],
    ) -> Vec<HybridSearchResult> {
        // Track RRF scores and metadata by URL
        let mut url_scores: HashMap<String, RrfEntry> = HashMap::new();

        // 5a. Apply chunk position bias and re-rank vector results
        let mut position_adjusted: Vec<(usize, &VectorSearchResult, f64)> = vector_results
            .iter()
            .enumerate()
            .map(|(i, r)| {
                // Position decay: chunk 0 = 1.0, chunk 50 ≈ 0.91
                let position_factor = 1.0 / (1.0 + 0.002 * r.chunk_index as f64);
                let adjusted_score = r.score as f64 * position_factor;
                (i, r, adjusted_score)
            })
            .collect();

        // Sort by position-adjusted score descending
        position_adjusted.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap());

        // Process re-ranked vector results — use best (max) chunk score per URL, not sum
        for (rank, (_orig_idx, result, _adj_score)) in position_adjusted.iter().enumerate() {
            let rrf_score = 1.0 / (RRF_K + (rank + 1) as f64);

            url_scores
                .entry(result.url.clone())
                .and_modify(|entry| {
                    if rrf_score > entry.rrf_vector {
                        entry.rrf_vector = rrf_score;
                        entry.vector_rank = Some(rank + 1);
                        // Use snippet from best-ranked chunk
                        if entry.keyword_rank.is_none() {
                            entry.snippet = truncate_snippet(&result.chunk_text, 200);
                        }
                    }
                    // Take max quality score
                    if result.quality_score > entry.quality_score {
                        entry.quality_score = result.quality_score;
                    }
                })
                .or_insert(RrfEntry {
                    url: result.url.clone(),
                    title: result.title.clone(),
                    snippet: truncate_snippet(&result.chunk_text, 200),
                    rrf_vector: rrf_score,
                    rrf_keyword: 0.0,
                    vector_rank: Some(rank + 1),
                    keyword_rank: None,
                    quality_score: result.quality_score,
                    content_simhash: result.content_simhash,
                });
        }

        // Process keyword results — one score per URL (FTS already deduplicates by page)
        for (rank, result) in keyword_results.iter().enumerate() {
            let rrf_score = 1.0 / (RRF_K + (rank + 1) as f64);

            url_scores
                .entry(result.url.clone())
                .and_modify(|entry| {
                    if rrf_score > entry.rrf_keyword {
                        entry.rrf_keyword = rrf_score;
                        entry.keyword_rank = Some(rank + 1);
                        // Prefer keyword snippet (has highlighting)
                        if !result.snippet.is_empty() {
                            entry.snippet = result.snippet.clone();
                        }
                    }
                    // Take max quality score
                    if result.quality_score > entry.quality_score {
                        entry.quality_score = result.quality_score;
                    }
                    if entry.content_simhash == 0 {
                        entry.content_simhash = result.content_simhash;
                    }
                })
                .or_insert(RrfEntry {
                    url: result.url.clone(),
                    title: result.title.clone(),
                    snippet: result.snippet.clone(),
                    rrf_vector: 0.0,
                    rrf_keyword: rrf_score,
                    vector_rank: None,
                    keyword_rank: Some(rank + 1),
                    quality_score: result.quality_score,
                    content_simhash: result.content_simhash,
                });
        }

        // 5b. Sort by quality-weighted combined RRF score (descending)
        let mut results: Vec<_> = url_scores.into_values().collect();
        results.sort_by(|a, b| {
            let quality_boost_a = 0.5 + a.quality_score as f64;
            let quality_boost_b = 0.5 + b.quality_score as f64;
            let score_a = (a.rrf_vector + a.rrf_keyword) * quality_boost_a;
            let score_b = (b.rrf_vector + b.rrf_keyword) * quality_boost_b;
            score_b.partial_cmp(&score_a).unwrap()
        });

        // Near-duplicate suppression
        let results = Self::suppress_near_duplicates(results);

        // Convert to HybridSearchResult
        results
            .into_iter()
            .map(|entry| {
                let quality_boost = 0.5 + entry.quality_score as f64;
                let final_score = (entry.rrf_vector + entry.rrf_keyword) * quality_boost;
                HybridSearchResult {
                    url: entry.url,
                    title: entry.title,
                    snippet: entry.snippet,
                    score: final_score,
                    vector_rank: entry.vector_rank,
                    keyword_rank: entry.keyword_rank,
                    quality_score: entry.quality_score,
                    content_simhash: entry.content_simhash,
                }
            })
            .collect()
    }

    /// Suppress near-duplicate results by SimHash Hamming distance.
    /// Keeps the highest-scoring URL from each cluster of near-duplicates.
    fn suppress_near_duplicates(results: Vec<RrfEntry>) -> Vec<RrfEntry> {
        use crate::indexer::simhash::hamming_distance;

        const MAX_HAMMING_DISTANCE: u32 = 10;

        let mut kept: Vec<RrfEntry> = Vec::new();

        for entry in results {
            if entry.content_simhash == 0 {
                kept.push(entry);
                continue;
            }

            let is_duplicate = kept.iter().any(|existing| {
                existing.content_simhash != 0
                    && hamming_distance(existing.content_simhash, entry.content_simhash)
                        <= MAX_HAMMING_DISTANCE
            });

            if !is_duplicate {
                kept.push(entry);
            }
        }

        kept
    }
}

struct RrfEntry {
    url: String,
    title: String,
    snippet: String,
    rrf_vector: f64,
    rrf_keyword: f64,
    vector_rank: Option<usize>,
    keyword_rank: Option<usize>,
    quality_score: f32,
    content_simhash: u64,
}

fn truncate_snippet(text: &str, max_len: usize) -> String {
    if text.len() <= max_len {
        return text.to_string();
    }

    // Find a valid char boundary at or before max_len
    let mut end = max_len;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }

    // Try to break at word boundary
    let truncated = &text[..end];
    if let Some(pos) = truncated.rfind(char::is_whitespace) {
        format!("{}...", &truncated[..pos])
    } else {
        format!("{}...", truncated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_search_mode_parsing() {
        assert_eq!("hybrid".parse::<SearchMode>().unwrap(), SearchMode::Hybrid);
        assert_eq!(
            "semantic".parse::<SearchMode>().unwrap(),
            SearchMode::Semantic
        );
        assert_eq!(
            "vector".parse::<SearchMode>().unwrap(),
            SearchMode::Semantic
        );
        assert_eq!(
            "keyword".parse::<SearchMode>().unwrap(),
            SearchMode::Keyword
        );
        assert_eq!("bm25".parse::<SearchMode>().unwrap(), SearchMode::Keyword);
        assert!("invalid".parse::<SearchMode>().is_err());
    }

    #[test]
    fn test_truncate_snippet() {
        let short = "Short text";
        assert_eq!(truncate_snippet(short, 100), "Short text");

        let long = "This is a much longer text that should be truncated at a word boundary";
        let truncated = truncate_snippet(long, 30);
        assert!(truncated.len() <= 33); // 30 + "..."
        assert!(truncated.ends_with("..."));
    }

    #[test]
    fn test_rrf_score_calculation() {
        // RRF score for rank 1: 1/(60+1) = 0.0164
        // RRF score for rank 2: 1/(60+2) = 0.0161
        let score1 = 1.0 / (RRF_K + 1.0);
        let score2 = 1.0 / (RRF_K + 2.0);

        assert!(score1 > score2);
        assert!((score1 - 0.0164).abs() < 0.001);
    }
}
