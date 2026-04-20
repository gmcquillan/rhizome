use crate::indexer::fts::{FtsIndex, FtsSearchResult};
use crate::indexer::ollama::OllamaClient;
use crate::indexer::vec_store::{SearchResult as VectorSearchResult, VecStore};
use anyhow::Result;
use std::collections::{HashMap, HashSet};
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
    pub graph_rank: Option<usize>,
    pub quality_score: f32,
    pub content_simhash: u64,
}

pub struct HybridSearcher<'a> {
    ollama: &'a OllamaClient,
    vec_store: &'a VecStore<'a>,
    fts: &'a FtsIndex,
    graph_config: Option<crate::config::GraphConfig>,
    fts_or_fallback_threshold: usize,
}

impl<'a> HybridSearcher<'a> {
    pub fn new(ollama: &'a OllamaClient, vec_store: &'a VecStore<'a>, fts: &'a FtsIndex) -> Self {
        Self {
            ollama,
            vec_store,
            fts,
            graph_config: None,
            fts_or_fallback_threshold: 0,
        }
    }

    pub fn with_graph_config(mut self, config: crate::config::GraphConfig) -> Self {
        self.graph_config = Some(config);
        self
    }

    pub fn with_fts_or_fallback_threshold(mut self, threshold: usize) -> Self {
        self.fts_or_fallback_threshold = threshold;
        self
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
        let fused = self.reciprocal_rank_fusion(query, &vector_results, &keyword_results);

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
                graph_rank: None,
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
                graph_rank: None,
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
        self.vec_store.search(&embedding, limit)
    }

    fn keyword_search_raw(&self, query: &str, limit: usize) -> Result<Vec<FtsSearchResult>> {
        self.fts
            .search_with_fallback(query, limit, self.fts_or_fallback_threshold)
    }

    fn reciprocal_rank_fusion(
        &self,
        query: &str,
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
                    description: String::new(),
                    snippet: truncate_snippet(&result.chunk_text, 200),
                    rrf_vector: rrf_score,
                    rrf_keyword: 0.0,
                    rrf_graph: 0.0,
                    vector_rank: Some(rank + 1),
                    keyword_rank: None,
                    graph_rank: None,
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
                    if entry.description.is_empty() {
                        entry.description = result.description.clone();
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
                    description: result.description.clone(),
                    snippet: result.snippet.clone(),
                    rrf_vector: 0.0,
                    rrf_keyword: rrf_score,
                    rrf_graph: 0.0,
                    vector_rank: None,
                    keyword_rank: Some(rank + 1),
                    graph_rank: None,
                    quality_score: result.quality_score,
                    content_simhash: result.content_simhash,
                });
        }

        // Compute graph scores for all URLs
        let all_urls: Vec<String> = url_scores.keys().cloned().collect();
        let graph_scores = self.compute_graph_scores(query, &all_urls);

        if !graph_scores.is_empty() {
            let mut graph_ranked: Vec<(String, f64)> = graph_scores.into_iter().collect();
            graph_ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap());

            for (rank, (url, _score)) in graph_ranked.iter().enumerate() {
                if let Some(entry) = url_scores.get_mut(url) {
                    entry.rrf_graph = 1.0 / (RRF_K + (rank + 1) as f64);
                    entry.graph_rank = Some(rank + 1);
                }
            }
        }

        // 5b. Sort by quality-weighted combined RRF score (descending)
        let mut results: Vec<_> = url_scores.into_values().collect();
        results.sort_by(|a, b| {
            let score_a = Self::compute_final_score(a, query);
            let score_b = Self::compute_final_score(b, query);
            score_b.partial_cmp(&score_a).unwrap()
        });

        // Near-duplicate suppression
        let results = Self::suppress_near_duplicates(results);

        // Convert to HybridSearchResult
        results
            .into_iter()
            .map(|entry| {
                let final_score = Self::compute_final_score(&entry, query);
                HybridSearchResult {
                    url: entry.url,
                    title: entry.title,
                    snippet: entry.snippet,
                    score: final_score,
                    vector_rank: entry.vector_rank,
                    keyword_rank: entry.keyword_rank,
                    graph_rank: entry.graph_rank,
                    quality_score: entry.quality_score,
                    content_simhash: entry.content_simhash,
                }
            })
            .collect()
    }

    /// Compute the final boosted score for an RRF entry.
    /// Combines quality boost, query-overlap boost, and title-match boost.
    /// Pages appearing in both vector and keyword results get a bonus,
    /// but pages appearing in only one aren't penalized.
    fn compute_final_score(entry: &RrfEntry, query: &str) -> f64 {
        let quality_boost = 0.5 + entry.quality_score as f64;
        let overlap_boost = 1.0 + 0.3 * compute_query_overlap(query, &entry.title, &entry.description);
        let title_boost = compute_title_boost(query, &entry.title);

        // Use the stronger signal as the base, with a bonus for appearing in both
        let (primary, secondary) = if entry.rrf_vector >= entry.rrf_keyword {
            (entry.rrf_vector, entry.rrf_keyword)
        } else {
            (entry.rrf_keyword, entry.rrf_vector)
        };
        let rrf_combined = primary + 0.5 * secondary + 0.3 * entry.rrf_graph;

        rrf_combined * quality_boost * overlap_boost * title_boost
    }

    fn compute_graph_scores(&self, query: &str, urls: &[String]) -> HashMap<String, f64> {
        let config = match &self.graph_config {
            Some(c) if c.enabled => c,
            _ => return HashMap::new(),
        };

        let conn = self.fts.conn();
        let mut scores = HashMap::new();

        for url in urls {
            let authority = crate::indexer::graph::get_graph_authority(conn, url).unwrap_or(0.0);
            let entity_relevance = self.compute_entity_relevance(conn, query, url);

            let graph_score = config.authority_weight * authority
                + config.entity_weight * entity_relevance;

            if graph_score > 0.0 {
                scores.insert(url.clone(), graph_score);
            }
        }

        scores
    }

    fn compute_entity_relevance(&self, conn: &rusqlite::Connection, query: &str, url: &str) -> f64 {
        // Get page_id for URL
        let page_id: Option<String> = conn.query_row(
            "SELECT page_id FROM pages WHERE url = ?1",
            rusqlite::params![url],
            |row| row.get(0),
        ).ok();

        let page_id = match page_id {
            Some(id) => id,
            None => return 0.0,
        };

        // Check if any entity on this page matches the query
        let query_lower = query.to_lowercase();
        let entities = crate::indexer::entity_extractor::get_page_entities(conn, &page_id)
            .unwrap_or_default();

        let mut max_relevance = 0.0;
        for entity in &entities {
            if entity.name.to_lowercase().contains(&query_lower)
                || query_lower.contains(&entity.name.to_lowercase())
            {
                let relevance = entity.confidence * (1.0 + (entity.mention_count as f64).ln());
                if relevance > max_relevance {
                    max_relevance = relevance;
                }
            }
        }

        max_relevance.min(1.0)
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
    description: String,
    snippet: String,
    rrf_vector: f64,
    rrf_keyword: f64,
    rrf_graph: f64,
    vector_rank: Option<usize>,
    keyword_rank: Option<usize>,
    graph_rank: Option<usize>,
    quality_score: f32,
    content_simhash: u64,
}

/// English stopwords — short common words that carry no topical signal.
/// Meaningful short terms like "AI", "ML", "Go", "UI", "DB" are intentionally absent.
fn stopwords() -> HashSet<&'static str> {
    [
        "a", "an", "am", "as", "at", "be", "by", "do", "go", "he", "if", "in", "is", "it",
        "me", "my", "no", "of", "on", "or", "so", "to", "up", "us", "we",
        "the", "and", "for", "are", "but", "not", "you", "all", "can", "has", "her", "his",
        "its", "our", "was", "who", "did", "had", "how", "may", "nor", "own", "too",
    ]
    .into_iter()
    .collect()
}

/// Extract meaningful query terms, filtering stopwords instead of by length.
fn extract_query_terms(query: &str) -> Vec<String> {
    let stops = stopwords();
    query
        .split_whitespace()
        .map(|t| t.to_lowercase())
        .filter(|t| !t.is_empty() && !stops.contains(t.as_str()))
        .collect()
}

/// Compute what fraction of query terms appear in the title + description.
/// Returns 0.0-1.0.
fn compute_query_overlap(query: &str, title: &str, description: &str) -> f64 {
    let query_terms = extract_query_terms(query);

    if query_terms.is_empty() {
        return 0.0;
    }

    let haystack = format!("{} {}", title, description).to_lowercase();

    let matches = query_terms
        .iter()
        .filter(|term| haystack.contains(term.as_str()))
        .count();

    matches as f64 / query_terms.len() as f64
}

/// Compute a title-match boost multiplier.
/// If any query terms appear in the title, boost the result.
/// Returns 1.0 (no boost) to 1.4 (strong title match).
fn compute_title_boost(query: &str, title: &str) -> f64 {
    let query_terms = extract_query_terms(query);

    if query_terms.is_empty() {
        return 1.0;
    }

    let title_lower = title.to_lowercase();
    let matches = query_terms
        .iter()
        .filter(|term| title_lower.contains(term.as_str()))
        .count();

    let match_ratio = matches as f64 / query_terms.len() as f64;

    // 0% match = 1.0x, 100% match = 1.4x
    1.0 + 0.4 * match_ratio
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

    #[test]
    fn test_query_term_overlap() {
        let score = compute_query_overlap("climate change energy", "Climate Change: A Comprehensive Guide", "This article about climate change discusses energy policy");
        assert!(score > 0.5, "High overlap should score > 0.5, got {}", score);

        let score_low = compute_query_overlap("climate change energy", "Tildes", "Various topics from the community");
        assert!(score_low < 0.3, "Low overlap should score < 0.3, got {}", score_low);
    }

    #[test]
    fn test_title_match_boost() {
        let boost = compute_title_boost("climate change", "Climate Change: What You Need to Know");
        assert!(boost > 1.0, "Title match should boost > 1.0, got {}", boost);

        let no_boost = compute_title_boost("climate change", "Tildes");
        assert!((no_boost - 1.0).abs() < f64::EPSILON, "No title match should be 1.0, got {}", no_boost);
    }
}
